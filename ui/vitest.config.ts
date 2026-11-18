/*
 * Copyright 2026 Brutor AI Ltd.
 * SPDX-License-Identifier: Apache-2.0
 */

import { defineConfig } from "vitest/config";

// Vitest config kept separate from vite.config.ts so the production
// `vite build` output stays unaffected by the test environment.
//
// Scope: `src/protocol.ts` only. The Leaflet/DOM bootstrap in
// `mcp-app.ts` imports leaflet/dist/leaflet.css and runs top-level
// statements that assume the singlefile-bundled HTML — exercising
// it under happy-dom would just smoke-test Leaflet, which isn't our
// code. The protocol module is the part with bugs that matter.
export default defineConfig({
    test: {
        environment: "happy-dom",
        include: ["src/__tests__/**/*.test.ts"],
        globals: false,
    },
});
