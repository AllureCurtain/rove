// @vitest-environment jsdom
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { createComposerDraftStore } from "../state/composer-draft-store";
import type {
  ProductMessageAttachmentRequest,
  ProductMessageDelivery,
} from "../product/product-api-types";
import { Composer, type ComposerSendOptions } from "./Composer";

const listSkills = vi.hoisted(() => vi.fn());
vi.mock("../product/product-client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../product/product-client")>()),
  createWorkbenchApiClient: () => ({ listSkills }),
}));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  listSkills.mockReset();
  listSkills.mockResolvedValue({
    workspace_id: "workspace-1",
    skills: [{
      skill_ref: "global:source-review",
      enabled: true,
      resources: [],
      summary: {
        skill_ref: "global:source-review",
        name: "source-review",
        title: "Source review",
        description: "Review method",
        version: "2.0.0",
        trust: "operator",
        source_path: "/private/SKILL.md",
        content_hash: "hash",
        tags: [],
        references: [],
        eligible: true,
        ineligibility_codes: [],
      },
    }],
  });
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

const IDENTITY = { workspaceId: "workspace-1", productSessionId: "session-1" };

async function renderComposer({
  accepted = true,
  initialRefs = ["global:source-review"],
  sendPaused = false,
  onDistillSession,
}: {
  accepted?: boolean;
  initialRefs?: string[];
  sendPaused?: boolean;
  onDistillSession?: () => Promise<boolean>;
} = {}) {
  const store = createComposerDraftStore();
  store.setText(IDENTITY, "review this change");
  const onSend = vi.fn(async (
    _message: string,
    _attachments: ProductMessageAttachmentRequest[],
    _delivery?: ProductMessageDelivery,
    _options?: ComposerSendOptions,
  ) => accepted);
  const skillChanges = vi.fn();
  function Harness({ paused }: { paused: boolean }) {
    const [refs, setRefs] = useState(initialRefs);
    return (
      <CopyProvider>
        <Composer
          draftBinding={{ store, ...IDENTITY }}
          workspaceId="workspace-1"
          skillRefs={refs}
          onSkillRefsChange={(next) => {
            skillChanges(next);
            setRefs(next);
          }}
          onDistillSession={onDistillSession}
          disabled={false}
          sendPaused={paused}
          busy={false}
          error={null}
          profiles={[]}
          modelConfig={null}
          modelConfigSaving={false}
          onSend={onSend}
          onCancel={() => {}}
          onLoadProviderModels={async () => ({ profile_id: "fixture", models: [] })}
          onModelConfigChange={async () => true}
          controlError={null}
        />
      </CopyProvider>
    );
  }
  await act(async () => root.render(<Harness paused={sendPaused} />));
  return {
    store,
    onSend,
    skillChanges,
    setSendPaused: async (paused: boolean) => {
      await act(async () => root.render(<Harness paused={paused} />));
    },
  };
}

async function submit() {
  await act(async () => {
    container.querySelector<HTMLButtonElement>('[data-slot="send"]')!.click();
  });
}

describe("Composer Skill attachments", () => {
  it("includes selected refs and consumes them only after an accepted send", async () => {
    const h = await renderComposer();
    expect(container.textContent).toContain("global:source-review");
    await submit();
    expect(h.onSend).toHaveBeenCalledWith(
      "review this change",
      [],
      undefined,
      { skillRefs: ["global:source-review"] },
    );
    expect(h.skillChanges).toHaveBeenCalledWith([]);
    expect(h.store.getSnapshot(IDENTITY).text).toBe("");
  });

  it("retains the draft and selected refs when the send is not accepted", async () => {
    const h = await renderComposer({ accepted: false });
    await submit();
    expect(h.onSend).toHaveBeenCalledTimes(1);
    expect(h.skillChanges).not.toHaveBeenCalled();
    expect(h.store.getSnapshot(IDENTITY).text).toBe("review this change");
    expect(container.textContent).toContain("global:source-review");
  });

  it("carries the same refs through a deferred send", async () => {
    const h = await renderComposer({ sendPaused: true });
    await submit();
    expect(h.onSend).not.toHaveBeenCalled();
    await h.setSendPaused(false);
    expect(h.onSend).toHaveBeenCalledWith(
      "review this change",
      [],
      undefined,
      { skillRefs: ["global:source-review"] },
    );
  });

  it("calls the host Distill action without inventing or clearing a draft", async () => {
    const onDistillSession = vi.fn(async () => true);
    const h = await renderComposer({ onDistillSession });
    await act(async () => {
      container.querySelector<HTMLButtonElement>("button.secondary")!.click();
    });
    expect(onDistillSession).toHaveBeenCalledTimes(1);
    expect(h.onSend).not.toHaveBeenCalled();
    expect(h.store.getSnapshot(IDENTITY).text).toBe("review this change");
    expect(h.skillChanges).not.toHaveBeenCalled();
  });

  it("keeps the Skills picker collapsed until toggled open", async () => {
    await renderComposer({ initialRefs: [] });
    const toggle = container.querySelector<HTMLButtonElement>(".chat-composer__skills-toggle")!;
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(container.querySelector("#composer-skills-panel")).toBeNull();
    expect(listSkills).not.toHaveBeenCalled();

    await act(async () => {
      toggle.click();
      await Promise.resolve();
    });
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(container.querySelector("#composer-skills-panel")).not.toBeNull();
    expect(listSkills).toHaveBeenCalledTimes(1);

    await act(async () => {
      toggle.click();
      await Promise.resolve();
    });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(container.querySelector("#composer-skills-panel")).toBeNull();
  });
});
