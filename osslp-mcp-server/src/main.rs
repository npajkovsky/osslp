//! MCP server for the OpenSSL personnel/CLA query API.
//!
//! Usage:
//!   osslp-mcp-server [--stdio] [--http [ADDR:PORT]] [--base-url URL]
//!
//! Defaults to stdio transport (for agent client configs). `--http`
//! serves the MCP streamable-HTTP endpoint on the given address
//! (default 127.0.0.1:8000). The API base URL defaults to
//! https://api.openssl.org and can be overridden with `--base-url` or the
//! `OSSLP_API_BASE_URL` environment variable.

use osslp_mcp_server::{serve_http, serve_stdio};
use osslp_query_client::QueryClient;

struct Args {
    http: Option<String>,
    base_url: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut http = None;
    let mut base_url = None;
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--http" => http = Some(iter.next().unwrap_or_else(|| "127.0.0.1:8000".into())),
            "--base-url" => {
                base_url = Some(iter.next().ok_or("--base-url requires a value")?);
            }
            "--stdio" => {}
            "--help" | "-h" => {
                print!(
                    "usage: osslp-mcp-server [--stdio] [--http [ADDR:PORT]] [--base-url URL]\n\
                     \n\
                     MCP tools over the OpenSSL personnel/CLA query API.\n\
                     Default transport is stdio; --http serves streamable HTTP.\n\
                     Base URL: --base-url or OSSLP_API_BASE_URL (default https://api.openssl.org).\n"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Args { http, base_url })
}

fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("error: {message}");
            std::process::exit(2);
        }
    };

    // All logging must go to stderr: with the stdio transport, stdout is
    // the MCP protocol channel.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .init();

    let base_url = args
        .base_url
        .or_else(|| std::env::var("OSSLP_API_BASE_URL").ok())
        .unwrap_or_else(|| "https://api.openssl.org".into());
    let client = match QueryClient::new(&base_url) {
        Ok(client) => client,
        Err(error) => {
            eprintln!("error: invalid base URL {base_url:?}: {error}");
            std::process::exit(2);
        }
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    let result = match args.http {
        Some(addr) => runtime.block_on(serve_http(client, addr)),
        None => runtime.block_on(serve_stdio(client)),
    };
    if let Err(error) = result {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}
