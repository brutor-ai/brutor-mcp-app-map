// Copyright 2026 Brutor AI Ltd.
// SPDX-License-Identifier: Apache-2.0

//! HTTP integration tests for brutor-mcp-app-map.
//!
//! Drives the real `Router` returned by `build_app` via
//! `tower::ServiceExt::oneshot` — the same middleware stack the binary
//! serves at runtime, just without binding a TCP socket. This catches
//! routing, auth header handling, JSON-RPC framing, and Content-Type
//! negotiation in one place.

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use brutor_mcp_app_map::{
    build_app, AppConfig, AppState, MCP_APP_MIME_TYPE, PROTOCOL_VERSION, RESOURCE_URI,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

// ─────────────────────────────────────────────────────────────────────
// Test helpers
// ─────────────────────────────────────────────────────────────────────

fn open_app() -> axum::Router {
    build_app(
        AppState {
            shared_secret: None,
            tile_key: None,
        },
        AppConfig::default(),
    )
}

fn auth_app(secret: &str) -> axum::Router {
    build_app(
        AppState {
            shared_secret: Some(secret.into()),
            tile_key: None,
        },
        AppConfig::default(),
    )
}

/// POST /mcp with a JSON-RPC body. Optionally stamps Authorization
/// and X-Tenant-ID headers so individual tests stay terse.
fn rpc_request(
    method: &str,
    params: Value,
    bearer: Option<&str>,
    tenant: Option<&str>,
) -> Request<Body> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": "1",
        "method": method,
        "params": params,
    });
    let mut builder = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(b) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {b}"));
    }
    if let Some(t) = tenant {
        builder = builder.header("X-Tenant-ID", t);
    }
    builder
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap()
}

async fn body_to_json(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).expect("response body must be valid JSON")
}

// ─────────────────────────────────────────────────────────────────────
// /health
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn health_returns_200_with_status_ok() {
    let app = open_app();
    let req = Request::builder()
        .uri("/health")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let v = body_to_json(resp).await;
    assert_eq!(v["status"], "ok");
    assert!(v["poi_count"].as_u64().unwrap() > 0);
    assert!(v["ui_html_bytes"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn health_does_not_require_auth() {
    // Even when shared_secret is set, /health must remain reachable
    // for ECS / docker healthchecks (which don't carry a bearer).
    let app = auth_app("topsecret");
    let req = Request::builder()
        .uri("/health")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

// ─────────────────────────────────────────────────────────────────────
// /mcp — initialize / tools/list / resources/list / ping
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn initialize_returns_protocol_version_and_capabilities() {
    let app = open_app();
    let resp = app
        .oneshot(rpc_request("initialize", json!({}), None, Some("ten-A")))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let v = body_to_json(resp).await;
    assert_eq!(v["jsonrpc"], "2.0");
    assert_eq!(v["id"], "1");
    assert_eq!(v["result"]["protocolVersion"], PROTOCOL_VERSION);
    assert_eq!(v["result"]["serverInfo"]["name"], "brutor-mcp-app-map");
    assert!(v["result"]["capabilities"]["tools"].is_object());
    assert!(v["result"]["capabilities"]["resources"].is_object());
}

#[tokio::test]
async fn tools_list_returns_both_tools_with_ui_meta() {
    let app = open_app();
    let resp = app
        .oneshot(rpc_request("tools/list", json!({}), None, None))
        .await
        .unwrap();
    let v = body_to_json(resp).await;

    let tools = v["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    for t in tools {
        // Load-bearing for MCP Apps detection on the host side.
        assert_eq!(t["_meta"]["ui"]["resourceUri"], RESOURCE_URI);
    }
}

#[tokio::test]
async fn resources_list_advertises_the_bundle() {
    let app = open_app();
    let resp = app
        .oneshot(rpc_request("resources/list", json!({}), None, None))
        .await
        .unwrap();
    let v = body_to_json(resp).await;
    let r = &v["result"]["resources"][0];
    assert_eq!(r["uri"], RESOURCE_URI);
    assert_eq!(r["mimeType"], MCP_APP_MIME_TYPE);
}

#[tokio::test]
async fn ping_returns_empty_result() {
    let app = open_app();
    let resp = app
        .oneshot(rpc_request("ping", json!({}), None, None))
        .await
        .unwrap();
    let v = body_to_json(resp).await;
    // MCP `ping` returns `{}` per the spec.
    assert_eq!(v["result"], json!({}));
    assert!(v["error"].is_null());
}

#[tokio::test]
async fn unknown_method_returns_method_not_found() {
    let app = open_app();
    let resp = app
        .oneshot(rpc_request("does/not/exist", json!({}), None, None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK); // JSON-RPC errors ride 200
    let v = body_to_json(resp).await;
    assert_eq!(v["error"]["code"], -32601);
}

// ─────────────────────────────────────────────────────────────────────
// /mcp — resources/read
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn resources_read_serves_bundled_html() {
    let app = open_app();
    let resp = app
        .oneshot(rpc_request(
            "resources/read",
            json!({"uri": RESOURCE_URI}),
            None,
            None,
        ))
        .await
        .unwrap();
    let v = body_to_json(resp).await;

    let c = &v["result"]["contents"][0];
    assert_eq!(c["uri"], RESOURCE_URI);
    assert_eq!(c["mimeType"], MCP_APP_MIME_TYPE);
    let html = c["text"].as_str().unwrap();
    assert!(!html.is_empty());
}

#[tokio::test]
async fn resources_read_unknown_uri_returns_invalid_params() {
    let app = open_app();
    let resp = app
        .oneshot(rpc_request(
            "resources/read",
            json!({"uri": "ui://nope/oops.html"}),
            None,
            None,
        ))
        .await
        .unwrap();
    let v = body_to_json(resp).await;
    assert_eq!(v["error"]["code"], -32602);
}

// ─────────────────────────────────────────────────────────────────────
// /mcp — tools/call dispatch
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn tools_call_show_location_happy_path() {
    let app = open_app();
    let resp = app
        .oneshot(rpc_request(
            "tools/call",
            json!({
                "name": "show_location",
                "arguments": {
                    "name": "Eiffel Tower", "lat": 48.8584, "lng": 2.2945, "zoom": 17
                }
            }),
            None,
            Some("ten-B"),
        ))
        .await
        .unwrap();
    let v = body_to_json(resp).await;
    assert_eq!(v["result"]["structuredContent"]["kind"], "show_location");
    assert_eq!(
        v["result"]["structuredContent"]["marker"]["name"],
        "Eiffel Tower"
    );
}

#[tokio::test]
async fn tools_call_find_nearby_returns_markers() {
    let app = open_app();
    let resp = app
        .oneshot(rpc_request(
            "tools/call",
            json!({
                "name": "find_nearby",
                "arguments": {"lat": 48.8566, "lng": 2.3522, "radius_km": 10.0}
            }),
            None,
            Some("ten-C"),
        ))
        .await
        .unwrap();
    let v = body_to_json(resp).await;
    assert_eq!(v["result"]["structuredContent"]["kind"], "find_nearby");
    assert!(v["result"]["structuredContent"]["markers"].is_array());
}

#[tokio::test]
async fn tools_call_unknown_tool_returns_invalid_params() {
    let app = open_app();
    let resp = app
        .oneshot(rpc_request(
            "tools/call",
            json!({"name": "drop_tables", "arguments": {}}),
            None,
            None,
        ))
        .await
        .unwrap();
    let v = body_to_json(resp).await;
    assert_eq!(v["error"]["code"], -32602);
}

#[tokio::test]
async fn tools_call_invalid_args_returns_invalid_params() {
    let app = open_app();
    let resp = app
        .oneshot(rpc_request(
            "tools/call",
            json!({
                "name": "show_location",
                "arguments": {"name": "x", "lat": 999.0, "lng": 0.0}
            }),
            None,
            None,
        ))
        .await
        .unwrap();
    let v = body_to_json(resp).await;
    assert_eq!(v["error"]["code"], -32602);
}

// ─────────────────────────────────────────────────────────────────────
// Auth — only enabled when shared_secret is configured
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn auth_open_app_passes_without_bearer() {
    let app = open_app();
    let resp = app
        .oneshot(rpc_request("ping", json!({}), None, None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn auth_locked_app_rejects_missing_bearer() {
    let app = auth_app("topsecret");
    let resp = app
        .oneshot(rpc_request("ping", json!({}), None, None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // RFC 6750 challenge header so non-portal clients get a clean signal.
    let www = resp.headers().get(header::WWW_AUTHENTICATE).unwrap();
    assert!(
        www.to_str().unwrap().starts_with("Bearer realm="),
        "bad WWW-Authenticate: {www:?}"
    );

    let v = body_to_json(resp).await;
    assert_eq!(v["error"]["message"], "missing bearer token");
}

#[tokio::test]
async fn auth_locked_app_rejects_wrong_bearer() {
    let app = auth_app("topsecret");
    let resp = app
        .oneshot(rpc_request("ping", json!({}), Some("nope"), None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let v = body_to_json(resp).await;
    assert_eq!(v["error"]["message"], "invalid bearer token");
}

#[tokio::test]
async fn auth_locked_app_accepts_correct_bearer() {
    let app = auth_app("topsecret");
    let resp = app
        .oneshot(rpc_request("ping", json!({}), Some("topsecret"), None))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_to_json(resp).await;
    assert!(v["error"].is_null());
}

// ─────────────────────────────────────────────────────────────────────
// JSON-RPC framing edge cases
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn malformed_json_body_returns_4xx() {
    let app = open_app();
    let req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{this is not json"))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert!(
        resp.status().is_client_error(),
        "expected 4xx, got {}",
        resp.status()
    );
}

#[tokio::test]
async fn missing_method_field_returns_4xx() {
    // axum's Json extractor rejects bodies that don't deserialize into
    // RpcRequest — `method` is required.
    let app = open_app();
    let req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"jsonrpc":"2.0","id":"1"}"#))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert!(
        resp.status().is_client_error(),
        "expected 4xx, got {}",
        resp.status()
    );
}

#[tokio::test]
async fn id_is_echoed_back_on_response() {
    // JSON-RPC 2.0, "Response object": the response `id` MUST equal the request id.
    let app = open_app();
    let body = json!({"jsonrpc": "2.0", "id": 42, "method": "ping", "params": {}});
    let req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let v = body_to_json(resp).await;
    assert_eq!(v["id"], 42);
}

// ─────────────────────────────────────────────────────────────────────
// CORS — permissive layer applied to /mcp
// ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn cors_preflight_options_for_mcp_succeeds() {
    let app = open_app();
    let req = Request::builder()
        .method("OPTIONS")
        .uri("/mcp")
        .header("origin", "https://portal.example.com")
        .header("access-control-request-method", "POST")
        .header(
            "access-control-request-headers",
            "content-type, authorization",
        )
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    // Permissive CORS layer should respond 2xx and include the
    // Access-Control-Allow-Origin header reflecting the origin.
    assert!(resp.status().is_success(), "got {}", resp.status());
    assert!(resp.headers().contains_key("access-control-allow-origin"));
}
