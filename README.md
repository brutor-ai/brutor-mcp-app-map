# brutor-mcp-app-map

Stateless, multi-tenant MCP server with an MCP-Apps Leaflet map UI.
Single Docker image, three deployment scenarios.

## Status (May 2026)

- Implements `initialize`, `tools/list`, `tools/call`, `resources/list`,
  `resources/read`, `prompts/list` (empty), `resources/templates/list`
  (empty), and `ping`. Empty-list responses for the latter two stop
  spec-compliant clients (the Brutor Portal) logging "Failed to load
  prompts / templates" against this server every connect.
- `initialize` advertises `tools`, `resources`, AND `prompts` capability
  blocks so the portal short-circuits the discovery probe.
- Method dispatch lives in `dispatch_method(method, params, tenant_id)`
  — extracted from the Axum handler so the match table is unit-testable
  without spinning up the HTTP stack. 54 lib tests covering happy paths
  + the empty-list contract.

## What it does

Two MCP tools, both returning an `_meta.ui.resourceUri` so MCP-host
implementations (the Brutor Portal in particular) render the result
inline as an interactive map iframe:

| Tool | Args | Behaviour |
|---|---|---|
| `show_location` | `{name, lat, lng, zoom?}` | Pans the map to a single point and drops a marker. |
| `find_nearby` | `{lat, lng, type?, radius_km?}` | Returns POIs within radius from the bundled demo dataset. Renders all hits as markers; user can click each to drill in. |

The bundled UI uses Leaflet with CARTO's Voyager basemap (OSM-derived;
OpenStreetMap's own tile servers refuse the sandboxed iframe, which sends
no Referer). No external script fetches at runtime — `vite-plugin-singlefile`
inlines all JS/CSS and Leaflet's marker icon images as data URLs. The only
outbound call the iframe makes is for tile PNGs, whitelisted via `_meta.ui.csp`.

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
│  • GET  /health     — for ECS / docker healthcheck               │
│  • UI bundle embedded at compile time via include_str!           │
│  • Optional shared-bearer auth via MCP_MAP_SHARED_SECRET         │
│  • Bounded concurrency (MCP_MAP_MAX_CONCURRENCY, default 100)    │
│  • Structured JSON logs to stdout (CloudWatch / docker)          │
└──────────────────────────────────────────────────────────────────┘
```

Stateless — every request is independent, no shared mutable state.
Tenant id arrives via `X-Tenant-ID` (forwarded by the gateway) and is
used for log attribution only; authorization happens at the gateway
boundary.

## Three deployment scenarios

### 1. Trial download bundle (`docker compose up`)

Add as a service to `brutor-trial-service/trial_bundle/docker-compose.yml`:

```yaml
mcp-app-map:
  image: brutor/mcp-app-map:0.1.0
  restart: unless-stopped
  environment:
    MCP_MAP_LOG_FORMAT: json
  healthcheck:
    test: ["CMD", "/app/brutor-mcp-app-map", "--health-probe"]
    # Or rely on the gateway-side health check via curl from another
    # container — distroless has no curl/wget.
  networks:
    - brutor
```

Gateway-control's `seed_shared_mcp_servers` (added separately) then
registers `http://mcp-app-map:3001/mcp` as a Default-group MCP server
on every newly-provisioned tenant.

### 2. Local dev (db / qdrant / redis / mcp-app-map dockerized,
gateway-core/control native)

Add to `brutor-gateway-control/docker-compose.yml` (the dev compose
that runs alongside natively-running gateway-control / gateway-core),
expose the port to the host so natively-running gateway-core can
reach it:

```yaml
mcp-app-map:
  image: brutor/mcp-app-map:0.1.0
  ports:
    - "3001:3001"
  environment:
    MCP_MAP_LOG_FORMAT: pretty
```

Then point the dev gateway at `http://localhost:3001/mcp`.

### 3. SaaS trial (AWS ECS, multi-tenant)

ECS task with the same image. Required production env:

```
MCP_MAP_SHARED_SECRET=<from secrets manager>
MCP_MAP_LOG_FORMAT=json
MCP_MAP_MAX_CONCURRENCY=100
```

Behind an internal ALB. Gateway-core ECS task receives the same
secret from Secrets Manager and adds it as `Authorization: Bearer …`
on every outbound call. ALB target group health-checks `GET /health`.

## Build

```bash
# UI bundle (Vite)
cd ui && npm install && npm run build && cd ..

# Server (Rust)
cargo build --release

# Both at once via Docker
docker build -t brutor/mcp-app-map:0.1.0 .
```

The two-step local build matters because `cargo build` does
`include_str!("../ui-dist/mcp-app.html")` — that file must exist
before the server compiles. The Dockerfile sequences the stages so
this Just Works inside a container build.

## Environment variables

| Var | Default | Notes |
|---|---|---|
| `MCP_MAP_BIND` | `0.0.0.0:3001` | host:port to listen on |
| `MCP_MAP_MAX_CONCURRENCY` | `100` | reject above this with 503; protects one task from being OOM'd by a tenant burst |
| `MCP_MAP_REQUEST_TIMEOUT_SECS` | `30` | per-request hard deadline |
| `MCP_MAP_SHARED_SECRET` | (unset) | enable bearer auth when set; required for SaaS |
| `MCP_MAP_LOG_FORMAT` | `json` | `json` for prod, `pretty` for local |
| `RUST_LOG` | `info,brutor_mcp_app_map=info` | tracing filter |

## Wire surface

Only the methods Brutor uses today:

- `initialize` → returns `protocolVersion`, capabilities, server info.
- `tools/list` → returns the two tools, each with `_meta.ui.resourceUri`.
- `tools/call` → dispatches `show_location` / `find_nearby`.
- `resources/list` → returns the single `ui://map/mcp-app.html` entry.
- `resources/read` → returns the bundled HTML with mime type `text/html+mcp-ui`.
- `ping` → empty result.

Anything else returns JSON-RPC error `-32601 Method not found`.
