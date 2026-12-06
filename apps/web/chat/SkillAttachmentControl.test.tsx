// @vitest-environment jsdom
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ProductSkillView } from "../product/product-api-types";
import { CopyProvider } from "../copy/CopyProvider";
import { SkillAttachmentControl } from "./SkillAttachmentControl";

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

function skill(
  skillRef: string,
  overrides: Partial<ProductSkillView> = {},
): ProductSkillView {
  const name = skillRef.split(":")[1]!;
  return {
    skill_ref: skillRef,
    enabled: true,
    resources: [],
    summary: {
      skill_ref: skillRef,
      name,
      title: name.replaceAll("-", " "),
      description: `${name} description`,
      version: "1.2.0",
      trust: skillRef.startsWith("workspace:") ? "workspace_trusted" : "operator",
      source_path: `/private/${name}/SKILL.md`,
      content_hash: `hash-${name}`,
      tags: [],
      references: [],
      eligible: true,
      ineligibility_codes: [],
    },
    ...overrides,
  };
}

const SKILLS = [
  skill("global:source-review"),
  skill("workspace:local-research"),
  skill("global:disabled", {
    enabled: false,
    blocked_reason: "disabled by operator",
    summary: {
      ...skill("global:disabled").summary!,
      eligible: false,
      ineligibility_codes: ["disabled"],
    },
  }),
  skill("workspace:untrusted", {
    blocked_reason: "project_trust_required: grant workspace_instructions",
    summary: {
      ...skill("workspace:untrusted").summary!,
      eligible: false,
      ineligibility_codes: ["project_trust_required"],
    },
  }),
];

async function renderControl(
  initialRefs: string[] = [],
  availableSkills: ProductSkillView[] = SKILLS,
) {
  const listSkills = vi.fn(async () => ({
    workspace_id: "workspace-1",
    skills: availableSkills,
  }));
  const onChange = vi.fn();
  const client = { listSkills };
  function Harness() {
    const [refs, setRefs] = useState(initialRefs);
    return (
      <CopyProvider>
        <SkillAttachmentControl
          workspaceId="workspace-1"
          skillRefs={refs}
          onSkillRefsChange={(next) => {
            onChange(next);
            setRefs(next);
          }}
          client={{ listSkills }}
        />
      </CopyProvider>
    );
  }
  await act(async () => root.render(<Harness />));
  expect(listSkills).toHaveBeenCalledWith("workspace-1", {
    signal: expect.any(AbortSignal),
  });
  return { listSkills, onChange };
}

function select() {
  return container.querySelector<HTMLSelectElement>("select")!;
}

async function choose(ref: string) {
  const option = container.querySelector<HTMLOptionElement>(`option[value="${ref}"]`)!;
  option.selected = true;
  await act(async () => {
    select().dispatchEvent(new Event("change", { bubbles: true }));
  });
}

describe("SkillAttachmentControl", () => {
  it("loads grouped metadata only and exposes enabled, eligible and trust blockers", async () => {
    const { listSkills } = await renderControl();
    expect(listSkills).toHaveBeenCalledTimes(1);
    expect(select().multiple).toBe(true);
    expect(select().disabled).toBe(false);
    expect(select().labels?.[0]?.textContent).toBe("挂载 Skills");
    expect([...container.querySelectorAll("optgroup")].map((group) => group.label)).toEqual([
      "全局 Skills",
      "工作区 Skills",
    ]);
    const enabled = container.querySelector<HTMLOptionElement>('option[value="global:source-review"]')!;
    expect(enabled.disabled).toBe(false);
    expect(enabled.textContent).toContain("v1.2.0");
    expect(enabled.textContent).toContain("operator");
    const disabled = container.querySelector<HTMLOptionElement>('option[value="global:disabled"]')!;
    expect(disabled.disabled).toBe(true);
    expect(disabled.textContent).toContain("disabled by operator");
    const untrusted = container.querySelector<HTMLOptionElement>('option[value="workspace:untrusted"]')!;
    expect(untrusted.disabled).toBe(true);
    expect(untrusted.textContent).toContain("信任受阻：project_trust_required");
  });

  it("advertises and enforces the runtime ceiling of eight selected Skills", async () => {
    const nineSkills = Array.from(
      { length: 9 },
      (_, index) => skill(`global:skill-${index}`),
    );
    const { onChange } = await renderControl([], nineSkills);
    expect(container.textContent).toContain("0/8");
    await act(async () => {
      for (const option of container.querySelectorAll<HTMLOptionElement>("option")) {
        option.selected = true;
      }
      select().dispatchEvent(new Event("change", { bubbles: true }));
    });
    expect(onChange).not.toHaveBeenCalled();
    expect(container.textContent).toContain("最多选择 8 个 Skills。");
  });

  it("refuses a programmatic attempt to attach a trust-blocked option", async () => {
    const { onChange } = await renderControl();
    await choose("workspace:untrusted");
    expect(onChange).not.toHaveBeenCalled();
    expect(container.textContent).toContain("workspace:untrusted 已被阻止");
  });

  it("attaches, switches and removes refs with selected metadata chips", async () => {
    const { onChange } = await renderControl();
    await choose("workspace:local-research");
    expect(onChange).toHaveBeenLastCalledWith(["workspace:local-research"]);
    expect(container.textContent).toContain("workspace:local-research");
    expect(container.textContent).toContain("v1.2.0 · workspace_trusted");

    await choose("global:source-review");
    expect(onChange).toHaveBeenLastCalledWith([
      "global:source-review",
      "workspace:local-research",
    ]);
    await act(async () => {
      container.querySelector<HTMLButtonElement>(
        'button[aria-label="移除 Skill workspace:local-research"]',
      )!.click();
    });
    expect(onChange).toHaveBeenLastCalledWith(["global:source-review"]);
    expect(container.querySelector('button[aria-label="移除 Skill workspace:local-research"]')).toBeNull();
  });

  it("keeps a previously selected now-blocked ref visible and removable", async () => {
    await renderControl(["workspace:untrusted"]);
    expect(container.textContent).toContain("信任受阻：project_trust_required");
    expect(
      container.querySelector('button[aria-label="移除 Skill workspace:untrusted"]'),
    ).not.toBeNull();
  });
});
