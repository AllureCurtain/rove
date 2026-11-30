import { describe, expect, it } from "vitest";

import type { ProductModelDescriptor } from "../product/product-api-types";
import {
  filterQuickModelOptions,
  quickModelOptions,
  quickModelReasoning,
} from "./QuickModelControl";

const catalog: ProductModelDescriptor[] = [
  {
    id: "provider-model-a",
    supports_reasoning: true,
    supported_reasoning: ["low", "medium", "high"],
  },
  {
    id: "provider-model-b",
    supports_reasoning: false,
    supported_reasoning: [],
    reasoning_unavailable_reason: "Reasoning is disabled by this provider.",
  },
];

describe("QuickModelControl inventory", () => {
  it("uses the real provider catalog while retaining the current model", () => {
    expect(
      quickModelOptions("current-model", ["stale-profile-default"], catalog),
    ).toEqual(["current-model", "provider-model-a", "provider-model-b"]);
  });

  it("keeps saved quick models and the current model outside search results", () => {
    const options = quickModelOptions(
      "current-model",
      [],
      catalog,
      ["saved-model", "provider-model-a"],
    );
    expect(options).toContain("current-model");
    expect(options).toContain("saved-model");
    expect(filterQuickModelOptions(options, "provider-model-a")).toEqual(["provider-model-a"]);
    expect(options).toContain("current-model");
  });

  it("distinguishes unknown reasoning from unsupported legacy metadata", () => {
    const unknown = quickModelReasoning("unknown-reasoning", [{
      id: "unknown-reasoning",
      reasoning: { state: "unknown", source: "unknown" },
    }]);
    expect(unknown.available).toBe(false);
    expect(unknown.reason).toContain("unknown");
    expect(unknown.reason).not.toContain("no reasoning controls");
  });

  it("derives reasoning availability from the selected provider model", () => {
    expect(quickModelReasoning("provider-model-a", catalog).available).toBe(true);
    expect(quickModelReasoning("provider-model-b", catalog)).toEqual({
      available: false,
      reason: "Reasoning is disabled by this provider.",
    });
    expect(quickModelReasoning("unknown-model", catalog).available).toBe(false);
    expect(quickModelReasoning("provider-model-a", undefined).available).toBe(false);
  });
});
