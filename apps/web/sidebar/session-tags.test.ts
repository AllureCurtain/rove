import { describe, expect, it } from "vitest";

import {
  MAX_PRODUCT_SESSION_TAGS_PER_SESSION,
} from "../product/product-api-types";
import type { SessionRecord } from "../state/product-types";
import {
  addSessionTag,
  bulkAddTagSets,
  collectSessionTags,
  manageSessionsFilter,
  removeSessionTag,
  sessionMatchesTagFilter,
} from "./session-tags";

function session(
  id: string,
  tags: string[],
  overrides: Partial<SessionRecord> = {},
): SessionRecord {
  return {
    id,
    workspaceId: "ws",
    title: id,
    createdAt: "2026-10-01T00:00:00Z",
    updatedAt: "2026-10-01T00:00:00Z",
    status: "idle",
    archived: false,
    hasDurableTurn: false,
    tags,
    ...overrides,
  };
}

describe("collectSessionTags", () => {
  it("unions every tag across sessions, deduped and sorted", () => {
    const tags = collectSessionTags([
      session("a", ["urgent", "review"]),
      session("b", ["review"]),
      session("c", []),
    ]);
    expect(tags).toEqual(["review", "urgent"]);
  });
});

describe("sessionMatchesTagFilter", () => {
  it("admits everything without a filter and only carriers with one", () => {
    const tagged = session("a", ["review"]);
    const untagged = session("b", []);
    expect(sessionMatchesTagFilter(tagged, null)).toBe(true);
    expect(sessionMatchesTagFilter(untagged, null)).toBe(true);
    expect(sessionMatchesTagFilter(tagged, "review")).toBe(true);
    expect(sessionMatchesTagFilter(untagged, "review")).toBe(false);
    expect(sessionMatchesTagFilter(tagged, "urgent")).toBe(false);
  });
});

describe("addSessionTag", () => {
  it("normalizes the candidate before adding", () => {
    expect(addSessionTag([], "  Review  ")).toEqual(["review"]);
    expect(addSessionTag(["review"], "Urgent")).toEqual(["review", "urgent"]);
  });

  it("rejects blank, duplicate, over-long and control-character candidates", () => {
    expect(addSessionTag([], "   ")).toBeNull();
    expect(addSessionTag(["review"], " REVIEW ")).toBeNull();
    expect(addSessionTag([], "x".repeat(65))).toBeNull();
    expect(addSessionTag([], "bad\ttag")).toBeNull();
    expect(addSessionTag([], "bad\u007ftag")).toBeNull();
  });

  it("refuses a 33rd tag — the store ceiling applies to the whole set", () => {
    const full = Array.from(
      { length: MAX_PRODUCT_SESSION_TAGS_PER_SESSION },
      (_, index) => `tag-${index}`,
    );
    expect(addSessionTag(full, "one-more")).toBeNull();
    expect(full).toHaveLength(32);
  });
});

describe("removeSessionTag", () => {
  it("drops exactly one tag", () => {
    expect(removeSessionTag(["review", "urgent"], "review")).toEqual(["urgent"]);
    expect(removeSessionTag(["review"], "missing")).toEqual(["review"]);
  });
});

describe("bulkAddTagSets", () => {
  it("only writes the selected sessions whose set actually changes", () => {
    const sessions = [
      session("a", []),
      session("b", ["review"]),
      session("c", []),
    ];
    const writes = bulkAddTagSets(sessions, new Set(["a", "b", "c"]), "Review");
    expect(writes).toEqual([
      { sessionId: "a", tags: ["review"] },
      { sessionId: "c", tags: ["review"] },
    ]);
  });

  it("ignores unselected sessions and malformed candidates", () => {
    const sessions = [session("a", []), session("b", [])];
    expect(bulkAddTagSets(sessions, new Set(["a"]), "  ")).toEqual([]);
    expect(
      bulkAddTagSets(sessions, new Set(["a"]), "ok").map((w) => w.sessionId),
    ).toEqual(["a"]);
  });
});

describe("manageSessionsFilter", () => {
  it("requires both the title query and the tag to match", () => {
    const row = session("a", ["review"], { title: "Fix the ledger" });
    expect(manageSessionsFilter(row, "ledger", "review")).toBe(true);
    expect(manageSessionsFilter(row, "LEDGER", "review")).toBe(true);
    expect(manageSessionsFilter(row, "ledger", "urgent")).toBe(false);
    expect(manageSessionsFilter(row, "other", "review")).toBe(false);
    expect(manageSessionsFilter(row, "", "review")).toBe(true);
    expect(manageSessionsFilter(row, "  ", null)).toBe(true);
  });
});
