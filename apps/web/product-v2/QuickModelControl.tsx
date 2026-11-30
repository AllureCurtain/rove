"use client";

import {
  CheckIcon,
  ChevronDownIcon,
  MixerHorizontalIcon,
  ReloadIcon,
} from "@radix-ui/react-icons";
import { useEffect, useId, useMemo, useRef, useState } from "react";

import { useCopy } from "../copy/CopyProvider";
import type {
  ProviderProfileRecord,
  SessionModelConfig,
  SessionModelConfigInput,
} from "../state/product-types";
import {
  PRODUCT_REASONING_PREFERENCES,
  type ProductModelDescriptor,
  type ProductProviderModelsResponse,
  type ProductReasoningPreference,
} from "../product/product-api-types";
import {
  readReasoningByModel,
  reasoningForModel,
  rememberReasoning,
  type ReasoningByModel,
} from "./reasoning-memory";

type ModelInventoryState =
  | { profileId: string; status: "loading" }
  | { profileId: string; status: "ready"; response: ProductProviderModelsResponse }
  | { profileId: string; status: "error"; message: string };

export function quickModelOptions(
  currentModel: string,
  profileDefaults: Array<string | undefined>,
  inventory: ProductModelDescriptor[] | undefined,
  selectedModels: readonly string[] = [],
): string[] {
  return Array.from(
    new Set(
      [
        currentModel,
        ...(inventory?.map(({ id }) => id) ?? profileDefaults),
        ...selectedModels,
      ]
        .filter((value): value is string => Boolean(value?.trim()))
        .map((value) => value.trim()),
    ),
  );
}

export function filterQuickModelOptions(
  options: readonly string[],
  query: string,
): string[] {
  const needle = query.trim().toLocaleLowerCase();
  if (!needle) {
    return [...options];
  }
  return options.filter((option) => option.toLocaleLowerCase().includes(needle));
}

export function quickModelReasoning(
  model: string,
  inventory: ProductModelDescriptor[] | undefined,
): { available: boolean; reason: string } {
  if (!inventory) {
    return {
      available: false,
      reason: "Load the provider model catalog before selecting reasoning.",
    };
  }
  const descriptor = inventory.find(({ id }) => id === model.trim());
  if (!descriptor) {
    return {
      available: false,
      reason: "The selected model was not reported by the provider.",
    };
  }
  const reasoningSupported = descriptor.reasoning
    ? descriptor.reasoning.state === "supported"
    : descriptor.supports_reasoning;
  if (reasoningSupported) {
    return {
      available: true,
      reason: descriptor.reasoning?.source === "inferred"
        ? "Reasoning controls are inferred from the wire protocol, not confirmed for this model."
        : "Reasoning controls are available for this model.",
    };
  }
  if (descriptor.reasoning?.state === "unsupported") {
    return {
      available: false,
      reason:
        descriptor.reasoning_unavailable_reason ??
        "The provider reports that this model does not support reasoning controls.",
    };
  }
  return {
    available: false,
    reason:
      descriptor.reasoning_unavailable_reason ??
      "Reasoning support is unknown for this model; this is not a report that it is unsupported.",
  };
}

export function QuickModelControl({
  profiles,
  modelConfig,
  saving,
  loadProviderModels,
  onModelConfigChange,
}: {
  profiles: ProviderProfileRecord[];
  modelConfig: SessionModelConfig;
  saving: boolean;
  loadProviderModels: (profileId: string) => Promise<ProductProviderModelsResponse>;
  onModelConfigChange: (config: SessionModelConfigInput) => Promise<boolean>;
}) {
  const { t } = useCopy();
  const [open, setOpen] = useState(false);
  const [profileId, setProfileId] = useState(modelConfig.profileId ?? "");
  const [model, setModel] = useState(modelConfig.model);
  const [modelQuery, setModelQuery] = useState("");
  const [reasoning, setReasoning] = useState<ProductReasoningPreference>(
    modelConfig.reasoning,
  );
  const [maxSteps, setMaxSteps] = useState(String(modelConfig.maxSteps));
  const [result, setResult] = useState<"idle" | "saved" | "error">("idle");
  const [inventory, setInventory] = useState<ModelInventoryState | null>(null);
  const [inventoryReload, setInventoryReload] = useState(0);
  const popoverId = useId();
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const inventoryRequestRef = useRef(0);
  /**
   * F10.1: the per-model reasoning memory. Read lazily on the first selection so
   * the first client render never depends on browser storage, then kept here
   * instead of re-parsing localStorage on every keystroke.
   */
  const reasoningMemoryRef = useRef<ReasoningByModel | null>(null);

  function reasoningMemory(): ReasoningByModel {
    if (reasoningMemoryRef.current === null) {
      reasoningMemoryRef.current = readReasoningByModel();
    }
    return reasoningMemoryRef.current;
  }

  /**
   * Select `nextModel` and bring back the reasoning effort last chosen for it.
   * `fallback` is the previous rule for models with no memory: keep the current
   * effort while staying on a reasoning-capable provider, and drop to the
   * provider default when the selected profile has no such controls.
   */
  function selectModel(nextModel: string, fallback?: ProductReasoningPreference) {
    setModel(nextModel);
    const remembered = reasoningForModel(reasoningMemory(), nextModel);
    if (remembered) {
      setReasoning(remembered);
    } else if (fallback) {
      setReasoning(fallback);
    }
  }

  function selectReasoning(nextReasoning: ProductReasoningPreference) {
    setReasoning(nextReasoning);
    reasoningMemoryRef.current = rememberReasoning(model, nextReasoning);
  }

  useEffect(() => {
    if (saving) {
      return;
    }
    setProfileId(modelConfig.profileId ?? "");
    setModel(modelConfig.model);
    setReasoning(modelConfig.reasoning);
    setMaxSteps(String(modelConfig.maxSteps));
  }, [modelConfig, saving]);

  useEffect(() => {
    if (!open) {
      return;
    }
    function handlePointerDown(event: PointerEvent) {
      if (!rootRef.current?.contains(event.target as Node)) {
        setOpen(false);
      }
    }
    function handleKeyDown(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.preventDefault();
        setOpen(false);
        window.requestAnimationFrame(() => triggerRef.current?.focus());
      }
    }
    document.addEventListener("pointerdown", handlePointerDown);
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("pointerdown", handlePointerDown);
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [open]);

  useEffect(() => {
    const request = ++inventoryRequestRef.current;
    if (!open || !profileId) {
      setInventory(null);
      return;
    }
    setInventory({ profileId, status: "loading" });
    void loadProviderModels(profileId).then(
      (response) => {
        if (inventoryRequestRef.current === request) {
          setInventory({ profileId, status: "ready", response });
        }
      },
      (error: unknown) => {
        if (inventoryRequestRef.current === request) {
          setInventory({
            profileId,
            status: "error",
            message: error instanceof Error ? error.message : "Provider model catalog failed.",
          });
        }
      },
    );
  }, [inventoryReload, loadProviderModels, open, profileId]);

  const loadedInventory =
    inventory?.profileId === profileId && inventory.status === "ready"
      ? inventory.response.models
      : undefined;
  const reasoningCapability = profileId
    ? quickModelReasoning(model, loadedInventory)
    : {
        available: false,
        reason: "Select a provider profile to use explicit reasoning controls.",
      };
  const reasoningAvailable = reasoningCapability.available;
  const reasoningDescriptor = loadedInventory?.find(({ id }) => id === model.trim());
  const reasoningStateLabel = !profileId
    ? null
    : reasoningDescriptor?.reasoning?.state === "unsupported"
      ? t("modelControl.reasoningUnsupported")
      : reasoningDescriptor?.reasoning?.state === "supported"
        ? reasoningDescriptor.reasoning.source === "inferred"
          ? t("modelControl.reasoningInferred")
          : t("modelControl.reasoningSupported")
        : t("modelControl.reasoningUnknown");
  const activeProfile = profiles.find((profile) => profile.id === profileId);
  const selectedModels = inventory?.status === "ready"
    ? inventory.response.selected_models
    : activeProfile?.selectedModels;
  const modelOptions = useMemo(
    () => quickModelOptions(
      model,
      profiles.map((profile) => profile.defaultModel),
      loadedInventory,
      selectedModels ?? [],
    ),
    [loadedInventory, model, profiles, selectedModels],
  );
  const filteredModelOptions = useMemo(
    () => filterQuickModelOptions(modelOptions, modelQuery),
    [modelOptions, modelQuery],
  );

  async function save() {
    const trimmedModel = model.trim();
    const parsedMaxSteps = Number(maxSteps);
    if (
      !trimmedModel ||
      !Number.isInteger(parsedMaxSteps) ||
      parsedMaxSteps < 1 ||
      parsedMaxSteps > 256 ||
      saving
    ) {
      setResult("error");
      return;
    }
    setResult("idle");
    const saved = await onModelConfigChange({
      profileId: profileId || undefined,
      model: trimmedModel,
      reasoning: reasoningAvailable ? reasoning : "default",
      maxSteps: parsedMaxSteps,
    });
    if (saved) {
      setResult("saved");
      setOpen(false);
      window.requestAnimationFrame(() => triggerRef.current?.focus());
    } else {
      setResult("error");
    }
  }

  return (
    <div ref={rootRef} className="quick-model" data-open={open}>
      <button
        ref={triggerRef}
        type="button"
        className="quick-model__trigger"
        aria-expanded={open}
        aria-controls={popoverId}
        aria-haspopup="dialog"
        aria-label={t("modelControl.change")}
        onClick={() => {
          setOpen((value) => !value);
          setResult("idle");
        }}
      >
        <MixerHorizontalIcon />
        <span className="quick-model__model">
          {modelConfig.model || t("modelControl.runtimeDefault")}
        </span>
        <ChevronDownIcon />
      </button>
      {open ? (
        <div
          id={popoverId}
          className="quick-model__popover"
          role="dialog"
          aria-label={t("modelControl.model")}
        >
          {/* A transient menu, not a settings card: Escape and outside click
              close it, so it carries no header chrome of its own. */}
          <p className="quick-model__note">{t("modelControl.applyNote")}</p>
          <label>
            <span>{t("modelControl.provider")}</span>
            <select
              aria-label={t("modelControl.provider")}
              value={profileId}
              disabled={saving}
              onChange={(event) => {
                const nextProfileId = event.target.value;
                const nextProfile = profiles.find((profile) => profile.id === nextProfileId);
                setProfileId(nextProfileId);
                // F10.1: the next profile's default model may already have a
                // remembered effort; without one the old rule stands (a provider
                // without reasoning controls drops back to the default).
                const fallback =
                  nextProfile?.providerType === "openai-responses" ? reasoning : "default";
                if (nextProfile?.defaultModel) {
                  selectModel(nextProfile.defaultModel, fallback);
                } else {
                  setReasoning(fallback);
                }
                setResult("idle");
              }}
            >
              <option value="">{t("modelControl.runtimeDefault")}</option>
              {profiles.map((profile) => (
                <option key={profile.id} value={profile.id}>{profile.label}</option>
              ))}
            </select>
          </label>
          <label>
            <span>{t("chat.model")}</span>
            <input
              aria-label={t("modelControl.model")}
              value={model}
              disabled={saving}
              onChange={(event) => {
                selectModel(event.target.value);
                setResult("idle");
              }}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault();
                  void save();
                }
              }}
            />
          </label>
          <label>
            <span>{t("modelControl.searchModels")}</span>
            <input
              type="search"
              aria-label={t("modelControl.searchModels")}
              value={modelQuery}
              placeholder={t("modelControl.searchModelsPlaceholder")}
              disabled={saving}
              onChange={(event) => setModelQuery(event.target.value)}
            />
          </label>
          {modelQuery && filteredModelOptions.length === 0 ? (
            <small role="status">{t("modelControl.noModelResults")}</small>
          ) : null}
          {filteredModelOptions.length > 0 ? (
            <div className="quick-model__model-list" role="listbox" aria-label={t("modelControl.model")}>
              {filteredModelOptions.map((option) => (
                <button
                  type="button"
                  role="option"
                  aria-selected={model.trim() === option}
                  data-selected={model.trim() === option}
                  key={option}
                  disabled={saving}
                  onClick={() => {
                    selectModel(option);
                    setModelQuery("");
                    setResult("idle");
                  }}
                >
                  <code>{option}</code>
                  {selectedModels?.includes(option) ? <small>{t("modelControl.saved")}</small> : null}
                </button>
              ))}
            </div>
          ) : null}
          {profileId ? (
            <span className="quick-model__inventory">
              <small
                role={inventory?.status === "error" ? "alert" : "status"}
                data-tone={inventory?.status === "error" ? "error" : undefined}
              >
                {inventory?.status === "loading"
                  ? t("modelControl.loadingModels")
                  : inventory?.status === "error"
                    ? inventory.message
                    : inventory?.status === "ready" && inventory.response.models.length === 0
                      ? t("modelControl.noModels")
                      : inventory?.status === "ready"
                        ? `${inventory.response.models.length}`
                        : t("modelControl.modelsNotLoaded")}
              </small>
              <button
                type="button"
                className="ghost icon-button"
                aria-label={t("modelControl.reloadModels")}
                title={t("modelControl.reloadModels")}
                disabled={inventory?.status === "loading"}
                onClick={() => setInventoryReload((value) => value + 1)}
              >
                <ReloadIcon />
              </button>
            </span>
          ) : null}
          <label>
            <span>{t("modelControl.reasoning")}</span>
            <select
              aria-label={t("modelControl.reasoning")}
              value={reasoning}
              disabled={saving || !reasoningAvailable}
              onChange={(event) => {
                selectReasoning(event.target.value as ProductReasoningPreference);
                setResult("idle");
              }}
            >
              {PRODUCT_REASONING_PREFERENCES.map((option) => (
                <option
                  key={option}
                  value={option}
                  disabled={option !== "default" && !reasoningAvailable}
                >
                  {option === "default" ? t("modelControl.providerDefault") : option}
                </option>
              ))}
            </select>
          </label>
          {reasoningStateLabel ? (
            <small className="quick-model__capability" role="status">
              {reasoningStateLabel}
            </small>
          ) : null}
          <label>
            <span>{t("modelControl.maxSteps")}</span>
            <input
              aria-label={t("modelControl.maxSteps")}
              type="number"
              min={1}
              max={256}
              step={1}
              value={maxSteps}
              disabled={saving}
              onChange={(event) => {
                setMaxSteps(event.target.value);
                setResult("idle");
              }}
            />
          </label>
          {result === "error" ? (
            <span className="quick-model__result" data-tone="error" role="alert">
              {t("modelControl.saveFailed")}
            </span>
          ) : null}
          <div className="field-actions">
            <button
              type="button"
              disabled={saving || !model.trim() || !maxSteps.trim()}
              onClick={() => void save()}
            >
              <CheckIcon /> {saving ? t("modelControl.saving") : t("modelControl.save")}
            </button>
          </div>
        </div>
      ) : null}
      {result === "saved" ? (
        <span className="quick-model__result" role="status">{t("modelControl.updated")}</span>
      ) : null}
    </div>
  );
}
