/*
 * Copyright 2026 Brutor AI Ltd.
 * SPDX-License-Identifier: Apache-2.0
 */

import { defineConfig } from "vite";
import { viteSingleFile } from "vite-plugin-singlefile";
import { resolve } from "node:path";
import { bundledLicences } from "./scripts/bundled-licences.mjs";

// Output path is `../ui-dist/mcp-app.html` so the Rust server's
// include_str!("../ui-dist/mcp-app.html") picks it up at compile
// time. Single-file mode inlines all JS + CSS + Leaflet's marker
// PNG icons (as data URLs via the imports in mcp-app.ts), so the
// resulting HTML is self-contained — the iframe's only outbound
// network calls are CARTO tile fetches (the resource's declared
// _meta.ui.csp.resourceDomains, in the server's resource_ui_meta).
export default defineConfig({
  plugins: [
    // Lists the packages the bundle ships, with their licences
    // (ui-dist/third-party-licenses.txt; see scripts/bundled-licences.mjs).
    bundledLicences({ lockFile: resolve(__dirname, "package-lock.json") }),
    viteSingleFile({
      removeViteModuleLoader: true,
      useRecommendedBuildConfig: true,
    }),
  ],
  build: {
    outDir: resolve(__dirname, "../ui-dist"),
    emptyOutDir: true,
    target: "es2022",
    rollupOptions: {
      input: resolve(__dirname, "mcp-app.html"),
    },
    assetsInlineLimit: 100 * 1024 * 1024, // inline everything
  },
});
