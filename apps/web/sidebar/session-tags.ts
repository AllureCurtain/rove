import type { SessionRecord } from "../state/product-types";
import {
  MAX_PRODUCT_SESSION_TAGS_PER_SESSION,
  normalizeSessionTag,
} from "../product/product-api-types";

/**
 * U13 session-tag model.
 *
 * Two decisions are load bearing:
 *
 * 1. The stored set is a **whole-set replace**, so every edit helper returns
 *    the complete next array — never a diff. The server re-normalizes what it
 *    receives, and the client's helpers normalize before the call so the
 *    request body already matches what will be stored.
 * 2. Tags the rail shows come from the catalog projection (`SessionRecord.tags`),
 *    which the server fills on every listing. The client never keeps a
 *    second copy in localStorage or a derived store — a session's tag set is
 *    durable product state, owned by the ProductStore.
 */

/**
 * Every distinct tag carried by at least one session, sorted. The rail's
 * filter strip reads this once per catalog change.
 */
export function collectSessionTags(sessions: readonly SessionRecord[]): string[] {
  const seen = new Set<string>();
  for (const session of sessions) {
    for (const tag of session.tags) {
      seen.add(tag);
    }
  }
  return [...seen].sort();
}

/**
 * Does the session pass the active tag filter? `null` (no filter) admits every
 * session; a set tag admits only sessions carrying it. Archived sessions are
 * not special-cased — the group layout decides where they render.
 */
export function sessionMatchesTagFilter(
  session: SessionRecord,
  filterTag: string | null,
): boolean {
  return filterTag === null || session.tags.includes(filterTag);
}

/** Remove one tag, preserving stored order. A no-op returns the same array. */
export function removeSessionTag(tags: readonly string[], tag: string): string[] {
  return tags.filter((item) => item !== tag);
}

/**
 * Add one raw tag candidate to the set. Returns `null` when the candidate
 * cannot produce a stored tag (blank, over-long, control characters, already
 * present after normalization, or the set is at the 32-tag ceiling) so the
 * editor can leave the input untouched instead of silently dropping it.
 */
export function addSessionTag(
  tags: readonly string[],
  candidate: string,
): string[] | null {
  const tag = normalizeSessionTag(candidate);
  if (tag === null) {
    return null;
  }
  if (tags.includes(tag)) {
    return null;
  }
  if (tags.length >= MAX_PRODUCT_SESSION_TAGS_PER_SESSION) {
    return null;
  }
  return [...tags, tag];
}

/**
 * Merge one tag into every listed set (bulk add-tag). Sessions already
 * carrying the tag — or at the per-session ceiling — keep their set, so the
 * caller only writes the sessions whose set actually changes.
 */
export function bulkAddTagSets(
  sessions: readonly SessionRecord[],
  sessionIds: ReadonlySet<string>,
  candidate: string,
): Array<{ sessionId: string; tags: string[] }> {
  const tag = normalizeSessionTag(candidate);
  if (tag === null) {
    return [];
  }
  const writes: Array<{ sessionId: string; tags: string[] }> = [];
  for (const session of sessions) {
    if (!sessionIds.has(session.id)) {
      continue;
    }
    const next = addSessionTag(session.tags, tag);
    if (next !== null) {
      writes.push({ sessionId: session.id, tags: next });
    }
  }
  return writes;
}

/**
 * The overlay's row predicate: the search box matches title (substring,
 * case-insensitive) and the optional tag chip requires the session to carry it.
 * Both must hold.
 */
export function manageSessionsFilter(
  session: SessionRecord,
  query: string,
  filterTag: string | null,
): boolean {
  const normalized = query.trim().toLocaleLowerCase();
  if (normalized && !session.title.toLocaleLowerCase().includes(normalized)) {
    return false;
  }
  return sessionMatchesTagFilter(session, filterTag);
}
