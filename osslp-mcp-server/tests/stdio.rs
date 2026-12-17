//! Launch the real binary to verify stdout framing, CLI wiring and EOF exit.

use serde_json::{json, Value};
use std::{process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn rpc(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    stdin
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    let mut line = String::new();
    let length = tokio::time::timeout(Duration::from_secs(5), stdout.read_line(&mut line))
        .await
        .expect("stdio response deadline")
        .unwrap();
    assert_ne!(length, 0, "unexpected EOF");
    // Any log line on stdout fails parsing rather than being skipped.
    let response: Value = serde_json::from_str(&line).expect("stdout contains JSON-RPC only");
    assert_eq!(response["jsonrpc"], "2.0");
    assert_eq!(response["id"], id);
    response
}

#[tokio::test]
async fn stdio_binary_preserves_protocol_and_exits_on_eof() {
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/0/People"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"[["a@b.c"]]"#))
        .expect(1)
        .mount(&upstream)
        .await;
    // No --stdio flag: exercise the default transport and CLI base-URL override.
    let mut child = Command::new(env!("CARGO_BIN_EXE_osslp-mcp-server"))
        .arg("--base-url")
        .arg(upstream.uri())
        .env("OSSLP_API_BASE_URL", "http://127.0.0.1:1")
        .env("RUST_LOG", "info")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut stderr = child.stderr.take().unwrap();
    let stderr_task = tokio::spawn(async move {
        let mut output = String::new();
        stderr.read_to_string(&mut output).await.unwrap();
        output
    });
    let initialized = rpc(
        &mut stdin,
        &mut stdout,
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "stdio-test", "version": "0"},
        }),
    )
    .await;
    assert_eq!(
        initialized["result"]["serverInfo"]["name"],
        "osslp-mcp-server"
    );
    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    let catalog = rpc(&mut stdin, &mut stdout, 2, "tools/list", json!({})).await;
    assert_eq!(catalog["result"]["tools"].as_array().unwrap().len(), 14);
    let result = rpc(
        &mut stdin,
        &mut stdout,
        3,
        "tools/call",
        json!({
            "name": "list_people", "arguments": {},
        }),
    )
    .await;
    assert_eq!(result["result"]["isError"], false);
    let payload: Value =
        serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload, json!({"people": [["a@b.c"]], "count": 1}));
    for (id, params, code) in [
        (4, json!({"name": "missing", "arguments": {}}), -32601),
        (5, json!({"name": "find_person", "arguments": {}}), -32602),
    ] {
        let result = rpc(&mut stdin, &mut stdout, id, "tools/call", params).await;
        assert_eq!(result["error"]["code"], code);
    }
    drop(stdin);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("binary exits on EOF")
        .unwrap();
    assert!(status.success(), "{status}");
    let mut remaining = String::new();
    stdout.read_to_string(&mut remaining).await.unwrap();
    assert!(remaining.is_empty(), "unexpected stdout: {remaining}");
    let logs = stderr_task.await.unwrap();
    assert!(!logs.is_empty(), "enabled logging must reach stderr");
}

#[tokio::test]
async fn stdio_eof_before_initialize_is_successful() {
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        Command::new(env!("CARGO_BIN_EXE_osslp-mcp-server"))
            .arg("--stdio")
            .env_remove("OSSLP_API_BASE_URL")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("binary exits on empty stdin")
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
}
