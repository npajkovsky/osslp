//! Exercise the same root HTTP application used by `serve_http` over TCP.

use super::*;
use poem::listener::TcpAcceptor;
use poem::Server;
use rmcp::transport::streamable_http_server::StreamableHttpServerConfig;
use std::time::Duration;
use tokio::sync::oneshot;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct HttpServer {
    url: String,
    client: reqwest::Client,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl HttpServer {
    async fn start(upstream: &MockServer) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let acceptor = TcpAcceptor::from_tokio(listener).unwrap();
        let config = StreamableHttpServerConfig::default().disable_allowed_hosts();
        let cancellation = config.cancellation_token.clone();
        let app = http_app(QueryClient::new(upstream.uri()).unwrap(), config);
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            let _guard = cancellation.clone().drop_guard();
            Server::new_with_acceptor(acceptor)
                .run_with_graceful_shutdown(
                    app,
                    async move {
                        let _ = stopped.await;
                        cancellation.cancel();
                    },
                    None,
                )
                .await
                .unwrap();
        });
        Self {
            url,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
            stop: Some(stop),
            task,
        }
    }

    fn post(&self, message: Value, session: Option<&str>) -> reqwest::RequestBuilder {
        let mut request = self
            .client
            .post(&self.url)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18")
            // The container listens externally, not only through loopback hosts.
            .header("host", "mcp.example.test:8080")
            .header("origin", "https://agent.example.test")
            .json(&message);
        if let Some(session) = session {
            request = request.header("mcp-session-id", session);
        }
        request
    }

    async fn rpc(&self, session: &str, id: u64, method: &str, params: Value) -> Value {
        let response = self
            .post(
                json!({
                    "jsonrpc": "2.0", "id": id, "method": method, "params": params,
                }),
                Some(session),
            )
            .send()
            .await
            .unwrap();
        response_message(response, id).await
    }

    async fn shutdown(mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), &mut self.task)
            .await
            .unwrap()
            .unwrap();
    }
}

async fn response_message(mut response: reqwest::Response, id: u64) -> Value {
    assert!(response.status().is_success(), "{}", response.status());
    if response.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("application/json")
    {
        let result: Value = response.json().await.unwrap();
        assert_eq!(result["id"], id);
        return result;
    }
    assert!(response.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/event-stream"));
    let mut buffer = Vec::new();
    while let Some(chunk) = response.chunk().await.unwrap() {
        buffer.extend_from_slice(&chunk);
        let text = String::from_utf8_lossy(&buffer).replace("\r\n", "\n");
        // Parse complete SSE events only; rmcp may send an empty priming event.
        let mut events: Vec<&str> = text.split("\n\n").collect();
        events.pop();
        for event in events {
            for line in event.lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    if let Ok(message) = serde_json::from_str::<Value>(data.trim()) {
                        if message["id"] == id {
                            return message;
                        }
                    }
                }
            }
        }
    }
    panic!("HTTP stream ended without response {id}");
}

#[tokio::test]
async fn root_http_supports_sessions_tools_errors_cors_and_delete() {
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/0/Person/ghost"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&upstream)
        .await;
    let server = HttpServer::start(&upstream).await;

    let preflight = server
        .client
        .request(reqwest::Method::OPTIONS, &server.url)
        .header("origin", "https://agent.example.test")
        .header("access-control-request-method", "POST")
        .header(
            "access-control-request-headers",
            "content-type,mcp-session-id,mcp-protocol-version",
        )
        .send()
        .await
        .unwrap();
    assert!(preflight.status().is_success());
    assert_eq!(
        preflight.headers()["access-control-allow-origin"],
        "https://agent.example.test"
    );
    assert!(preflight.headers()["access-control-allow-headers"]
        .to_str()
        .unwrap()
        .contains("mcp-session-id"));
    assert!(!preflight
        .headers()
        .contains_key("access-control-allow-credentials"));

    let response = server
        .post(
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                    "protocolVersion": "2025-06-18", "capabilities": {},
                    "clientInfo": {"name": "http-test", "version": "0"},
                },
            }),
            None,
        )
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    assert_eq!(
        response.headers()["access-control-allow-origin"],
        "https://agent.example.test"
    );
    assert!(response.headers()["access-control-expose-headers"]
        .to_str()
        .unwrap()
        .contains("mcp-session-id"));
    let session = response.headers()["mcp-session-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let init = response_message(response, 1).await;
    assert_eq!(init["result"]["serverInfo"]["name"], "osslp-mcp-server");
    let initialized = server
        .post(
            json!({
                "jsonrpc": "2.0", "method": "notifications/initialized",
            }),
            Some(&session),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(initialized.status(), reqwest::StatusCode::ACCEPTED);

    let catalog = server.rpc(&session, 2, "tools/list", json!({})).await;
    assert_eq!(catalog["result"]["tools"].as_array().unwrap().len(), 14);
    let result = server
        .rpc(
            &session,
            3,
            "tools/call",
            json!({
                "name": "find_person", "arguments": {"id": "ghost"},
            }),
        )
        .await;
    assert_eq!(result["result"]["isError"], false);
    let payload: Value =
        serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["found"], false);
    assert!(result["result"].get("structuredContent").is_none());

    for (id, params, code) in [
        (4, json!({"name": "unknown", "arguments": {}}), -32601),
        (
            5,
            json!({"name": "find_person", "arguments": {"id": 42}}),
            -32602,
        ),
    ] {
        let response = server.rpc(&session, id, "tools/call", params).await;
        assert_eq!(response["error"]["code"], code);
    }
    let failed = server
        .rpc(
            &session,
            6,
            "tools/call",
            json!({
                "name": "email_has_cla", "arguments": {"email": "not-an-email"},
            }),
        )
        .await;
    assert_eq!(failed["result"]["isError"], true);

    let deleted = server
        .client
        .delete(&server.url)
        .header("mcp-session-id", &session)
        .header("mcp-protocol-version", "2025-06-18")
        .send()
        .await
        .unwrap();
    assert!(deleted.status().is_success());
    let after_delete = server
        .post(
            json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/list", "params": {},
            }),
            Some(&session),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(after_delete.status(), reqwest::StatusCode::NOT_FOUND);
    server.shutdown().await;
}

#[tokio::test]
async fn occupied_http_address_returns_an_error() {
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = QueryClient::new("http://127.0.0.1:1").unwrap();
    assert!(
        serve_http(client, occupied.local_addr().unwrap().to_string())
            .await
            .is_err()
    );
}
