import type { ProviderType } from "../lib/rove-types";
import type { PlatformAdapter } from "../platform/types";
import { webPlatform } from "../platform/web";
import { readJsonStore, writeJsonStore } from "./local-store";
import {
  newId,
  type ActiveProviderSelection,
  type ProviderProfileRecord,
} from "./product-types";

const PROFILES_KEY = "rove.product.providerProfiles";
const SELECTION_KEY = "rove.product.providerSelection";

export interface ProviderServicePreset {
  id: string;
  label: string;
  providerType: ProviderType;
  apiBase: string;
  apiKeyEnv: string;
  defaultModel: string;
}

/** Static connection defaults only; never embed credentials here. */
export const PROVIDER_SERVICE_PRESETS: readonly ProviderServicePreset[] = [
  {
    id: "openai",
    label: "OpenAI",
    providerType: "openai",
    apiBase: "https://api.openai.com/v1",
    apiKeyEnv: "OPENAI_API_KEY",
    defaultModel: "gpt-4.1-mini",
  },
  {
    id: "anthropic",
    label: "Anthropic",
    providerType: "anthropic",
    apiBase: "https://api.anthropic.com",
    apiKeyEnv: "ANTHROPIC_API_KEY",
    defaultModel: "claude-sonnet-4-5",
  },
  {
    id: "deepseek",
    label: "DeepSeek",
    providerType: "openai",
    apiBase: "https://api.deepseek.com/v1",
    apiKeyEnv: "DEEPSEEK_API_KEY",
    defaultModel: "deepseek-chat",
  },
  {
    id: "siliconflow",
    label: "SiliconFlow",
    providerType: "openai",
    apiBase: "https://api.siliconflow.cn/v1",
    apiKeyEnv: "SILICONFLOW_API_KEY",
    defaultModel: "deepseek-ai/DeepSeek-V3.2",
  },
  {
    id: "openrouter",
    label: "OpenRouter",
    providerType: "openai",
    apiBase: "https://openrouter.ai/api/v1",
    apiKeyEnv: "OPENROUTER_API_KEY",
    defaultModel: "openai/gpt-4o-mini",
  },
  {
    id: "ollama",
    label: "Ollama",
    providerType: "ollama",
    apiBase: "http://localhost:11434",
    apiKeyEnv: "",
    defaultModel: "llama3.2",
  },
  {
    id: "custom-openai",
    label: "Custom OpenAI-compatible",
    providerType: "openai",
    apiBase: "https://example.com/v1",
    apiKeyEnv: "CUSTOM_OPENAI_API_KEY",
    defaultModel: "",
  },
] as const;

export function isDemoModel(
  selection: { model: string; profileId?: string } | null | undefined,
  profiles: readonly ProviderProfileRecord[],
): boolean {
  if (!selection) return false;
  return selection.model === "fake" || selection.model === "fake-raw"
    || profiles.some((profile) => profile.id === selection.profileId && profile.providerType === "fake");
}

export function loadProviderProfiles(
  platform: PlatformAdapter = webPlatform,
): ProviderProfileRecord[] {
  return readJsonStore<ProviderProfileRecord[]>(PROFILES_KEY, [], platform);
}

export function saveProviderProfiles(
  profiles: ProviderProfileRecord[],
  platform: PlatformAdapter = webPlatform,
): void {
  writeJsonStore(PROFILES_KEY, profiles, platform);
}

export function defaultProviderSelection(): ActiveProviderSelection {
  return {
    mode: "default",
    model: "fake",
    approval: "ask",
    maxSteps: 8,
  };
}

export function loadProviderSelection(
  platform: PlatformAdapter = webPlatform,
): ActiveProviderSelection {
  return readJsonStore(
    SELECTION_KEY,
    defaultProviderSelection(),
    platform,
  );
}

export function saveProviderSelection(
  selection: ActiveProviderSelection,
  platform: PlatformAdapter = webPlatform,
): void {
  writeJsonStore(SELECTION_KEY, selection, platform);
}

export function upsertProviderProfile(
  profiles: ProviderProfileRecord[],
  input: {
    id?: string;
    label: string;
    providerType: ProviderType;
    apiBase: string;
    apiKeyEnv?: string;
    defaultModel?: string;
    selectedModels?: string[];
  },
): ProviderProfileRecord[] {
  const now = new Date().toISOString();
  if (input.id) {
    const exists = profiles.some((profile) => profile.id === input.id);
    if (exists) {
      return profiles.map((profile) =>
        profile.id === input.id
          ? {
              ...profile,
              label: input.label,
              providerType: input.providerType,
              apiBase: input.apiBase,
              apiKeyEnv: input.apiKeyEnv,
              defaultModel: input.defaultModel,
              selectedModels: input.selectedModels,
              updatedAt: now,
            }
          : profile,
      );
    }
  }

  const record: ProviderProfileRecord = {
    id: input.id ?? newId("prov"),
    label: input.label,
    providerType: input.providerType,
    apiBase: input.apiBase,
    apiKeyEnv: input.apiKeyEnv,
    defaultModel: input.defaultModel,
    selectedModels: input.selectedModels,
    updatedAt: now,
    catalogRevision: input.id
      ? profiles.find((profile) => profile.id === input.id)?.catalogRevision ??
        "legacy-local"
      : "legacy-local",
  };
  return [record, ...profiles.filter((profile) => profile.id !== record.id)];
}

export function removeProviderProfile(
  profiles: ProviderProfileRecord[],
  profileId: string,
): ProviderProfileRecord[] {
  return profiles.filter((profile) => profile.id !== profileId);
}

export function providerRequiresKey(type: ProviderType): boolean {
  return type === "openai" || type === "openai-responses" || type === "anthropic";
}

export function providerDefaultApiBase(type: ProviderType): string {
  switch (type) {
    case "anthropic":
      return "https://api.anthropic.com";
    case "ollama":
      return "http://localhost:11434";
    case "fake":
      return "";
    case "openai":
    case "openai-responses":
      return "https://api.openai.com/v1";
  }
}

export function providerDefaultKeyEnv(type: ProviderType): string {
  switch (type) {
    case "anthropic":
      return "ANTHROPIC_API_KEY";
    case "openai":
    case "openai-responses":
      return "OPENAI_API_KEY";
    default:
      return "";
  }
}

export function providerDisplayName(type: ProviderType | "default"): string {
  switch (type) {
    case "openai":
      return "OpenAI";
    case "openai-responses":
      return "OpenAI Responses";
    case "anthropic":
      return "Anthropic";
    case "ollama":
      return "Ollama";
    case "fake":
      return "Local demo";
    default:
      return "Runtime default";
  }
}
