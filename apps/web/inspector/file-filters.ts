/**
 * Renderer-side file-list visibility rules (vetta ADR-0124): whether a row is
 * shown is a UI concern, so the listing fetch stays unfiltered and the panel
 * applies these pure predicates. Kept apart from the component so the rules
 * are unit-testable without a DOM harness.
 */

import type { ProductFileEntry } from "../product/product-api-types";

/** A dotfile or any entry under a dot-directory (`.git`, `.config/…`). */
export function isHiddenPath(path: string): boolean {
  return path.split("/").some((segment) => segment.startsWith(".") && segment !== ".");
}

/**
 * One exclude glob against a workspace-relative path.
 *
 * Supported: `*`, `?`, `**` (any depth), anchored at both ends. A pattern is
 * matched against the full relative path and against each path suffix so
 * `node_modules` also excludes `a/node_modules/b` — the "any component" reading
 * a user expects from a filter box. An empty or invalid pattern matches
 * nothing rather than silently filtering everything.
 */
export function pathMatchesGlob(path: string, pattern: string): boolean {
  const regex = globToRegex(pattern);
  if (!regex) {
    return false;
  }
  if (regex.test(path)) {
    return true;
  }
  const segments = path.split("/");
  // A single-component pattern like `node_modules` should hide any entry that
  // has it as a path component (`a/node_modules`, `a/node_modules/b`) without
  // the caller writing `**\/node_modules`.
  if (!pattern.includes("/")) {
    return segments.some((segment) => regex.test(segment));
  }
  // Multi-component patterns match the full path and any suffix so `src/gen`
  // also hides `a/src/gen/b`.
  for (let index = 1; index < segments.length; index += 1) {
    if (regex.test(segments.slice(index).join("/"))) {
      return true;
    }
  }
  return false;
}

/**
 * Parse a comma/whitespace-separated exclude list into matchers. Patterns that
 * cannot compile are dropped, so a half-typed `*.` never blanks the listing.
 */
export function compileExcludeGlobs(raw: string): string[] {
  return raw
    .split(/[\s,]+/u)
    .map((part) => part.trim())
    .filter((part) => part.length > 0 && globToRegex(part) !== null);
}

/** Apply hidden + exclude rules to a fetched page. */
export function filterFileEntries(
  entries: ProductFileEntry[],
  options: { showHidden: boolean; excludeGlobs: string[] },
): ProductFileEntry[] {
  return entries.filter((entry) => {
    if (!options.showHidden && isHiddenPath(entry.path)) {
      return false;
    }
    if (options.excludeGlobs.some((pattern) => pathMatchesGlob(entry.path, pattern))) {
      return false;
    }
    return true;
  });
}

function globToRegex(pattern: string): RegExp | null {
  if (pattern.length > 256 || pattern.includes("\0")) {
    return null;
  }
  let source = "^";
  let index = 0;
  while (index < pattern.length) {
    const char = pattern[index];
    if (char === "*") {
      if (pattern[index + 1] === "*") {
        // `**` alone is a path-depth wildcard; `**/` also matches zero dirs.
        if (pattern[index + 2] === "/") {
          source += "(?:[^/]+/)*";
          index += 3;
        } else {
          source += ".*";
          index += 2;
        }
        continue;
      }
      source += "[^/]*";
      index += 1;
      continue;
    }
    if (char === "?") {
      source += "[^/]";
      index += 1;
      continue;
    }
    source += escapeRegexChar(char);
    index += 1;
  }
  source += "$";
  try {
    return new RegExp(source, "u");
  } catch {
    return null;
  }
}

function escapeRegexChar(char: string): string {
  return /[.+^${}()|[\]\\]/u.test(char) ? `\\${char}` : char;
}
