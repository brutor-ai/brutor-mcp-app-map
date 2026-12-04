# brutor-mcp-app-map

A small, stateless MCP server with an interactive map as its user interface
(an [MCP App](https://modelcontextprotocol.io/)): two tools, `show_location`
and `find_nearby`, whose results an MCP host renders inline as a Leaflet map.
One Rust binary, one Docker image, no database. Apache License 2.0.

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
directly. It is released on its own, with its own version and image; the
Brutor Agent Control packages pin the image version they run.

## What it does

Two MCP tools. Both results carry `_meta.ui.resourceUri =
"ui://map/mcp-app.html"`, so an MCP Apps host (the Brutor Agent Control User
Portal, for one) renders the result inline as an interactive map; a host
without MCP Apps support shows the text content.

| Tool | Arguments | Result |
|---|---|---|
| `show_location` | `name` (string), `lat` (-90 to 90), `lng` (-180 to 180), `zoom` (optional, default 13, clamped to 1–19) | One marker, the map centred on it. Text: `Showing <name> at <lat>, <lng>`. |
| `find_nearby` | `lat`, `lng`, `type` (optional: `landmark`, `restaurant`, `park`, `museum` or `any`, default `any`), `radius_km` (optional, 0.1 to 5000, default 5) | The places of the bundled dataset (see [Data](#data)) within the radius, nearest first, at most 50, each with its distance in km. The map frames them all. Text: the count and the nearest five. |

Arguments outside their range, a missing required argument and an unknown
tool are refused with JSON-RPC error `-32602`.

Each result's `structuredContent` is what the map draws:

```json
{
  "kind": "find_nearby",
  "center": {"lat": 48.8566, "lng": 2.3522},
  "radius_km": 10.0,
  "filter_type": "museum",
  "markers": [{"name": "Musée du quai Branly", "type": "museum", "lat": 48.8612, "lng": 2.298, "distance_km": 4.0}],
  "view": {"lat": 48.8612, "lng": 2.298, "zoom": 11}
}
```

`show_location` returns `kind: "show_location"`, one `marker` and the `view`.

### The map view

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

The UI talks to its host over the MCP Apps `postMessage` bridge: it announces
itself with `ui/ready`, takes `ui/initialize` and `ui/toolResult` from the
host, and calls tools back through the host with `ui/tools/call`. Clicking a
marker offers "Find nearby", which runs a fresh `find_nearby` on the server
through the host, without a page reload.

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
tile URL. Unset, the server logs a warning at startup. The key reaches every
browser that opens the map, so use a key meant for the browser, not a secret.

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
│  • UI bundle and data embedded at compile time (include_str!)    │
│  • Optional shared-bearer auth via MCP_MAP_SHARED_SECRET         │
│  • Bounded concurrency (MCP_MAP_MAX_CONCURRENCY, default 100)    │
│  • Structured JSON logs to stdout                                │
└──────────────────────────────────────────────────────────────────┘
```

Stateless — every request is independent, no shared mutable state.
Tenant id arrives via `X-Tenant-ID` (forwarded by the gateway) and is
used for log attribution only; authorization happens at the gateway
boundary.

Source layout: `src/lib.rs` (routes, handlers, tools, unit tests),
`src/main.rs` (configuration from the environment, the server, the
`--health-probe` mode), `tests/http.rs` (the HTTP surface end to end),
`ui/` (the map view: `src/protocol.ts` is the host bridge, `src/mcp-app.ts`
wires Leaflet), `data/pois.json` (the places).

## Build and run

The server embeds the UI bundle at compile time
(`include_str!("../ui-dist/mcp-app.html")`), so build the UI first.
Node 22 and a stable Rust toolchain (1.85 or newer):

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

Try it:

```bash
curl -s localhost:3001/health
curl -s localhost:3001/mcp -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}'
curl -s localhost:3001/mcp -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"find_nearby","arguments":{"lat":48.8566,"lng":2.3522,"type":"museum","radius_km":10}}}'
```

To see the map, connect an MCP Apps host to `http://localhost:3001/mcp`, or
put the server behind Brutor Agent Control and open it from the User Portal.

## Docker image

Released images are published as `ghcr.io/brutor-ai/brutor-mcp-app-map`,
for `linux/amd64` and `linux/arm64`, when a `v<version>` tag is pushed: tags
`<version>` (for example `0.11.32`), `<major>.<minor>`, `<major>` and
`latest`.

The image is distroless (no shell, no package manager), runs as a non-root
user and listens on 3001. It carries the licence, the notice and the
third-party licences under `/usr/share/licenses/brutor/` (`LICENSE`,
`NOTICE`, `THIRD_PARTY_LICENSES`; the last also in `/app`), and the OCI
labels for its title, licence and source. Having no shell, it is its own
healthcheck in Docker Compose:

```yaml
mcp-app-map:
  image: ghcr.io/brutor-ai/brutor-mcp-app-map:<version>
  environment:
    MCP_MAP_CARTO_API_KEY: ${MCP_MAP_CARTO_API_KEY}
  healthcheck:
    test: ["CMD", "/app/brutor-mcp-app-map", "--health-probe"]
```

`--health-probe` connects to the port of `MCP_MAP_BIND` on the loopback
address and exits 0 when it answers, 1 otherwise.

Set `MCP_MAP_SHARED_SECRET` whenever the server is reachable by anything
other than the gateway in front of it; the gateway then sends it as
`Authorization: Bearer <secret>`.

## Environment variables

| Var | Default | Notes |
|---|---|---|
| `MCP_MAP_BIND` | `0.0.0.0:3001` | host:port to listen on |
| `MCP_MAP_MAX_CONCURRENCY` | `100` | requests served at once; more wait for a free slot, within the request timeout |
| `MCP_MAP_REQUEST_TIMEOUT_SECS` | `30` | per-request hard deadline; past it the answer is HTTP 504 with JSON-RPC error `-32000` |
| `MCP_MAP_SHARED_SECRET` | (unset) | when set, every `/mcp` request needs `Authorization: Bearer <secret>` |
| `MCP_MAP_CARTO_API_KEY` | (unset) | CARTO basemap key (see above); unset, the map renders grey |
| `MCP_MAP_LOG_FORMAT` | `json` | `json`, or anything else (`pretty`) for human-readable lines |
| `RUST_LOG` | `info,brutor_mcp_app_map=info,tower_http=info` | tracing filter; the image sets `info,brutor_mcp_app_map=info` |

## HTTP and MCP surface

- `POST /mcp` takes one JSON-RPC 2.0 request with `Content-Type:
  application/json` and answers with one JSON-RPC response (HTTP 200, the
  error, if any, in the body). A body that is not JSON is answered with HTTP
  400, a missing content type with 415.
- `GET /health` answers `{"status":"ok","poi_count":21,"ui_html_bytes":<n>}`.
  It needs no authentication.
- With `MCP_MAP_SHARED_SECRET` set, a `/mcp` request without the bearer, or
  with another one, gets HTTP 401 with `WWW-Authenticate: Bearer` and
  JSON-RPC error `-32001`. The comparison takes constant time.
- Every response allows any origin (CORS), as a sample server may be called
  from a browser-based client.

The MCP methods it answers (protocol version `2025-06-18`):

- `initialize` → `protocolVersion`, capabilities (`tools`, `resources`,
  `prompts`), server info (name and version).
- `tools/list` → the two tools, each with its input schema and
  `_meta.ui.resourceUri`.
- `tools/call` → runs `show_location` or `find_nearby`.
- `resources/list` → the single `ui://map/mcp-app.html` entry, with its
  `_meta.ui.csp`.
- `resources/read` → the bundled HTML with mime type `text/html+mcp-ui` and
  the content item's `_meta.ui.csp`.
- `prompts/list`, `resources/templates/list` → empty lists.
- `ping` → empty result.

Anything else returns JSON-RPC error `-32601 Method not found`.

## Data

`data/pois.json` is the dataset `find_nearby` searches: 21 well-known places
in Paris, London, New York, Tokyo and Sydney (landmarks, restaurants, parks,
museums). It is a JSON array; each entry is

```json
{"name": "Eiffel Tower", "type": "landmark", "lat": 48.8584, "lng": 2.2945, "country": "FR"}
```

`name`, `type`, `lat` and `lng` are required; `country` (ISO 3166-1
alpha-2) is optional. `type` is one of the values the tool's `type`
argument lists. The file is embedded in the binary at compile time: change
it, then rebuild. It is a short hand-written list of public facts (names
and rounded coordinates), part of this repository under its licence; it is
not an extract of a third-party database.

## Checks

CI (`.github/workflows/ci.yml`) runs the UI tests and build, `cargo test`,
Clippy, rustfmt, `cargo audit`, `cargo deny --locked check` (`deny.toml`),
the third-party licence file (`scripts/third-party-licenses.sh --check`),
the licence header of every source file, the scan for references to records
outside this repository, and gitleaks. `.github/workflows/docker-build.yml`
builds the image for both platforms on every pull request and publishes it
on a version tag. [CONTRIBUTING.md](CONTRIBUTING.md) lists the commands to
run before a pull request.

## Contributing, conduct and security

Contributions are welcome under the Developer Certificate of Origin: see
[CONTRIBUTING.md](CONTRIBUTING.md). Taking part means following the
[Code of Conduct](CODE_OF_CONDUCT.md). To report a vulnerability, do not open
an issue: follow [SECURITY.md](SECURITY.md).

## Licence

Copyright 2026 Brutor AI Ltd. Licensed under the Apache License, Version 2.0:
see [LICENSE](LICENSE) and [NOTICE](NOTICE). Every source file carries the
`SPDX-License-Identifier: Apache-2.0` header.

The third-party crates and the npm packages the binary is built from are
listed, with their licence texts, in [THIRD_PARTY_LICENSES](THIRD_PARTY_LICENSES);
the UI bundle includes Leaflet (BSD 2-Clause). The basemap tiles are not
part of this repository: the browser loads them from CARTO at run time,
under CARTO's terms; map data © OpenStreetMap contributors.

"Brutor" and the Brutor logos are trademarks of Brutor AI Ltd; the licence
does not grant permission to use them.
