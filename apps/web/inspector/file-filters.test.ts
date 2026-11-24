import { describe, expect, it } from "vitest";

import type { ProductFileEntry } from "../product/product-api-types";
import {
  compileExcludeGlobs,
  filterFileEntries,
  isHiddenPath,
  pathMatchesGlob,
} from "./file-filters";

function entry(path: string): ProductFileEntry {
  return { path, kind: "file", size: 0 };
}

describe("isHiddenPath", () => {
  it("flags dotfiles and entries under dot-directories", () => {
    expect(isHiddenPath(".env")).toBe(true);
    expect(isHiddenPath(".git/config")).toBe(true);
    expect(isHiddenPath("a/.config/x")).toBe(true);
  });

  it("leaves ordinary paths visible", () => {
    expect(isHiddenPath("src/main.ts")).toBe(false);
    expect(isHiddenPath("a/b.txt")).toBe(false);
  });
});

describe("pathMatchesGlob", () => {
  it("matches '*' within a path segment only", () => {
    expect(pathMatchesGlob("a.log", "*.log")).toBe(true);
    expect(pathMatchesGlob("dir/a.log", "*.log")).toBe(true); // suffix match
    expect(pathMatchesGlob("a.logx", "*.log")).toBe(false);
    // A `*.log`-named directory hides its subtree under the any-component rule.
    expect(pathMatchesGlob("a.log/b", "*.log")).toBe(true);
  });

  it("matches '?' as a single character", () => {
    expect(pathMatchesGlob("a1.txt", "a?.txt")).toBe(true);
    expect(pathMatchesGlob("a12.txt", "a?.txt")).toBe(false);
  });

  it("matches '**' across any depth", () => {
    expect(pathMatchesGlob("a/b/c.ts", "**/c.ts")).toBe(true);
    expect(pathMatchesGlob("c.ts", "**/c.ts")).toBe(true);
    expect(pathMatchesGlob("deep/x/y/out", "deep/**/out")).toBe(true);
  });

  it("hides a named directory anywhere in the tree", () => {
    expect(pathMatchesGlob("node_modules", "node_modules")).toBe(true);
    expect(pathMatchesGlob("a/node_modules/b/index.js", "node_modules")).toBe(true);
    expect(pathMatchesGlob("node_modules_extra", "node_modules")).toBe(false);
  });

  it("escapes regex metacharacters in patterns", () => {
    expect(pathMatchesGlob("a+b.txt", "a+b.txt")).toBe(true);
    expect(pathMatchesGlob("axb.txt", "a+b.txt")).toBe(false);
    expect(pathMatchesGlob("v1.0/x", "v1.0/x")).toBe(true);
    expect(pathMatchesGlob("v100/x", "v1.0/x")).toBe(false);
  });
});

describe("compileExcludeGlobs", () => {
  it("splits on whitespace and commas and drops empties", () => {
    expect(compileExcludeGlobs("*.log, node_modules  *.tmp")).toEqual([
      "*.log",
      "node_modules",
      "*.tmp",
    ]);
    expect(compileExcludeGlobs("   ")).toEqual([]);
  });
});

describe("filterFileEntries", () => {
  const entries = [
    entry("src/main.ts"),
    entry(".env"),
    entry("a/.git/config"),
    entry("build/out.js"),
    entry("build/node_modules/x.js"),
  ];

  it("hides hidden entries unless showHidden is set", () => {
    const shown = filterFileEntries(entries, {
      showHidden: false,
      excludeGlobs: [],
    });
    expect(shown.map((e) => e.path)).toEqual([
      "src/main.ts",
      "build/out.js",
      "build/node_modules/x.js",
    ]);
  });

  it("keeps hidden entries when showHidden is set", () => {
    const shown = filterFileEntries(entries, {
      showHidden: true,
      excludeGlobs: [],
    });
    expect(shown).toHaveLength(entries.length);
  });

  it("applies exclude globs on top of the hidden rule", () => {
    const shown = filterFileEntries(entries, {
      showHidden: true,
      excludeGlobs: ["node_modules", "*.js"],
    });
    expect(shown.map((e) => e.path)).toEqual(["src/main.ts", ".env", "a/.git/config"]);
  });
});
