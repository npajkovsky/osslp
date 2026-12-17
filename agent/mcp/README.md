# MCP client configuration examples

Examples for Pi, Codex, and Claude Code, for both stdio and Streamable HTTP.

Build the server first:

```sh
cargo build --locked --release --bin osslp-mcp-server
```

Replace `/path/to/osslp` in every example with the absolute path to this checkout.

## Destinations

| Client | Config location | Examples |
| --- | --- | --- |
| Pi (user) | `~/.pi/agent/mcp.json` | `pi/stdio.json`, `pi/http.json` |
| Pi (project) | `.pi/mcp.json` in a trusted project | `pi/stdio.json`, `pi/http.json` |
| Codex | `~/.codex/config.toml` | `codex/stdio.toml`, `codex/http.toml` |
| Claude Code (project) | `.mcp.json` in the project root | `claude/stdio.json`, `claude/http.json` |
| Claude Code (user) | Managed by `claude mcp add --scope user` | `claude/stdio.json`, `claude/http.json` |

The Pi and Claude examples use the `mcpServers` shape; merge the `osslp` entry
into an existing config if you already have other servers. The Codex examples
are TOML snippets to append to `config.toml`.

## Pi

Use `pi/stdio.json` for the default stdio transport, or `pi/http.json` when the
server is running with `--http`.

Pi reads user-level servers from `~/.pi/agent/mcp.json` and project servers
from `.pi/mcp.json` after project trust is granted. Check the connection with:

```sh
pi mcp list
```

## Codex

Use `codex/stdio.toml` for stdio or `codex/http.toml` for Streamable HTTP.

Equivalent CLI commands:

```sh
codex mcp add osslp --env OSSLP_API_BASE_URL=https://api.openssl.org -- \
  /path/to/osslp/target/release/osslp-mcp-server --stdio
codex mcp add osslp-http --url http://127.0.0.1:8000/
```

## Claude

For Claude Code, copy the contents of `claude/stdio.json` or `claude/http.json`
into `.mcp.json` in the project root. The file is the same `mcpServers` shape
used by Claude Desktop, so the stdio entry can also be merged into
`~/Library/Application Support/Claude/claude_desktop_config.json`.

Equivalent Claude Code commands:

```sh
claude mcp add --scope project osslp -- \
  /path/to/osslp/target/release/osslp-mcp-server --stdio
claude mcp add --scope project --transport http osslp-http \
  http://127.0.0.1:8000/
```

## Common notes

- The server defaults to stdio, so `--stdio` is optional.
- Set `OSSLP_API_BASE_URL` to override the default
  `https://api.openssl.org` API endpoint.
- Every entry exposes the same 14 tools; the transport only changes how the
  client connects.
- `claude/http.json` and `pi/http.json` expect the server at
  `http://127.0.0.1:8000/`. Start it with
  `osslp-mcp-server --http 127.0.0.1:8000` or use the container:
  `docker run --rm -p 8080:8080 osslp-mcp-server` and change the URL to
  `http://127.0.0.1:8080/`.
