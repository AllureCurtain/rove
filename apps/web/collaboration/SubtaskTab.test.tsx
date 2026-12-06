import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import type { AgentRole } from "../product/collaboration-client";
import { RoleSkillSnapshot } from "./SubtaskTab";

const role: AgentRole = {
  id: "role-1",
  name: "Reviewer",
  description: "Review",
  instructions: "Read only",
  profile_id: null,
  model: null,
  capabilities: ["files.read", "skills"],
  skill_refs: ["global:source-review"],
  max_steps: 16,
  revision: 3,
  created_at: "2026-01-01T00:00:00Z",
  updated_at: "2026-01-01T00:00:00Z",
};

describe("SubtaskTab role Skill snapshot", () => {
  it("renders two different frozen bindings with their role revision", () => {
    const first = renderToStaticMarkup(<RoleSkillSnapshot role={role} />);
    const second = renderToStaticMarkup(
      <RoleSkillSnapshot
        role={{
          ...role,
          id: "role-2",
          name: "Researcher",
          revision: 9,
          skill_refs: ["workspace:local-research", "global:source-review"],
        }}
      />,
    );
    expect(first).toContain("global:source-review");
    expect(first).toContain("Reviewer@");
    expect(first).toContain("v3");
    expect(first).not.toContain("workspace:local-research");
    expect(second).toContain("workspace:local-research");
    expect(second).toContain("Researcher@");
    expect(second).toContain("v9");
    expect(second).toContain("后续修改不会改变");
  });

  it("renders a legacy role fixture without skill_refs as explicitly unbound", () => {
    const { skill_refs: _omitted, ...legacy } = role;
    const html = renderToStaticMarkup(<RoleSkillSnapshot role={legacy as AgentRole} />);
    expect(html).toContain("此角色快照未绑定 Skill");
    expect(html).not.toContain("global:source-review");
  });
});
