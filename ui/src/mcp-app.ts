/*
 * Copyright 2026 Brutor AI Ltd.
 * SPDX-License-Identifier: Apache-2.0
 */

/**
 * Brutor Map MCP App — UI bootstrap.
 *
 * Wires Leaflet to the DOM and connects the host bridge from
 * `protocol.ts`. Two interaction surfaces:
 *
 *   1. Inbound from host: when the host pushes a tool result via
 *      `ui/toolResult`, the bridge dispatches by `kind`. Same call
 *      works for show_location and find_nearby — they share the
 *      structuredContent shape.
 *
 *   2. Outbound to host: when the user clicks a marker, the popup
 *      offers a "Find nearby" button that calls back through the
 *      host via `ui/tools/call`, asking the server for POIs near
 *      the clicked marker.
 *
 * Pure protocol logic (RPC correlation, escapeHtml, popup HTML) lives
 * in `protocol.ts` so it's exhaustively unit-tested without dragging
 * Leaflet into the test runtime. This file is deliberately thin and
 * not unit-tested — the integration surface is exercised by the
 * Playwright-style smoke during the trial bundle build.
 *
 * Keep dependencies thin: Leaflet only, postMessage hand-rolled.
 * `vite-plugin-singlefile` inlines everything into the HTML so the
 * runtime never fetches anything except OSM tiles.
 */

import L from "leaflet";
import "leaflet/dist/leaflet.css";

// Leaflet's default marker icons reference URLs. Vite + the
// singlefile plugin inline them as data URLs so the iframe doesn't
// need network access for icons.
import markerIconUrl from "leaflet/dist/images/marker-icon.png";
import markerIcon2xUrl from "leaflet/dist/images/marker-icon-2x.png";
import markerShadowUrl from "leaflet/dist/images/marker-shadow.png";
L.Icon.Default.mergeOptions({
    iconUrl: markerIconUrl,
    iconRetinaUrl: markerIcon2xUrl,
    shadowUrl: markerShadowUrl,
});

import {
    buildPopupHtml,
    createHostBridge,
    dispatchToolResult,
    nextRpcId,
    readTileKey,
    tileUrl,
    type FindNearbyPayload,
    type HostMessage,
    type ShowLocationPayload,
    type ToolResult,
} from "./protocol";

// ─────────────────────────────────────────────────────────────────────
// Map setup
// ─────────────────────────────────────────────────────────────────────

const mapEl = document.getElementById("map") as HTMLDivElement;
const statusEl = document.getElementById("status") as HTMLDivElement;

const map = L.map(mapEl, {
    zoomControl: true,
    attributionControl: true,
}).setView([20, 0], 2);

// Tile source: CARTO Voyager (OSM-derived, no Referer required; needs an
// API key, injected by the server — see protocol.ts).
//
// Why not the canonical OSM tiles? OpenStreetMap's volunteer tile
// servers enforce a Referer-presence rule per
// https://operations.osmfoundation.org/policies/tiles/. MCP App
// bundles render inside a sandboxed iframe (`srcdoc` +
// `sandbox="allow-scripts"` without `allow-same-origin`) which has an
// opaque origin, so tile requests carry no usable Referer and OSM
// returns 403 "Access blocked". CARTO's basemap CDN does not enforce
// that rule and is intended for embedded use, with attribution to
// both CARTO and OSM (per their attribution guidelines). Drop-in
// compatible with Leaflet's tile layer.
// CARTO's Voyager basemap lives under the `rastertiles/` prefix —
// `https://{s}.basemaps.cartocdn.com/voyager/...` (without it) returns
// 404. The `light_all` and `dark_all` styles do NOT need the prefix,
// which is why people sometimes confuse the two URL shapes.
const tileKey = readTileKey(document);
if (!tileKey) {
    console.warn("[brutor-map] no tile key: CARTO serves keyless tiles as a watermark; set MCP_MAP_CARTO_API_KEY on the map server");
}
L.tileLayer(tileUrl(tileKey), {
    maxZoom: 19,
    subdomains: "abcd",
    attribution:
        '© <a href="https://www.openstreetmap.org/copyright">OpenStreetMap</a> contributors © <a href="https://carto.com/attributions">CARTO</a>',
}).addTo(map);

// Force a re-measure once the iframe has settled.
//
// MCP App bundles render inside a sandboxed iframe whose height is
// set by the host *after* the document has parsed and our scripts
// have run. Leaflet measures the map container exactly once at
// `L.map(...)` time — if that fires while the iframe is still 0×0
// (or the host's `initialHeight` hasn't been applied), Leaflet
// computes a zero-tile viewport and never requests any tiles, so
// the bundle sits forever showing "Loading…". `invalidateSize()`
// triggers a fresh measurement + tile load. We call it on the next
// tick (sync postMessage delivery is already complete by then) and
// again on `window.resize` so the host's ui/resize round-trip also
// kicks tiles to load.
const kickResize = () => map.invalidateSize();
setTimeout(kickResize, 0);
window.addEventListener("resize", kickResize);

let markerLayer: L.LayerGroup | null = null;

function setStatus(text: string, hideAfterMs = 0): void {
    statusEl.textContent = text;
    statusEl.style.display = "block";
    if (hideAfterMs > 0) {
        setTimeout(() => {
            statusEl.style.display = "none";
        }, hideAfterMs);
    }
}

// ─────────────────────────────────────────────────────────────────────
// Host bridge
// ─────────────────────────────────────────────────────────────────────

const bridge = createHostBridge({
    send: (msg) => {
        // The host listens on its window; the iframe's parent is the
        // host. targetOrigin "*" is correct here because the iframe
        // is sandboxed (srcdoc → opaque origin) so no other origin
        // can be confused for the host. The host validates that the
        // message comes from its known iframe.
        window.parent.postMessage(msg, "*");
    },
    onToolResult: (result: ToolResult) => {
        dispatchToolResult(result, {
            onShowLocation: renderSingle,
            onFindNearby: renderNearby,
            onUnknown: (reason) => setStatus(reason, 4000),
        });
    },
    onInitialize: () => setStatus("Map ready.", 1500),
});

window.addEventListener("message", (event: MessageEvent<HostMessage>) => {
    bridge.handleMessage(event);
});

// Tell the host we're ready. Hosts that proactively push the initial
// tool result via ui/toolResult will do so on receipt of this. Hosts
// using ui/initialize-then-toolResult will send those instead.
window.parent.postMessage(
    { jsonrpc: "2.0", id: nextRpcId(), method: "ui/ready" } satisfies HostMessage,
    "*",
);

// ─────────────────────────────────────────────────────────────────────
// Render handlers
// ─────────────────────────────────────────────────────────────────────

function clearMarkers(): void {
    if (markerLayer) {
        markerLayer.remove();
    }
    markerLayer = L.layerGroup().addTo(map);
}

function renderSingle(payload: ShowLocationPayload): void {
    clearMarkers();
    const m = L.marker([payload.marker.lat, payload.marker.lng])
        .bindPopup(buildPopupHtml(payload.marker))
        .addTo(markerLayer!);
    m.openPopup();
    map.setView([payload.view.lat, payload.view.lng], payload.view.zoom);
    setStatus(payload.marker.name, 2500);
    wirePopupButtons();
}

function renderNearby(payload: FindNearbyPayload): void {
    clearMarkers();
    payload.markers.forEach((mkr) => {
        L.marker([mkr.lat, mkr.lng])
            .bindPopup(buildPopupHtml(mkr))
            .addTo(markerLayer!);
    });
    // Center marker (subtle).
    L.circleMarker([payload.center.lat, payload.center.lng], {
        radius: 6,
        color: "#1bb5e8",
        fillColor: "#1bb5e8",
        fillOpacity: 0.8,
        weight: 1,
    }).addTo(markerLayer!);
    map.setView([payload.view.lat, payload.view.lng], payload.view.zoom);
    setStatus(
        `${payload.markers.length} ${payload.filter_type} within ${payload.radius_km} km`,
        3000,
    );
    wirePopupButtons();
}

function wirePopupButtons(): void {
    // Leaflet rebuilds popup DOM on each open; delegate clicks at
    // map level so we only attach one listener.
    mapEl.removeEventListener("click", popupClickHandler, true);
    mapEl.addEventListener("click", popupClickHandler, true);
}

async function popupClickHandler(ev: Event): Promise<void> {
    const target = ev.target as HTMLElement | null;
    if (!target || target.tagName !== "BUTTON") return;
    if (target.dataset.action !== "find-nearby") return;
    const lat = Number(target.dataset.lat);
    const lng = Number(target.dataset.lng);
    if (Number.isNaN(lat) || Number.isNaN(lng)) return;
    setStatus("Finding nearby…");
    try {
        const result = await bridge.callServerTool("find_nearby", {
            lat,
            lng,
            type: "any",
            radius_km: 5,
        });
        dispatchToolResult(result, {
            onShowLocation: renderSingle,
            onFindNearby: renderNearby,
            onUnknown: (reason) => setStatus(reason, 4000),
        });
    } catch (e) {
        setStatus(`find_nearby failed: ${(e as Error).message}`, 5000);
    }
}
