//! Async REST client for the OpenSSL CLA/personnel query API.
//!
//! Covers the version 0 API (`/0/...`) as served by
//! `omc-tools/QueryApp/bin/query.psgi` and by its Django rewrite in
//! `openssl/images` `cla-app` (deployed at `https://api.openssl.org`).
//! See `examples/live.rs` for a smoke test against the live service.
//!
//! | Method | Endpoint |
//! |---|---|
//! | [`QueryClient::list_people`] | `GET /0/People` |
//! | [`QueryClient::find_person`] | `GET /0/Person/:name` |
//! | [`QueryClient::membership`] | `GET /0/Person/:name/Membership` |
//! | [`QueryClient::is_member_of`] | `GET /0/Person/:name/IsMemberOf/:group` |
//! | [`QueryClient::find_person_tag`] | `GET /0/Person/:name/ValueOfTag/:tag` |
//! | [`QueryClient::person_clas`] | `GET /0/Person/:name/HasCLA` |
//! | [`QueryClient::has_cla`] | `GET /0/HasCLA/:id` |
//! | [`QueryClient::members_of`] | `GET /0/Group/:group/Members` |
//! | [`QueryClient::group_clas`] | `GET /0/Group/:group/CLAs` |
//! | [`QueryClient::list_clas`] | `GET /0/CLAs` |
//!
//! Server semantics encoded in this client:
//!
//! - `204 No Content` means "no result". List-returning methods yield an
//!   empty vector, single-result methods yield `None`, and
//!   [`QueryClient::has_cla`] yields `false`.
//! - `400 Bad Request` (the legacy psgi server's "Malformed identity"
//!   answer) becomes [`Error::BadRequest`]. [`QueryClient::has_cla`]
//!   pre-validates the identity locally and fails without a network round
//!   trip; the Django deployment would instead report "no CLA" (204) for
//!   malformed ids.
//! - A `:name` may be given as `type:value` (e.g. `fullname:Nikola Pajkovsky`);
//!   see [`PersonRef`]. The psgi backend parses such names and matches
//!   typed ids; the Django deployment matches plain values only (name,
//!   nick, github, ghe, email, identity string) and returns 204 for typed
//!   strings, so prefer plain lookups there.
//! - Path segments are percent-encoded; the server percent-decodes them
//!   again, so values such as `Jöhn Döe` survive the round trip.
//! - Membership dates and tag values are application-specific JSON scalars
//!   or arrays ([`serde_json::Value`]); [`Person::member_dates`] stringifies
//!   them for convenience.
//! - [`QueryClient::get_raw`] is an escape hatch for future API versions.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};
use reqwest::{Client, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Percent-encodes one URL path segment: RFC 3986 `pchar` characters
/// (including `:` for `type:value` ids) pass through, everything else is
/// encoded, so segments never leak `/` or `%` into the routing.
const SEGMENT_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

fn encode_segment(input: &str) -> String {
    utf8_percent_encode(input, SEGMENT_SET).to_string()
}

fn is_emailish(id: &str) -> bool {
    !id.chars().any(char::is_whitespace)
        && id
            .split_once('@')
            .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty())
}

fn unwrap_single(payload: Value) -> Option<Value> {
    match payload {
        Value::Array(items) => items.into_iter().next(),
        other => Some(other),
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty() && s != "0",
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn snippet(body: &str) -> String {
    if body.chars().count() <= 512 {
        body.to_string()
    } else {
        body.chars().take(512).collect()
    }
}

/// Errors produced by [`QueryClient`].
#[derive(Debug, Error)]
pub enum Error {
    #[error("request to {url} failed: {source}")]
    Http {
        url: Url,
        #[source]
        source: reqwest::Error,
    },
    #[error("invalid URL: {0}")]
    Url(#[from] url::ParseError),
    #[error("client configuration error: {0}")]
    Config(String),
    #[error("could not decode JSON response from {url} (HTTP {status}): {source}")]
    Decode {
        url: Url,
        status: u16,
        #[source]
        source: serde_json::Error,
    },
    #[error("bad request: {body}")]
    BadRequest { body: String },
    #[error("unexpected HTTP status for {url}: {status}")]
    Status { url: Url, status: StatusCode },
}

/// One identity of a person, as stored in the person database.
///
/// Ids are either plain strings (usually email addresses or short names) or
/// typed ids serialized as single-entry JSON objects, e.g.
/// `{"fullname":"Nikola Pajkovsky"}` or `{"github":"npajkovsky"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Id {
    Typed(BTreeMap<String, String>),
    Plain(String),
}

impl Id {
    pub fn typed(kind: impl Into<String>, value: impl Into<String>) -> Self {
        Id::Typed(BTreeMap::from([(kind.into(), value.into())]))
    }

    pub fn plain(value: impl Into<String>) -> Self {
        Id::Plain(value.into())
    }

    pub fn kind(&self) -> Option<&str> {
        match self {
            Id::Typed(map) => map.keys().next().map(String::as_str),
            Id::Plain(_) => None,
        }
    }

    pub fn value(&self) -> Option<&str> {
        match self {
            Id::Typed(map) => map.values().next().map(String::as_str),
            Id::Plain(s) => Some(s),
        }
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Id::Typed(map) => match map.iter().next() {
                Some((kind, value)) => write!(f, "{kind}:{value}"),
                None => Ok(()),
            },
            Id::Plain(s) => f.write_str(s),
        }
    }
}

/// How to address a person on the wire.
///
/// The server treats a name of the form `type:value` (one colon) as a typed
/// id and anything else as a plain id. [`PersonRef::Plain`] strings that
/// contain a colon are therefore interpreted as typed ids by the server;
/// use [`PersonRef::typed`] to be explicit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersonRef {
    Typed { kind: String, value: String },
    Plain(String),
}

impl PersonRef {
    pub fn typed(kind: impl Into<String>, value: impl Into<String>) -> Self {
        PersonRef::Typed {
            kind: kind.into(),
            value: value.into(),
        }
    }

    pub fn plain(value: impl Into<String>) -> Self {
        PersonRef::Plain(value.into())
    }

    pub fn name(value: impl Into<String>) -> Self {
        Self::typed("name", value)
    }

    pub fn fullname(value: impl Into<String>) -> Self {
        Self::typed("fullname", value)
    }

    pub fn email(value: impl Into<String>) -> Self {
        Self::typed("email", value)
    }

    pub fn github(value: impl Into<String>) -> Self {
        Self::typed("github", value)
    }

    pub fn raw(&self) -> String {
        match self {
            PersonRef::Typed { kind, value } => format!("{kind}:{value}"),
            PersonRef::Plain(s) => s.clone(),
        }
    }
}

impl From<&str> for PersonRef {
    fn from(s: &str) -> Self {
        PersonRef::Plain(s.to_string())
    }
}

impl From<&String> for PersonRef {
    fn from(s: &String) -> Self {
        PersonRef::Plain(s.clone())
    }
}

impl From<String> for PersonRef {
    fn from(s: String) -> Self {
        PersonRef::Plain(s)
    }
}

impl fmt::Display for PersonRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw())
    }
}

/// The complete record of a person, as returned by
/// [`QueryClient::find_person`].
///
/// `memberof` maps a group to the date (or dates) the person joined or was
/// reinstated; values keep their JSON type (number, string, or array).
/// `tags` holds application-specific tag values.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Person {
    pub ids: Vec<Id>,
    #[serde(default)]
    pub memberof: BTreeMap<String, Value>,
    #[serde(default)]
    pub tags: BTreeMap<String, Value>,
}

impl Person {
    pub fn tag(&self, tag: &str) -> Option<&Value> {
        self.tags.get(tag)
    }

    pub fn member_dates(&self, group: &str) -> Vec<String> {
        match self.memberof.get(group) {
            Some(Value::Array(items)) => items.iter().map(value_to_string).collect(),
            Some(value) => vec![value_to_string(value)],
            None => Vec::new(),
        }
    }
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Company affiliation recorded on a CCLA, as reported by the v1 API.
///
/// Absent affiliations appear as `{}` or `null` depending on the endpoint;
/// both deserialize into default fields here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Company {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub alias: Option<String>,
}

/// One entry of the paginated v1 contributor roster
/// (`v1/contributors?page=N`, 200 entries per page).
///
/// All fields except `email` may be absent or null; `committer_since` /
/// `committer_until` are ISO dates (`until` comes from the commit-alumni
/// group).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Contributor {
    pub email: String,
    #[serde(default)]
    pub public_name: Option<String>,
    #[serde(default)]
    pub full_name: Option<String>,
    #[serde(default)]
    pub company: Option<Company>,
    #[serde(default)]
    pub github: Option<String>,
    #[serde(default)]
    pub emails: Option<Vec<String>>,
    #[serde(default)]
    pub committer_since: Option<String>,
    #[serde(default)]
    pub committer_until: Option<String>,
}

/// The result of a single v1 contributor lookup (`v1/contributor/<email>`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContributorSummary {
    #[serde(default)]
    pub full_name: Option<String>,
    #[serde(default)]
    pub public_name: Option<String>,
    pub email: String,
    #[serde(default)]
    pub company: Option<Company>,
}

/// A group membership record as reported by the v1 API, with end date and
/// active status.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MembershipApi {
    pub group: String,
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub until: Option<String>,
    #[serde(default)]
    pub active: bool,
}

/// A person record as reported by the v1 API.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersonV1 {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub joined_at: Option<String>,
    #[serde(default)]
    pub github: Option<String>,
    #[serde(default)]
    pub ghe: Option<String>,
    #[serde(default)]
    pub nick: Option<String>,
    #[serde(default)]
    pub rev: Option<String>,
    #[serde(default)]
    pub pgp: Option<String>,
    #[serde(default)]
    pub emails: Vec<String>,
    #[serde(default)]
    pub identities: Vec<String>,
    #[serde(default)]
    pub memberships: Vec<MembershipApi>,
    #[serde(default)]
    pub icla_emails: Vec<String>,
}

/// One member of a v1 group roster: the person record (flattened) plus the
/// membership entry in the queried group.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GroupMember {
    #[serde(flatten)]
    pub person: PersonV1,
    #[serde(default)]
    pub membership: MembershipApi,
}

/// The complete v1 group roster (`v1/group/<group>`), including past
/// members.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GroupDetail {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub members: Vec<GroupMember>,
}

/// The v1 contributors page payload.
///
/// The current deployment returns the bare `{email: contributor}` map while
/// the repository wraps it in `{"contributors": ...}`; both are accepted.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
enum ContributorsPage {
    Wrapped {
        contributors: BTreeMap<String, Contributor>,
    },
    Bare(BTreeMap<String, Contributor>),
}

/// Client for the QueryApp version 0 REST API.
///
/// Cheap to clone; the underlying [`reqwest::Client`] pools connections and
/// is safe to share concurrently. The base URL may include a mount prefix
/// (e.g. `https://host/QueryApp`); query strings and fragments are ignored.
#[derive(Debug, Clone)]
pub struct QueryClient {
    base: Url,
    http: Client,
}

impl QueryClient {
    pub fn new(base_url: impl Into<String>) -> Result<Self, Error> {
        let http = Client::builder()
            .user_agent(concat!("osslp-query-client/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| Error::Config(e.to_string()))?;
        Self::with_http_client(base_url, http)
    }

    pub fn with_http_client(base_url: impl Into<String>, http: Client) -> Result<Self, Error> {
        let mut base = Url::parse(&base_url.into())?;
        base.set_query(None);
        base.set_fragment(None);
        let path = base.path().trim_end_matches('/').to_string();
        base.set_path(&path);
        Ok(Self { base, http })
    }

    pub fn base_url(&self) -> &Url {
        &self.base
    }

    fn url_for(&self, path: &str) -> Result<Url, Error> {
        let joined = format!("{}{}", self.base.as_str().trim_end_matches('/'), path);
        Ok(Url::parse(&joined)?)
    }

    fn endpoint(&self, segments: &[&str]) -> Result<Url, Error> {
        self.endpoint_at("0", segments)
    }

    fn endpoint_at(&self, version: &str, segments: &[&str]) -> Result<Url, Error> {
        let mut path = format!("/{version}");
        for segment in segments {
            path.push('/');
            path.push_str(&encode_segment(segment));
        }
        self.url_for(&path)
    }

    fn person_endpoint(&self, name: &PersonRef, tail: &[&str]) -> Result<Url, Error> {
        let raw = name.raw();
        let mut segments = Vec::with_capacity(2 + tail.len());
        segments.push("Person");
        segments.push(raw.as_str());
        segments.extend_from_slice(tail);
        self.endpoint(&segments)
    }

    async fn send_ext(
        &self,
        url: Url,
        not_found_is_none: bool,
    ) -> Result<Option<reqwest::Response>, Error> {
        let response = self
            .http
            .get(url.clone())
            .send()
            .await
            .map_err(|source| Error::Http {
                url: url.clone(),
                source,
            })?;
        let status = response.status();
        match status {
            StatusCode::OK => Ok(Some(response)),
            StatusCode::NO_CONTENT => Ok(None),
            StatusCode::NOT_FOUND if not_found_is_none => Ok(None),
            StatusCode::BAD_REQUEST => {
                let body = response.text().await.unwrap_or_default();
                Err(Error::BadRequest {
                    body: snippet(&body),
                })
            }
            _ => Err(Error::Status { url, status }),
        }
    }

    async fn get_json<T: DeserializeOwned>(&self, url: Url) -> Result<Option<T>, Error> {
        self.get_json_ext(url, false).await
    }

    async fn get_json_ext<T: DeserializeOwned>(
        &self,
        url: Url,
        not_found_is_none: bool,
    ) -> Result<Option<T>, Error> {
        let Some(response) = self.send_ext(url.clone(), not_found_is_none).await? else {
            return Ok(None);
        };
        let bytes = response.bytes().await.map_err(|source| Error::Http {
            url: url.clone(),
            source,
        })?;
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|source| Error::Decode {
                url,
                status: StatusCode::OK.as_u16(),
                source,
            })
    }

    async fn get_unwrapped(&self, url: Url) -> Result<Option<Value>, Error> {
        Ok(self.get_json::<Value>(url).await?.and_then(unwrap_single))
    }

    /// All people known to the database, as lists of their identities.
    pub async fn list_people(&self) -> Result<Vec<Vec<Id>>, Error> {
        let url = self.endpoint(&["People"])?;
        Ok(self.get_json(url).await?.unwrap_or_default())
    }

    /// The complete record of a person, or `None` if unknown.
    pub async fn find_person(&self, name: impl Into<PersonRef>) -> Result<Option<Person>, Error> {
        let url = self.person_endpoint(&name.into(), &[])?;
        self.get_json(url).await
    }

    /// The groups a person is a member of, with joining/reinstatement dates.
    pub async fn membership(
        &self,
        name: impl Into<PersonRef>,
    ) -> Result<Option<BTreeMap<String, Value>>, Error> {
        let url = self.person_endpoint(&name.into(), &["Membership"])?;
        self.get_json(url).await
    }

    /// The date(s) a person became or was reinstated member of a group.
    ///
    /// The server wraps the value in a one-element JSON array; the element is
    /// returned as-is (a scalar, or an array for multiple dates).
    pub async fn is_member_of(
        &self,
        name: impl Into<PersonRef>,
        group: &str,
    ) -> Result<Option<Value>, Error> {
        let url = self.person_endpoint(&name.into(), &["IsMemberOf", group])?;
        self.get_unwrapped(url).await
    }

    /// The value of an application-specific tag for a person.
    pub async fn find_person_tag(
        &self,
        name: impl Into<PersonRef>,
        tag: &str,
    ) -> Result<Option<Value>, Error> {
        let url = self.person_endpoint(&name.into(), &["ValueOfTag", tag])?;
        self.get_unwrapped(url).await
    }

    /// The identities under which a person has a CLA.
    pub async fn person_clas(&self, name: impl Into<PersonRef>) -> Result<Vec<String>, Error> {
        let url = self.person_endpoint(&name.into(), &["HasCLA"])?;
        Ok(self.get_json::<Vec<String>>(url).await?.unwrap_or_default())
    }

    /// Whether a CLA exists under exactly this identity (an email-like
    /// string). Ids failing the API's `^\S+@\S+$` identity rule are rejected
    /// locally with [`Error::BadRequest`]; the Django deployment only ever
    /// matches exact, active ICLA emails.
    pub async fn has_cla(&self, id: &str) -> Result<bool, Error> {
        if !is_emailish(id) {
            return Err(Error::BadRequest {
                body: format!("identity must be email-like (\\S+@\\S+): {id:?}"),
            });
        }
        let url = self.endpoint(&["HasCLA", id])?;
        Ok(self
            .get_json::<Value>(url)
            .await?
            .and_then(unwrap_single)
            .map(|v| truthy(&v))
            .unwrap_or(false))
    }

    /// The identities of all members of a group.
    pub async fn members_of(&self, group: &str) -> Result<Vec<Vec<Id>>, Error> {
        let url = self.endpoint(&["Group", group, "Members"])?;
        Ok(self.get_json(url).await?.unwrap_or_default())
    }

    /// The email identities of a group's members that have a CLA.
    pub async fn group_clas(&self, group: &str) -> Result<Vec<String>, Error> {
        let url = self.endpoint(&["Group", group, "CLAs"])?;
        Ok(self.get_json::<Vec<String>>(url).await?.unwrap_or_default())
    }

    /// All identities that have a CLA.
    pub async fn list_clas(&self) -> Result<Vec<String>, Error> {
        let url = self.endpoint(&["CLAs"])?;
        Ok(self.get_json::<Vec<String>>(url).await?.unwrap_or_default())
    }

    /// The v1 contributor summary for an exact email: names plus the CCLA
    /// company affiliation. HTTP 404 (unknown email) yields `None`.
    pub async fn contributor(&self, email: &str) -> Result<Option<ContributorSummary>, Error> {
        let url = self.endpoint_at("v1", &["contributor", email])?;
        self.get_json_ext(url, true).await
    }

    /// One page (200 entries) of the v1 contributor roster, keyed by email.
    /// HTTP 404 (beyond the last page) yields `None`.
    pub async fn contributors(
        &self,
        page: u32,
    ) -> Result<Option<BTreeMap<String, Contributor>>, Error> {
        let mut url = self.endpoint_at("v1", &["contributors"])?;
        url.query_pairs_mut().append_pair("page", &page.to_string());
        Ok(self
            .get_json_ext::<ContributorsPage>(url, true)
            .await?
            .map(|page| match page {
                ContributorsPage::Wrapped { contributors } => contributors,
                ContributorsPage::Bare(contributors) => contributors,
            }))
    }

    /// The complete v1 group roster: active and past members with their
    /// membership history (including `until` dates). HTTP 404 (unknown
    /// group) yields `None`.
    pub async fn group_details(&self, group: &str) -> Result<Option<GroupDetail>, Error> {
        let url = self.endpoint_at("v1", &["group", group])?;
        self.get_json_ext(url, true).await
    }

    /// Escape hatch: fetch an arbitrary versioned path (e.g. `/1/...`)
    /// against the configured base URL. The path is used verbatim, without
    /// percent-encoding.
    pub async fn get_raw(&self, path: &str) -> Result<Option<Value>, Error> {
        self.get_json(self.url_for(path)?).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encodes_spaces_slashes_and_percent() {
        assert_eq!(encode_segment("Nikola Pajkovsky"), "Nikola%20Pajkovsky");
        assert_eq!(encode_segment("a/b"), "a%2Fb");
        assert_eq!(encode_segment("100% sure"), "100%25%20sure");
        assert_eq!(encode_segment("Jöhn Döe"), "J%C3%B6hn%20D%C3%B6e");
    }

    #[test]
    fn keeps_path_safe_characters() {
        assert_eq!(
            encode_segment("fullname:Nikola Pajkovsky"),
            "fullname:Nikola%20Pajkovsky"
        );
        assert_eq!(encode_segment("a&b=c"), "a&b=c");
        assert_eq!(encode_segment("a-b.c_d~e"), "a-b.c_d~e");
        assert_eq!(encode_segment("a?b@c"), "a%3Fb@c");
        assert_eq!(encode_segment("a\"b<c>"), "a%22b%3Cc%3E");
    }

    #[test]
    fn email_like_check_mirrors_server() {
        assert!(is_emailish("nikolap@openssl.org"));
        assert!(is_emailish("a@b@c"));
        assert!(!is_emailish("@openssl.org"));
        assert!(!is_emailish("nikolap@"));
        assert!(!is_emailish("no-at-sign"));
        assert!(!is_emailish("nikolap @openssl.org"));
        assert!(!is_emailish("nikolap@our place.com"));
    }

    #[test]
    fn unwraps_the_server_single_element_array() {
        assert_eq!(unwrap_single(json!([1950])), Some(json!(1950)));
        assert_eq!(
            unwrap_single(json!([[1891, 1940]])),
            Some(json!([1891, 1940]))
        );
        assert_eq!(unwrap_single(json!(true)), Some(json!(true)));
        assert_eq!(unwrap_single(json!([])), None);
    }

    #[test]
    fn truthiness_matches_perl() {
        assert!(truthy(&json!(1)));
        assert!(truthy(&json!(true)));
        assert!(truthy(&json!("x")));
        assert!(truthy(&json!([0])));
        assert!(!truthy(&json!(0)));
        assert!(!truthy(&json!("")));
        assert!(!truthy(&json!("0")));
        assert!(!truthy(&json!(null)));
        assert!(!truthy(&json!([])));
        assert!(!truthy(&json!({})));
    }

    #[test]
    fn ids_round_trip() {
        assert_eq!(
            serde_json::from_value::<Id>(json!({"fullname": "Nikola Pajkovsky"})).unwrap(),
            Id::typed("fullname", "Nikola Pajkovsky")
        );
        assert_eq!(
            serde_json::from_value::<Id>(json!("nikolap@openssl.org")).unwrap(),
            Id::plain("nikolap@openssl.org")
        );
        let id = Id::typed("github", "npajkovsky");
        assert_eq!(id.kind(), Some("github"));
        assert_eq!(id.value(), Some("npajkovsky"));
        assert_eq!(id.to_string(), "github:npajkovsky");
        assert_eq!(Id::plain("Nikola").kind(), None);
        assert_eq!(Id::plain("Nikola").value(), Some("Nikola"));
    }

    #[test]
    fn person_refs_render_as_typed_strings() {
        assert_eq!(
            PersonRef::fullname("Nikola Pajkovsky").raw(),
            "fullname:Nikola Pajkovsky"
        );
        assert_eq!(
            PersonRef::from("Nikola Pajkovsky").raw(),
            "Nikola Pajkovsky"
        );
        assert_eq!(PersonRef::from(String::from("Nikola")).raw(), "Nikola");
        assert_eq!(
            PersonRef::github("npajkovsky").to_string(),
            "github:npajkovsky"
        );
    }

    #[test]
    fn person_member_dates_flatten_scalars_and_arrays() {
        let person: Person = serde_json::from_value(json!({
            "ids": [{"fullname": "Jöhn Döe"}, "Nikola"],
            "memberof": {"writers": [1891, 1940], "readers": 1895}
        }))
        .unwrap();
        assert_eq!(person.member_dates("writers"), vec!["1891", "1940"]);
        assert_eq!(person.member_dates("readers"), vec!["1895"]);
        assert!(person.member_dates("nomads").is_empty());
        assert!(person.tags.is_empty());
        assert_eq!(person.tag("author"), None);
    }
}
