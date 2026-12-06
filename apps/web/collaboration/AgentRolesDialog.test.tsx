// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { RoveApiError } from "../lib/rove-client";
import type {
  AgentRole,
  AgentRoleInput,
} from "../product/collaboration-client";
import { AgentRolesDialog } from "./AgentRolesDialog";

const api = vi.hoisted(() => ({
  listAgentRoles: vi.fn(),
  createAgentRole: vi.fn(),
  updateAgentRole: vi.fn(),
  listSkills: vi.fn(),
}));

vi.mock("../product/collaboration-client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../product/collaboration-client")>()),
  listAgentRoles: api.listAgentRoles,
  createAgentRole: api.createAgentRole,
  updateAgentRole: api.updateAgentRole,
}));

vi.mock("../product/product-client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../product/product-client")>()),
  createWorkbenchApiClient: () => ({ listSkills: api.listSkills }),
}));

let container: HTMLDivElement;
let root: Root;
let roles: AgentRole[];

const BASE_ROLE: AgentRole = {
  id: "role-review",
  name: "Reviewer",
  description: "Review changes",
  instructions: "Inspect the diff",
  profile_id: null,
  model: null,
  capabilities: ["files.read", "skills"],
  skill_refs: ["global:source-review"],
  max_steps: 16,
  revision: 1,
  created_at: "2026-01-01T00:00:00Z",
  updated_at: "2026-01-01T00:00:00Z",
};

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  roles = [
    BASE_ROLE,
    {
      ...BASE_ROLE,
      id: "role-research",
      name: "Researcher",
      revision: 4,
      skill_refs: ["workspace:local-research"],
    },
  ];
  api.listAgentRoles.mockReset();
  api.listAgentRoles.mockImplementation(async () => ({ roles }));
  api.createAgentRole.mockReset();
  api.updateAgentRole.mockReset();
  api.updateAgentRole.mockImplementation(async (id: string, input: AgentRoleInput) => {
    const previous = roles.find((role) => role.id === id)!;
    return {
      ...previous,
      ...input,
      id,
      revision: previous.revision + 1,
      updated_at: "2026-01-02T00:00:00Z",
    };
  });
  api.listSkills.mockReset();
  api.listSkills.mockResolvedValue({
    workspace_id: "workspace-1",
    skills: [
      metadata("global:source-review", "1.0.0"),
      metadata("workspace:local-research", "2.1.0"),
    ],
  });
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

function metadata(ref: string, version: string) {
  const name = ref.split(":")[1]!;
  return {
    skill_ref: ref,
    enabled: true,
    resources: [],
    summary: {
      skill_ref: ref,
      name,
      title: name,
      description: `${name} metadata`,
      version,
      trust: ref.startsWith("workspace:") ? "workspace_trusted" : "operator",
      source_path: `/private/${name}/SKILL.md`,
      content_hash: `hash-${name}`,
      tags: [],
      references: [],
      eligible: true,
      ineligibility_codes: [],
    },
  };
}

async function renderDialog() {
  await act(async () => {
    root.render(
      <CopyProvider>
        <AgentRolesDialog workspaceId="workspace-1" onClose={() => {}} />
      </CopyProvider>,
    );
  });
}

async function editRole(name: string) {
  const button = [...container.querySelectorAll<HTMLButtonElement>(".collaboration-role-row")]
    .find((candidate) => candidate.textContent?.includes(name));
  if (!button) throw new Error(`Missing role ${name}`);
  await act(async () => button.click());
}

async function save() {
  const button = [...container.querySelectorAll<HTMLButtonElement>('button[type="submit"]')]
    .find((candidate) => candidate.textContent?.match(/保存新版本|创建角色/));
  if (!button) throw new Error("Missing save button");
  await act(async () => button.click());
}

function selectedSkillText(): string {
  return container.querySelector(".skill-attachment-control__selected")?.textContent ?? "";
}

describe("AgentRolesDialog Skill bindings", () => {
  it("saves two different role snapshots with their own refs and CAS revisions", async () => {
    await renderDialog();
    await editRole("Reviewer");
    expect(selectedSkillText()).toContain("global:source-review");
    expect(selectedSkillText()).toContain("v1.0.0 · operator");
    await save();
    const first = api.updateAgentRole.mock.calls[0]!;
    expect(first[0]).toBe("role-review");
    expect(first[1]).toMatchObject({
      skill_refs: ["global:source-review"],
      expected_revision: 1,
      capabilities: ["files.read", "skills"],
    });
    expect(first[1]).not.toHaveProperty("source_path");
    expect(first[1]).not.toHaveProperty("body");
    expect(JSON.stringify(first[1])).not.toContain("/private/");

    await editRole("Researcher");
    expect(selectedSkillText()).toContain("workspace:local-research");
    expect(selectedSkillText()).not.toContain("global:source-review");
    expect(selectedSkillText()).toContain("v2.1.0 · workspace_trusted");
    await save();
    const second = api.updateAgentRole.mock.calls[1]!;
    expect(second[0]).toBe("role-research");
    expect(second[1]).toMatchObject({
      skill_refs: ["workspace:local-research"],
      expected_revision: 4,
    });
  });

  it("requires an explicit skills choice and never grants shell or file writes", async () => {
    roles = [{
      ...BASE_ROLE,
      capabilities: ["files.read"],
    }];
    await renderDialog();
    await editRole("Reviewer");
    const required = container.querySelector('[data-required-for-skills="true"]');
    expect(required?.textContent).toContain("绑定 Skill 所必需");
    await save();
    expect(api.updateAgentRole).not.toHaveBeenCalled();
    expect(container.textContent).toContain("必须明确勾选 skills");
    expect(container.textContent).toContain("不会自动授予 shell 或文件权限");

    const checkbox = required?.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    await act(async () => checkbox.click());
    await save();
    const input = api.updateAgentRole.mock.calls[0]![1];
    expect(input.capabilities).toEqual(["files.read", "skills"]);
    expect(input.capabilities).not.toContain("shell");
    expect(input.capabilities).not.toContain("files.write");
    expect(input.skill_refs).toEqual(["global:source-review"]);
  });

  it("loads legacy empty roles and submits an explicit empty binding", async () => {
    const { skill_refs: _omitted, ...legacy } = BASE_ROLE;
    roles = [{ ...(legacy as AgentRole), capabilities: ["files.read"] }];
    await renderDialog();
    await editRole("Reviewer");
    expect(container.querySelector(".skill-attachment-control__selected")).toBeNull();
    await save();
    expect(api.updateAgentRole.mock.calls[0]![1]).toMatchObject({
      skill_refs: [],
      expected_revision: 1,
      capabilities: ["files.read"],
    });
  });

  it("preserves conflict handling and reloads the latest CAS revision", async () => {
    api.updateAgentRole.mockRejectedValueOnce(
      new RoveApiError(409, "product_revision_conflict", "stale revision"),
    );
    await renderDialog();
    await editRole("Reviewer");
    await save();
    expect(container.textContent).toContain("保存冲突");
    expect(container.textContent).toContain("revision 1");
    expect(container.querySelector<HTMLButtonElement>('button[type="submit"]')!.disabled).toBe(true);

    roles = [{ ...BASE_ROLE, revision: 2, description: "Latest server role" }];
    const reload = [...container.querySelectorAll<HTMLButtonElement>("button")]
      .find((button) => button.textContent?.includes("载入最新版本"))!;
    await act(async () => reload.click());
    expect(container.textContent).toContain("已载入 revision 2");
    expect(container.textContent).not.toContain("保存冲突");
    await save();
    expect(api.updateAgentRole.mock.calls.at(-1)![1].expected_revision).toBe(2);
  });
});
