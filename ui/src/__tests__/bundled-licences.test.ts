/*
 * Copyright 2026 Brutor AI Ltd.
 * SPDX-License-Identifier: Apache-2.0
 */

// The UI bundle's licence list: which package a module belongs to, and a
// package under a licence nobody reviewed, or not the locked version,
// fails the build.

import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, sep } from "node:path";

import { afterEach, beforeEach, describe, expect, it } from "vitest";

// @ts-expect-error -- a plain ES module without type declarations
import { packageOf, render } from "../../scripts/bundled-licences.mjs";

let root: string;

function install(name: string, version: string, license: string | undefined, licenceFile = true, locked = version) {
  const dir = join(root, "node_modules", ...name.split("/"));
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "package.json"), JSON.stringify({ name, version, license }));
  if (licenceFile) writeFileSync(join(dir, "LICENSE"), `${license} text of ${name}\r\n`);
  return { [`node_modules/${name}`]: { version: locked } };
}

function lockWith(...entries: Record<string, { version: string }>[]) {
  const file = join(root, "package-lock.json");
  writeFileSync(file, JSON.stringify({ packages: Object.assign({ "": {} }, ...entries) }));
  return file;
}

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), "map-ui-licences-"));
});

afterEach(() => {
  rmSync(root, { recursive: true });
});

describe("bundled licences", () => {
  it("names the package of a module, scoped or not, and none for the UI's own", () => {
    expect(packageOf(`/x/ui/node_modules/leaflet/dist/leaflet-src.js`.split("/").join(sep))?.name).toBe("leaflet");
    expect(packageOf(`/x/ui/node_modules/@scope/pkg/index.js?inline`.split("/").join(sep))?.name).toBe("@scope/pkg");
    expect(packageOf(`/x/ui/src/protocol.ts`.split("/").join(sep))).toBeUndefined();
  });

  it("lists each bundled package once, with its licence text", () => {
    const lock = lockWith(install("leaflet", "1.9.4", "BSD-2-Clause"));
    const dir = join(root, "node_modules", "leaflet");
    const { text, problems } = render([join(dir, "a.js"), join(dir, "b.css"), join(root, "src", "own.ts")], lock);
    expect(problems).toEqual([]);
    expect(text).toContain("1 package(s)");
    expect(text).toContain("leaflet 1.9.4 BSD-2-Clause\n");
    expect(text).toContain("BSD-2-Clause text of leaflet\n");
  });

  it("fails on a licence not reviewed, a missing licence file and a version not locked", () => {
    const lock = lockWith(
      install("copyleft", "1.0.0", "GPL-3.0-only"),
      install("bare", "1.0.0", "MIT", false),
      install("drifted", "2.0.0", "MIT", true, "1.0.0"),
    );
    const ids = ["copyleft", "bare", "drifted"].map((n) => join(root, "node_modules", n, "index.js"));
    const { problems } = render(ids, lock);
    expect(problems).toEqual([
      "bare 1.0.0: no licence file",
      "copyleft 1.0.0: licence GPL-3.0-only is not allowed",
      "drifted: installed 2.0.0, package-lock.json locks 1.0.0",
    ]);
  });
});
