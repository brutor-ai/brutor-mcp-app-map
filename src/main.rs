// Copyright 2026 Brutor AI Ltd.
// SPDX-License-Identifier: Apache-2.0

//! brutor-mcp-app-map binary entrypoint.
//!
//! All routes, handlers, helpers, and tests live in
//! [`brutor_mcp_app_map`] (the sibling library). This file just parses
//! environment configuration, builds the Router, and serves it over
//! TCP — kept thin so integration tests can construct the same Router
//! via `build_app` without spinning a real socket.

use std::net::SocketAddr;
use std::time::Duration;

use brutor_mcp_app_map::{build_app, AppConfig, AppState};
use tracing::{info, warn};
use tracing_subscriber::{prelude::*, EnvFilter};

#[tokio::main]
async fn main() {
    // `--health-probe` is the distroless-friendly liveness check the
    // ECS task definition + docker-compose healthcheck both call. It
    // doesn't spin up tracing or load any state — just dials the
    // listen port and exits 0 on success, 1 on failure. Runs in
    // ~5ms so ECS' 10s healthCheck timeout has plenty of headroom.
    let argv: Vec<String> = std::env::args().collect();
    if argv.iter().any(|a| a == "--health-probe") {
        let bind = std::env::var("MCP_MAP_BIND").unwrap_or_else(|_| "0.0.0.0:3001".to_string());
        // Probe over loopback even when MCP_MAP_BIND is `0.0.0.0:N` —
        // a probe must always land on the same container. Extract the
        // port and dial 127.0.0.1:<port>.
        let port = bind
            .rsplit(':')
            .next()
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(3001);
        std::process::exit(probe_localhost(port));
    }

    init_tracing();

    let bind: SocketAddr = std::env::var("MCP_MAP_BIND")
        .unwrap_or_else(|_| "0.0.0.0:3001".to_string())
        .parse()
        .expect("MCP_MAP_BIND must be a valid host:port");

    let max_concurrency: usize = std::env::var("MCP_MAP_MAX_CONCURRENCY")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(100);

    let request_timeout = std::env::var("MCP_MAP_REQUEST_TIMEOUT_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(30);

    let shared_secret = std::env::var("MCP_MAP_SHARED_SECRET")
        .ok()
        .filter(|s| !s.is_empty());

    if shared_secret.is_none() {
        warn!(
            "MCP_MAP_SHARED_SECRET not set; running without auth. Fine for \
             docker-compose local dev; required for production."
        );
    }

    let tile_key = std::env::var("MCP_MAP_CARTO_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if tile_key.is_none() {
        warn!(
            "MCP_MAP_CARTO_API_KEY not set; CARTO serves keyless basemap tiles as an \
             \"API KEY REQUIRED\" watermark, so the map will render without map data. \
             Register a free key at https://carto.com/basemaps/apikey and set it."
        );
    }

    let state = AppState {
        shared_secret,
        tile_key,
    };
    let cfg = AppConfig {
        max_concurrency,
        request_timeout: Duration::from_secs(request_timeout),
    };

    let app = build_app(state, cfg);

    info!(
        bind = %bind,
        max_concurrency,
        request_timeout_secs = request_timeout,
        "brutor-mcp-app-map starting",
    );

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .expect("listen failed");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .expect("server crashed");

    info!("brutor-mcp-app-map exiting");
}

/// Synchronous TCP-connect probe to localhost:<port>. Returns the
/// process exit code: 0 on success, 1 on any failure. Times out
/// fast — 2 seconds — so a hung listener doesn't stretch ECS'
/// healthCheck window.
fn probe_localhost(port: u16) -> i32 {
    use std::io::Write;
    use std::net::TcpStream;

    let addr = format!("127.0.0.1:{port}");
    match TcpStream::connect_timeout(
        &addr.parse().expect("loopback address must parse"),
        std::time::Duration::from_secs(2),
    ) {
        Ok(_) => 0,
        Err(e) => {
            // Use stderr directly — tracing isn't initialised in the
            // probe path. ECS captures the line in CloudWatch via the
            // task's stderr stream.
            let _ = writeln!(std::io::stderr(), "health probe failed: {e}");
            1
        }
    }
}

fn init_tracing() {
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,brutor_mcp_app_map=info,tower_http=info"));
    let json_logs = std::env::var("MCP_MAP_LOG_FORMAT")
        .map(|v| v == "json")
        .unwrap_or(true);
    let registry = tracing_subscriber::registry().with(env_filter);
    if json_logs {
        registry
            .with(tracing_subscriber::fmt::layer().json())
            .init();
    } else {
        registry.with(tracing_subscriber::fmt::layer()).init();
    }
}

async fn shutdown_signal() {
    use tokio::signal;
    let ctrl_c = async {
        let _ = signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("shutdown signal received");
}
