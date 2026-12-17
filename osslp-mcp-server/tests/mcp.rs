//! Protocol-level integration tests over an initialized rmcp JSON-RPC transport,
//! with a wiremock-backed upstream API.

use osslp_query_client::QueryClient;
use rmcp::ServiceExt;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const LIVE_PERSON: &str = r#"{"ids":["nikolap@openssl.org","Nikola Pajkovsky",{"ghe":"nikolap"},{"github":"npajkovsky"}],"tags":{"rev":"Nikola Pajkovsky <nikolap@openssl.org>"},"memberof":{"commit":"2025-11-14","corporation":"2025-06-01"}}"#;

struct McpTest {
    transport: BufReader<DuplexStream>,
    task: tokio::task::JoinHandle<()>,
    next_id: u64,
    initialize: Value,
}

impl Drop for McpTest {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn rpc(mcp: &mut McpTest, method: &str, params: Value) -> Value {
    let id = mcp.next_id;
    mcp.next_id += 1;
    let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    mcp.transport
        .get_mut()
        .write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();
    mcp.transport.get_mut().flush().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let mut line = String::new();
            assert_ne!(
                mcp.transport.read_line(&mut line).await.unwrap(),
                0,
                "unexpected EOF"
            );
            let response: Value = serde_json::from_str(&line).expect("JSON-RPC response");
            if response["id"] == id {
                return response;
            }
        }
    })
    .await
    .expect("MCP response within timeout")
}

async fn tool_payload(result: &Value) -> Value {
    let text = result["result"]["content"][0]["text"]
        .as_str()
        .expect("text content");
    serde_json::from_str(text)
        .unwrap_or_else(|error| panic!("JSON tool payload: {error}; text = {text:?}"))
}

async fn serve_at(paths: &[(&str, u16, &str)]) -> (MockServer, McpTest) {
    let server = MockServer::start().await;
    for (route, status, body) in paths {
        Mock::given(method("GET"))
            .and(path(*route))
            .respond_with(ResponseTemplate::new(*status).set_body_string(*body))
            .mount(&server)
            .await;
    }
    let client = QueryClient::new(server.uri()).unwrap();
    let (transport, server_transport) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(async move {
        let service = osslp_mcp_server::mcp_server(client)
            .serve(server_transport)
            .await
            .unwrap();
        service.waiting().await.unwrap();
    });
    let mut mcp = McpTest {
        transport: BufReader::new(transport),
        task,
        next_id: 1,
        initialize: Value::Null,
    };
    mcp.initialize = rpc(
        &mut mcp,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}
        }),
    )
    .await;
    assert!(mcp.initialize.get("error").is_none(), "{}", mcp.initialize);
    mcp.transport
        .get_mut()
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();
    mcp.transport.get_mut().flush().await.unwrap();
    (server, mcp)
}

#[tokio::test]
async fn initialize_reports_server_info() {
    let (_server, mcp) = serve_at(&[]).await;
    let result = &mcp.initialize["result"];
    assert_eq!(result["serverInfo"]["name"], "osslp-mcp-server");
    assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(result["protocolVersion"], "2025-06-18");
    assert!(result["capabilities"]["tools"].is_object());
    assert!(result["instructions"]
        .as_str()
        .unwrap()
        .contains("plain values"));
}

#[tokio::test]
async fn tools_list_contains_full_catalog() {
    let (_server, mcp) = serve_at(&[]).await;
    let mut mcp = mcp;
    let response = rpc(&mut mcp, "tools/list", json!({})).await;
    let names: Vec<String> = response["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name").to_string())
        .collect();
    let expected: Vec<&str> = vec![
        "find_person",
        "person_membership",
        "person_is_member_of",
        "person_tag_value",
        "person_cla_identities",
        "email_has_cla",
        "group_members",
        "group_cla_emails",
        "list_people",
        "list_clas",
        "cla_status",
        "contributor",
        "contributors_page",
        "group_details",
    ];
    assert_eq!(names, expected);
    for tool in response["result"]["tools"].as_array().unwrap() {
        assert!(
            tool["description"].as_str().is_some_and(|d| !d.is_empty()),
            "tool without description: {tool}"
        );
        let schema = &tool["inputSchema"];
        assert_eq!(schema["type"], "object");
        assert_eq!(
            schema["title"],
            format!("{}_Request", tool["name"].as_str().unwrap())
        );
        assert_eq!(
            schema["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        assert!(tool.get("outputSchema").is_none());
        for (name, property) in schema["properties"].as_object().unwrap() {
            assert!(property["description"]
                .as_str()
                .is_some_and(|d| !d.is_empty()));
            if name == "page" {
                assert_eq!(property["type"], json!(["integer", "null"]));
                assert_eq!(property["minimum"], 0);
                assert!(property.get("default").is_none());
                assert!(schema.get("required").is_none());
            } else {
                assert_eq!(property["type"], "string");
                assert!(schema["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(name)));
            }
        }
    }
}

#[tokio::test]
async fn typed_arguments_and_optional_page_are_preserved() {
    let (server, mut mcp) = serve_at(&[("/v1/contributors", 200, "{}")]).await;
    for (arguments, page) in [
        (json!({}), 1),
        (json!({"page": null}), 1),
        (json!({"page": 0}), 0),
        (json!({"page": 3}), 3),
    ] {
        let result = rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "contributors_page", "arguments": arguments}),
        )
        .await;
        assert_eq!(result["result"]["isError"], false);
        assert!(result["result"].get("structuredContent").is_none());
        assert_eq!(
            tool_payload(&result).await,
            json!({"page": page, "contributors": {}, "count": 0})
        );
        let requests = server.received_requests().await.unwrap();
        assert_eq!(
            requests.last().unwrap().url.query(),
            Some(format!("page={page}").as_str())
        );
    }
    for arguments in [
        json!({"page": -1}),
        json!({"page": 1.5}),
        json!({"page": 4294967296_u64}),
        json!({"page": "1"}),
    ] {
        let result = rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "contributors_page", "arguments": arguments}),
        )
        .await;
        assert_eq!(result["error"]["code"], -32602);
    }
    let result = rpc(
        &mut mcp,
        "tools/call",
        json!({"name": "find_person", "arguments": {"id": 42}}),
    )
    .await;
    assert_eq!(result["error"]["code"], -32602);
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
}

#[tokio::test]
async fn unknown_tool_is_method_not_found() {
    let (_server, mcp) = serve_at(&[]).await;
    let mut mcp = mcp;
    let response = rpc(
        &mut mcp,
        "tools/call",
        json!({"name": "no_such_tool", "arguments": {}}),
    )
    .await;
    assert_eq!(response["error"]["code"], -32601);
}

#[tokio::test]
async fn invalid_arguments_are_protocol_error() {
    let (_server, mcp) = serve_at(&[]).await;
    let mut mcp = mcp;
    let response = rpc(
        &mut mcp,
        "tools/call",
        json!({"name": "find_person", "arguments": {"wrong": 1}}),
    )
    .await;
    assert_eq!(response["error"]["code"], -32602);
}

#[tokio::test]
async fn find_person_found() {
    let (server, mcp) = serve_at(&[("/0/Person/npajkovsky", 200, LIVE_PERSON)]).await;
    let mut mcp = mcp;
    let result = rpc(
        &mut mcp,
        "tools/call",
        json!({"name": "find_person", "arguments": {"id": "npajkovsky"}}),
    )
    .await;
    let payload = tool_payload(&result).await;
    assert_eq!(payload["found"], true);
    assert_eq!(payload["person"]["memberof"]["commit"], "2025-11-14");
    assert_eq!(payload["person"]["ids"][3]["github"], "npajkovsky");
    assert_eq!(result["result"]["isError"], false);
    let request = &server.received_requests().await.unwrap()[0];
    assert_eq!(request.url.path(), "/0/Person/npajkovsky");
}

#[tokio::test]
async fn find_person_not_found_has_hint() {
    let (_server, mcp) = serve_at(&[("/0/Person/ghost", 204, "")]).await;
    let mut mcp = mcp;
    let result = rpc(
        &mut mcp,
        "tools/call",
        json!({"name": "find_person", "arguments": {"id": "ghost"}}),
    )
    .await;
    let payload = tool_payload(&result).await;
    assert_eq!(payload["found"], false);
    assert!(payload["hint"].as_str().is_some_and(|h| !h.is_empty()));
}

#[tokio::test]
async fn person_is_member_of_reports_date_or_false() {
    let (_server, mcp) = serve_at(&[
        (
            "/0/Person/npajkovsky/IsMemberOf/commit",
            200,
            r#"["2025-11-14"]"#,
        ),
        ("/0/Person/npajkovsky/IsMemberOf/omc", 204, ""),
    ])
    .await;
    let mut mcp = mcp;
    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "person_is_member_of", "arguments": {"id": "npajkovsky", "group": "commit"}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["member"], true);
    assert_eq!(payload["since"], "2025-11-14");

    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "person_is_member_of", "arguments": {"id": "npajkovsky", "group": "omc"}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["member"], false);
}

#[tokio::test]
async fn email_has_cla_true_false_and_malformed() {
    let (_server, mcp) = serve_at(&[
        ("/0/HasCLA/nikolap@openssl.org", 200, "[1]"),
        ("/0/HasCLA/ghost@openssl.org", 204, ""),
    ])
    .await;
    let mut mcp = mcp;

    let result = rpc(
        &mut mcp,
        "tools/call",
        json!({"name": "email_has_cla", "arguments": {"email": "nikolap@openssl.org"}}),
    )
    .await;
    assert_eq!(tool_payload(&result).await["has_cla"], true);

    let result = rpc(
        &mut mcp,
        "tools/call",
        json!({"name": "email_has_cla", "arguments": {"email": "ghost@openssl.org"}}),
    )
    .await;
    assert_eq!(tool_payload(&result).await["has_cla"], false);

    let result = rpc(
        &mut mcp,
        "tools/call",
        json!({"name": "email_has_cla", "arguments": {"email": "not-an-email"}}),
    )
    .await;
    assert_eq!(result["result"]["isError"], true);
    assert!(result["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("email-like"));
}

#[tokio::test]
async fn list_tools_return_counts() {
    let (_server, mcp) = serve_at(&[
        ("/0/People", 200, r#"[["a@b.c"],["d@e.f"]]"#),
        ("/0/CLAs", 200, r#"["a@b.c"]"#),
        ("/0/Group/commit/Members", 200, r#"[["a@b.c"]]"#),
        ("/0/Group/commit/CLAs", 200, r#"["a@b.c"]"#),
        ("/0/Person/a@b.c/HasCLA", 200, r#"["a@b.c"]"#),
        ("/0/Person/a@b.c/ValueOfTag/rev", 200, r#"["A B <a@b.c>"]"#),
        (
            "/0/Person/a@b.c/Membership",
            200,
            r#"{"commit":"2020-01-01"}"#,
        ),
    ])
    .await;
    let mut mcp = mcp;

    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "list_people", "arguments": {}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["count"], 2);

    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "list_clas", "arguments": {}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["count"], 1);
    assert_eq!(payload["identities"][0], "a@b.c");

    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "group_members", "arguments": {"group": "commit"}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["count"], 1);

    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "group_cla_emails", "arguments": {"group": "commit"}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["emails"][0], "a@b.c");

    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "person_cla_identities", "arguments": {"id": "a@b.c"}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["identities"][0], "a@b.c");

    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "person_tag_value", "arguments": {"id": "a@b.c", "tag": "rev"}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["value"], "A B <a@b.c>");

    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "person_membership", "arguments": {"id": "a@b.c"}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["groups"]["commit"], "2020-01-01");
}

#[tokio::test]
async fn cla_status_full_composite() {
    let (_server, mcp) = serve_at(&[
        ("/0/Person/npajkovsky", 200, LIVE_PERSON),
        (
            "/0/Person/npajkovsky/HasCLA",
            200,
            r#"["nikola@pajkovsky.cz","nikolap@openssl.org"]"#,
        ),
        ("/0/HasCLA/nikolap@openssl.org", 200, "[1]"),
    ])
    .await;
    let mut mcp = mcp;
    let result = rpc(
        &mut mcp,
        "tools/call",
        json!({"name": "cla_status", "arguments": {"id_or_email": "npajkovsky"}}),
    )
    .await;
    let payload = tool_payload(&result).await;
    assert_eq!(payload["person_found"], true);
    assert_eq!(payload["person_id"], "npajkovsky");
    assert_eq!(payload["groups"]["commit"], "2025-11-14");
    assert_eq!(payload["cla_identities"].as_array().unwrap().len(), 2);
    assert_eq!(payload["has_cla"], true);
    // "npajkovsky" is not email-shaped, so no exact-email check was made.
    assert!(payload.get("exact_email").is_none());
}

#[tokio::test]
async fn cla_status_bracketed_name_falls_back_to_email() {
    let (_server, mcp) = serve_at(&[
        ("/0/Person/Nikola%20Pajkovsky", 204, ""),
        ("/0/Person/nikolap@openssl.org", 200, LIVE_PERSON),
        (
            "/0/Person/nikolap@openssl.org/HasCLA",
            200,
            r#"["nikolap@openssl.org"]"#,
        ),
        ("/0/HasCLA/nikolap@openssl.org", 200, "[1]"),
    ])
    .await;
    let mut mcp = mcp;
    let result = rpc(
        &mut mcp,
        "tools/call",
        json!({"name": "cla_status", "arguments": {"id_or_email": "Nikola Pajkovsky <nikolap@openssl.org>"}}),
    )
    .await;
    let payload = tool_payload(&result).await;
    assert_eq!(payload["person_found"], true);
    assert_eq!(payload["person_id"], "nikolap@openssl.org");
    assert_eq!(payload["has_cla"], true);
}

#[tokio::test]
async fn cla_status_unknown_person_still_checks_exact_email() {
    let (_server, mcp) = serve_at(&[
        ("/0/Person/stranger@openssl.org", 204, ""),
        ("/0/HasCLA/stranger@openssl.org", 200, "[1]"),
    ])
    .await;
    let mut mcp = mcp;
    let result = rpc(
        &mut mcp,
        "tools/call",
        json!({"name": "cla_status", "arguments": {"id_or_email": "stranger@openssl.org"}}),
    )
    .await;
    let payload = tool_payload(&result).await;
    assert_eq!(payload["person_found"], false);
    assert_eq!(payload["exact_email"]["has_cla"], true);
    assert_eq!(payload["has_cla"], true);
}

#[tokio::test]
async fn cla_status_nothing_found() {
    let (_server, mcp) = serve_at(&[("/0/Person/nobody", 204, "")]).await;
    let mut mcp = mcp;
    let result = rpc(
        &mut mcp,
        "tools/call",
        json!({"name": "cla_status", "arguments": {"id_or_email": "nobody"}}),
    )
    .await;
    let payload = tool_payload(&result).await;
    assert_eq!(payload["person_found"], false);
    assert_eq!(payload["has_cla"], false);
}

#[tokio::test]
async fn v1_tools_found_and_not_found() {
    let (_server, mcp) = serve_at(&[
        ("/v1/contributor/nikolap@openssl.org", 200, r#"{"full_name":"Nikola Pajkovsky","public_name":"","email":"nikolap@openssl.org","company":{"name":"Remote Technology Czech s.r.o.","alias":"OpenSSL"}}"#),
        ("/v1/contributors", 200, r#"{"a@b.c": {"email":"a@b.c","full_name":"A B","public_name":"","company":null,"github":null,"emails":null,"committer_since":null,"committer_until":null}}"#),
        ("/v1/group/commit", 200, r#"{"id":"2664afe2-ba08-460a-81e9-7fb697eed651","name":"commit","members":[{"id":"e5f","name":"Nikola Pajkovsky","country":"CZ","joined_at":null,"github":"npajkovsky","ghe":"nikolap","nick":"Nikola","rev":"Nikola Pajkovsky <nikolap@openssl.org>","pgp":"0000 0000","emails":["nikolap@openssl.org"],"identities":["nikolap"],"memberships":[{"group":"commit","since":"2014-04-25","until":null,"active":true}],"icla_emails":["nikolap@openssl.org"],"membership":{"group":"commit","since":"2014-04-25","until":null,"active":true}}]}"#),
        ("/v1/group/ghost", 404, ""),
        ("/v1/contributor/ghost@openssl.org", 404, ""),
    ])
    .await;
    let mut mcp = mcp;

    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "contributor", "arguments": {"email": "nikolap@openssl.org"}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["found"], true);
    assert_eq!(payload["contributor"]["company"]["alias"], "OpenSSL");

    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "contributor", "arguments": {"email": "ghost@openssl.org"}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["found"], false);

    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "contributors_page", "arguments": {}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["page"], 1);
    assert_eq!(payload["count"], 1);

    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "group_details", "arguments": {"group": "commit"}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["found"], true);
    assert_eq!(payload["group"]["members"][0]["github"], "npajkovsky");
    assert_eq!(
        payload["group"]["members"][0]["membership"]["since"],
        "2014-04-25"
    );

    let payload = tool_payload(
        &rpc(
            &mut mcp,
            "tools/call",
            json!({"name": "group_details", "arguments": {"group": "ghost"}}),
        )
        .await,
    )
    .await;
    assert_eq!(payload["found"], false);
}

#[tokio::test]
async fn api_failure_surfaces_as_tool_error() {
    let (_server, mcp) = serve_at(&[("/0/Person/npajkovsky", 500, "boom")]).await;
    let mut mcp = mcp;
    let result = rpc(
        &mut mcp,
        "tools/call",
        json!({"name": "find_person", "arguments": {"id": "npajkovsky"}}),
    )
    .await;
    assert_eq!(result["result"]["isError"], true);
    assert!(result["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("500"));
}
