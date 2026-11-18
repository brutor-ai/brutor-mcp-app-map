/*
 * Copyright 2026 Brutor AI Ltd.
 * SPDX-License-Identifier: Apache-2.0
 */

// The third-party packages the map UI bundle ships, with their licences: a
// Vite plugin that writes them, at build time, next to the bundle
// (`ui-dist/third-party-licenses.txt`). The server embeds the bundle, so
// scripts/third-party-licenses.sh appends this file to the crates'
// THIRD_PARTY_LICENSES.
//
// What is listed is every package with a module in the build's graph (the
// script, the stylesheet and the images Leaflet's markers use, all inlined
// into the one HTML file). Each package must be the version package-lock.json
// locks, carry a licence file, and be under a licence in ALLOWED; otherwise
// the build fails, every problem named at once.

import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve, sep } from "node:path";

/** Licences a package bundled into the UI may be under. A new one is reviewed first. */
export const ALLOWED = ["BSD-2-Clause", "BSD-3-Clause", "ISC", "MIT"];

export const OUTPUT_NAME = "third-party-licenses.txt";

/** The package a module id belongs to, as `{ name, dir }`, or undefined for the UI's own modules. */
export function packageOf(id) {
  const path = id.split("?")[0].replace(/^\0/, "");
  const marker = `${sep}node_modules${sep}`;
  const at = path.lastIndexOf(marker);
  if (at < 0) return undefined;
  const parts = path.slice(at + marker.length).split(sep);
  const name = parts[0].startsWith("@") ? `${parts[0]}/${parts[1]}` : parts[0];
  return { name, dir: path.slice(0, at + marker.length) + name.split("/").join(sep) };
}

/** The licence section for the packages of `moduleIds`, and every problem found. */
export function render(moduleIds, lockFile) {
  const lock = JSON.parse(readFileSync(lockFile, "utf8"));
  const lockDir = dirname(lockFile);
  const packages = new Map();
  for (const id of moduleIds) {
    const found = packageOf(id);
    if (found) packages.set(found.dir, found);
  }
  const problems = [];
  const listed = [];
  for (const { name, dir } of [...packages.values()].sort((a, b) => a.name.localeCompare(b.name))) {
    const manifest = JSON.parse(readFileSync(join(dir, "package.json"), "utf8"));
    const key = join(dir).slice(lockDir.length + 1).split(sep).join("/");
    const locked = lock.packages?.[key]?.version;
    if (locked !== manifest.version) problems.push(`${name}: installed ${manifest.version}, package-lock.json locks ${locked ?? "nothing"}`);
    if (!ALLOWED.includes(manifest.license)) problems.push(`${name} ${manifest.version}: licence ${manifest.license ?? "(none declared)"} is not allowed`);
    const files = readdirSync(dir).filter((f) => /^(licen[cs]e|copying)(\..*)?$/i.test(f)).sort();
    if (!files.length) problems.push(`${name} ${manifest.version}: no licence file`);
    const text = files.map((f) => readFileSync(join(dir, f), "utf8").replace(/\r\n/g, "\n").trimEnd()).join("\n\n");
    listed.push({ name, version: manifest.version, licence: manifest.license, text });
  }
  const lines = [
    "",
    "================================================================================",
    `Bundled into the map UI (ui-dist/mcp-app.html, embedded in the binary): ${listed.length} package(s), from ui/package-lock.json`,
    ...listed.map((p) => `${p.name} ${p.version} ${p.licence}`),
  ];
  for (const p of listed) {
    lines.push(
      "",
      "================================================================================",
      p.licence,
      `Used by: ${p.name} ${p.version}`,
      "--------------------------------------------------------------------------------",
      p.text,
    );
  }
  return { text: `${lines.join("\n")}\n`, problems };
}

/** The Vite plugin: writes `<outDir>/third-party-licenses.txt`, fails the build on a problem. */
export function bundledLicences({ lockFile }) {
  let outDir;
  let ids = [];
  return {
    name: "brutor-bundled-licences",
    apply: "build",
    configResolved(config) {
      outDir = resolve(config.root, config.build.outDir);
    },
    generateBundle() {
      ids = [...this.getModuleIds()];
    },
    writeBundle() {
      const { text, problems } = render(ids, lockFile);
      if (problems.length) {
        this.error(`third-party licences of the UI bundle:\n  ${problems.join("\n  ")}`);
      }
      if (!existsSync(outDir)) throw new Error(`${outDir} does not exist`);
      writeFileSync(join(outDir, OUTPUT_NAME), text);
    },
  };
}
