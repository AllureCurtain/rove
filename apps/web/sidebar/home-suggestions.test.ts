import { describe, expect, it } from "vitest";

import {
  HOME_SUGGESTION_LIMIT,
  pickHomeSuggestions,
} from "./home-suggestions";

/**
 * The candidate picker is pure and honest: it only ever proposes prompts whose
 * premise was actually listed — a README prompt needs a README, a Rust prompt
 * needs Cargo.toml. Anything it cannot detect falls back to the generic set.
 */
describe("pickHomeSuggestions", () => {
  it("picks rust-flavored prompts from a Cargo workspace root", () => {
    const ids = pickHomeSuggestions([
      "Cargo.toml",
      "Cargo.lock",
      "README.md",
      "crates",
      ".git",
    ]);
    expect(ids).toContain("readmeSummary");
    expect(ids).toContain("rustTests");
    expect(ids.length).toBeLessThanOrEqual(HOME_SUGGESTION_LIMIT);
  });

  it("prefers the manifest's own flavor over generic prompts", () => {
    expect(pickHomeSuggestions(["package.json"])).toContain("nodeScripts");
    expect(pickHomeSuggestions(["pyproject.toml"])).toContain("pythonLayout");
    expect(pickHomeSuggestions(["requirements.txt"])).toContain("pythonLayout");
    expect(pickHomeSuggestions(["go.mod"])).toContain("goCommands");
  });

  it("never proposes the README prompt without a listed README", () => {
    const ids = pickHomeSuggestions(["Cargo.toml", "src", ".git"]);
    expect(ids).not.toContain("readmeSummary");
  });

  it("offers the git prompt only when a .git entry was listed", () => {
    expect(pickHomeSuggestions([".git", "src"])).toContain("gitRecent");
    expect(pickHomeSuggestions(["src", "docs"])).not.toContain("gitRecent");
  });

  it("falls back to the generic set for an empty or unknown root", () => {
    expect(pickHomeSuggestions([])).toEqual([
      "explore",
      "bugHunt",
      "docsGaps",
    ]);
    expect(pickHomeSuggestions(["random-file.bin"])).toEqual([
      "explore",
      "bugHunt",
      "docsGaps",
    ]);
  });

  it("caps the row at three chips", () => {
    const ids = pickHomeSuggestions([
      "README.md",
      "Cargo.toml",
      "package.json",
      "pyproject.toml",
      "go.mod",
      ".git",
    ]);
    expect(ids).toHaveLength(HOME_SUGGESTION_LIMIT);
    expect(new Set(ids).size).toBe(ids.length);
  });
});
