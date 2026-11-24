# brutor-mcp-app-map

A small, stateless MCP server with an interactive map as its user interface
(an [MCP App](https://modelcontextprotocol.io/)): two tools, `show_location`
and `find_nearby`, whose results an MCP host renders inline as a Leaflet map.
One Rust binary, one Docker image, no database.

## How it relates to Brutor Agent Control

[Brutor Agent Control](https://github.com/brutor-ai/brutor-agent-control) is
an AI governance gateway for LLM, MCP, A2A and skill traffic. This server is
a sample MCP server to put behind it: register it as an MCP server in the
Admin Console (URL `http://<host>:3001/mcp`) and its tools are governed like
any other — API keys, groups, guardrails, audit. The Enterprise Edition's
trial package runs it as the `map` server and the User Portal renders its
map inline. Brutor Agent Control does not need it: the Community package
starts without it.

It is also a plain MCP server: any MCP client or MCP Apps host can call it
directly.

## What it does

Two MCP tools, both returning an `_meta.ui.resourceUri` so MCP-host
implementations (the Brutor Agent Control User Portal, for one) render the result
inline as an interactive map iframe:

| Tool | Args | Behaviour |
|---|---|---|
| `show_location` | `{name, lat, lng, zoom?}` | Pans the map to a single point and drops a marker. |
| `find_nearby` | `{lat, lng, type?, radius_km?}` | Returns POIs within radius from the bundled demo dataset. Renders all hits as markers; user can click each to drill in. |

The bundled UI uses Leaflet with CARTO's Voyager basemap (OSM-derived;
OpenStreetMap's own tile servers refuse the sandboxed iframe, which sends
no Referer). No external script fetches at runtime — `vite-plugin-singlefile`
inlines all JS/CSS and Leaflet's marker icon images as data URLs. The only
outbound call the iframe makes is for tile PNGs, from the one origin the
resource declares in its MCP Apps policy: `_meta.ui.csp.resourceDomains =
["https://*.basemaps.cartocdn.com"]`, `connectDomains = []`. Popups style by
CSS class, never by an inline `style` attribute, so the view renders under a
host policy that allows only the document's own (hashed) inline styles, as the
Brutor Portal's does.

**Tile API key (required since August 2026).** CARTO now answers keyless
tile requests with a watermark tile reading "API KEY REQUIRED", so without
a key the map renders grey. Register a free key at
<https://carto.com/basemaps/apikey> (5M requests/month non-commercial, 1M
commercial; keep the OpenStreetMap and CARTO attribution, which the app
shows) and set it on the server:

```
MCP_MAP_CARTO_API_KEY=<your key>
```

The server fills the key into the bundle's `<meta name="brutor-tile-key">`
each time the UI resource is read; the browser appends `?key=` to every
tile URL. Unset, the server logs a warning at startup.

The bundled UI also implements the host-bridge postMessage protocol
(`ui/initialize`, `ui/toolResult`, `ui/tools/call`) — clicking a marker
on a `find_nearby` result triggers a fresh server-side `find_nearby`
through the host, no page reload.

## Architecture

```
┌──────────────────────────────────────────────────────────────────┐
│ brutor-mcp-app-map (single Docker image)                         │
│                                                                  │
│  • axum + tokio HTTP server on :3001                             │
│  • POST /mcp        — JSON-RPC 2.0 (initialize, tools/list,      │
│                        tools/call, resources/list, resources/    │
│                        read, ping)                               │
│  • GET  /health     — for container healthchecks                 │
│  • UI bundle embedded at compile time via include_str!           │
│  • Optional shared-bearer auth via MCP_MAP_SHARED_SECRET         │
│  • Bounded concurrency (MCP_MAP_MAX_CONCURRENCY, default 100)    │
│  • Structured JSON logs to stdout                                │
└──────────────────────────────────────────────────────────────────┘
```

Stateless — every request is independent, no shared mutable state.
Tenant id arrives via `X-Tenant-ID` (forwarded by the gateway) and is
used for log attribution only; authorization happens at the gateway
boundary.

## Build and run

The server embeds the UI bundle at compile time
(`include_str!("../ui-dist/mcp-app.html")`), so build the UI first.
Node 22 and a stable Rust toolchain:

```bash
# UI bundle (Vite): writes ui-dist/mcp-app.html and ui-dist/third-party-licenses.txt
(cd ui && npm ci && npm run test:run && npm run build)

# Server
cargo test --locked --all-targets
cargo run --locked                      # listens on 0.0.0.0:3001

# Or both in one Docker build
docker build -t brutor-mcp-app-map .
docker run --rm -p 3001:3001 -e MCP_MAP_LOG_FORMAT=pretty brutor-mcp-app-map
```

Released images are published as `ghcr.io/brutor-ai/brutor-mcp-app-map`.

Try it:

```bash
curl -s localhost:3001/health
curl -s localhost:3001/mcp -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}'
```

In Docker Compose, the image has no shell; its own `--health-probe` mode is
the healthcheck:

```yaml
mcp-app-map:
  image: ghcr.io/brutor-ai/brutor-mcp-app-map:<version>
  healthcheck:
    test: ["CMD", "/app/brutor-mcp-app-map", "--health-probe"]
```

Set `MCP_MAP_SHARED_SECRET` whenever the server is reachable by anything
other than the gateway in front of it; the gateway then sends it as
`Authorization: Bearer <secret>`.

## Environment variables

| Var | Default | Notes |
|---|---|---|
| `MCP_MAP_BIND` | `0.0.0.0:3001` | host:port to listen on |
| `MCP_MAP_MAX_CONCURRENCY` | `100` | reject above this with 503 |
| `MCP_MAP_REQUEST_TIMEOUT_SECS` | `30` | per-request hard deadline |
| `MCP_MAP_SHARED_SECRET` | (unset) | when set, every `/mcp` request needs `Authorization: Bearer <secret>` |
| `MCP_MAP_CARTO_API_KEY` | (unset) | CARTO basemap key (see above); unset, the map renders grey |
| `MCP_MAP_LOG_FORMAT` | `json` | `json`, or `pretty` for local use |
| `RUST_LOG` | `info,brutor_mcp_app_map=info` | tracing filter |

## Checks

CI (`.github/workflows/ci.yml`) runs the UI tests and build, `cargo test`,
Clippy, rustfmt, `cargo audit`, `cargo deny --locked check` (`deny.toml`),
the third-party licence file (`scripts/third-party-licenses.sh --check`),
the licence header of every source file, the scan for references to records
outside this repository, and gitleaks.

## Wire surface

The methods it answers:

- `initialize` → returns `protocolVersion`, capabilities, server info.
- `tools/list` → returns the two tools, each with `_meta.ui.resourceUri`.
- `tools/call` → dispatches `show_location` / `find_nearby`.
- `resources/list` → returns the single `ui://map/mcp-app.html` entry, with its `_meta.ui.csp`.
- `resources/read` → returns the bundled HTML with mime type `text/html+mcp-ui` and the content item's `_meta.ui.csp`.
- `prompts/list`, `resources/templates/list` → empty lists.
- `ping` → empty result.

Anything else returns JSON-RPC error `-32601 Method not found`.

## Licence

Apache License, Version 2.0: see [LICENSE](LICENSE) and [NOTICE](NOTICE).
The third-party crates and the npm packages the binary is built from are
listed, with their licence texts, in [THIRD_PARTY_LICENSES](THIRD_PARTY_LICENSES).

Contributions are welcome under the Developer Certificate of Origin: see
[CONTRIBUTING.md](CONTRIBUTING.md). To report a vulnerability, follow
[SECURITY.md](SECURITY.md).
