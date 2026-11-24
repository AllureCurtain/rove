/**
 * Home-surface suggestion chips (design §9.1): a quiet row of prompt starters
 * under the composer. Clicking one only fills the composer draft — sends stay
 * explicit, so these are detection heuristics, not actions.
 *
 * The candidate picker is pure: it maps a root file listing (from
 * `listWorkspaceFiles`, or nothing when the workspace cannot be listed) onto a
 * short list of suggestion ids. The copy for each id lives under
 * `home.suggestion.*`, so prompts stay localizable and the picker never
 * strings user-facing text together itself.
 */

/** The suggestion ids `pickHomeSuggestions` can return; copy key suffixes. */
export type HomeSuggestionId =
  | "readmeSummary"
  | "entrypoint"
  | "gitRecent"
  | "rustTests"
  | "nodeScripts"
  | "pythonLayout"
  | "goCommands"
  | "explore"
  | "bugHunt"
  | "docsGaps";

/** At most this many chips render — the row must stay a hint, not a menu. */
export const HOME_SUGGESTION_LIMIT = 3;

/**
 * Workspace-agnostic prompts, used when the root listing is empty, unknown,
 * or matches nothing specific. Every entry is a real task a coding agent can
 * attempt in any project; nothing here pretends to know files it has not seen.
 */
const GENERIC_SUGGESTIONS: readonly HomeSuggestionId[] = [
  "explore",
  "bugHunt",
  "docsGaps",
];

/** Lowercase basename of a listed path (listings may be nested for prefix ""). */
function basename(path: string): string {
  const normalized = path.replace(/[\\/]+$/, "");
  const index = Math.max(
    normalized.lastIndexOf("/"),
    normalized.lastIndexOf("\\"),
  );
  return normalized.slice(index + 1).toLowerCase();
}

/**
 * Pick up to {@link HOME_SUGGESTION_LIMIT} suggestion ids from the workspace
 * root's file names. Specific detections (manifest → its flavor) beat generic
 * ones, and the README prompt only appears when a README was actually listed —
 * the chip text must stay honest about what exists.
 */
export function pickHomeSuggestions(
  rootFilePaths: readonly string[],
): readonly HomeSuggestionId[] {
  const names = new Set(rootFilePaths.map(basename));

  const hasReadme = [...names].some((name) => name.startsWith("readme"));
  const hasCargo = names.has("cargo.toml");
  const hasPackageJson = names.has("package.json");
  const hasPyproject =
    names.has("pyproject.toml") ||
    names.has("requirements.txt") ||
    names.has("setup.py");
  const hasGoMod = names.has("go.mod");
  const hasGit = names.has(".git");

  const picked: HomeSuggestionId[] = [];
  const push = (id: HomeSuggestionId) => {
    if (picked.length < HOME_SUGGESTION_LIMIT && !picked.includes(id)) {
      picked.push(id);
    }
  };

  // A README is the strongest "summarize this" anchor regardless of language.
  if (hasReadme) {
    push("readmeSummary");
  }
  if (hasCargo) {
    push("rustTests");
    push("entrypoint");
  }
  if (hasPackageJson) {
    push("nodeScripts");
    push("entrypoint");
  }
  if (hasPyproject) {
    push("pythonLayout");
    push("entrypoint");
  }
  if (hasGoMod) {
    push("goCommands");
    push("entrypoint");
  }
  if (hasGit) {
    push("gitRecent");
  }

  // Top up with the workspace-agnostic set so the row is never a single chip
  // unless nothing at all applies.
  for (const id of GENERIC_SUGGESTIONS) {
    push(id);
  }
  return picked;
}
