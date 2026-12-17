//! MCP server exposing the OpenSSL CLA/personnel query API
//! (`https://api.openssl.org`, the Django rewrite of `omc-tools` QueryApp)
//! as MCP tools, on top of [`osslp_query_client`].
//!
//! Both transports are provided: stdio (default, for agent client configs)
//! and streamable HTTP ([`serve_http`]).

use std::fmt;

use osslp_query_client::QueryClient;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorCode,
    Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::{json, Value};

/// Tool execution error. Rendered as MCP tool-result content with
/// `is_error: true`; only unexpected API/transport failures and invalid
/// arguments produce it.
#[derive(Debug)]
pub struct ToolError(String);

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<osslp_query_client::Error> for ToolError {
    fn from(error: osslp_query_client::Error) -> Self {
        ToolError(error.to_string())
    }
}

/// Email-shaped per the API's identity rule: no whitespace and a non-empty
/// local part and domain around a single `@`.
fn email_like(value: &str) -> bool {
    !value.chars().any(char::is_whitespace)
        && value
            .split_once('@')
            .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty())
}

/// Extracts the email from `Name <email>` style input.
fn extract_angle_email(input: &str) -> Option<String> {
    let start = input.find('<')? + 1;
    let end = input[start..].find('>')? + start;
    let email = input[start..end].trim();
    email_like(email).then(|| email.to_string())
}

/// Splits `Name <email>` input into lookup candidates: the bare name part
/// (if any) and the email (from brackets, or the input itself when
/// email-shaped). Mirrors the legacy DB layer, which extracts the email
/// from angle brackets before matching.
fn split_name_and_email(input: &str) -> (Option<String>, Option<String>) {
    let input = input.trim();
    let email = extract_angle_email(input).or_else(|| {
        if email_like(input) {
            Some(input.to_string())
        } else {
            None
        }
    });
    let name_part = if input.contains('<') {
        let name = input[..input.find('<').expect("contains '<' checked above")].trim();
        (!name.is_empty()).then(|| name.to_string())
    } else {
        Some(input.to_string())
    };
    (name_part, email)
}

/// MCP tools over the OpenSSL personnel/CLA API.
pub struct OmcTools {
    client: QueryClient,
}

impl OmcTools {
    pub fn new(client: QueryClient) -> Self {
        Self { client }
    }
}

const INSTRUCTIONS: &str = r#"Query the OpenSSL project personnel and CLA database
(https://api.openssl.org).

Identity matching: ids are plain values matched exactly - full name
("Matt Caswell"), nick ("matt"), GitHub login ("mattcaswell"), GHE id,
or an email address. The "type:value" prefixes of the legacy Perl API
(e.g. "github:mattcaswell") are NOT understood by this deployment; pass
the bare value.

Typical questions:
- "Is X an OpenSSL committer / OTC / foundation member?" - use
  find_person and inspect `memberof` (active memberships only), or
  group_details for the complete roster including past members with end
  dates.
- "Does X have a signed CLA?" - use cla_status (recommended), which
  resolves the person and checks all their identities in one call.
  Exact single-email checks use email_has_cla.
- Group names include: commit, commit-alumni, otc, osf, corporation,
  foundation, bots."#;

impl OmcTools {
    /// Full record of a person: their identities, membership (group ->
    /// join date) and tags. Ids are matched exactly against name, nick,
    /// GitHub login, GHE id or email (plain values only).
    async fn find_person(&self, id: String) -> Result<Value, ToolError> {
        let person = self.client.find_person(id.as_str()).await?;
        Ok(match person {
            Some(person) => json!({"found": true, "person": person}),
            None => json!({
                "found": false,
                "id": id,
                "hint": "no person matches this id; try another spelling, the GitHub login, or an email address"
            }),
        })
    }

    /// Groups a person belongs to with the date they joined or were
    /// reinstated (active memberships only). Returns `found: false` for
    /// unknown persons.
    async fn person_membership(&self, id: String) -> Result<Value, ToolError> {
        let membership = self.client.membership(id.as_str()).await?;
        Ok(match membership {
            Some(groups) => json!({"found": true, "groups": groups}),
            None => json!({"found": false, "id": id}),
        })
    }

    /// Whether a person is a member of a group, with the date they joined
    /// or were reinstated. Note: `member: false` also results when the
    /// person is unknown.
    async fn person_is_member_of(&self, id: String, group: String) -> Result<Value, ToolError> {
        let member = self.client.is_member_of(id.as_str(), &group).await?;
        Ok(match member {
            Some(since) => json!({"member": true, "since": since}),
            None => json!({"member": false}),
        })
    }

    /// Value of an application-specific tag for a person (tags include
    /// "rev", "pgp" and "country").
    async fn person_tag_value(&self, id: String, tag: String) -> Result<Value, ToolError> {
        let value = self.client.find_person_tag(id.as_str(), &tag).await?;
        Ok(match value {
            Some(value) => json!({"found": true, "tag": tag, "value": value}),
            None => json!({"found": false, "tag": tag}),
        })
    }

    /// Email identities under which a person has an active CLA. An empty
    /// list means the person is unknown or has no active CLA.
    async fn person_cla_identities(&self, id: String) -> Result<Value, ToolError> {
        let identities = self.client.person_clas(id.as_str()).await?;
        let count = identities.len();
        Ok(json!({"identities": identities, "count": count}))
    }

    /// Whether an exact email address has an active CLA on file. The email
    /// must be exact and email-shaped ("user@domain"); other shapes are
    /// rejected. Unknown emails yield `has_cla: false`.
    async fn email_has_cla(&self, email: String) -> Result<Value, ToolError> {
        let has_cla = self.client.has_cla(&email).await?;
        Ok(json!({"email": email, "has_cla": has_cla}))
    }

    /// Identity lists of a group's active members.
    async fn group_members(&self, group: String) -> Result<Value, ToolError> {
        let members = self.client.members_of(&group).await?;
        let count = members.len();
        Ok(json!({"group": group, "members": members, "count": count}))
    }

    /// Email addresses of a group's members that have an active CLA.
    async fn group_cla_emails(&self, group: String) -> Result<Value, ToolError> {
        let emails = self.client.group_clas(&group).await?;
        let count = emails.len();
        Ok(json!({"group": group, "emails": emails, "count": count}))
    }

    /// All people known to the database, each as a list of identities
    /// (plain strings and typed {"github": ...}-style entries).
    async fn list_people(&self) -> Result<Value, ToolError> {
        let people = self.client.list_people().await?;
        let count = people.len();
        Ok(json!({"people": people, "count": count}))
    }

    /// All email identities with an active CLA (large list, ~1300 entries).
    async fn list_clas(&self) -> Result<Value, ToolError> {
        let identities = self.client.list_clas().await?;
        let count = identities.len();
        Ok(json!({"identities": identities, "count": count}))
    }

    /// One-stop answer to "is this person a member with an active CLA?".
    /// Resolves the person (falling back to the bracketed email of
    /// "Name <email>" input), lists their groups and CLA identities, and
    /// additionally checks the exact email if one is available.
    async fn cla_status(&self, id_or_email: String) -> Result<Value, ToolError> {
        let input = id_or_email.trim().to_string();
        let (name_part, email) = split_name_and_email(&input);

        let mut candidates: Vec<String> = Vec::new();
        if let Some(name) = &name_part {
            candidates.push(name.clone());
        }
        if let Some(candidate) = &email {
            if !candidates.contains(candidate) {
                candidates.push(candidate.clone());
            }
        }
        if candidates.is_empty() {
            candidates.push(input.clone());
        }

        let mut resolved = None;
        for candidate in &candidates {
            if let Some(person) = self.client.find_person(candidate).await? {
                resolved = Some((candidate.clone(), person));
                break;
            }
        }

        let mut result = json!({"input": input, "has_cla": false});
        if let Some((id, person)) = resolved {
            let identities = self.client.person_clas(&id).await?;
            let has_cla = !identities.is_empty();
            result["person_found"] = json!(true);
            result["person_id"] = json!(id);
            result["groups"] = json!(person.memberof);
            result["cla_identities"] = json!(identities);
            if has_cla {
                result["has_cla"] = json!(true);
            }
        } else {
            result["person_found"] = json!(false);
        }

        if let Some(email) = email {
            let exact = self.client.has_cla(&email).await?;
            result["exact_email"] = json!({"email": email, "has_cla": exact});
            if exact {
                result["has_cla"] = json!(true);
            }
        }

        Ok(result)
    }

    /// Names and company affiliation (CCLA) for one CLA signer, by exact
    /// email.
    async fn contributor(&self, email: String) -> Result<Value, ToolError> {
        let summary = self.client.contributor(&email).await?;
        Ok(match summary {
            Some(contributor) => json!({"found": true, "contributor": contributor}),
            None => json!({"found": false, "email": email}),
        })
    }

    /// One page of the CLA signer roster, keyed by email (200 entries per
    /// page). Includes each signer's GitHub login, known emails, company
    /// and committer tenure.
    async fn contributors_page(&self, page: Option<u32>) -> Result<Value, ToolError> {
        let page = page.unwrap_or(1);
        let contributors = self.client.contributors(page).await?.unwrap_or_default();
        let count = contributors.len();
        Ok(json!({"page": page, "contributors": contributors, "count": count}))
    }

    /// Complete roster of a group: active AND past members, with each
    /// person's full membership history (including end dates), identities,
    /// emails and CLA emails.
    async fn group_details(&self, group: String) -> Result<Value, ToolError> {
        let detail = self.client.group_details(&group).await?;
        Ok(match detail {
            Some(detail) => json!({"found": true, "group": detail}),
            None => json!({"found": false, "group": group}),
        })
    }
}

// Schema metadata and typed dispatch share one catalog. A manual handler keeps
// unknown tools and invalid arguments as protocol errors (-32601 and -32602).
macro_rules! define_tools {
    ($(
        $name:ident($params:ident) {
            $($arg:ident: $ty:ty => $doc:literal,)*
        } => $description:literal;
    )*) => {
        $(
            #[derive(serde::Deserialize, schemars::JsonSchema)]
            #[allow(non_camel_case_types)]
            struct $params {
                $(#[doc = $doc] $arg: $ty,)*
            }
        )*

        impl OmcTools {
            fn tool_definitions() -> Vec<Tool> {
                vec![$({
                    let schema = schemars::SchemaGenerator::default()
                        .into_root_schema_for::<$params>();
                    let mut schema = serde_json::to_value(schema)
                        .expect("serialize input schema")
                        .as_object()
                        .expect("object input schema")
                        .clone();
                    schema.entry("properties").or_insert_with(|| json!({}));
                    Tool::new(stringify!($name), $description, schema)
                }),*]
            }

            async fn dispatch(
                &self,
                name: &str,
                arguments: Value,
            ) -> Result<CallToolResult, ErrorData> {
                match name {
                    $(stringify!($name) => {
                        let $params { $($arg,)* } = serde_json::from_value(arguments)
                            .map_err(|error| ErrorData::invalid_params(
                                format!("invalid parameters: {error}"), None,
                            ))?;
                        Ok(match self.$name($($arg),*).await {
                            Ok(value) => CallToolResult::success(vec![
                                ContentBlock::text(value.to_string()),
                            ]),
                            Err(error) => CallToolResult::error(vec![
                                ContentBlock::text(error.to_string()),
                            ]),
                        })
                    },)*
                    _ => Err(ErrorData::new(
                        ErrorCode::METHOD_NOT_FOUND,
                        format!("method not found: {name}"),
                        None,
                    )),
                }
            }
        }
    };
}

define_tools! {
    find_person(find_person_Request) {
        id: String => "Person id: name, nick, GitHub login, GHE id or email.",
    } => "Full record of a person: their identities, membership (group ->\njoin date) and tags. Ids are matched exactly against name, nick,\nGitHub login, GHE id or email (plain values only).";
    person_membership(person_membership_Request) {
        id: String => "Person id: name, nick, GitHub login, GHE id or email.",
    } => "Groups a person belongs to with the date they joined or were\nreinstated (active memberships only). Returns `found: false` for\nunknown persons.";
    person_is_member_of(person_is_member_of_Request) {
        id: String => "Person id: name, nick, GitHub login, GHE id or email.",
        group: String => "Group name, e.g. \"commit\", \"otc\", \"foundation\".",
    } => "Whether a person is a member of a group, with the date they joined\nor were reinstated. Note: `member: false` also results when the\nperson is unknown.";
    person_tag_value(person_tag_value_Request) {
        id: String => "Person id: name, nick, GitHub login, GHE id or email.",
        tag: String => "Tag name, e.g. \"rev\", \"pgp\", \"country\".",
    } => "Value of an application-specific tag for a person (tags include\n\"rev\", \"pgp\" and \"country\").";
    person_cla_identities(person_cla_identities_Request) {
        id: String => "Person id: name, nick, GitHub login, GHE id or email.",
    } => "Email identities under which a person has an active CLA. An empty\nlist means the person is unknown or has no active CLA.";
    email_has_cla(email_has_cla_Request) {
        email: String => "Exact email address to check.",
    } => "Whether an exact email address has an active CLA on file. The email\nmust be exact and email-shaped (\"user@domain\"); other shapes are\nrejected. Unknown emails yield `has_cla: false`.";
    group_members(group_members_Request) {
        group: String => "Group name, e.g. \"commit\", \"otc\", \"foundation\".",
    } => "Identity lists of a group's active members.";
    group_cla_emails(group_cla_emails_Request) {
        group: String => "Group name, e.g. \"commit\", \"otc\", \"foundation\".",
    } => "Email addresses of a group's members that have an active CLA.";
    list_people(list_people_Request) {} => "All people known to the database, each as a list of identities\n(plain strings and typed {\"github\": ...}-style entries).";
    list_clas(list_clas_Request) {} => "All email identities with an active CLA (large list, ~1300 entries).";
    cla_status(cla_status_Request) {
        id_or_email: String => "Person id or email, optionally as \"Name <email>\".",
    } => "One-stop answer to \"is this person a member with an active CLA?\".\nResolves the person (falling back to the bracketed email of\n\"Name <email>\" input), lists their groups and CLA identities, and\nadditionally checks the exact email if one is available.";
    contributor(contributor_Request) {
        email: String => "Exact email address of the CLA signer.",
    } => "Names and company affiliation (CCLA) for one CLA signer, by exact\nemail.";
    contributors_page(contributors_page_Request) {
        page: Option<u32> => "1-based page number; defaults to 1.",
    } => "One page of the CLA signer roster, keyed by email (200 entries per\npage). Includes each signer's GitHub login, known emails, company\nand committer tenure.";
    group_details(group_details_Request) {
        group: String => "Group name, e.g. \"commit\", \"commit-alumni\", \"otc\".",
    } => "Complete roster of a group: active AND past members, with each\nperson's full membership history (including end dates), identities,\nemails and CLA emails.";
}

impl ServerHandler for OmcTools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "osslp-mcp-server",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(Self::tool_definitions()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.dispatch(
            &request.name,
            Value::Object(request.arguments.unwrap_or_default()),
        )
        .await
        .map(Into::into)
    }
}

/// Builds an rmcp handler with all osslp tools registered.
pub fn mcp_server(client: QueryClient) -> OmcTools {
    OmcTools::new(client)
}

/// Runs the MCP server on stdin/stdout (JSON-RPC over stdio).
pub async fn serve_stdio(client: QueryClient) -> std::io::Result<()> {
    use rmcp::service::{QuitReason, ServerInitializeError};

    let service = match mcp_server(client).serve(rmcp::transport::stdio()).await {
        Ok(service) => service,
        // EOF before initialization is a normal stdio client disconnect.
        Err(ServerInitializeError::ConnectionClosed(_)) => return Ok(()),
        Err(error) => return Err(std::io::Error::other(error.to_string())),
    };
    match service.waiting().await.map_err(std::io::Error::other)? {
        QuitReason::JoinError(error) => Err(std::io::Error::other(error)),
        _ => Ok(()),
    }
}

fn http_app(
    client: QueryClient,
    config: rmcp::transport::streamable_http_server::StreamableHttpServerConfig,
) -> axum::Router {
    use rmcp::transport::streamable_http_server::{
        session::local::LocalSessionManager, StreamableHttpService,
    };
    use std::{sync::Arc, time::Duration};
    use tower_http::cors::{AllowHeaders, AllowOrigin, Any, CorsLayer};

    let service = StreamableHttpService::new(
        move || Ok(mcp_server(client.clone())),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    axum::Router::new().route_service("/", service).layer(
        CorsLayer::new()
            .allow_origin(AllowOrigin::mirror_request())
            .allow_headers(AllowHeaders::mirror_request())
            .allow_methods(Any)
            .expose_headers([axum::http::HeaderName::from_static("mcp-session-id")])
            .max_age(Duration::from_secs(86400)),
    )
}

/// Runs the MCP server as a native rmcp streamable HTTP endpoint at `/`.
pub async fn serve_http(client: QueryClient, addr: impl Into<String>) -> std::io::Result<()> {
    use rmcp::transport::streamable_http_server::StreamableHttpServerConfig;

    let listener = tokio::net::TcpListener::bind(addr.into()).await?;
    // Preserve the existing externally reachable --http/container behavior.
    // Deployments should enforce their host/origin policy at the reverse proxy.
    let config = StreamableHttpServerConfig::default().disable_allowed_hosts();
    let cancellation = config.cancellation_token.clone();
    let _cancel_on_drop = cancellation.clone().drop_guard();
    axum::serve(listener, http_app(client, config))
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            cancellation.cancel();
        })
        .await
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = terminate.recv() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod http_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_shape_check() {
        assert!(email_like("nikolap@openssl.org"));
        assert!(email_like("a@b@c"));
        assert!(!email_like("@openssl.org"));
        assert!(!email_like("nikolap@"));
        assert!(!email_like("not-an-email"));
        assert!(!email_like("nik olap@openssl.org"));
    }

    #[test]
    fn extracts_bracketed_email() {
        assert_eq!(
            extract_angle_email("Nikola Pajkovsky <nikolap@openssl.org>"),
            Some("nikolap@openssl.org".to_string())
        );
        assert_eq!(extract_angle_email("no brackets here"), None);
        assert_eq!(extract_angle_email("<not-an-email>"), None);
        assert_eq!(extract_angle_email("broken <nickolap@openssl.org"), None);
    }

    #[test]
    fn splits_input_into_lookup_candidates() {
        let (name, email) = split_name_and_email("Nikola Pajkovsky <nikolap@openssl.org>");
        assert_eq!(name.as_deref(), Some("Nikola Pajkovsky"));
        assert_eq!(email.as_deref(), Some("nikolap@openssl.org"));

        let (name, email) = split_name_and_email("npajkovsky");
        assert_eq!(name.as_deref(), Some("npajkovsky"));
        assert_eq!(email, None);

        let (name, email) = split_name_and_email("nikolap@openssl.org");
        assert_eq!(name.as_deref(), Some("nikolap@openssl.org"));
        assert_eq!(email.as_deref(), Some("nikolap@openssl.org"));

        let (name, email) = split_name_and_email("<nikolap@openssl.org>");
        assert_eq!(name, None);
        assert_eq!(email.as_deref(), Some("nikolap@openssl.org"));

        let (name, email) = split_name_and_email("  Nikola Pajkovsky  ");
        assert_eq!(name.as_deref(), Some("Nikola Pajkovsky"));
        assert_eq!(email, None);
    }
}
