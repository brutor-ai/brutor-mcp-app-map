# syntax=docker/dockerfile:1.7

# ──────────────────────────────────────────────────────────────────────
# Stage 1 — build the UI bundle with Vite.
#
# Output is `ui-dist/mcp-app.html` (single self-contained HTML file).
# This stage is build-only; Node never appears in the runtime image.
# ──────────────────────────────────────────────────────────────────────
FROM node:20-alpine AS ui-build
WORKDIR /app
COPY ui/package.json ui/package-lock.json* ui/
RUN cd ui && (npm ci --no-audit --no-fund || npm install --no-audit --no-fund)
COPY ui ./ui
RUN cd ui && npm run build
# Result: /app/ui-dist/mcp-app.html

# ──────────────────────────────────────────────────────────────────────
# Stage 2 — build the Rust binary with the bundled HTML embedded.
#
# `include_str!("../ui-dist/mcp-app.html")` resolves to the artifact
# Stage 1 produced. We pull the UI bundle into the workspace before
# `cargo build --release` so the embed succeeds.
#
# Pinning the Rust base to >= 1.85 because some transitive deps now
# ship with `edition = "2024"` (cargo's stable edition2024 landed in
# 1.85). Older toolchains fail at `cargo fetch` parsing those
# manifests. `rust:1` would also work — pinning a specific minor
# keeps the image deterministic across rebuilds.
# ──────────────────────────────────────────────────────────────────────
FROM rust:1.85-alpine AS server-build
RUN apk add --no-cache musl-dev pkgconf
WORKDIR /app
# Copy BOTH Cargo.toml AND Cargo.lock so `cargo fetch --locked`
# resolves to the same set of crate versions every developer has
# committed. Without the lockfile copy, --locked errors out and the
# `|| cargo fetch` fallback regenerates against bleeding-edge crates,
# which has bitten us when transitive deps started requiring
# rust-version > our base image (most recently
# wit-bindgen-rust-macro pulling in edition2024).
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY data ./data
# Stub out the bundle dir before fetch, then overwrite with the real
# bundle from Stage 1. This way `cargo fetch` and dependency builds
# can be cached on Cargo.toml + Cargo.lock + src/ alone.
RUN mkdir -p ui-dist && echo "<!-- placeholder -->" > ui-dist/mcp-app.html
# Locked is mandatory in CI: a fresh resolution would produce a
# non-reproducible image. If it fails, the lockfile is genuinely
# stale — fix it locally with `cargo update -p <crate>` and commit,
# rather than papering over with `|| cargo fetch`.
RUN cargo fetch --locked
COPY --from=ui-build /app/ui-dist/mcp-app.html ./ui-dist/mcp-app.html
RUN cargo build --release --bin brutor-mcp-app-map --locked
RUN strip target/release/brutor-mcp-app-map

# ──────────────────────────────────────────────────────────────────────
# Stage 3 — runtime. Distroless / static; no shell, no package
# manager. Final image ≈ 15–20 MB on ARM64.
# ──────────────────────────────────────────────────────────────────────
FROM gcr.io/distroless/static-debian12:nonroot
WORKDIR /app
COPY --from=server-build /app/target/release/brutor-mcp-app-map /app/brutor-mcp-app-map

# Defaults; the trial download bundle / dev compose / SaaS ECS task
# all override via env. MCP_MAP_SHARED_SECRET is unset by default —
# safe for local docker-compose, REQUIRED for SaaS ECS.
ENV MCP_MAP_BIND="0.0.0.0:3001" \
    MCP_MAP_MAX_CONCURRENCY="100" \
    MCP_MAP_REQUEST_TIMEOUT_SECS="30" \
    MCP_MAP_LOG_FORMAT="json" \
    RUST_LOG="info,brutor_mcp_app_map=info"

EXPOSE 3001
USER nonroot:nonroot
ENTRYPOINT ["/app/brutor-mcp-app-map"]
