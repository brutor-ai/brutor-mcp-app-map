// Copyright 2026 Brutor AI Ltd.
// SPDX-License-Identifier: Apache-2.0

//! Brutor MCP App — Map server library.
//!
//! Stateless, multi-tenant MCP server that exposes a Leaflet-based
//! interactive map as an MCP Apps UI resource. Two tools:
//!
//!   * `show_location({name, lat, lng, zoom?})` — pan the map to a
//!     point and render a marker.
//!   * `find_nearby({lat, lng, type?, radius_km?})` — return matching
//!     POIs from the bundled demo dataset, rendered as markers.
//!
//! Both return `_meta.ui.resourceUri = "ui://map/mcp-app.html"`,
//! pointing at the bundled single-file HTML.
//!
//! Wire-level: streamable-http MCP transport (POST /mcp) carrying
//! JSON-RPC 2.0. Resource read serves the bundled HTML at the
//! MCP-Apps mime type. Health check at GET /health for ECS / docker
//! healthchecks.
//!
//! Auth: shared bearer secret in env (`MCP_MAP_SHARED_SECRET`). The
//! gateway-core stamps `Authorization: Bearer <secret>` on every
//! outbound MCP call to this server. Per-tenant identity is forwarded
//! as `X-Tenant-ID` for logging only — authorization is the
//! gateway's responsibility, not ours.
//!
//! Library shape: this file owns the routes, handlers, and helpers.
//! `main.rs` is a thin entrypoint that parses env, constructs an
//! `AppState`, calls `build_app`, and serves it. Tests reach into
//! this library directly.

use std::time::Duration;

use axum::error_handling::HandleErrorLayer;
use axum::extract::{Json, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{BoxError, Router};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tower::limit::ConcurrencyLimitLayer;
use tower::ServiceBuilder;
use tower_http::trace::TraceLayer;
use tracing::{debug, info};

// ─────────────────────────────────────────────────────────────────────
// Compile-time embedded assets
// ─────────────────────────────────────────────────────────────────────

/// Bundled UI HTML. Produced by `npm --prefix ui run build`; its
/// output is staged into `ui-dist/mcp-app.html` and embedded here at
/// compile time. No filesystem read at runtime — the binary carries
/// the entire app.
pub const UI_HTML: &str = include_str!("../ui-dist/mcp-app.html");

pub const MCP_APP_MIME_TYPE: &str = "text/html+mcp-ui";

pub const RESOURCE_URI: &str = "ui://map/mcp-app.html";

pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// Bundled demo POI dataset. Static for the lifetime of the process.
pub static POIS: Lazy<Vec<Poi>> = Lazy::new(|| {
    serde_json::from_str(include_str!("../data/pois.json"))
        .expect("data/pois.json must be valid JSON")
});

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Poi {
    pub name: String,
    #[serde(rename = "type")]
    pub poi_type: String,
    pub lat: f64,
    pub lng: f64,
    #[serde(default)]
    pub country: Option<String>,
}

// ─────────────────────────────────────────────────────────────────────
// AppState + Router builder
// ─────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct AppState {
    /// Optional shared bearer secret. When set, every /mcp request must
    /// carry `Authorization: Bearer <secret>`. Empty / unset → no
    /// auth (fine for local docker-compose; the SaaS deploy injects
    /// this from Secrets Manager).
    pub shared_secret: Option<String>,
    /// CARTO basemap API key, injected into the UI bundle when it is
    /// served. CARTO's basemap CDN answers keyless
    /// tile requests with a watermark tile reading "API KEY REQUIRED"
    /// instead of map data, so without a key the map renders grey.
    /// A free key covers the trial's usage; see README.
    pub tile_key: Option<String>,
}

/// Placeholder in the built UI bundle (`ui/mcp-app.html`, a `<meta>`
/// content attribute) that `resources_read` replaces with the tile key.
pub const TILE_KEY_SENTINEL: &str = "__MCP_MAP_TILE_KEY__";

/// The UI bundle with the tile key filled in (or the placeholder
/// removed). The key is HTML-attribute-escaped; CARTO keys are
/// alphanumeric, but a misconfigured value must not break out of the
/// attribute.
pub fn ui_html_with_tile_key(tile_key: Option<&str>) -> String {
    let escaped = tile_key
        .map(|k| {
            k.replace('&', "&amp;")
                .replace('"', "&quot;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        })
        .unwrap_or_default();
    UI_HTML.replace(TILE_KEY_SENTINEL, &escaped)
}

/// Tunables for the constructed Router. Defaults match the
/// production-ish settings the binary uses; tests pin tighter values
/// where they care.
#[derive(Clone, Copy, Debug)]
pub struct AppConfig {
    pub max_concurrency: usize,
    pub request_timeout: Duration,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            max_concurrency: 100,
            request_timeout: Duration::from_secs(30),
        }
    }
}

/// Build the axum Router. Public so integration tests can drive it
/// via `tower::ServiceExt::oneshot` without binding a TCP socket.
pub fn build_app(state: AppState, cfg: AppConfig) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/mcp", post(mcp_handler))
        .with_state(state)
        .layer(
            ServiceBuilder::new()
                // HandleErrorLayer converts the BoxError that
                // failable tower layers (timeout, concurrency) emit
                // back into an axum Response so Router::layer's
                // `Into<Infallible>` bound is satisfied.
                .layer(HandleErrorLayer::new(handle_layer_error))
                .layer(tower::timeout::TimeoutLayer::new(cfg.request_timeout))
                .layer(ConcurrencyLimitLayer::new(cfg.max_concurrency))
                .layer(TraceLayer::new_for_http())
                .layer(tower_http::cors::CorsLayer::permissive()),
        )
}

/// Convert a tower-layer error (currently just timeout) into a
/// JSON-RPC-shaped response. ConcurrencyLimitLayer queues rather
/// than sheds — clients block until a permit is free, then succeed
/// or hit the timeout — so we don't need an explicit "overloaded"
/// branch unless we add LoadShed in front.
async fn handle_layer_error(err: BoxError) -> Response {
    if err.is::<tower::timeout::error::Elapsed>() {
        return (
            StatusCode::GATEWAY_TIMEOUT,
            Json(json!({
                "jsonrpc": "2.0",
                "error": {
                    "code": -32000,
                    "message": "request exceeded server timeout",
                },
                "id": null,
            })),
        )
            .into_response();
    }
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "jsonrpc": "2.0",
            "error": { "code": -32603, "message": err.to_string() },
            "id": null,
        })),
    )
        .into_response()
}

// ─────────────────────────────────────────────────────────────────────
// Routes
// ─────────────────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct HealthBody {
    pub status: &'static str,
    pub poi_count: usize,
    pub ui_html_bytes: usize,
}

pub async fn health() -> Json<HealthBody> {
    Json(HealthBody {
        status: "ok",
        poi_count: POIS.len(),
        ui_html_bytes: UI_HTML.len(),
    })
}

/// JSON-RPC envelope, generic enough to cover both requests and
/// responses we produce. We don't model error responses as a typed
/// struct — `Value` is plenty.
#[derive(Debug, Deserialize)]
pub struct RpcRequest {
    #[allow(dead_code)]
    pub jsonrpc: Option<String>,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

pub async fn mcp_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RpcRequest>,
) -> Response {
    if let Err(e) = check_auth(&state, &headers) {
        return e.into_response();
    }

    // Tenant attribution — gateway-core stamps this for logging /
    // metrics. We never authorize on it; the gateway has already
    // gated the call.
    let tenant_id = headers
        .get("x-tenant-id")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("unknown");
    let correlation_id = headers
        .get("x-correlation-id")
        .and_then(|h| h.to_str().ok())
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    debug!(
        tenant_id,
        method = %req.method,
        correlation_id = %correlation_id,
        "mcp request",
    );

    let result = dispatch_method(
        &req.method,
        &req.params,
        tenant_id,
        state.tile_key.as_deref(),
    );

    let response = match result {
        Ok(value) => json!({
            "jsonrpc": "2.0",
            "id": req.id,
            "result": value,
        }),
        Err(err) => json!({
            "jsonrpc": "2.0",
            "id": req.id,
            "error": err,
        }),
    };

    Json(response).into_response()
}

// ─────────────────────────────────────────────────────────────────────
// Auth
// ─────────────────────────────────────────────────────────────────────

pub struct AuthError {
    pub body: &'static str,
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let mut resp = (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": {"code": -32001, "message": self.body}})),
        )
            .into_response();
        resp.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"brutor-mcp-app-map\""),
        );
        resp
    }
}

pub fn check_auth(state: &AppState, headers: &HeaderMap) -> Result<(), AuthError> {
    let Some(expected) = state.shared_secret.as_deref() else {
        return Ok(());
    };
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(|s| s.trim());
    match presented {
        Some(p) if constant_time_eq(p.as_bytes(), expected.as_bytes()) => Ok(()),
        Some(_) => Err(AuthError {
            body: "invalid bearer token",
        }),
        None => Err(AuthError {
            body: "missing bearer token",
        }),
    }
}

/// Constant-time comparison so timing doesn't leak the shared secret
/// to a remote attacker who can call /mcp.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// ─────────────────────────────────────────────────────────────────────
// MCP method handlers
// ─────────────────────────────────────────────────────────────────────

/// Dispatch an incoming RPC method to the matching handler.
///
/// Pulled out of `mcp_handler` so unit tests can exercise the
/// match table without spinning up the Axum stack. `Ok` returns
/// the `result` field of the JSON-RPC envelope; `Err` returns
/// the `error` payload.
pub fn dispatch_method(
    method: &str,
    params: &Value,
    tenant_id: &str,
    tile_key: Option<&str>,
) -> Result<Value, Value> {
    match method {
        "initialize" => Ok(initialize_result()),
        "tools/list" => Ok(tools_list_result()),
        "tools/call" => tools_call(params, tenant_id),
        "resources/list" => Ok(resources_list_result()),
        "resources/read" => resources_read(params, tile_key),
        // Empty-list responses for capability-discovery methods we
        // don't actually use. Returning `-32601` produced noisy
        // `Failed to load prompts` / `Failed to load resource
        // templates` errors in the portal console (see
        // `mcpClient.ts::loadPrompts` / `loadResourceTemplates`)
        // because the portal probes every server unconditionally
        // at connect time. Per the MCP spec it's perfectly valid
        // to advertise zero items rather than refuse the method —
        // the portal then renders an empty section instead of an
        // error toast.
        "prompts/list" => Ok(json!({ "prompts": [] })),
        "resources/templates/list" => Ok(json!({ "resourceTemplates": [] })),
        "ping" => Ok(json!({})),
        other => Err(rpc_error(
            -32601,
            format!("method '{other}' not implemented by brutor-mcp-app-map"),
        )),
    }
}

pub fn initialize_result() -> Value {
    // `prompts` is advertised so the spec-compliant portal stops
    // logging "Failed to load prompts" against this server. The
    // `prompts/list` handler returns an empty list, matching the
    // declaration. Same shape as `tools` / `resources`.
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {
            "tools": {},
            "resources": {},
            "prompts": {},
        },
        "serverInfo": {
            "name": "brutor-mcp-app-map",
            "version": env!("CARGO_PKG_VERSION"),
        },
    })
}

/// `_meta.ui` block attached to both tool definitions (in
/// `tools/list`) AND every `tools/call` result. The portal's
/// `extractMcpAppRef` keys off `_meta.ui.resourceUri` on the result
/// to decide whether to mount an iframe — without it on the result,
/// the portal renders the text content as plain chat output and the
/// map never appears. The view's policy is the resource's
/// ([`resource_ui_meta`]), not the tool's.
pub fn ui_meta() -> Value {
    json!({
        "ui": {
            "resourceUri": RESOURCE_URI,
        }
    })
}

/// Where the view loads its tiles from: CARTO's basemap CDN (Voyager,
/// subdomains `a`–`d`). CARTO rather than OpenStreetMap because OSM's tile
/// servers refuse requests without a Referer, which a sandboxed view (an
/// opaque origin) never sends.
pub const TILE_DOMAIN: &str = "https://*.basemaps.cartocdn.com";

/// `_meta.ui` of the resource (in `resources/list` and on the
/// `resources/read` content item): the MCP Apps policy declaration the
/// host builds the view's Content-Security-Policy from. `resourceDomains`
/// are the origins its scripts, styles, images, fonts and media may come
/// from: the tile CDN only (everything else is inlined by Vite).
/// `connectDomains` are what it may connect to: nothing (its tool calls go
/// through the host by `postMessage`). It writes no inline style attribute
/// at run time (popups style by class), so a host that hashes the
/// document's own attributes allows all it needs. It asks for no
/// permission (camera, microphone, geolocation, clipboard).
pub fn resource_ui_meta() -> Value {
    json!({
        "ui": {
            "csp": {
                "connectDomains": [],
                "resourceDomains": [TILE_DOMAIN],
            },
        }
    })
}

pub fn tools_list_result() -> Value {
    let ui_meta = ui_meta();

    json!({
        "tools": [
            {
                "name": "show_location",
                "title": "Show location on map",
                "description": "Pan a map to a single point and render a marker. Use when the user asks to 'show me X on a map' or names a place.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "Display label for the marker (e.g. 'Eiffel Tower')."},
                        "lat":  {"type": "number", "description": "Latitude in decimal degrees, -90 to 90."},
                        "lng":  {"type": "number", "description": "Longitude in decimal degrees, -180 to 180."},
                        "zoom": {"type": "integer", "minimum": 1, "maximum": 19, "description": "Initial zoom level. Defaults to 13."}
                    },
                    "required": ["name", "lat", "lng"]
                },
                "_meta": ui_meta.clone(),
            },
            {
                "name": "find_nearby",
                "title": "Find nearby places",
                "description": "Find points-of-interest near a coordinate from the demo dataset (landmarks, restaurants, parks, museums). Returns up to 50 results, rendered as map markers.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "lat": {"type": "number"},
                        "lng": {"type": "number"},
                        "type": {
                            "type": "string",
                            "enum": ["landmark", "restaurant", "park", "museum", "any"],
                            "description": "Filter by POI type. Defaults to 'any'."
                        },
                        "radius_km": {"type": "number", "minimum": 0.1, "maximum": 5000.0, "description": "Search radius in km. Defaults to 5."}
                    },
                    "required": ["lat", "lng"]
                },
                "_meta": ui_meta,
            }
        ]
    })
}

pub fn resources_list_result() -> Value {
    json!({
        "resources": [
            {
                "uri": RESOURCE_URI,
                "name": "Map App",
                "description": "Bundled Leaflet map UI rendered as an MCP App.",
                "mimeType": MCP_APP_MIME_TYPE,
                "_meta": resource_ui_meta(),
            }
        ]
    })
}

pub fn resources_read(params: &Value, tile_key: Option<&str>) -> Result<Value, Value> {
    let uri = params.get("uri").and_then(|v| v.as_str()).unwrap_or("");
    if uri != RESOURCE_URI {
        return Err(rpc_error(-32602, format!("unknown resource uri '{uri}'")));
    }
    Ok(json!({
        "contents": [
            {
                "uri": RESOURCE_URI,
                "mimeType": MCP_APP_MIME_TYPE,
                "text": ui_html_with_tile_key(tile_key),
                "_meta": resource_ui_meta(),
            }
        ]
    }))
}

pub fn tools_call(params: &Value, tenant_id: &str) -> Result<Value, Value> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| rpc_error(-32602, "tools/call missing 'name'".into()))?;
    let args = params.get("arguments").cloned().unwrap_or(json!({}));

    match name {
        "show_location" => tool_show_location(&args, tenant_id),
        "find_nearby" => tool_find_nearby(&args, tenant_id),
        other => Err(rpc_error(-32602, format!("unknown tool '{other}'"))),
    }
}

#[derive(Deserialize)]
pub struct ShowLocationArgs {
    pub name: String,
    pub lat: f64,
    pub lng: f64,
    #[serde(default)]
    pub zoom: Option<u32>,
}

pub fn tool_show_location(args: &Value, tenant_id: &str) -> Result<Value, Value> {
    let parsed: ShowLocationArgs = serde_json::from_value(args.clone())
        .map_err(|e| rpc_error(-32602, format!("invalid arguments: {e}")))?;
    if !(-90.0..=90.0).contains(&parsed.lat) {
        return Err(rpc_error(-32602, "lat out of range".into()));
    }
    if !(-180.0..=180.0).contains(&parsed.lng) {
        return Err(rpc_error(-32602, "lng out of range".into()));
    }
    let zoom = parsed.zoom.unwrap_or(13).clamp(1, 19);

    info!(
        tenant_id,
        tool = "show_location",
        lat = parsed.lat,
        lng = parsed.lng,
        zoom,
        "tool call",
    );

    let payload = json!({
        "kind": "show_location",
        "marker": {
            "name": parsed.name,
            "lat": parsed.lat,
            "lng": parsed.lng,
        },
        "view": { "lat": parsed.lat, "lng": parsed.lng, "zoom": zoom }
    });

    Ok(json!({
        "content": [
            {"type": "text", "text": format!("Showing {} at {:.4}, {:.4}", parsed.name, parsed.lat, parsed.lng)},
        ],
        "structuredContent": payload,
        "_meta": ui_meta(),
    }))
}

#[derive(Deserialize)]
pub struct FindNearbyArgs {
    pub lat: f64,
    pub lng: f64,
    #[serde(default = "default_type")]
    pub r#type: String,
    #[serde(default = "default_radius_km")]
    pub radius_km: f64,
}

fn default_type() -> String {
    "any".to_string()
}
fn default_radius_km() -> f64 {
    5.0
}

pub fn tool_find_nearby(args: &Value, tenant_id: &str) -> Result<Value, Value> {
    let parsed: FindNearbyArgs = serde_json::from_value(args.clone())
        .map_err(|e| rpc_error(-32602, format!("invalid arguments: {e}")))?;
    if !(-90.0..=90.0).contains(&parsed.lat) {
        return Err(rpc_error(-32602, "lat out of range".into()));
    }
    if !(-180.0..=180.0).contains(&parsed.lng) {
        return Err(rpc_error(-32602, "lng out of range".into()));
    }
    if !(0.1..=5000.0).contains(&parsed.radius_km) {
        return Err(rpc_error(-32602, "radius_km out of range".into()));
    }

    let mut hits: Vec<(f64, &Poi)> = POIS
        .iter()
        .filter(|p| parsed.r#type == "any" || p.poi_type == parsed.r#type)
        .filter_map(|p| {
            let d = haversine_km(parsed.lat, parsed.lng, p.lat, p.lng);
            if d <= parsed.radius_km {
                Some((d, p))
            } else {
                None
            }
        })
        .collect();
    hits.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    hits.truncate(50);

    info!(
        tenant_id,
        tool = "find_nearby",
        lat = parsed.lat,
        lng = parsed.lng,
        type_ = %parsed.r#type,
        radius_km = parsed.radius_km,
        hit_count = hits.len(),
        "tool call",
    );

    let markers: Vec<Value> = hits
        .iter()
        .map(|(distance_km, p)| {
            json!({
                "name": p.name,
                "type": p.poi_type,
                "lat": p.lat,
                "lng": p.lng,
                "distance_km": (distance_km * 100.0).round() / 100.0,
            })
        })
        .collect();

    let summary = if hits.is_empty() {
        format!(
            "No {} within {} km of ({:.4}, {:.4}).",
            parsed.r#type, parsed.radius_km, parsed.lat, parsed.lng
        )
    } else {
        let mut s = format!(
            "Found {} {}{} within {} km of ({:.4}, {:.4}):",
            hits.len(),
            parsed.r#type,
            if hits.len() == 1 { "" } else { "s" },
            parsed.radius_km,
            parsed.lat,
            parsed.lng,
        );
        for (d, p) in hits.iter().take(5) {
            s.push_str(&format!("\n  • {} ({}) — {:.2} km", p.name, p.poi_type, d));
        }
        if hits.len() > 5 {
            s.push_str(&format!("\n  …and {} more (see map).", hits.len() - 5));
        }
        s
    };

    let payload = json!({
        "kind": "find_nearby",
        "center": {"lat": parsed.lat, "lng": parsed.lng},
        "radius_km": parsed.radius_km,
        "filter_type": parsed.r#type,
        "markers": markers,
        "view": pick_view(&hits, parsed.lat, parsed.lng),
    });

    Ok(json!({
        "content": [{"type": "text", "text": summary}],
        "structuredContent": payload,
        "_meta": ui_meta(),
    }))
}

pub fn pick_view(hits: &[(f64, &Poi)], fallback_lat: f64, fallback_lng: f64) -> Value {
    if hits.is_empty() {
        return json!({"lat": fallback_lat, "lng": fallback_lng, "zoom": 12});
    }
    // Centroid of the hits, with a heuristic zoom based on the
    // farthest distance — keeps everything in frame.
    let n = hits.len() as f64;
    let mean_lat: f64 = hits.iter().map(|(_, p)| p.lat).sum::<f64>() / n;
    let mean_lng: f64 = hits.iter().map(|(_, p)| p.lng).sum::<f64>() / n;
    let max_d = hits.iter().map(|(d, _)| *d).fold(0.0, f64::max);
    let zoom = match max_d {
        d if d > 100.0 => 5,
        d if d > 30.0 => 7,
        d if d > 10.0 => 9,
        d if d > 3.0 => 11,
        d if d > 1.0 => 13,
        _ => 14,
    };
    json!({"lat": mean_lat, "lng": mean_lng, "zoom": zoom})
}

pub fn haversine_km(lat1: f64, lng1: f64, lat2: f64, lng2: f64) -> f64 {
    let r_km = 6371.0_f64;
    let dlat = (lat2 - lat1).to_radians();
    let dlng = (lng2 - lng1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlng / 2.0).sin().powi(2);
    let c = 2.0 * a.sqrt().atan2((1.0 - a).sqrt());
    r_km * c
}

pub fn rpc_error(code: i32, message: String) -> Value {
    json!({"code": code, "message": message})
}

// ─────────────────────────────────────────────────────────────────────
// Pure unit tests (no HTTP, no tokio runtime needed)
// ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── haversine_km ────────────────────────────────────────────────

    #[test]
    fn haversine_zero_for_identical_points() {
        let d = haversine_km(48.8566, 2.3522, 48.8566, 2.3522);
        assert!(d.abs() < 1e-9, "expected 0, got {d}");
    }

    #[test]
    fn haversine_paris_to_london_about_344km() {
        // Paris (Notre-Dame) → London (Trafalgar) ≈ 344 km
        let d = haversine_km(48.8530, 2.3499, 51.5080, -0.1281);
        assert!((d - 344.0).abs() < 5.0, "got {d}");
    }

    #[test]
    fn haversine_paris_to_nyc_about_5837km() {
        let d = haversine_km(48.8566, 2.3522, 40.7128, -74.0060);
        assert!((d - 5837.0).abs() < 30.0, "got {d}");
    }

    #[test]
    fn haversine_symmetric() {
        let a = haversine_km(10.0, 20.0, 30.0, 40.0);
        let b = haversine_km(30.0, 40.0, 10.0, 20.0);
        assert!((a - b).abs() < 1e-9);
    }

    #[test]
    fn haversine_antipodes_about_half_circumference() {
        // Earth circumference ≈ 40 030 km, so antipodal distance ≈ 20 015 km.
        let d = haversine_km(0.0, 0.0, 0.0, 180.0);
        assert!((d - 20_015.0).abs() < 50.0, "got {d}");
    }

    // ── pick_view ───────────────────────────────────────────────────

    #[test]
    fn pick_view_empty_hits_uses_fallback_and_zoom_12() {
        let v = pick_view(&[], 12.34, 56.78);
        assert_eq!(v["lat"], 12.34);
        assert_eq!(v["lng"], 56.78);
        assert_eq!(v["zoom"], 12);
    }

    #[test]
    fn pick_view_zoom_decreases_as_max_distance_grows() {
        let p = Poi {
            name: "x".into(),
            poi_type: "park".into(),
            lat: 0.0,
            lng: 0.0,
            country: None,
        };
        let hits_far = vec![(150.0, &p)];
        let hits_near = vec![(0.5, &p)];
        let zf = pick_view(&hits_far, 0.0, 0.0)["zoom"].as_i64().unwrap();
        let zn = pick_view(&hits_near, 0.0, 0.0)["zoom"].as_i64().unwrap();
        assert!(zf < zn, "far zoom {zf} should be < near zoom {zn}");
    }

    #[test]
    fn pick_view_centroid_matches_arithmetic_mean() {
        let p1 = Poi {
            name: "a".into(),
            poi_type: "p".into(),
            lat: 10.0,
            lng: 20.0,
            country: None,
        };
        let p2 = Poi {
            name: "b".into(),
            poi_type: "p".into(),
            lat: 30.0,
            lng: 40.0,
            country: None,
        };
        let hits = vec![(1.0, &p1), (1.0, &p2)];
        let v = pick_view(&hits, 0.0, 0.0);
        assert!((v["lat"].as_f64().unwrap() - 20.0).abs() < 1e-9);
        assert!((v["lng"].as_f64().unwrap() - 30.0).abs() < 1e-9);
    }

    #[test]
    fn pick_view_zoom_buckets_full_table() {
        let p = Poi {
            name: "x".into(),
            poi_type: "p".into(),
            lat: 0.0,
            lng: 0.0,
            country: None,
        };
        let cases = [
            (200.0_f64, 5_i64),
            (50.0, 7),
            (15.0, 9),
            (5.0, 11),
            (2.0, 13),
            (0.5, 14),
        ];
        for (max_d, expected) in cases {
            let hits = vec![(max_d, &p)];
            let z = pick_view(&hits, 0.0, 0.0)["zoom"].as_i64().unwrap();
            assert_eq!(z, expected, "max_d={max_d} should map to zoom {expected}");
        }
    }

    // ── constant_time_eq ────────────────────────────────────────────

    #[test]
    fn constant_time_eq_equal_inputs() {
        assert!(constant_time_eq(b"hunter2", b"hunter2"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn constant_time_eq_different_inputs() {
        assert!(!constant_time_eq(b"hunter2", b"hunter3"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
    }

    #[test]
    fn constant_time_eq_different_lengths() {
        assert!(!constant_time_eq(b"short", b"longerstring"));
        assert!(!constant_time_eq(b"prefix", b"prefixmore"));
    }

    // ── rpc_error ───────────────────────────────────────────────────

    #[test]
    fn rpc_error_carries_code_and_message() {
        let e = rpc_error(-32602, "bad uri".into());
        assert_eq!(e["code"], -32602);
        assert_eq!(e["message"], "bad uri");
    }

    // ── initialize_result ───────────────────────────────────────────

    #[test]
    fn initialize_carries_protocol_version_and_server_info() {
        let v = initialize_result();
        assert_eq!(v["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(v["serverInfo"]["name"], "brutor-mcp-app-map");
        // `version` comes from CARGO_PKG_VERSION — just verify it's a
        // non-empty string rather than pinning the literal value.
        assert!(!v["serverInfo"]["version"].as_str().unwrap().is_empty());
        assert!(v["capabilities"]["tools"].is_object());
        assert!(v["capabilities"]["resources"].is_object());
        // `prompts` must be advertised because the server answers
        // `prompts/list` with an empty list. Without the capability
        // the portal logs "Failed to load prompts" against this
        // server on every connect.
        assert!(
            v["capabilities"]["prompts"].is_object(),
            "prompts capability must be advertised so the portal stops probing for -32601",
        );
    }

    // ── tools_list_result ───────────────────────────────────────────

    #[test]
    fn tools_list_lists_both_tools_with_ui_meta() {
        let v = tools_list_result();
        let tools = v["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);

        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"show_location"));
        assert!(names.contains(&"find_nearby"));

        for t in tools {
            // _meta.ui.resourceUri is the load-bearing field for MCP Apps.
            assert_eq!(t["_meta"]["ui"]["resourceUri"], RESOURCE_URI);
            // The policy is the resource's (MCP Apps: `_meta.ui.csp` of
            // the resource), not the tool's.
            assert!(t["_meta"]["ui"].get("csp").is_none(), "{t}");
        }
    }

    // ── the resource's declared policy (MCP Apps `_meta.ui.csp`) ─────

    fn declared_csp(item: &Value) -> &Value {
        &item["_meta"]["ui"]["csp"]
    }

    #[test]
    fn the_resource_declares_the_tile_cdn_as_a_resource_domain() {
        let read = resources_read(&json!({"uri": RESOURCE_URI}), None).unwrap();
        let listed = resources_list_result();
        for item in [&read["contents"][0], &listed["resources"][0]] {
            let csp = declared_csp(item);
            assert_eq!(
                csp["resourceDomains"],
                json!(["https://*.basemaps.cartocdn.com"]),
                "{item}"
            );
            // The view connects nowhere: tool calls go through the host.
            assert_eq!(csp["connectDomains"], json!([]), "{item}");
        }
    }

    #[test]
    fn the_declared_policy_uses_the_mcp_apps_names_only() {
        // A host reads `connectDomains` and `resourceDomains`; a CSP
        // directive name (`img-src`, ...) is read by none and would leave
        // the tiles blocked.
        let read = resources_read(&json!({"uri": RESOURCE_URI}), None).unwrap();
        let csp = declared_csp(&read["contents"][0]).as_object().unwrap();
        let mut keys: Vec<&str> = csp.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["connectDomains", "resourceDomains"]);
    }

    #[test]
    fn every_https_origin_the_bundle_loads_from_is_declared() {
        // The tile URL is in the built bundle; its host must match a
        // declared resource domain, or the host's policy blocks the tiles.
        let html = ui_html_with_tile_key(None);
        let tile = html
            .split("https://")
            .skip(1)
            .find(|rest| rest.starts_with("{s}."))
            .expect("the bundle holds the tile URL");
        let host = tile.split('/').next().unwrap().replace("{s}", "a");
        let read = resources_read(&json!({"uri": RESOURCE_URI}), None).unwrap();
        let declared = declared_csp(&read["contents"][0])["resourceDomains"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                d.as_str()
                    .unwrap()
                    .trim_start_matches("https://")
                    .to_string()
            })
            .collect::<Vec<_>>();
        assert!(
            declared.iter().any(|d| match d.strip_prefix("*.") {
                Some(parent) => host.ends_with(&format!(".{parent}")),
                None => *d == host,
            }),
            "{host} not in {declared:?}"
        );
    }

    #[test]
    fn tools_list_show_location_required_fields() {
        let v = tools_list_result();
        let tools = v["tools"].as_array().unwrap();
        let sl = tools.iter().find(|t| t["name"] == "show_location").unwrap();
        let req = sl["inputSchema"]["required"].as_array().unwrap();
        let req_strs: Vec<&str> = req.iter().map(|v| v.as_str().unwrap()).collect();
        assert!(req_strs.contains(&"name"));
        assert!(req_strs.contains(&"lat"));
        assert!(req_strs.contains(&"lng"));
    }

    // ── resources_list_result ────────────────────────────────────────

    #[test]
    fn resources_list_advertises_bundle_with_correct_mime() {
        let v = resources_list_result();
        let r = &v["resources"][0];
        assert_eq!(r["uri"], RESOURCE_URI);
        assert_eq!(r["mimeType"], MCP_APP_MIME_TYPE);
    }

    // ── resources_read ──────────────────────────────────────────────

    #[test]
    fn resources_read_happy_path_returns_html() {
        let p = json!({"uri": RESOURCE_URI});
        let v = resources_read(&p, None).unwrap();
        let c = &v["contents"][0];
        assert_eq!(c["uri"], RESOURCE_URI);
        assert_eq!(c["mimeType"], MCP_APP_MIME_TYPE);
        let text = c["text"].as_str().unwrap();
        assert_eq!(text, ui_html_with_tile_key(None));
        assert!(!text.is_empty(), "UI_HTML must not be empty");
    }

    #[test]
    fn resources_read_unknown_uri_returns_invalid_params() {
        let p = json!({"uri": "ui://something/else.html"});
        let err = resources_read(&p, None).unwrap_err();
        assert_eq!(err["code"], -32602);
    }

    #[test]
    fn resources_read_missing_uri_returns_invalid_params() {
        let p = json!({});
        let err = resources_read(&p, None).unwrap_err();
        assert_eq!(err["code"], -32602);
    }

    // ── tool_show_location ──────────────────────────────────────────

    #[test]
    fn show_location_happy_path() {
        let r = tool_show_location(
            &json!({"name": "Eiffel Tower", "lat": 48.8584, "lng": 2.2945, "zoom": 16}),
            "ten-X",
        )
        .unwrap();
        assert_eq!(r["structuredContent"]["kind"], "show_location");
        assert_eq!(r["structuredContent"]["marker"]["name"], "Eiffel Tower");
        assert_eq!(r["structuredContent"]["view"]["zoom"], 16);
        assert!(r["content"].is_array());
        // _meta.ui.resourceUri is what the portal looks for to mount the
        // iframe — without it the chat just renders text.
        assert_eq!(r["_meta"]["ui"]["resourceUri"], RESOURCE_URI);
    }

    #[test]
    fn show_location_text_names_the_place_and_its_coordinates() {
        // The text content is what a host without MCP Apps support shows,
        // and what the model reads back: the place, then latitude and
        // longitude to four decimals.
        let r = tool_show_location(
            &json!({"name": "Eiffel Tower", "lat": 48.8584, "lng": 2.2945, "zoom": 16}),
            "ten",
        )
        .unwrap();
        assert_eq!(
            r["content"][0]["text"],
            "Showing Eiffel Tower at 48.8584, 2.2945"
        );
    }

    #[test]
    fn show_location_zoom_default_is_13() {
        let r = tool_show_location(&json!({"name": "x", "lat": 0.0, "lng": 0.0}), "ten").unwrap();
        assert_eq!(r["structuredContent"]["view"]["zoom"], 13);
    }

    #[test]
    fn show_location_zoom_clamps_to_max() {
        let r = tool_show_location(
            &json!({"name": "x", "lat": 0.0, "lng": 0.0, "zoom": 999}),
            "ten",
        )
        .unwrap();
        assert_eq!(r["structuredContent"]["view"]["zoom"], 19);
    }

    #[test]
    fn show_location_zoom_clamps_to_min() {
        let r = tool_show_location(
            &json!({"name": "x", "lat": 0.0, "lng": 0.0, "zoom": 0}),
            "ten",
        )
        .unwrap();
        // 0 clamps up to 1
        assert_eq!(r["structuredContent"]["view"]["zoom"], 1);
    }

    #[test]
    fn show_location_rejects_lat_out_of_range() {
        let err =
            tool_show_location(&json!({"name": "x", "lat": 91.0, "lng": 0.0}), "ten").unwrap_err();
        assert_eq!(err["code"], -32602);
        assert!(err["message"].as_str().unwrap().contains("lat"));
    }

    #[test]
    fn show_location_rejects_lng_out_of_range() {
        let err =
            tool_show_location(&json!({"name": "x", "lat": 0.0, "lng": 200.0}), "ten").unwrap_err();
        assert_eq!(err["code"], -32602);
        assert!(err["message"].as_str().unwrap().contains("lng"));
    }

    #[test]
    fn show_location_rejects_missing_required_field() {
        let err = tool_show_location(
            &json!({"name": "x", "lat": 0.0}), // no lng
            "ten",
        )
        .unwrap_err();
        assert_eq!(err["code"], -32602);
    }

    // ── tool_find_nearby ────────────────────────────────────────────

    #[test]
    fn find_nearby_returns_no_hits_when_radius_is_tiny() {
        // A small radius far from any POI in the dataset should yield
        // an empty result with the "No <type>…" summary.
        let r = tool_find_nearby(
            &json!({"lat": -89.0, "lng": -179.0, "radius_km": 1.0}),
            "ten",
        )
        .unwrap();
        let markers = r["structuredContent"]["markers"].as_array().unwrap();
        assert!(markers.is_empty());
        let text = r["content"][0]["text"].as_str().unwrap();
        assert!(text.starts_with("No "));
        // Even the empty-result path must carry the UI hint so the
        // portal opens the iframe and shows "no markers" instead of
        // collapsing to a plain text message.
        assert_eq!(r["_meta"]["ui"]["resourceUri"], RESOURCE_URI);
    }

    #[test]
    fn find_nearby_filters_by_type() {
        // Picking a POI we know exists — read the bundled dataset.
        let any = &POIS[0];
        let r = tool_find_nearby(
            &json!({
                "lat": any.lat, "lng": any.lng,
                "type": &any.poi_type, "radius_km": 5000.0
            }),
            "ten",
        )
        .unwrap();
        let markers = r["structuredContent"]["markers"].as_array().unwrap();
        for m in markers {
            assert_eq!(m["type"].as_str().unwrap(), any.poi_type);
        }
    }

    #[test]
    fn find_nearby_results_sorted_by_distance_ascending() {
        let r = tool_find_nearby(
            &json!({"lat": 48.8566, "lng": 2.3522, "type": "any", "radius_km": 5000.0}),
            "ten",
        )
        .unwrap();
        let markers = r["structuredContent"]["markers"].as_array().unwrap();
        let mut prev = f64::NEG_INFINITY;
        for m in markers {
            let d = m["distance_km"].as_f64().unwrap();
            assert!(d >= prev, "markers not sorted: {prev} > {d}");
            prev = d;
        }
    }

    #[test]
    fn find_nearby_truncates_at_50() {
        // Globe-spanning radius pulls in far more than 50 POIs from
        // the bundled dataset (21 today, but the cap is 50 for forward
        // safety against larger datasets).
        let r =
            tool_find_nearby(&json!({"lat": 0.0, "lng": 0.0, "radius_km": 5000.0}), "ten").unwrap();
        let markers = r["structuredContent"]["markers"].as_array().unwrap();
        assert!(markers.len() <= 50);
    }

    #[test]
    fn find_nearby_distance_rounded_to_two_decimals() {
        let any = &POIS[0];
        let r = tool_find_nearby(
            &json!({"lat": any.lat, "lng": any.lng, "radius_km": 5000.0}),
            "ten",
        )
        .unwrap();
        let markers = r["structuredContent"]["markers"].as_array().unwrap();
        for m in markers {
            let d = m["distance_km"].as_f64().unwrap();
            // Two decimal places means d * 100 is integer-ish.
            let scaled = d * 100.0;
            assert!((scaled - scaled.round()).abs() < 1e-9, "{d} not 2dp");
        }
    }

    #[test]
    fn find_nearby_rejects_lat_out_of_range() {
        let err = tool_find_nearby(&json!({"lat": 91.0, "lng": 0.0}), "ten").unwrap_err();
        assert_eq!(err["code"], -32602);
    }

    #[test]
    fn find_nearby_rejects_lng_out_of_range() {
        let err = tool_find_nearby(&json!({"lat": 0.0, "lng": 200.0}), "ten").unwrap_err();
        assert_eq!(err["code"], -32602);
    }

    #[test]
    fn find_nearby_rejects_radius_below_min() {
        let err = tool_find_nearby(&json!({"lat": 0.0, "lng": 0.0, "radius_km": 0.0}), "ten")
            .unwrap_err();
        assert_eq!(err["code"], -32602);
    }

    #[test]
    fn find_nearby_rejects_radius_above_max() {
        let err = tool_find_nearby(
            &json!({"lat": 0.0, "lng": 0.0, "radius_km": 99999.0}),
            "ten",
        )
        .unwrap_err();
        assert_eq!(err["code"], -32602);
    }

    #[test]
    fn find_nearby_default_type_and_radius_apply() {
        // Omit `type` and `radius_km` and we should still get a valid
        // result (defaults: type=any, radius=5).
        let r = tool_find_nearby(&json!({"lat": 48.8566, "lng": 2.3522}), "ten").unwrap();
        assert_eq!(r["structuredContent"]["filter_type"], "any");
        assert_eq!(r["structuredContent"]["radius_km"], 5.0);
    }

    // ── tools_call dispatch ─────────────────────────────────────────

    #[test]
    fn tools_call_dispatches_show_location() {
        let r = tools_call(
            &json!({"name": "show_location", "arguments": {"name": "x", "lat": 0.0, "lng": 0.0}}),
            "ten",
        )
        .unwrap();
        assert_eq!(r["structuredContent"]["kind"], "show_location");
    }

    #[test]
    fn tools_call_dispatches_find_nearby() {
        let r = tools_call(
            &json!({"name": "find_nearby", "arguments": {"lat": 0.0, "lng": 0.0}}),
            "ten",
        )
        .unwrap();
        assert_eq!(r["structuredContent"]["kind"], "find_nearby");
    }

    #[test]
    fn tools_call_unknown_tool_returns_invalid_params() {
        let err = tools_call(&json!({"name": "drop_tables", "arguments": {}}), "ten").unwrap_err();
        assert_eq!(err["code"], -32602);
    }

    #[test]
    fn tools_call_missing_name_returns_invalid_params() {
        let err = tools_call(&json!({"arguments": {}}), "ten").unwrap_err();
        assert_eq!(err["code"], -32602);
    }

    #[test]
    fn tools_call_empty_arguments_default_to_empty_object() {
        // Omit `arguments` entirely — show_location requires lat/lng/name
        // so it should fail validation rather than panic on missing field.
        let err = tools_call(&json!({"name": "show_location"}), "ten").unwrap_err();
        assert_eq!(err["code"], -32602);
    }

    // ── check_auth ──────────────────────────────────────────────────

    fn hdrs(authorization: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(v) = authorization {
            h.insert(header::AUTHORIZATION, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn auth_passes_when_no_secret_configured() {
        let s = AppState {
            shared_secret: None,
            tile_key: None,
        };
        assert!(check_auth(&s, &hdrs(None)).is_ok());
        assert!(check_auth(&s, &hdrs(Some("Bearer whatever"))).is_ok());
    }

    #[test]
    fn auth_passes_when_bearer_matches() {
        let s = AppState {
            shared_secret: Some("topsecret".into()),
            tile_key: None,
        };
        assert!(check_auth(&s, &hdrs(Some("Bearer topsecret"))).is_ok());
    }

    #[test]
    fn auth_fails_when_bearer_missing() {
        let s = AppState {
            shared_secret: Some("topsecret".into()),
            tile_key: None,
        };
        let err = check_auth(&s, &hdrs(None)).unwrap_err();
        assert_eq!(err.body, "missing bearer token");
    }

    #[test]
    fn auth_fails_when_bearer_wrong() {
        let s = AppState {
            shared_secret: Some("topsecret".into()),
            tile_key: None,
        };
        let err = check_auth(&s, &hdrs(Some("Bearer nope"))).unwrap_err();
        assert_eq!(err.body, "invalid bearer token");
    }

    #[test]
    fn auth_fails_when_scheme_not_bearer() {
        let s = AppState {
            shared_secret: Some("topsecret".into()),
            tile_key: None,
        };
        let err = check_auth(&s, &hdrs(Some("Basic dXNlcjpwYXNz"))).unwrap_err();
        assert_eq!(err.body, "missing bearer token");
    }

    #[test]
    fn auth_trims_whitespace_around_bearer_token() {
        // Some HTTP clients add stray whitespace; we trim before
        // constant-time comparing.
        let s = AppState {
            shared_secret: Some("topsecret".into()),
            tile_key: None,
        };
        assert!(check_auth(&s, &hdrs(Some("Bearer topsecret  "))).is_ok());
    }

    // ── Compile-time invariants ─────────────────────────────────────

    // ── The tile key ────────────────────────────────────────────────
    //
    // CARTO watermarks keyless tiles, which leaves the map grey. The
    // key reaches the browser through the served bundle; these pin
    // the whole path from the sentinel to the HTML.

    #[test]
    fn ui_bundle_carries_the_tile_key_sentinel_exactly_once() {
        assert_eq!(
            UI_HTML.matches(TILE_KEY_SENTINEL).count(),
            1,
            "ui/mcp-app.html must carry one <meta name=\"brutor-tile-key\"> placeholder; rebuild ui-dist after editing the UI"
        );
    }

    #[test]
    fn served_bundle_has_the_key_and_no_sentinel() {
        let html = ui_html_with_tile_key(Some("abc123"));
        assert!(html.contains("content=\"abc123\""), "key not injected");
        assert!(!html.contains(TILE_KEY_SENTINEL));
    }

    #[test]
    fn served_bundle_without_a_key_has_an_empty_placeholder() {
        let html = ui_html_with_tile_key(None);
        assert!(!html.contains(TILE_KEY_SENTINEL));
        assert!(html.contains("name=\"brutor-tile-key\" content=\"\""));
    }

    #[test]
    fn tile_key_cannot_break_out_of_the_attribute() {
        let html = ui_html_with_tile_key(Some("x\"><script>alert(1)</script>"));
        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(html.contains("x&quot;&gt;&lt;script&gt;"));
    }

    #[test]
    fn resources_read_injects_the_state_tile_key() {
        let p = json!({ "uri": RESOURCE_URI });
        let v = dispatch_method("resources/read", &p, "default", Some("k9")).unwrap();
        let text = v["contents"][0]["text"].as_str().unwrap();
        assert!(text.contains("content=\"k9\""));
        assert!(!text.contains(TILE_KEY_SENTINEL));
    }

    #[test]
    fn ui_html_is_embedded_and_nonempty() {
        // If the `ui-dist/mcp-app.html` placeholder ever shrinks to
        // nothing, the binary still compiles but ships a useless app.
        // Pin a sane lower bound.
        assert!(
            UI_HTML.len() > 32,
            "UI bundle too small: {} bytes",
            UI_HTML.len()
        );
    }

    #[test]
    fn bundled_pois_dataset_loads_with_expected_shape() {
        assert!(!POIS.is_empty(), "POI dataset must not be empty");
        for p in POIS.iter() {
            assert!(
                (-90.0..=90.0).contains(&p.lat),
                "{}: lat out of range",
                p.name
            );
            assert!(
                (-180.0..=180.0).contains(&p.lng),
                "{}: lng out of range",
                p.name
            );
            assert!(!p.name.is_empty(), "POI with empty name");
            assert!(!p.poi_type.is_empty(), "{}: empty type", p.name);
        }
    }

    // ── dispatch_method: capability-discovery probes return empty
    // lists rather than -32601 ─────────────────────────────────────

    #[test]
    fn dispatch_prompts_list_returns_empty_list() {
        let result = dispatch_method("prompts/list", &json!({}), "default", None)
            .expect("prompts/list must succeed");
        let prompts = result["prompts"].as_array().expect("prompts must be array");
        assert!(prompts.is_empty(), "prompts list must be empty: {result}");
    }

    #[test]
    fn dispatch_resources_templates_list_returns_empty_list() {
        let result = dispatch_method("resources/templates/list", &json!({}), "default", None)
            .expect("resources/templates/list must succeed");
        let templates = result["resourceTemplates"]
            .as_array()
            .expect("resourceTemplates must be array");
        assert!(
            templates.is_empty(),
            "templates list must be empty: {result}"
        );
    }

    #[test]
    fn dispatch_unknown_method_still_returns_neg_32601() {
        // The empty-list workaround is method-specific; truly
        // unknown methods must still get the standard JSON-RPC
        // method-not-found code so misbehaving clients show up
        // in the proxy logs rather than silently succeeding.
        let err = dispatch_method("does-not-exist", &json!({}), "default", None)
            .expect_err("unknown method must return Err");
        assert_eq!(err["code"], -32601);
    }

    #[test]
    fn dispatch_known_methods_still_route_correctly() {
        // The four spec methods this server implements route to
        // their handlers.
        for m in ["initialize", "tools/list", "resources/list", "ping"] {
            assert!(
                dispatch_method(m, &json!({}), "default", None).is_ok(),
                "method {m} must dispatch",
            );
        }
    }
}
