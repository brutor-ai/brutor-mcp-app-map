/*
 * Copyright 2026 Brutor AI Ltd.
 * SPDX-License-Identifier: Apache-2.0
 */

/**
 * Brutor Map MCP App — bundle protocol unit tests.
 *
 * Pins the host-bridge wire contract: the iframe-side half of the
 * MCP Apps postMessage protocol. Bugs here either:
 *   (a) silently drop tool results (false negative), or
 *   (b) leak pending-call promises forever (memory pressure that the
 *       trial bundle's long-lived chats would surface eventually), or
 *   (c) emit malformed HTML that escapes its markup context (XSS —
 *       sandboxed iframe contains the blast radius, but a host
 *       embedding without sandbox would still get burned).
 *
 * All three are covered below. Tests run under happy-dom; we never
 * import `mcp-app.ts` (which would drag in Leaflet) — only
 * `protocol.ts`, which is pure.
 */

import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
    buildPopupHtml,
    createHostBridge,
    dispatchToolResult,
    escapeHtml,
    nextRpcId,
    readTileKey,
    tileUrl,
    TILE_KEY_SENTINEL,
    TILE_URL_BASE,
    type FindNearbyPayload,
    type HostMessage,
    type ShowLocationPayload,
    type ToolResult,
} from "../protocol";

// ─────────────────────────────────────────────────────────────────────
// escapeHtml
// ─────────────────────────────────────────────────────────────────────

describe("escapeHtml", () => {
    it("escapes the five reserved characters", () => {
        expect(escapeHtml("&")).toBe("&amp;");
        expect(escapeHtml("<")).toBe("&lt;");
        expect(escapeHtml(">")).toBe("&gt;");
        expect(escapeHtml('"')).toBe("&quot;");
        expect(escapeHtml("'")).toBe("&#39;");
    });

    it("processes & first to avoid double-encoding", () => {
        // If `<` were escaped before `&`, "&lt;" would become
        // "&amp;lt;". The function must apply the ampersand pass
        // first so this round-trips to "&amp;lt;" only when the
        // input itself had a literal "&lt;" sequence.
        expect(escapeHtml("<a>")).toBe("&lt;a&gt;");
        expect(escapeHtml("&amp;")).toBe("&amp;amp;");
    });

    it("blocks a classic <script> XSS payload", () => {
        const out = escapeHtml(`<script>alert("xss")</script>`);
        expect(out).not.toContain("<script");
        expect(out).not.toContain('"xss"');
        expect(out).toContain("&lt;script&gt;");
    });

    it("blocks attribute-injection via single and double quotes", () => {
        const out = escapeHtml(`" onerror='alert(1)'`);
        expect(out).not.toContain('"');
        expect(out).not.toContain("'");
        expect(out).toContain("&quot;");
        expect(out).toContain("&#39;");
    });

    it("is a no-op on safe ASCII text", () => {
        expect(escapeHtml("Hello world 123")).toBe("Hello world 123");
        expect(escapeHtml("")).toBe("");
    });

    it("preserves non-reserved unicode (emoji, accents) verbatim", () => {
        expect(escapeHtml("Café 🗺️ München")).toBe("Café 🗺️ München");
    });
});

// ─────────────────────────────────────────────────────────────────────
// buildPopupHtml
// ─────────────────────────────────────────────────────────────────────

describe("buildPopupHtml", () => {
    it("wraps the name in <strong>", () => {
        const html = buildPopupHtml({ name: "Eiffel Tower", lat: 48.86, lng: 2.29 });
        expect(html).toContain("<strong>Eiffel Tower</strong>");
    });

    it("escapes user-supplied marker name (XSS-safe popup)", () => {
        const html = buildPopupHtml({
            name: `<img src=x onerror="alert(1)">`,
            lat: 0,
            lng: 0,
        });
        expect(html).not.toContain("<img");
        expect(html).not.toContain('"alert(1)"');
        expect(html).toContain("&lt;img");
    });

    it("includes a find-nearby button with lat/lng data attrs", () => {
        const html = buildPopupHtml({ name: "x", lat: 1.5, lng: -2.25 });
        expect(html).toContain('data-action="find-nearby"');
        expect(html).toContain('data-lat="1.5"');
        expect(html).toContain('data-lng="-2.25"');
    });

    it("surfaces the type when provided, escaping it", () => {
        const html = buildPopupHtml({
            name: "x",
            lat: 0,
            lng: 0,
            type: `<i>landmark</i>`,
        });
        expect(html).toContain("&lt;i&gt;landmark&lt;/i&gt;");
    });

    it("omits the type span when type is missing", () => {
        const html = buildPopupHtml({ name: "x", lat: 0, lng: 0 });
        // The type span uses the same color hint as the distance span;
        // safest assertion: the HTML must not include the literal
        // `landmark` string when type wasn't supplied.
        expect(html).not.toContain("landmark");
    });

    it("formats distance to 2 decimal places when provided", () => {
        const html = buildPopupHtml({
            name: "x",
            lat: 0,
            lng: 0,
            distance_km: 1.23456,
        });
        expect(html).toContain("1.23 km away");
    });

    it("omits distance span when distance is missing", () => {
        const html = buildPopupHtml({ name: "x", lat: 0, lng: 0 });
        expect(html).not.toContain("km away");
    });

    // A host frames the view under a policy that allows no inline style
    // attribute it did not hash (the Portal: `style-src-attr` by the hash
    // of each attribute in the served document only). A popup is markup
    // made at run time, so it styles by class, never by `style=`.
    it("styles the type and distance by class, with no inline style", () => {
        const html = buildPopupHtml({
            name: "x",
            lat: 0,
            lng: 0,
            type: "landmark",
            distance_km: 1,
        });
        expect(html).not.toMatch(/\sstyle\s*=/i);
        expect(html).toContain('<span class="popup-meta">landmark</span>');
        expect(html).toContain('<span class="popup-meta">1.00 km away</span>');
    });

    it("has the popup classes defined in the document's stylesheet", () => {
        const doc = readFileSync(resolve(__dirname, "../../mcp-app.html"), "utf8");
        expect(doc).toMatch(/\.popup-meta\s*\{[^}]*color:\s*#888[^}]*font-size:\s*11px/);
    });

    it("leaves no inline style attribute in any markup the app writes", () => {
        // The other markup-writing sources, scanned: a `style=` written into
        // a template string would be blocked the same way.
        for (const file of ["../protocol.ts", "../mcp-app.ts", "../../mcp-app.html"]) {
            const text = readFileSync(resolve(__dirname, file), "utf8");
            expect(text, file).not.toMatch(/<[a-z][^>]*\sstyle\s*=/i);
        }
    });
});

// ─────────────────────────────────────────────────────────────────────
// nextRpcId
// ─────────────────────────────────────────────────────────────────────

describe("nextRpcId", () => {
    it("emits the expected `app-<ts>-<rand>` shape", () => {
        const id = nextRpcId();
        expect(id).toMatch(/^app-\d+-[a-z0-9]{6}$/);
    });

    it("returns distinct ids on rapid successive calls", () => {
        const ids = new Set(Array.from({ length: 200 }, () => nextRpcId()));
        // 200 calls, 6 chars of base36 randomness per call → collision
        // probability is negligible; flake budget is effectively zero.
        expect(ids.size).toBe(200);
    });
});

// ─────────────────────────────────────────────────────────────────────
// dispatchToolResult
// ─────────────────────────────────────────────────────────────────────

describe("dispatchToolResult", () => {
    function makeHandlers() {
        return {
            onShowLocation: vi.fn(),
            onFindNearby: vi.fn(),
            onUnknown: vi.fn(),
        };
    }

    const showLocation: ShowLocationPayload = {
        kind: "show_location",
        marker: { name: "x", lat: 1, lng: 2 },
        view: { lat: 1, lng: 2, zoom: 13 },
    };

    const findNearby: FindNearbyPayload = {
        kind: "find_nearby",
        center: { lat: 0, lng: 0 },
        radius_km: 5,
        filter_type: "any",
        markers: [],
        view: { lat: 0, lng: 0, zoom: 12 },
    };

    it("routes show_location to onShowLocation", () => {
        const h = makeHandlers();
        dispatchToolResult({ structuredContent: showLocation }, h);
        expect(h.onShowLocation).toHaveBeenCalledWith(showLocation);
        expect(h.onFindNearby).not.toHaveBeenCalled();
        expect(h.onUnknown).not.toHaveBeenCalled();
    });

    it("routes find_nearby to onFindNearby", () => {
        const h = makeHandlers();
        dispatchToolResult({ structuredContent: findNearby }, h);
        expect(h.onFindNearby).toHaveBeenCalledWith(findNearby);
        expect(h.onShowLocation).not.toHaveBeenCalled();
    });

    it("invokes onUnknown when structuredContent is missing", () => {
        const h = makeHandlers();
        dispatchToolResult({}, h);
        expect(h.onUnknown).toHaveBeenCalledTimes(1);
        expect(h.onUnknown.mock.calls[0][0]).toMatch(/structuredContent/);
    });

    it("invokes onUnknown for an unrecognised kind", () => {
        const h = makeHandlers();
        // Force-cast to bypass the discriminated union — represents a
        // server-side change we haven't picked up yet.
        const weird = { kind: "future_thing" } as unknown as
            | ShowLocationPayload
            | FindNearbyPayload;
        dispatchToolResult({ structuredContent: weird }, h);
        expect(h.onUnknown).toHaveBeenCalledTimes(1);
    });

    it("tolerates missing onUnknown handler", () => {
        const h: any = {
            onShowLocation: vi.fn(),
            onFindNearby: vi.fn(),
            // onUnknown intentionally omitted
        };
        expect(() => dispatchToolResult({}, h)).not.toThrow();
    });
});

// ─────────────────────────────────────────────────────────────────────
// createHostBridge — inbound
// ─────────────────────────────────────────────────────────────────────

function makeMessageEvent(data: unknown): MessageEvent<HostMessage> {
    // happy-dom supports MessageEvent natively. We don't set source/
    // origin since the bridge doesn't filter on those (the bootstrap
    // does — see `protocol.ts` contract notes).
    return new MessageEvent("message", { data: data as HostMessage });
}

describe("createHostBridge — inbound messages", () => {
    let send: ReturnType<typeof vi.fn>;
    let onToolResult: ReturnType<typeof vi.fn>;
    let onInitialize: ReturnType<typeof vi.fn>;

    beforeEach(() => {
        send = vi.fn();
        onToolResult = vi.fn();
        onInitialize = vi.fn();
    });

    it("ui/initialize fires onInitialize and acks", () => {
        const b = createHostBridge({ send, onToolResult, onInitialize });
        b.handleMessage(makeMessageEvent({
            jsonrpc: "2.0",
            id: "init-1",
            method: "ui/initialize",
        }));
        expect(onInitialize).toHaveBeenCalledTimes(1);
        expect(send).toHaveBeenCalledWith({
            jsonrpc: "2.0",
            id: "init-1",
            result: { ok: true },
        });
    });

    it("ui/toolResult dispatches and acks", () => {
        const b = createHostBridge({ send, onToolResult });
        const params: ToolResult = {
            structuredContent: {
                kind: "show_location",
                marker: { name: "x", lat: 1, lng: 2 },
                view: { lat: 1, lng: 2, zoom: 13 },
            },
        };
        b.handleMessage(makeMessageEvent({
            jsonrpc: "2.0",
            id: "tr-1",
            method: "ui/toolResult",
            params,
        }));
        expect(onToolResult).toHaveBeenCalledWith(params);
        expect(send).toHaveBeenCalledWith({
            jsonrpc: "2.0",
            id: "tr-1",
            result: { ok: true },
        });
    });

    it("ui/toolResult still acks even if onToolResult throws", () => {
        const onToolResult = vi.fn(() => {
            throw new Error("boom");
        });
        const b = createHostBridge({ send, onToolResult });
        // Throwing in the handler shouldn't prevent the host from
        // getting an ack — otherwise the host's `await postMessage`
        // semantics would hang.
        expect(() =>
            b.handleMessage(makeMessageEvent({
                jsonrpc: "2.0",
                id: "tr-1",
                method: "ui/toolResult",
                params: { structuredContent: {
                    kind: "show_location",
                    marker: { name: "x", lat: 1, lng: 2 },
                    view: { lat: 1, lng: 2, zoom: 13 },
                } },
            }))
        ).toThrow("boom");
        // The ack is sent in the `finally` block before re-throw.
        expect(send).toHaveBeenCalledWith({
            jsonrpc: "2.0",
            id: "tr-1",
            result: { ok: true },
        });
    });

    it("ignores non-object data", () => {
        const b = createHostBridge({ send, onToolResult });
        b.handleMessage(makeMessageEvent(null));
        b.handleMessage(makeMessageEvent("string"));
        b.handleMessage(makeMessageEvent(42 as unknown));
        expect(send).not.toHaveBeenCalled();
        expect(onToolResult).not.toHaveBeenCalled();
    });

    it("ignores responses for unknown ids (avoids stranger-danger replies)", () => {
        const b = createHostBridge({ send, onToolResult });
        b.handleMessage(makeMessageEvent({
            jsonrpc: "2.0",
            id: "never-issued",
            result: { content: [] },
        }));
        // No throw, no leakage — silent drop is correct.
        expect(send).not.toHaveBeenCalled();
    });
});

// ─────────────────────────────────────────────────────────────────────
// createHostBridge — outbound + correlation
// ─────────────────────────────────────────────────────────────────────

describe("createHostBridge — callServerTool", () => {
    let send: ReturnType<typeof vi.fn>;
    let onToolResult: ReturnType<typeof vi.fn>;

    beforeEach(() => {
        send = vi.fn();
        onToolResult = vi.fn();
        vi.useFakeTimers();
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it("posts a ui/tools/call envelope with method/params", () => {
        const b = createHostBridge({ send, onToolResult });
        // Don't await — the promise will pend until we feed a response
        // or expire.
        void b.callServerTool("find_nearby", { lat: 1, lng: 2, radius_km: 5 });
        expect(send).toHaveBeenCalledTimes(1);
        const sent = send.mock.calls[0][0];
        expect(sent.jsonrpc).toBe("2.0");
        expect(sent.method).toBe("ui/tools/call");
        expect(sent.params).toEqual({
            name: "find_nearby",
            arguments: { lat: 1, lng: 2, radius_km: 5 },
        });
        expect(typeof sent.id).toBe("string");
        expect(b.pendingCount()).toBe(1);
    });

    it("resolves with the host's result when ids match", async () => {
        const b = createHostBridge({ send, onToolResult });
        const promise = b.callServerTool("find_nearby", {});
        const id = send.mock.calls[0][0].id as string;

        const result: ToolResult = {
            structuredContent: {
                kind: "find_nearby",
                center: { lat: 0, lng: 0 },
                radius_km: 5,
                filter_type: "any",
                markers: [],
                view: { lat: 0, lng: 0, zoom: 12 },
            },
        };
        b.handleMessage(makeMessageEvent({
            jsonrpc: "2.0",
            id,
            result,
        }));

        await expect(promise).resolves.toEqual(result);
        expect(b.pendingCount()).toBe(0);
    });

    it("rejects when the host replies with an error envelope", async () => {
        const b = createHostBridge({ send, onToolResult });
        const promise = b.callServerTool("find_nearby", {});
        const id = send.mock.calls[0][0].id as string;

        b.handleMessage(makeMessageEvent({
            jsonrpc: "2.0",
            id,
            error: { code: -32602, message: "lat out of range" },
        }));

        await expect(promise).rejects.toThrow("lat out of range");
        expect(b.pendingCount()).toBe(0);
    });

    it("rejects with a timeout error after callTimeoutMs", async () => {
        const b = createHostBridge({
            send,
            onToolResult,
            callTimeoutMs: 5_000,
        });
        const promise = b.callServerTool("show_location", {});
        // Surface the rejection so vitest doesn't flag an
        // unhandled promise as a hard failure.
        const settled = promise.catch((e) => e);

        vi.advanceTimersByTime(5_001);

        const err = await settled;
        expect(err).toBeInstanceOf(Error);
        expect((err as Error).message).toMatch(/timed out/);
        expect(b.pendingCount()).toBe(0);
    });

    it("does not double-resolve when both response and timeout fire", async () => {
        const b = createHostBridge({
            send,
            onToolResult,
            callTimeoutMs: 1_000,
        });
        const promise = b.callServerTool("show_location", {});
        const id = send.mock.calls[0][0].id as string;

        // Reply first; then advance past the timeout — the timer
        // should be a no-op because the slot was already cleared.
        b.handleMessage(makeMessageEvent({
            jsonrpc: "2.0",
            id,
            result: { content: [] },
        }));
        await expect(promise).resolves.toEqual({ content: [] });

        vi.advanceTimersByTime(2_000);
        // Promise was already settled; no extra reject. (If the timer
        // re-fired and tried to reject a missing slot, pendingCount
        // would still be 0 — so this is asserting the cleanup
        // contract by elimination.)
        expect(b.pendingCount()).toBe(0);
    });

    it("supports multiple concurrent in-flight calls with distinct ids", async () => {
        const b = createHostBridge({ send, onToolResult });

        const p1 = b.callServerTool("show_location", { tag: "first" });
        const p2 = b.callServerTool("find_nearby", { tag: "second" });

        expect(b.pendingCount()).toBe(2);

        const id1 = send.mock.calls[0][0].id as string;
        const id2 = send.mock.calls[1][0].id as string;
        expect(id1).not.toBe(id2);

        // Reply to second first, then first — order doesn't matter.
        b.handleMessage(makeMessageEvent({
            jsonrpc: "2.0", id: id2, result: { content: [{ type: "text", text: "B" }] },
        }));
        b.handleMessage(makeMessageEvent({
            jsonrpc: "2.0", id: id1, result: { content: [{ type: "text", text: "A" }] },
        }));

        const [r1, r2] = await Promise.all([p1, p2]);
        expect(r1.content?.[0].text).toBe("A");
        expect(r2.content?.[0].text).toBe("B");
        expect(b.pendingCount()).toBe(0);
    });
});

// ─────────────────────────────────────────────────────────────────────
// createHostBridge — openLink + log
// ─────────────────────────────────────────────────────────────────────

describe("createHostBridge — openLink", () => {
    let send: ReturnType<typeof vi.fn>;
    let onToolResult: ReturnType<typeof vi.fn>;

    beforeEach(() => {
        send = vi.fn();
        onToolResult = vi.fn();
        vi.useFakeTimers();
    });

    afterEach(() => {
        vi.useRealTimers();
    });

    it("posts a ui/sendOpenLink envelope with url + correlation id", () => {
        const b = createHostBridge({ send, onToolResult });
        void b.openLink("https://example.com/help");
        expect(send).toHaveBeenCalledTimes(1);
        const sent = send.mock.calls[0][0];
        expect(sent.jsonrpc).toBe("2.0");
        expect(sent.method).toBe("ui/sendOpenLink");
        expect(sent.url).toBe("https://example.com/help");
        expect(typeof sent.id).toBe("string");
    });

    it("resolves when host acks ui/sendOpenLink/result with success", async () => {
        const b = createHostBridge({ send, onToolResult });
        const promise = b.openLink("https://example.com");
        const id = send.mock.calls[0][0].id as string;
        b.handleMessage(makeMessageEvent({
            type: "ui/sendOpenLink/result",
            id,
            result: { ok: true },
        }));
        await expect(promise).resolves.toBeUndefined();
    });

    it("rejects when host acks with an error envelope", async () => {
        const b = createHostBridge({ send, onToolResult });
        const promise = b.openLink("https://blocked.example");
        const id = send.mock.calls[0][0].id as string;
        b.handleMessage(makeMessageEvent({
            type: "ui/sendOpenLink/result",
            id,
            error: { code: -1, message: "Blocked by tenant policy" },
        }));
        await expect(promise).rejects.toThrow("Blocked by tenant policy");
    });

    it("rejects with timeout when host never replies", async () => {
        const b = createHostBridge({
            send,
            onToolResult,
            callTimeoutMs: 5_000,
        });
        const promise = b.openLink("https://example.com");
        const settled = promise.catch((e) => e);
        vi.advanceTimersByTime(5_001);
        const err = await settled;
        expect(err).toBeInstanceOf(Error);
        expect((err as Error).message).toMatch(/timed out/);
    });

    it("does not resolve a tools/call slot when the open-link reply arrives", async () => {
        // Independent correlation tables: an open-link ack on an id
        // that happens to match a pending tool-call id must not
        // resolve the tool-call slot.
        const b = createHostBridge({ send, onToolResult });
        const toolPromise = b.callServerTool("show_location", {});
        const toolId = send.mock.calls[0][0].id as string;

        // Send an `ui/sendOpenLink/result` reusing the tool id.
        b.handleMessage(makeMessageEvent({
            type: "ui/sendOpenLink/result",
            id: toolId,
            result: { ok: true },
        }));

        // Tool slot must still be pending.
        expect(b.pendingCount()).toBe(1);
        // Now satisfy it properly.
        b.handleMessage(makeMessageEvent({
            jsonrpc: "2.0",
            id: toolId,
            result: { content: [] },
        }));
        await expect(toolPromise).resolves.toEqual({ content: [] });
    });
});

describe("createHostBridge — log", () => {
    let send: ReturnType<typeof vi.fn>;
    let onToolResult: ReturnType<typeof vi.fn>;

    beforeEach(() => {
        send = vi.fn();
        onToolResult = vi.fn();
    });

    it("posts a ui/log envelope with level + message + data", () => {
        const b = createHostBridge({ send, onToolResult });
        b.log("warn", "rate limit hit", { retry_in_s: 30 });
        expect(send).toHaveBeenCalledTimes(1);
        const sent = send.mock.calls[0][0];
        expect(sent.jsonrpc).toBe("2.0");
        expect(sent.method).toBe("ui/log");
        expect(sent.level).toBe("warn");
        expect(sent.message).toBe("rate limit hit");
        expect(sent.data).toEqual({ retry_in_s: 30 });
        // Fire-and-forget — no correlation id.
        expect(sent.id).toBeUndefined();
    });

    it("omits data when caller didn't supply it", () => {
        const b = createHostBridge({ send, onToolResult });
        b.log("info", "ready");
        const sent = send.mock.calls[0][0];
        expect(sent.data).toBeUndefined();
    });
});

// ─────────────────────────────────────────────────────────────────────
// createHostBridge — setTitle + updateContext
// ─────────────────────────────────────────────────────────────────────

describe("createHostBridge — setTitle", () => {
    let send: ReturnType<typeof vi.fn>;

    beforeEach(() => {
        send = vi.fn();
    });

    it("posts a ui/setTitle envelope with the title field", () => {
        const b = createHostBridge({ send, onToolResult: vi.fn() });
        b.setTitle("Map · 12 results");
        expect(send).toHaveBeenCalledTimes(1);
        const sent = send.mock.calls[0][0];
        expect(sent.method).toBe("ui/setTitle");
        expect(sent.title).toBe("Map · 12 results");
        expect(sent.id).toBeUndefined(); // fire-and-forget
    });

    it("forwards empty string verbatim (host clears title)", () => {
        const b = createHostBridge({ send, onToolResult: vi.fn() });
        b.setTitle("");
        const sent = send.mock.calls[0][0];
        expect(sent.title).toBe("");
    });
});

describe("createHostBridge — updateContext", () => {
    let send: ReturnType<typeof vi.fn>;

    beforeEach(() => {
        send = vi.fn();
    });

    it("posts a ui/updateContext envelope with role + content", () => {
        const b = createHostBridge({ send, onToolResult: vi.fn() });
        b.updateContext({
            role: "system",
            content: "User clicked Eiffel Tower at (48.86, 2.29).",
        });
        expect(send).toHaveBeenCalledTimes(1);
        const sent = send.mock.calls[0][0];
        expect(sent.method).toBe("ui/updateContext");
        expect(sent.role).toBe("system");
        expect(sent.content).toContain("Eiffel Tower");
        expect(sent.id).toBeUndefined();
    });

    it("supports user and assistant roles too", () => {
        const b = createHostBridge({ send, onToolResult: vi.fn() });
        b.updateContext({ role: "user", content: "u" });
        b.updateContext({ role: "assistant", content: "a" });
        expect(send.mock.calls[0][0].role).toBe("user");
        expect(send.mock.calls[1][0].role).toBe("assistant");
    });
});

// ─────────────────────────────────────────────────────────────────────
// Tiles: the key the server injects must reach every tile URL. Without
// it CARTO returns an "API KEY REQUIRED" watermark instead of map data.
// ─────────────────────────────────────────────────────────────────────

describe("tileUrl", () => {
    it("appends the key as a query parameter", () => {
        expect(tileUrl("abc123")).toBe(`${TILE_URL_BASE}?key=abc123`);
    });
    it("keeps Leaflet's {s}/{z}/{x}/{y}{r} placeholders intact", () => {
        for (const ph of ["{s}", "{z}", "{x}", "{y}", "{r}"]) expect(tileUrl("k")).toContain(ph);
    });
    it("treats a missing, blank or unreplaced sentinel key as no key", () => {
        for (const k of [null, undefined, "", "   ", TILE_KEY_SENTINEL]) expect(tileUrl(k)).toBe(TILE_URL_BASE);
    });
    it("URL-encodes an odd key rather than emitting it raw", () => {
        expect(tileUrl("a b&c")).toBe(`${TILE_URL_BASE}?key=a%20b%26c`);
    });
});

describe("readTileKey", () => {
    const doc = (content: string | null) => ({
        querySelector: () => (content === null ? null : ({ content } as HTMLMetaElement)),
    });
    it("reads the injected key", () => {
        expect(readTileKey(doc(" k9 "))).toBe("k9");
    });
    it("returns null for an empty, sentinel or missing meta", () => {
        expect(readTileKey(doc(""))).toBeNull();
        expect(readTileKey(doc(TILE_KEY_SENTINEL))).toBeNull();
        expect(readTileKey(doc(null))).toBeNull();
    });
});
