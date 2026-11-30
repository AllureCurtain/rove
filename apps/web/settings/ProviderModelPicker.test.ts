import { describe, expect, it } from "vitest";

import type { ProductModelDescriptor } from "../product/product-api-types";
import {
  countHiddenSelectedModels,
  filterProviderModels,
  toggleProviderModelSelection,
} from "./ProviderModelPicker";

function model(id: string): ProductModelDescriptor {
  return {
    id,
    context_window: undefined,
    reasoning: { state: "unknown", source: "unknown" },
    tool_calls: { state: "unknown", source: "unknown" },
    vision: { state: "unknown", source: "unknown" },
  };
}

describe("ProviderModelPicker selection", () => {
  it("filters the complete inventory without truncating it", () => {
    const models = Array.from({ length: 500 }, (_, index) => model(`model-${index}`));
    expect(filterProviderModels(models, "model-499")).toHaveLength(1);
    expect(filterProviderModels(models, "model-")).toHaveLength(500);
    expect(filterProviderModels(models, "MODEL-12")).toHaveLength(11);
    expect(filterProviderModels(models, "missing")).toEqual([]);
  });

  it("retains selected ids hidden by search and reports the hidden count", () => {
    const selected = ["model-1", "model-499"];
    const next = toggleProviderModelSelection(selected, "model-500", true);
    expect(next).toEqual(["model-1", "model-499", "model-500"]);
    expect(countHiddenSelectedModels(next, ["model-499"])).toBe(2);

    const removed = toggleProviderModelSelection(next, "model-1", false);
    expect(removed).toEqual(["model-499", "model-500"]);
    expect(countHiddenSelectedModels(removed, ["model-499"])).toBe(1);
  });
});
