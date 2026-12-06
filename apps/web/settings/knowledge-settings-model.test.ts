import { describe, expect, it } from "vitest";

import {
  buildKnowledgeTree,
  canResumeKnowledgeJob,
  collectKnowledgeTags,
  groupKnowledgeSources,
  hasActiveKnowledgeJobs,
  isKnowledgeLogicalPath,
  knowledgeErrorLabel,
  parseKnowledgeIntervalSeconds,
  parseKnowledgeWatchDirectories,
  upsertKnowledgeJob,
  type KnowledgeJobDetail,
  type KnowledgePageDescriptor,
  type KnowledgeSourceGroupView,
  type KnowledgeSourceView,
} from "./knowledge-settings-model";

function source(id: string, groupName: string, path = `${id}.md`): KnowledgeSourceView {
  return {
    dirty: true,
    failure: null,
    source: {
      source_id: id,
      workspace_id: "ws-1",
      group_name: groupName,
      display_name: id,
      storage_kind: "managed",
      path,
      format: "markdown",
      media_kind: "document",
      sha256: `sha256:${id}`,
      byte_size: 10,
      current_revision: 1,
      current_hash: `sha256:${id}`,
      processed_revision: null,
      processed_hash: null,
      status: "pending",
      parser: "markdown",
      created_at: "2026-12-01T00:00:00Z",
      updated_at: "2026-12-01T00:00:00Z",
    },
  };
}

function group(name: string, sources: KnowledgeSourceView[]): KnowledgeSourceGroupView {
  return {
    group: {
      workspace_id: "ws-1",
      group_name: name,
      display_name: name,
      created_at: "2026-12-01T00:00:00Z",
      updated_at: "2026-12-01T00:00:00Z",
    },
    sources,
  };
}

function page(pageId: string, path: string, key = pageId): KnowledgePageDescriptor {
  return {
    page_id: pageId,
    key,
    title: `Title ${pageId}`,
    summary: "Summary",
    path,
    tags: key === "a" ? ["alpha", "shared"] : ["beta", "shared"],
    source_ids: ["source-a"],
    section: "Guides",
    revision: 1,
    updated_at: "2026-12-01T00:00:00Z",
  };
}

function job(status: KnowledgeJobDetail["job"]["status"], itemStatuses: KnowledgeJobDetail["items"][number]["status"][]): KnowledgeJobDetail {
  return {
    job: {
      job_id: "job-a",
      workspace_id: "ws-1",
      status,
      total_items: itemStatuses.length,
      finished_items: itemStatuses.filter((item) => item === "done").length,
      created_at: "2026-12-01T00:00:00Z",
      updated_at: "2026-12-01T00:00:00Z",
    },
    items: itemStatuses.map((status, index) => ({
      item_id: `item-${index}`,
      job_id: "job-a",
      source_id: `source-${index}`,
      source_revision: 1,
      source_hash: `sha256:${index}`,
      status,
      attempt_count: 1,
      created_at: "2026-12-01T00:00:00Z",
      updated_at: "2026-12-01T00:00:00Z",
    })),
    attempts: [],
  };
}

describe("knowledge settings model", () => {
  it("regroups by authoritative source group and preserves empty groups", () => {
    const result = groupKnowledgeSources([
      group("zeta", [source("b", "alpha"), source("a", "zeta")]),
      group("alpha", [source("c", "alpha")]),
      group("empty", []),
    ]);

    expect(result.map((entry) => entry.group.group_name)).toEqual(["alpha", "empty", "zeta"]);
    expect(result[0].sources.map((entry) => entry.source.source_id)).toEqual(["b", "c"]);
    expect(result[1].sources).toEqual([]);
    expect(result[2].sources.map((entry) => entry.source.source_id)).toEqual(["a"]);
  });

  it("builds nested logical paths while retaining stable page IDs", () => {
    const tree = buildKnowledgeTree([
      page("b", "guides/nested/b.md"),
      page("a", "guides/a.md"),
      page("root", "readme.md"),
    ]);

    expect(tree.map((node) => node.name)).toEqual(["guides", "readme.md"]);
    expect(tree[0].children.map((node) => node.path)).toEqual(["guides/a.md", "guides/nested"]);
    expect(tree[0].children[0].pages[0].page_id).toBe("a");
    expect(tree[0].children[1].children[0].pages[0].page_id).toBe("b");
    expect(tree[1].pages[0].page_id).toBe("root");
    expect(collectKnowledgeTags([page("a", "a.md"), page("b", "b.md")])).toEqual([
      "alpha", "beta", "shared",
    ]);
  });

  it("validates the API interval and portable logical paths", () => {
    expect(parseKnowledgeIntervalSeconds("15")).toBe(15);
    expect(parseKnowledgeIntervalSeconds("86400")).toBe(86_400);
    for (const invalid of ["", "14", "86401", "1.5", "-1", "1e3", "abc"]) {
      expect(parseKnowledgeIntervalSeconds(invalid)).toBeNull();
    }
    for (const valid of ["docs/guide.md", "资料/页面.md", "a/b/c.txt"]) {
      expect(isKnowledgeLogicalPath(valid)).toBe(true);
    }
    for (const invalid of ["", "/tmp/a", "../a", "a//b", "a/./b", "a\\b", "C:/a", " a "]) {
      expect(isKnowledgeLogicalPath(invalid)).toBe(false);
    }
  });

  it("parses optional watch directories without broadening an empty configuration", () => {
    expect(parseKnowledgeWatchDirectories("")).toEqual({ ok: true, directories: [] });
    expect(parseKnowledgeWatchDirectories("docs, references/guide\ndocs\n资料")).toEqual({
      ok: true,
      directories: ["docs", "references/guide", "资料"],
    });
    for (const invalid of ["../outside", "/absolute", "C:/work", "docs//nested", "docs\\nested"]) {
      expect(parseKnowledgeWatchDirectories(invalid).ok).toBe(false);
    }
    const sixtyFour = Array.from({ length: 64 }, (_, index) => `dir-${index}`).join("\n");
    expect(parseKnowledgeWatchDirectories(sixtyFour).ok).toBe(true);
    expect(parseKnowledgeWatchDirectories(`${sixtyFour}\noverflow`).ok).toBe(false);
  });

  it("polls only active jobs and resumes only incomplete eligible batches", () => {
    expect(hasActiveKnowledgeJobs([job("done", ["done"])])).toBe(false);
    expect(hasActiveKnowledgeJobs([job("queued", ["queued"])])).toBe(true);
    expect(hasActiveKnowledgeJobs([job("running", ["done", "running"])])).toBe(true);
    expect(canResumeKnowledgeJob(job("done", ["done"]))).toBe(false);
    expect(canResumeKnowledgeJob(job("running", ["running"]))).toBe(false);
    expect(canResumeKnowledgeJob(job("failed", ["done"]))).toBe(false);
    const resumable = job("interrupted", ["done", "interrupted"]);
    expect(canResumeKnowledgeJob(resumable)).toBe(true);
    expect(resumable.items.map((item) => item.status)).toEqual(["done", "interrupted"]);
  });

  it("upserts durable no-op jobs and exposes stable extraction errors", () => {
    const original = job("done", []);
    const next = { ...original, job: { ...original.job, status: "failed" as const } };
    expect(upsertKnowledgeJob([], original)).toHaveLength(1);
    expect(upsertKnowledgeJob([original], next)[0].job.status).toBe("failed");
    expect(knowledgeErrorLabel("corrupt_pdf")).toContain("损坏");
    expect(knowledgeErrorLabel("no_extractable_text")).toContain("文本");
    expect(knowledgeErrorLabel("encrypted_pdf")).toContain("加密");
  });
});
