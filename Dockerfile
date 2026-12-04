# syntax=docker/dockerfile:1.7
# Copyright 2026 Brutor AI Ltd.
# SPDX-License-Identifier: Apache-2.0

# ──────────────────────────────────────────────────────────────────────
# Stage 1 — build the UI bundle with Vite.
#
# Output is `ui-dist/mcp-app.html` (single self-contained HTML file) and
# `ui-dist/third-party-licenses.txt` (the packages the bundle ships, with
# their licence texts). This stage is build-only; Node never appears in
# the runtime image. Node 22, as CI builds it; `npm ci` installs exactly
# what ui/package-lock.json locks, and fails when the lock is stale.
# ──────────────────────────────────────────────────────────────────────
FROM node:22-alpine AS ui-build
WORKDIR /app
COPY ui/package.json ui/package-lock.json ui/
RUN cd ui && npm ci --no-audit --no-fund
COPY ui ./ui
RUN cd ui && npm run build
# Result: /app/ui-dist/mcp-app.html, /app/ui-dist/third-party-licenses.txt

# ──────────────────────────────────────────────────────────────────────
# Stage 2 — build the Rust binary with the bundled HTML embedded.
#
# `include_str!("../ui-dist/mcp-app.html")` resolves to the artifact
# Stage 1 produced. We pull the UI bundle into the workspace before
# `cargo build --release` so the embed succeeds.
#
# Pinning the Rust base to >= 1.85 because some transitive deps
# ship with `edition = "2024"` (stable in cargo from 1.85). Older
# toolchains fail at `cargo fetch` parsing those manifests. `rust:1` would also work — pinning a specific minor
# keeps the image deterministic across rebuilds.
# ──────────────────────────────────────────────────────────────────────
FROM rust:1.85-alpine AS server-build
RUN apk add --no-cache musl-dev pkgconf
WORKDIR /app
# Copy BOTH Cargo.toml AND Cargo.lock so `cargo fetch --locked`
# resolves to the same set of crate versions every developer has
# committed. Without the lockfile copy, --locked errors out and the
# `|| cargo fetch` fallback regenerates against bleeding-edge crates,
# whose transitive deps may require a rust-version newer than the base
# image (for example wit-bindgen-rust-macro pulling in edition2024).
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
# Stage 3 — the third-party licences the image ships.
#
# Generated here, offline, from Cargo.lock (cargo-about 0.9.3, pinned)
# and the UI bundle's package list from Stage 1, by the same script CI
# runs (scripts/third-party-licenses.sh). The build fails when a crate's
# licence is outside about.toml's accepted list or cannot be read, and
# when the committed THIRD_PARTY_LICENSES is not current. cargo-about
# needs Rust 1.88 or newer, so this stage has its own toolchain image
# (the one the Brutor Agent Control images build with); nothing from it
# but the generated file reaches the runtime image.
# ──────────────────────────────────────────────────────────────────────
FROM rust:1.100.0-slim-bookworm@sha256:7c7d4eb4d05b7781187a327809466cfddf29753f6defdc3d19a0e291951b7a37 AS licences
RUN cargo install --locked --features cli cargo-about@0.9.3
WORKDIR /app
COPY Cargo.toml Cargo.lock about.toml about.hbs THIRD_PARTY_LICENSES ./
COPY src ./src
COPY scripts/third-party-licenses.sh scripts/
COPY --from=ui-build /app/ui-dist/third-party-licenses.txt ./ui-dist/third-party-licenses.txt
RUN scripts/third-party-licenses.sh --check --out /app/THIRD_PARTY_LICENSES.generated

# ──────────────────────────────────────────────────────────────────────
# Stage 4 — runtime. Distroless / static; no shell, no package
# manager. Final image ≈ 15–20 MB on ARM64.
# ──────────────────────────────────────────────────────────────────────
FROM gcr.io/distroless/static-debian12:nonroot

# Metadata (https://github.com/opencontainers/image-spec/blob/main/annotations.md).
# The version label (`org.opencontainers.image.version`) is given by the
# build that knows it.
LABEL org.opencontainers.image.title="Brutor MCP App Map"
LABEL org.opencontainers.image.description="A stateless MCP server whose tools render an interactive map, as an MCP App"
LABEL org.opencontainers.image.licenses="Apache-2.0"
LABEL org.opencontainers.image.source="https://github.com/brutor-ai/brutor-mcp-app-map"
LABEL org.opencontainers.image.vendor="Brutor AI Ltd"
# Where the third-party licences file is (and /app/THIRD_PARTY_LICENSES).
LABEL ai.brutor.third-party-licenses="/usr/share/licenses/brutor/THIRD_PARTY_LICENSES"

WORKDIR /app
COPY --from=server-build /app/target/release/brutor-mcp-app-map /app/brutor-mcp-app-map
# The licence, the notice and the third-party licences travel with the binary.
COPY LICENSE NOTICE /usr/share/licenses/brutor/
COPY --from=licences /app/THIRD_PARTY_LICENSES.generated /usr/share/licenses/brutor/THIRD_PARTY_LICENSES
COPY --from=licences /app/THIRD_PARTY_LICENSES.generated /app/THIRD_PARTY_LICENSES

# Defaults; override them through the container's environment.
# MCP_MAP_SHARED_SECRET is unset by default: set it whenever anything
# other than the gateway in front of the server can reach it.
ENV MCP_MAP_BIND="0.0.0.0:3001" \
    MCP_MAP_MAX_CONCURRENCY="100" \
    MCP_MAP_REQUEST_TIMEOUT_SECS="30" \
    MCP_MAP_LOG_FORMAT="json" \
    RUST_LOG="info,brutor_mcp_app_map=info"

EXPOSE 3001
USER nonroot:nonroot
ENTRYPOINT ["/app/brutor-mcp-app-map"]
