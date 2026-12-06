import { describe, expect, it } from "vitest";

import type { components } from "../generated/api-types";
import { createWorkbenchApiClient } from "./product-client";

interface RecordedRequest {
  url: string;
  init?: RequestInit;
}

function harness() {
  const requests: RecordedRequest[] = [];
  const fetchImpl: typeof fetch = async (input, init) => {
    const url = String(input);
    requests.push({ url, init });
    if (url.endsWith("/raw")) {
      return new Response(new Blob(["raw"]), {
        status: 200,
        headers: { "content-type": "text/plain" },
      });
    }
    if (init?.method === "DELETE" && /\/skills\/|skill-drafts\/[^/]+$/u.test(url)) {
      return new Response(null, { status: 204 });
    }
    return new Response("{}", {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  };
  return {
    requests,
    client: createWorkbenchApiClient({ fetch: fetchImpl, apiToken: "test-token" }),
  };
}

describe("workbench Canvas routes", () => {
  it("uses scoped current/version/export routes and never widens ProductApiClient", async () => {
    const { client, requests } = harness();
    await client.listWorkspaceCanvases("workspace 1");
    await client.listSessionCanvases("session 1");
    await client.getCanvas("workspace 1", "canvas 1");
    await client.getCanvasVersion("workspace 1", "canvas 1", 2);
    await client.listCanvasVersions("workspace 1", "canvas 1");
    await client.getCanvasExport("workspace 1", "canvas 1", 2);
    await client.saveCanvasExport("workspace 1", "canvas 1", { version: 2 });

    expect(requests.map((request) => [request.init?.method ?? "GET", request.url])).toEqual([
      ["GET", "/api/product/workspaces/workspace%201/canvases"],
      ["GET", "/api/product/sessions/session%201/canvases"],
      ["GET", "/api/product/workspaces/workspace%201/canvases/canvas%201"],
      ["GET", "/api/product/workspaces/workspace%201/canvases/canvas%201/versions/2"],
      ["GET", "/api/product/workspaces/workspace%201/canvases/canvas%201/versions"],
      ["GET", "/api/product/workspaces/workspace%201/canvases/canvas%201/export?version=2"],
      ["POST", "/api/product/workspaces/workspace%201/canvases/canvas%201/export"],
    ]);
    expect(requests.at(-1)?.init?.body).toBe(JSON.stringify({ version: 2 }));
    expect(requests.every((request) =>
      new Headers(request.init?.headers).get("authorization") === "Bearer test-token"
    )).toBe(true);
    expect(() => client.getCanvasVersion("workspace", "canvas", 0)).toThrow(/positive integer/u);
    expect(() => client.getCanvasExport("workspace", "canvas", 0)).toThrow(/positive integer/u);
  });
});

describe("workbench Knowledge routes", () => {
  it("covers raw source I/O, pages, navigation, search, jobs, and settings", async () => {
    const { client, requests } = harness();
    await client.getKnowledgeDashboard("ws");
    await client.linkKnowledgeSource("ws", { path: "docs/a.md" });
    const bytes = new Blob(["source"]);
    await client.importKnowledgeSource("ws", bytes, {
      filename: "a.md",
      group_name: "docs",
      display_name: "A",
      path: "imports/a.md",
    });
    await client.replaceKnowledgeSourceContent("ws", "source 1", bytes);
    await client.updateKnowledgeSource("ws", "source 1", { display_name: "Renamed" });
    await client.deleteKnowledgeSource("ws", "source 1");
    await client.getKnowledgeSource("ws", "source 1");
    await client.downloadKnowledgeSource("ws", "source 1");
    await client.listKnowledgePages("ws", { limit: 20 });
    await client.getKnowledgePage("ws", "page 1");
    await client.moveKnowledgePage("ws", "page 1", { path: "wiki/page.md" });
    await client.getKnowledgeNavigation("ws");
    await client.searchKnowledge("ws", {
      q: "launch",
      tags_all: ["release", "approved"],
      tags_any: ["web"],
      source: ["source 1"],
      group: ["docs"],
      limit: 10,
    });
    await client.processKnowledge("ws", { source_ids: ["source 1"], group_name: "docs" });
    await client.listKnowledgeJobs("ws", { limit: 5 });
    await client.getKnowledgeJob("ws", "job 1");
    await client.resumeKnowledgeJob("ws", "job 1");
    await client.getKnowledgeSettings("ws");
    await client.setKnowledgeSettings("ws", { auto_enabled: true, interval_seconds: 60 });

    const imported = requests.find((request) => request.url.includes("/sources/import?"))!;
    expect(imported.init?.method).toBe("POST");
    expect(imported.init?.body).toBe(bytes);
    expect(new Headers(imported.init?.headers).get("content-type")).toBe("application/octet-stream");
    const importQuery = new URL(imported.url, "http://local").searchParams;
    expect(importQuery.get("filename")).toBe("a.md");
    expect(importQuery.get("group_name")).toBe("docs");
    expect(importQuery.get("display_name")).toBe("A");
    expect(importQuery.get("path")).toBe("imports/a.md");

    const replaced = requests.find((request) => request.url.includes("/content"))!;
    expect(replaced.init?.method).toBe("PUT");
    expect(replaced.init?.body).toBe(bytes);
    expect(requests.find((request) => request.url.endsWith("/raw"))).toBeDefined();
    const deleted = requests.find((request) =>
      request.init?.method === "DELETE" && request.url.includes("/knowledge/sources/")
    )!;
    expect(deleted.init?.body).toBeUndefined();

    const search = requests.find((request) => request.url.includes("/knowledge/search?"))!;
    const query = new URL(search.url, "http://local").searchParams;
    expect(query.get("q")).toBe("launch");
    expect(query.getAll("tags_all")).toEqual(["release", "approved"]);
    expect(query.getAll("tags_any")).toEqual(["web"]);
    expect(query.get("source")).toBe("source 1");
    expect(query.get("group")).toBe("docs");
    expect(query.get("limit")).toBe("10");
    expect(requests.find((request) => request.url.endsWith("/jobs/job%201/resume"))?.init?.method).toBe("POST");
  });

  it("requests independent graph continuation cursors and the bounded link limit", async () => {
    const { client, requests } = harness();
    await client.getKnowledgePageLinks("workspace 1", "page 1", {
      outgoing_after: "target 1",
      unresolved_outgoing_after: "missing 1",
      backlinks_after: "source 1",
      limit: 128,
    });
    const request = requests[0]!;
    expect(request.init?.method ?? "GET").toBe("GET");
    expect(request.url).toBe(
      "/api/product/workspaces/workspace%201/knowledge/pages/page%201/links?outgoing_after=target+1&unresolved_outgoing_after=missing+1&backlinks_after=source+1&limit=128",
    );
  });

  it("gets and whole-set replaces watch directories, including an empty disable list", async () => {
    const { client, requests } = harness();
    const controller = new AbortController();
    await client.getKnowledgeWatchDirectories("workspace 1", { signal: controller.signal });
    await client.setKnowledgeWatchDirectories("workspace 1", { paths: [] });

    expect(requests.map((request) => [request.init?.method ?? "GET", request.url])).toEqual([
      ["GET", "/api/product/workspaces/workspace%201/knowledge/watch-directories"],
      ["PUT", "/api/product/workspaces/workspace%201/knowledge/watch-directories"],
    ]);
    expect(requests[0]?.init?.signal).toBe(controller.signal);
    expect(requests[1]?.init?.body).toBe(JSON.stringify({ paths: [] }));
  });
});

describe("workbench Skill routes", () => {
  it("covers managed Skills, drafts, and run-qualified snapshots", async () => {
    const { client, requests } = harness();
    const write: components["schemas"]["ProductSkillWriteRequest"] = {
      scope: "workspace",
      name: "review",
      description: "Review",
      body: "Body",
    };
    const bundle: components["schemas"]["ProductSkillBundle"] = {
      name: "draft",
      description: "Draft",
      body: "Body",
    };
    await client.listSkills("ws");
    await client.createSkill("ws", write);
    await client.importSkill("ws", write);
    await client.getSkill("ws", "workspace", "review");
    await client.updateSkill("ws", "workspace", "review", write);
    await client.deleteSkill("ws", "workspace", "review");
    await client.setSkillEnabled("ws", "workspace", "review", { enabled: false });
    await client.listSkillDrafts("session 1");
    await client.createSkillDraft("session 1", bundle);
    await client.getSkillDraft("draft 1");
    await client.updateSkillDraft("draft 1", bundle);
    await client.deleteSkillDraft("draft 1");
    await client.saveSkillDraft("draft 1", { scope: "workspace", enable: true, overwrite: false });
    await client.listSkillSnapshots("session 1", { runId: "run 1" });
    await client.getSkillSnapshot("session 1", "workspace:review", { runId: "run 1" });

    expect(requests.map((request) => request.url)).toEqual(expect.arrayContaining([
      "/api/product/workspaces/ws/skills",
      "/api/product/workspaces/ws/skills/import",
      "/api/product/workspaces/ws/skills/workspace/review",
      "/api/product/workspaces/ws/skills/workspace/review/enabled",
      "/api/product/sessions/session%201/skill-drafts",
      "/api/product/skill-drafts/draft%201",
      "/api/product/skill-drafts/draft%201/save",
      "/api/product/sessions/session%201/skill-snapshots?run_id=run+1",
      "/api/product/sessions/session%201/skill-snapshots/workspace%3Areview?run_id=run+1",
    ]));
    expect(requests.find((request) => request.url.endsWith("/enabled"))?.init?.method).toBe("PUT");
    expect(requests.find((request) => request.url.endsWith("/save"))?.init?.method).toBe("POST");
  });
});
