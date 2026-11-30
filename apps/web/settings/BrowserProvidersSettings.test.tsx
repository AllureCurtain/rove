// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createTranslator } from "../copy";
import type { ProviderProfileRecord } from "../state/product-types";
import { SettingsShell, type SettingsShellProps } from "./SettingsShell";

const mocks = vi.hoisted(() => ({
  onboard: vi.fn(), listSaved: vi.fn(), completion: vi.fn(), test: vi.fn(), listDraft: vi.fn(), notify: vi.fn(),
}));
vi.mock("../platform/desktop-commands", () => ({ desktopProviderCredentialPromptAvailable: () => false }));
vi.mock("../product/product-client", () => ({ createProductApiClient: () => ({
  onboardProvider: mocks.onboard,
  listProviderModels: mocks.listSaved,
  testProviderProfile: mocks.completion,
}) }));
vi.mock("../shell/toast/ToastProvider", () => ({ useToast: () => ({ notify: mocks.notify }) }));
vi.mock("../copy/CopyProvider", () => ({ useCopy: () => ({ t: createTranslator("en-US") }) }));

const profile: ProviderProfileRecord = {
  id: "saved-profile", label: "Example", providerType: "openai", apiBase: "https://example.test/v1",
  defaultModel: "model-a", updatedAt: "2026-11-09T00:00:00Z", catalogRevision: "revision-1",
  credentialSource: { source: "keyring", service: "service", account: "account" },
};
let props: SettingsShellProps;
let container: HTMLDivElement;
let root: Root;
beforeEach(async () => {
  vi.clearAllMocks();
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  Element.prototype.scrollIntoView = vi.fn();
  props = {
    section: "providers", onSectionChange: vi.fn(), settingsClient: {} as SettingsShellProps["settingsClient"],
    profiles: [profile], selection: { mode: "default", model: "fake", approval: "ask", maxSteps: 8 },
    defaultApprovalPolicy: "ask", onCreateProfile: vi.fn(async () => profile), onUpdateProfile: vi.fn(async () => profile),
    onDeleteProfile: vi.fn(), onRefreshProviderProfiles: vi.fn(async () => [profile]), onSelectionChange: vi.fn(async () => true),
    onDefaultApprovalPolicyChange: vi.fn(), workspaces: [], sessions: [], activeWorkspaceId: null,
    activeSessionId: null, onSelectWorkspace: vi.fn(), onSelectSession: vi.fn(), onTogglePin: vi.fn(),
    onRemoveWorkspace: vi.fn(), onRenameSession: vi.fn(), onDeleteSession: vi.fn(), connectionLabel: "", theme: "light",
    onThemeChange: vi.fn(), error: null,
  };
  container = document.createElement("div"); document.body.append(container); root = createRoot(container);
  await act(async () => root.render(<SettingsShell {...props} />));
});
afterEach(async () => {
  await act(async () => root.unmount()); container.remove();
});
function button(text: string) {
  const found = Array.from(container.querySelectorAll<HTMLButtonElement>("button"))
    .find((element) => element.textContent?.trim() === text);
  expect(found, text).toBeDefined(); return found!;
}
async function click(text: string) { await act(async () => button(text).click()); }
async function fill(id: string, value: string) {
  const input = container.querySelector<HTMLInputElement>(`#${id}`)!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}
async function selectType(value: string) {
  await act(async () => {
    const select = container.querySelector<HTMLSelectElement>("#profile-type")!;
    select.value = value;
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
}

describe("browser provider setup", () => {
  it("validates the address beside its field before making a request", async () => {
    await fill("profile-base", "not-a-url"); await click("Save changes");
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("complete http:// or https://");
    expect(container.querySelector('#profile-base')?.getAttribute('aria-invalid')).toBe("true");
    expect(document.activeElement?.id).toBe("profile-base");
    expect(props.onCreateProfile).not.toHaveBeenCalled(); expect(mocks.onboard).not.toHaveBeenCalled();
  });

  it("preserves keyring credentials when renaming a saved profile", async () => {
    await click("Edit"); await fill("profile-label", "Renamed"); await click("Save changes");
    expect(props.onUpdateProfile).toHaveBeenCalledWith(profile.id, expect.objectContaining({ label: "Renamed", apiKeyEnv: undefined }));
    expect(container.textContent).toContain("Profile saved");
  });

  it("runs a real completion test for the saved profile and reports model errors separately", async () => {
    mocks.completion.mockResolvedValue({
      profile_id: profile.id, model: "model-a", basic_completion: true,
      terminal_event: true, duration_ms: 12, not_tested: ["tools", "vision"],
    });
    await click("Edit"); await click("Test real completion");
    expect(mocks.completion).toHaveBeenCalledWith(profile.id, { model: "model-a" });
    expect(mocks.listSaved).not.toHaveBeenCalled();
    expect(container.querySelector('.testline')?.textContent).toContain("Real completion succeeded");

    mocks.completion.mockRejectedValue({ code: "provider_model_not_found" });
    await fill("profile-default-model", "missing-model"); await click("Test real completion");
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("Selected model is unavailable");
  });

  it("loads the complete inventory into the searchable model picker", async () => {
    const models = Array.from({ length: 300 }, (_, index) => ({ id: `model-${index}` }));
    mocks.listSaved.mockResolvedValue({
      profile_id: profile.id,
      default_model: "model-0",
      selected_models: ["model-0", "saved-model-not-listed"],
      models,
    });
    await click("Edit"); await click("Fetch and select models");
    expect(mocks.listSaved).toHaveBeenCalledWith(profile.id);
    expect(container.querySelectorAll(".provider-model-row")).toHaveLength(301);
    expect(container.textContent).toContain("2 selected");
    expect(container.textContent).toContain("saved-model-not-listed");
    expect(container.textContent).toContain("Saved quick model; absent from this inventory response");
    await fill("provider-model-search", "model-299");
    expect(container.querySelectorAll(".provider-model-row")).toHaveLength(1);
    expect(container.textContent).toContain("hidden by the filter and still retained");
  });

  it("preserves stored credentials across compatible protocol changes", async () => {
    await click("Edit"); await selectType("openai-responses");
    await fill("profile-default-model", "model-a"); await click("Save changes");
    expect(props.onUpdateProfile).toHaveBeenCalledWith(profile.id, expect.objectContaining({ providerType: "openai-responses", apiKeyEnv: undefined }));
  });

  it("reuses the stored secret reference when changing authentication style", async () => {
    await click("Edit"); await selectType("anthropic"); await fill("profile-default-model", "model-b");
    await click("Save changes");
    expect(props.onUpdateProfile).toHaveBeenCalledWith(profile.id, expect.objectContaining({
      providerType: "anthropic",
      apiKeyEnv: undefined,
    }));
    expect(container.querySelector('[role="alert"]')).toBeNull();
  });

  it("does not test a changed endpoint using an old saved identity", async () => {
    await click("Edit"); await fill("profile-base", "https://other.test/v1"); await click("Test real completion");
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("Save them before testing");
    expect(mocks.listSaved).not.toHaveBeenCalled(); expect(mocks.test).not.toHaveBeenCalled();
  });

  it("directs a draft key only to onboarding and keeps it on verification failure", async () => {
    const input = container.querySelector<HTMLInputElement>('#profile-api-key')!;
    expect(input.disabled).toBe(false);
    await fill("profile-api-key", "fixture-credential");
    expect(button("Test real completion").disabled).toBe(true); expect(button("Fetch and select models").disabled).toBe(true);
    mocks.onboard.mockRejectedValue({ code: "provider_authentication", message: "fixture-credential" });
    await click("Verify and save");
    expect(mocks.onboard).toHaveBeenCalledWith(expect.objectContaining({ credential: "fixture-credential" }));
    expect(mocks.test).not.toHaveBeenCalled(); expect(mocks.listDraft).not.toHaveBeenCalled();
    // A failed verification must not wipe the pasted key: the user has to fix
    // the cause and retry, which requires the credential to stay in the field.
    expect(input.value).toBe("fixture-credential");
    expect(container.textContent).not.toContain("fixture-credential");
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("authentication failed");
    expect(button("Verify and save")).toBeDefined();
    expect(props.onCreateProfile).not.toHaveBeenCalled();
    expect(props.onUpdateProfile).not.toHaveBeenCalled();
  });

  it("keeps the credential on an unreachable endpoint so the base URL can be fixed", async () => {
    const input = container.querySelector<HTMLInputElement>('#profile-api-key')!;
    await fill("profile-api-key", "fixture-credential");
    mocks.onboard.mockRejectedValue({ code: "provider_transport", message: "unreachable" });
    await click("Verify and save");
    expect(input.value).toBe("fixture-credential");
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("could not be reached");
    // Correcting the endpoint and retrying reuses the retained key.
    mocks.onboard.mockResolvedValue({
      profile_id: "new-profile", label: "Example", provider_type: "openai",
      api_base: "https://example.test/v1", model: "model-a", catalog_revision: "revision-2",
      credential_source: "keyring",
      probe: { inventory_count: 1, streaming_supported: true, native_tool_calls_supported: true, usage_supported: true },
      selected: true,
    });
    await fill("profile-base", "https://fixed.test/v1");
    await click("Verify and save");
    expect(mocks.onboard).toHaveBeenLastCalledWith(expect.objectContaining({ credential: "fixture-credential", api_base: "https://fixed.test/v1" }));
    expect(input.value).toBe("");
    expect(container.querySelector('[role="status"]')?.textContent).toContain("Key verified");
  });

  it("clears the uncontrolled credential immediately while verification is pending", async () => {
    let reject!: (error: unknown) => void;
    mocks.onboard.mockReturnValue(new Promise((_resolve, fail) => { reject = fail; }));
    await fill("profile-api-key", "fixture-pending-key");
    await click("Verify and save");
    const input = container.querySelector<HTMLInputElement>("#profile-api-key")!;
    expect(input.value).toBe("");
    expect(input.disabled).toBe(true);
    expect(mocks.onboard).toHaveBeenCalledOnce();
    await act(async () => reject({ code: "provider_authentication" }));
    // On failure the credential is restored so the user can retry.
    expect(input.value).toBe("fixture-pending-key");
    expect(input.disabled).toBe(false);
  });

  it("explains a saved profile when updating the default selection fails", async () => {
    vi.mocked(props.onSelectionChange).mockResolvedValue(false);
    await click("Save changes");
    expect(props.onCreateProfile).toHaveBeenCalledOnce(); expect(props.onSelectionChange).toHaveBeenCalledOnce();
    expect(container.textContent).toContain("Profile saved, but the new-session default was not updated");
  });
});
