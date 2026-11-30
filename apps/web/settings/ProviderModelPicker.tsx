"use client";

import { CheckIcon, ReloadIcon } from "@radix-ui/react-icons";
import { useMemo, useState } from "react";

import { useCopy } from "../copy/CopyProvider";
import type {
  ProductModelCapability,
  ProductModelDescriptor,
} from "../product/product-api-types";

export type ProviderModelInventoryState =
  | { status: "idle" }
  | { status: "loading" }
  | { status: "ready"; models: ProductModelDescriptor[] }
  | { status: "error"; message: string };

export function filterProviderModels(
  models: readonly ProductModelDescriptor[],
  query: string,
): ProductModelDescriptor[] {
  const needle = query.trim().toLocaleLowerCase();
  if (!needle) {
    return [...models];
  }
  return models.filter((model) => model.id.toLocaleLowerCase().includes(needle));
}

export function toggleProviderModelSelection(
  selected: readonly string[],
  modelId: string,
  checked: boolean,
): string[] {
  const next = new Set(selected);
  if (checked) {
    next.add(modelId);
  } else {
    next.delete(modelId);
  }
  return Array.from(next);
}

export function countHiddenSelectedModels(
  selected: readonly string[],
  visible: readonly string[],
): number {
  const visibleIds = new Set(visible);
  return selected.filter((id) => !visibleIds.has(id)).length;
}

function unknownDescriptor(id: string): ProductModelDescriptor {
  return {
    id,
    context_window: undefined,
    context_window_source: "unknown",
    reasoning: { state: "unknown", source: "unknown" },
    tool_calls: { state: "unknown", source: "unknown" },
    vision: { state: "unknown", source: "unknown" },
    supports_reasoning: false,
    supported_reasoning: [],
  };
}

function capabilityText(
  label: string,
  capability: ProductModelCapability | undefined,
  t: (path: string, values?: Record<string, string | number>) => string,
): string {
  const capabilityState = capability?.state ?? "unknown";
  const state = t(`settings.providers.capability.${capabilityState}`);
  if (capabilityState === "unknown") {
    return `${label}: ${state}`;
  }
  const source = t(`settings.providers.capabilitySource.${capability?.source ?? "unknown"}`);
  return `${label}: ${state} (${source})`;
}

export function ProviderModelPicker({
  inventory,
  selectedModels,
  defaultModel,
  savingSelection,
  onSelectedModelsChange,
  onDefaultModelChange,
  onRetry,
  onSaveSelection,
}: {
  inventory: ProviderModelInventoryState;
  selectedModels: readonly string[];
  defaultModel: string;
  savingSelection: boolean;
  onSelectedModelsChange: (models: string[]) => void;
  onDefaultModelChange: (model: string) => void;
  onRetry: () => void;
  onSaveSelection: () => void;
}) {
  const { t } = useCopy();
  const [query, setQuery] = useState("");
  const selected = useMemo(() => new Set(selectedModels), [selectedModels]);
  const rows = useMemo(() => {
    const models = inventory.status === "ready" ? inventory.models : [];
    const known = new Set(models.map((model) => model.id));
    const missingSelected = selectedModels
      .filter((id) => !known.has(id))
      .map(unknownDescriptor);
    return [...models, ...missingSelected];
  }, [inventory, selectedModels]);
  const filtered = useMemo(() => filterProviderModels(rows, query), [rows, query]);
  const inventoryIds = useMemo(
    () => new Set(inventory.status === "ready" ? inventory.models.map((model) => model.id) : []),
    [inventory],
  );
  const hiddenSelectedCount = countHiddenSelectedModels(
    selectedModels,
    filtered.map((model) => model.id),
  );
  const loading = inventory.status === "loading";
  const ready = inventory.status === "ready";
  const empty = ready && inventory.models.length === 0;
  const noResults = ready && !empty && filtered.length === 0;

  function toggle(modelId: string, checked: boolean): void {
    onSelectedModelsChange(toggleProviderModelSelection(selectedModels, modelId, checked));
  }

  return (
    <section className="provider-model-picker" aria-label={t("settings.providers.modelsTitle")}>
      <div className="settings-card__heading">
        <div>
          <h3>{t("settings.providers.modelsTitle")}</h3>
          <p className="settings-inline-note">{t("settings.providers.modelsHint")}</p>
        </div>
        <button
          type="button"
          className="secondary"
          disabled={loading}
          onClick={onRetry}
        >
          <ReloadIcon /> {loading ? t("common.loading") : t("settings.providers.refreshModels")}
        </button>
      </div>

      <div className="field">
        <label htmlFor="provider-model-search">{t("settings.providers.searchModels")}</label>
        <input
          id="provider-model-search"
          type="search"
          value={query}
          placeholder={t("settings.providers.searchModelsPlaceholder")}
          onChange={(event) => setQuery(event.target.value)}
        />
      </div>

      <div className="provider-model-picker__summary" role="status">
        <span>
          {t("settings.providers.selectedCount", { count: selectedModels.length })}
          {hiddenSelectedCount > 0
            ? ` · ${t("settings.providers.hiddenSelectedCount", { count: hiddenSelectedCount })}`
            : ""}
        </span>
        <span>{t("settings.providers.defaultModelHint")}</span>
      </div>

      {inventory.status === "error" ? (
        <div className="chat-error settings-stack-8" role="alert">
          <span>{inventory.message}</span>
          <button type="button" className="secondary" onClick={onRetry}>
            {t("common.retry")}
          </button>
        </div>
      ) : null}
      {inventory.status === "idle" ? (
        <p className="placeholder-note">{t("settings.providers.modelsIdle")}</p>
      ) : null}
      {loading ? (
        <p className="placeholder-note" role="status">{t("modelControl.loadingModels")}</p>
      ) : null}
      {empty ? (
        <div className="placeholder-note" role="status">
          <p>{t("modelControl.noModels")}</p>
          <button type="button" className="secondary" onClick={onRetry}>
            {t("common.retry")}
          </button>
        </div>
      ) : null}
      {noResults ? (
        <div className="placeholder-note" role="status">
          <p>{t("settings.providers.noModelResults")}</p>
          <button type="button" className="secondary" onClick={() => setQuery("")}>
            {t("settings.providers.clearModelSearch")}
          </button>
        </div>
      ) : null}

      {filtered.length > 0 && !loading ? (
        <div className="provider-model-list" role="list" aria-label={t("settings.providers.modelsTitle")}>
          {filtered
            .map((model) => {
            const isSelected = selected.has(model.id);
            const isDefault = defaultModel.trim() === model.id;
            const context = model.context_window
              ? t("settings.providers.contextWindow", { count: model.context_window })
              : t("settings.providers.contextUnknown");
            return (
              <div className="provider-model-row" role="listitem" key={model.id}>
                <input
                  type="radio"
                  name="provider-default-model"
                  aria-label={t("settings.providers.setDefaultModel", { model: model.id })}
                  checked={isDefault}
                  onChange={() => onDefaultModelChange(model.id)}
                />
                <input
                  type="checkbox"
                  aria-label={t("settings.providers.selectModel", { model: model.id })}
                  checked={isSelected}
                  onChange={(event) => toggle(model.id, event.currentTarget.checked)}
                />
                <div className="provider-model-row__body">
                  <code className="settings-break">{model.id}</code>
                  <span className="provider-model-row__capabilities">
                    <span>{context}</span>
                    <span title={model.reasoning?.source ?? "unknown"}>
                      {capabilityText(t("settings.providers.reasoning"), model.reasoning, t)}
                    </span>
                    <span title={model.tool_calls?.source ?? "unknown"}>
                      {capabilityText(t("settings.providers.tools"), model.tool_calls, t)}
                    </span>
                    <span title={model.vision?.source ?? "unknown"}>
                      {capabilityText(t("settings.providers.vision"), model.vision, t)}
                    </span>
                  </span>
                  {!inventoryIds.has(model.id) ? (
                    <small>{t("settings.providers.savedModelNotInInventory")}</small>
                  ) : null}
                </div>
                {isDefault ? (
                  <span className="status-chip" data-status="active">
                    {t("settings.providers.defaultModelBadge")}
                  </span>
                ) : null}
              </div>
            );
            })}
        </div>
      ) : null}

      <div className="field-actions">
        <button
          type="button"
          disabled={savingSelection || !defaultModel.trim()}
          onClick={onSaveSelection}
        >
          <CheckIcon />
          {savingSelection
            ? t("common.saving")
            : t("settings.providers.saveModelSelection")}
        </button>
      </div>
    </section>
  );
}
