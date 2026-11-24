/*
 * Copyright 2026 Brutor AI Ltd.
 * SPDX-License-Identifier: Apache-2.0
 */

/**
 * Brutor Map MCP App — host-bridge protocol.
 *
 * Pure (no Leaflet, no DOM) logic for the MCP Apps host bridge plus
 * a few rendering helpers. Lives outside `mcp-app.ts` so the
 * postMessage protocol, RPC correlation, and HTML escaping can be
 * exhaustively unit-tested with happy-dom — without importing
 * Leaflet (which assumes a real document with a `#map` element).
 *
 * What lives here:
 *   - `escapeHtml`            — XSS-safe attribute/text escaping
 *   - `buildPopupHtml`        — Leaflet popup body for a marker
 *   - `nextRpcId`             — outbound JSON-RPC id allocator
 *   - `createHostBridge`      — message-driven RPC bridge over
 *                               `postMessage`, with timeout-bounded
 *                               pending calls
 *   - `dispatchToolResult`    — payload `kind` → handler dispatch
 *
 * Contract notes (security):
 *   - The bridge does NOT validate `event.source` itself; that's the
 *     embedding bootstrap's job. By the time a message reaches
 *     `handleMessage` the bootstrap has already filtered to the
 *     parent window. Tests pass synthetic events directly.
 */

// ─────────────────────────────────────────────────────────────────────
// Wire types — server payload + host envelope
// ─────────────────────────────────────────────────────────────────────

export interface Marker {
    name: string;
    type?: string;
    lat: number;
    lng: number;
    distance_km?: number;
}

export interface View {
    lat: number;
    lng: number;
    zoom: number;
}

export interface ShowLocationPayload {
    kind: "show_location";
    marker: Marker;
    view: View;
}

export interface FindNearbyPayload {
    kind: "find_nearby";
    center: { lat: number; lng: number };
    radius_km: number;
    filter_type: string;
    markers: Marker[];
    view: View;
}

export type StructuredContent = ShowLocationPayload | FindNearbyPayload;

export interface ToolResult {
    content?: Array<{ type: string; text?: string }>;
    structuredContent?: StructuredContent;
}

export interface HostMessage {
    jsonrpc?: "2.0";
    /** JSON-RPC-style methods (`ui/initialize`, `ui/toolResult`,
     * `ui/tools/call`). */
    method?: string;
    /** Type-tagged messages used for replies that don't fit the
     * JSON-RPC reply shape, like `ui/sendOpenLink/result`. */
    type?: string;
    id?: string | number;
    params?: unknown;
    result?: unknown;
    error?: { code: number; message: string };
}

// ─────────────────────────────────────────────────────────────────────
// HTML helpers
// ─────────────────────────────────────────────────────────────────────

/** Escape the five characters HTML treats specially in attribute or
 * text contexts. Order matters: `&` MUST come first so we don't
 * double-encode the entities we just produced. */
// ─────────────────────────────────────────────────────────────────────
// Tiles
// ─────────────────────────────────────────────────────────────────────

/**
 * CARTO Voyager, the app's basemap (OSM's own tile servers refuse the
 * sandboxed iframe, which sends no Referer). CARTO requires an API key
 * on every tile URL and answers keyless requests with a watermark tile. The server fills the key into
 * `<meta name="brutor-tile-key">` when it serves the bundle.
 */
export const TILE_URL_BASE =
    "https://{s}.basemaps.cartocdn.com/rastertiles/voyager/{z}/{x}/{y}{r}.png";

/**
 * The placeholder the server replaces; seen only in an unserved bundle.
 * Assembled at runtime so the inlined script does not carry the literal:
 * the server replaces every occurrence in the served HTML, and a literal
 * here would become the key itself, making `readTileKey` reject it.
 */
export const TILE_KEY_SENTINEL = ["__MCP_MAP_", "TILE_KEY__"].join("");

/** The tile URL template for Leaflet, with `?key=` when a key is set. */
export function tileUrl(key: string | null | undefined): string {
    const k = (key ?? "").trim();
    if (!k || k === TILE_KEY_SENTINEL) return TILE_URL_BASE;
    return `${TILE_URL_BASE}?key=${encodeURIComponent(k)}`;
}

/** The key the server injected, or null. */
export function readTileKey(doc: Pick<Document, "querySelector">): string | null {
    const meta = doc.querySelector('meta[name="brutor-tile-key"]') as HTMLMetaElement | null;
    const v = meta?.content?.trim() ?? "";
    return v && v !== TILE_KEY_SENTINEL ? v : null;
}

export function escapeHtml(s: string): string {
    return s
        .replace(/&/g, "&amp;")
        .replace(/</g, "&lt;")
        .replace(/>/g, "&gt;")
        .replace(/"/g, "&quot;")
        .replace(/'/g, "&#39;");
}

/** Body for a Leaflet popup. Always carries a `find-nearby` button so
 * the user can drill in from any marker; optional `type` and
 * `distance_km` are surfaced when the server included them. Styled by
 * class (`mcp-app.html`), never by a `style` attribute: a host's policy
 * allows only the inline style attributes of the served document. */
export function buildPopupHtml(m: Marker): string {
    const parts: string[] = [];
    parts.push(`<strong>${escapeHtml(m.name)}</strong>`);
    if (m.type) {
        parts.push(
            `<br><span class="popup-meta">${escapeHtml(m.type)}</span>`,
        );
    }
    if (typeof m.distance_km === "number") {
        parts.push(
            `<br><span class="popup-meta">${m.distance_km.toFixed(2)} km away</span>`,
        );
    }
    parts.push(
        `<br><button data-action="find-nearby" data-lat="${m.lat}" data-lng="${m.lng}">Find nearby</button>`,
    );
    return parts.join("");
}

// ─────────────────────────────────────────────────────────────────────
// RPC id allocator
// ─────────────────────────────────────────────────────────────────────

/** Monotonic-ish RPC id; a Date.now() prefix plus a 6-char random
 * suffix means duplicates are vanishingly unlikely even within the
 * same millisecond. */
export function nextRpcId(): string {
    return `app-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
}

// ─────────────────────────────────────────────────────────────────────
// Tool-result dispatch
// ─────────────────────────────────────────────────────────────────────

export interface DispatchHandlers {
    onShowLocation: (p: ShowLocationPayload) => void;
    onFindNearby: (p: FindNearbyPayload) => void;
    /** Called when `structuredContent` is missing or the `kind` is
     * unrecognised. Bootstrap normally surfaces a status message. */
    onUnknown?: (reason: string) => void;
}

export function dispatchToolResult(
    result: ToolResult,
    handlers: DispatchHandlers,
): void {
    const sc = result.structuredContent;
    if (!sc) {
        handlers.onUnknown?.("missing structuredContent");
        return;
    }
    if (sc.kind === "show_location") {
        handlers.onShowLocation(sc);
    } else if (sc.kind === "find_nearby") {
        handlers.onFindNearby(sc);
    } else {
        handlers.onUnknown?.(`unknown kind`);
    }
}

// ─────────────────────────────────────────────────────────────────────
// Host bridge
// ─────────────────────────────────────────────────────────────────────

export interface HostBridgeDeps {
    /** Ship a message to the host. In production this is
     * `(m) => window.parent.postMessage(m, "*")`. */
    send: (msg: HostMessage) => void;
    /** Invoked when the host pushes `ui/toolResult`. */
    onToolResult: (result: ToolResult) => void;
    /** Invoked when the host announces `ui/initialize`. */
    onInitialize?: () => void;
    /** Outbound RPC timeout in ms. Defaults to 30s. Tests override. */
    callTimeoutMs?: number;
}

export interface HostBridge {
    handleMessage(event: MessageEvent<HostMessage>): void;
    callServerTool(name: string, args: Record<string, unknown>): Promise<ToolResult>;
    /** Ask the host to open a URL in a new tab. Fire-and-forget from
     * the bundle's perspective — the host posts back a result/error
     * envelope on `ui/sendOpenLink/result` but bundles rarely care.
     * Returns a Promise that resolves when the host acks. */
    openLink(url: string): Promise<void>;
    /** Forward a log line to the host (and from there, to the host's
     * console + telemetry). Fire-and-forget; no ack expected. */
    log(level: BundleLogLevel, message: string, data?: unknown): void;
    /** Set the iframe header label (e.g. "Map · 12 results"). Empty
     * string clears the title. Host caps to 80 chars. */
    setTitle(title: string): void;
    /** Push structured data into the chat history so the next LLM
     * turn sees it. The host inserts a ChatMessage with the given
     * role + content. Host caps content to 4096 chars. */
    updateContext(entry: BundleContextEntry): void;
    /** Number of outstanding outbound calls. Exposed for tests +
     * leak diagnostics. */
    pendingCount(): number;
}

export interface BundleContextEntry {
    role: "system" | "user" | "assistant";
    content: string;
}

export type BundleLogLevel = "debug" | "info" | "warn" | "error";

interface PendingSlot {
    resolve: (r: ToolResult) => void;
    reject: (e: Error) => void;
    timer: ReturnType<typeof setTimeout> | null;
}

/**
 * Build a bridge that handles inbound host messages and offers an
 * outbound `callServerTool` for ui/tools/call requests.
 *
 * Assumes the bootstrap has already filtered messages to those whose
 * `event.source` is the parent window — the bridge does not re-check
 * that here so it can be exercised under happy-dom with synthetic
 * events.
 */
export function createHostBridge(deps: HostBridgeDeps): HostBridge {
    const pendingCalls = new Map<string, PendingSlot>();
    const callTimeoutMs = deps.callTimeoutMs ?? 30_000;
    // Outstanding ui/sendOpenLink correlations. Same pattern as
    // pendingCalls but typed for the void result.
    const pendingOpens = new Map<
        string,
        { resolve: () => void; reject: (e: Error) => void; timer: ReturnType<typeof setTimeout> }
    >();

    function handleMessage(event: MessageEvent<HostMessage>): void {
        const msg = event.data;
        if (!msg || typeof msg !== "object") return;

        // Push from host: initial tool result, or a re-pushed result
        // after a server-side change. Both flow through the same
        // handler. We ack so the host can show a "delivered" state.
        if (msg.method === "ui/initialize") {
            deps.onInitialize?.();
            deps.send({ jsonrpc: "2.0", id: msg.id, result: { ok: true } });
            return;
        }
        if (msg.method === "ui/toolResult" && msg.params) {
            try {
                deps.onToolResult(msg.params as ToolResult);
            } finally {
                deps.send({ jsonrpc: "2.0", id: msg.id, result: { ok: true } });
            }
            return;
        }

        // Host's response to an outbound `openLink` rides a typed
        // method name rather than the bare {id, result|error} shape
        // the host uses for `tools/call` replies. Branch on it
        // explicitly so a `tools/call` reply can't accidentally
        // resolve an open-link slot or vice-versa.
        if (msg.type === "ui/sendOpenLink/result" && msg.id !== undefined) {
            const key = String(msg.id);
            const slot = pendingOpens.get(key);
            if (!slot) return;
            pendingOpens.delete(key);
            clearTimeout(slot.timer);
            if (msg.error) {
                slot.reject(new Error(msg.error.message));
            } else {
                slot.resolve();
            }
            return;
        }

        // Reply to one of our outbound ui/tools/call requests.
        if (
            msg.id !== undefined &&
            (msg.result !== undefined || msg.error !== undefined)
        ) {
            const key = String(msg.id);
            const slot = pendingCalls.get(key);
            if (!slot) return;
            pendingCalls.delete(key);
            if (slot.timer) clearTimeout(slot.timer);
            if (msg.error) {
                slot.reject(new Error(msg.error.message));
            } else {
                slot.resolve(msg.result as ToolResult);
            }
        }
    }

    function callServerTool(
        name: string,
        args: Record<string, unknown>,
    ): Promise<ToolResult> {
        return new Promise<ToolResult>((resolve, reject) => {
            const id = nextRpcId();
            const timer = setTimeout(() => {
                if (pendingCalls.delete(id)) {
                    reject(new Error(`tool call '${name}' timed out`));
                }
            }, callTimeoutMs);
            pendingCalls.set(id, { resolve, reject, timer });
            deps.send({
                jsonrpc: "2.0",
                id,
                method: "ui/tools/call",
                params: { name, arguments: args },
            });
        });
    }

    function openLink(url: string): Promise<void> {
        return new Promise<void>((resolve, reject) => {
            const id = nextRpcId();
            const timer = setTimeout(() => {
                if (pendingOpens.delete(id)) {
                    reject(new Error(`openLink timed out`));
                }
            }, callTimeoutMs);
            pendingOpens.set(id, { resolve, reject, timer });
            deps.send({
                jsonrpc: "2.0",
                id,
                method: "ui/sendOpenLink",
                // Per the spec, the URL ships as a top-level field on
                // the envelope rather than as a `params` member —
                // matches the host's expectation in McpAppFrame.
                ...({ url } as Record<string, unknown>),
            });
        });
    }

    function log(level: BundleLogLevel, message: string, data?: unknown): void {
        // Fire-and-forget — no correlation id, no ack expected. The
        // host validates level + message and writes to console /
        // telemetry on its own clock.
        deps.send({
            jsonrpc: "2.0",
            method: "ui/log",
            ...({ level, message, data } as Record<string, unknown>),
        });
    }

    function setTitle(title: string): void {
        deps.send({
            jsonrpc: "2.0",
            method: "ui/setTitle",
            ...({ title } as Record<string, unknown>),
        });
    }

    function updateContext(entry: BundleContextEntry): void {
        deps.send({
            jsonrpc: "2.0",
            method: "ui/updateContext",
            ...({ role: entry.role, content: entry.content } as Record<string, unknown>),
        });
    }

    return {
        handleMessage,
        callServerTool,
        openLink,
        log,
        setTitle,
        updateContext,
        pendingCount: () => pendingCalls.size,
    };
}
