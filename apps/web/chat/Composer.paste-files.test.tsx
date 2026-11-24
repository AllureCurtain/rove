// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { createComposerDraftStore } from "../state/composer-draft-store";
import type { ProductAttachmentUpload } from "../product/product-api-types";
import { Composer } from "./Composer";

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

const UPLOAD: ProductAttachmentUpload = {
  attachment_id: "att-1",
  content_type: "image/png",
  name: "image.png",
  product_session_id: "session-a",
  sha256: "abc123",
  size: 4,
  status: "staged",
  warnings: [],
};

function pasteEvent(init: {
  files?: readonly File[];
  text?: string;
}): Event {
  const event = new Event("paste", { bubbles: true, cancelable: true });
  const files = init.files ?? [];
  // jsdom has no DataTransfer/FileList constructor; the handler only reads
  // `.length`, iterates via `Array.from`, and calls `getData`, so a shaped
  // stand-in carries the same contract.
  const clipboardData = {
    files: {
      length: files.length,
      item: (index: number) => files[index] ?? null,
      [Symbol.iterator]: files[Symbol.iterator].bind(files),
    },
    getData: (format: string) => (format === "text/plain" ? (init.text ?? "") : ""),
    types: files.length > 0 ? ["Files"] : ["text/plain"],
  };
  Object.defineProperty(event, "clipboardData", { value: clipboardData });
  return event;
}

async function renderComposer(
  options: { onUploadAttachment?: (file: File, name: string) => Promise<ProductAttachmentUpload> } = {},
) {
  const store = createComposerDraftStore();
  const identity = { workspaceId: "workspace-a", productSessionId: "session-a" };
  const onSend = vi.fn(async () => true);
  await act(async () => {
    root.render(
      <CopyProvider>
        <Composer
          draftBinding={{ store, ...identity }}
          disabled={false}
          busy={false}
          error={null}
          profiles={[]}
          modelConfig={null}
          modelConfigSaving={false}
          onSend={onSend}
          onUploadAttachment={options.onUploadAttachment}
          onCancel={() => {}}
          onLoadProviderModels={async () => ({ profile_id: "fixture", models: [] })}
          onModelConfigChange={async () => true}
          controlError={null}
        />
      </CopyProvider>,
    );
  });
  return { store, onSend };
}

function textarea() {
  return container.querySelector("textarea")!;
}

describe("Composer paste files", () => {
  it("attaches a pasted image through the file pipeline, not the text pipeline", async () => {
    const onUploadAttachment = vi.fn(async (_file: File, _name: string) => UPLOAD);
    await renderComposer({ onUploadAttachment });
    const image = new File([new Uint8Array([1, 2, 3, 4])], "image.png", {
      type: "image/png",
    });
    const event = pasteEvent({ files: [image], text: "also some text" });
    await act(async () => {
      textarea().dispatchEvent(event);
    });
    expect(event.defaultPrevented).toBe(true);
    expect(onUploadAttachment).toHaveBeenCalledTimes(1);
    expect(onUploadAttachment).toHaveBeenCalledWith(image, "image.png");
    // The file chip renders and reaches the uploaded state.
    const chip = container.querySelector(".file-chip");
    expect(chip).not.toBeNull();
    expect(chip!.textContent).toContain("image.png");
    expect(chip!.getAttribute("data-status")).toBe("uploaded");
    // No paste chip and no text insert for the file path.
    expect(container.querySelector(".paste-chip")).toBeNull();
    expect(textarea().value).toBe("");
  });

  it("keeps the text paste path when the clipboard carries no files", async () => {
    const onUploadAttachment = vi.fn(async () => UPLOAD);
    await renderComposer({ onUploadAttachment });
    const event = pasteEvent({ files: [], text: "short paste" });
    await act(async () => {
      textarea().dispatchEvent(event);
    });
    // An insertable paste is left to the default behavior entirely.
    expect(event.defaultPrevented).toBe(false);
    expect(onUploadAttachment).not.toHaveBeenCalled();
    expect(container.querySelector(".file-chip")).toBeNull();
    expect(container.querySelector(".paste-chip")).toBeNull();
  });

  it("keeps the text paste path when uploads are unavailable", async () => {
    await renderComposer();
    const image = new File([new Uint8Array([1])], "image.png", { type: "image/png" });
    const event = pasteEvent({ files: [image], text: "short paste" });
    await act(async () => {
      textarea().dispatchEvent(event);
    });
    // With no upload slot the paste must not be claimed: the default insert
    // still happens and no file row appears.
    expect(event.defaultPrevented).toBe(false);
    expect(container.querySelector(".file-chip")).toBeNull();
  });

  it("flashes the drop-target highlight when a pasted file lands", async () => {
    vi.useFakeTimers();
    try {
      const onUploadAttachment = vi.fn(async () => UPLOAD);
      await renderComposer({ onUploadAttachment });
      const image = new File([new Uint8Array([1])], "image.png", { type: "image/png" });
      const form = () => container.querySelector("form")!;
      expect(form().getAttribute("data-paste-active")).toBeNull();
      await act(async () => {
        textarea().dispatchEvent(pasteEvent({ files: [image] }));
      });
      expect(form().getAttribute("data-paste-active")).toBe("true");
      // The drop hint is drag copy, not paste copy: the flash must not show it.
      expect(container.querySelector(".chat-composer__drop-hint")).toBeNull();
      await act(async () => {
        vi.advanceTimersByTime(1_100);
      });
      expect(form().getAttribute("data-paste-active")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });
});
