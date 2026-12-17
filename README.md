# osslp

OpenSSL personnel and CLA tooling, exposed both as a reusable async Rust client
and as a Model Context Protocol (MCP) server.

The crates talk to the OpenSSL CLA/personnel query API at
`https://api.openssl.org` (the Django rewrite of `omc-tools` QueryApp).

## Workspace layout

- `osslp-query-client/` — async REST client for the version 0 and version 1 API.
- `osslp-mcp-server/` — MCP server exposing the API as MCP tools over stdio and
  streamable HTTP.

## MCP server

### Build

```sh
cargo build --workspace --locked
```

### Run

```sh
# stdio transport (default, for agent clients)
cargo run --locked --bin osslp-mcp-server

# streamable HTTP on 127.0.0.1:8000
cargo run --locked --bin osslp-mcp-server -- --http

# explicit HTTP address and API base URL
cargo run --locked --bin osslp-mcp-server -- \
  --http 0.0.0.0:8080 \
  --base-url https://api.openssl.org
```

CLI options:

```text
osslp-mcp-server [--stdio] [--http [ADDR:PORT]] [--base-url URL]
```

- The default transport is stdio.
- `--http` serves the MCP streamable HTTP endpoint at `/` and defaults to
  `127.0.0.1:8000`.
- The API base URL defaults to `https://api.openssl.org` and can be overridden
  with `--base-url` or the `OSSLP_API_BASE_URL` environment variable.

All logs are written to stderr so stdout remains clean for the stdio protocol.

### Tools

The server exposes 14 MCP tools:

- `find_person`
- `person_membership`
- `person_is_member_of`
- `person_tag_value`
- `person_cla_identities`
- `email_has_cla`
- `group_members`
- `group_cla_emails`
- `list_people`
- `list_clas`
- `cla_status`
- `contributor`
- `contributors_page`
- `group_details`

Id matching in the deployed API is exact against plain values: full name, nick,
GitHub login, GHE id, or email address. Use `cla_status` for a one-call check of
a person's groups and CLA status.

### Client configuration examples

Ready-to-copy MCP client configurations for Pi, Codex, and Claude Code live in
[`agent/mcp/`](agent/mcp/):

- `pi/` — Pi `mcp.json` examples for stdio and Streamable HTTP
- `codex/` — Codex `config.toml` examples for stdio and Streamable HTTP
- `claude/` — Claude Code `.mcp.json` examples for stdio and Streamable HTTP

Replace `/path/to/osslp` with the absolute path to this checkout before using
them. See [`agent/mcp/README.md`](agent/mcp/README.md) for destination
paths and details.

## Query client

Add `osslp-query-client` as a path or git dependency, then create a client:

```rust
use osslp_query_client::{PersonRef, QueryClient};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = QueryClient::new("https://api.openssl.org")?;

    let person = client.find_person(PersonRef::plain("npajkovsky")).await?;
    println!("person: {person:#?}");

    let has_cla = client.has_cla("user@example.com").await?;
    println!("has CLA: {has_cla}");

    Ok(())
}
```

A live smoke example is available:

```sh
cargo run -p osslp-query-client --example live -- https://api.openssl.org npajkovsky
```

## Container

Build from the repository root:

```sh
docker build -f osslp-mcp-server/Containerfile -t osslp-mcp-server .
docker run --rm -p 8080:8080 osslp-mcp-server
```

The resulting image runs the streamable HTTP server on `0.0.0.0:8080`.

## Tests and checks

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
```

CI runs the same checks on push and pull requests.

## License

Apache-2.0.
