"use client";

import { CheckIcon, Cross2Icon, Pencil2Icon, TrashIcon } from "@radix-ui/react-icons";
import { FormEvent, useEffect, useMemo, useRef, useState } from "react";

import { BrowserSessionSettings } from "./BrowserSessionSettings";
import { useCopy } from "../copy/CopyProvider";
import { LatestWinsGate } from "../lib/latest-wins";
import { useUiSkin } from "../shell/ui-skin";
import type { ProviderType } from "../lib/rove-types";
import {
  desktopCloseActionAvailable,
  desktopProviderCredentialPromptAvailable,
  getDesktopCloseAction,
  promptDesktopProviderCredential,
  setDesktopCloseAction,
  useDesktopProvider,
  type DesktopCloseAction,
  type DesktopProviderProbe,
} from "../platform/desktop-commands";
import { providerCredentialEntryAvailable } from "../platform/desktop-transport";
import { createProductApiClient } from "../product/product-client";
import type {
  ProductApprovalPreference,
  ProductProviderModelsResponse,
} from "../product/product-api-types";
import {
  PROVIDER_SERVICE_PRESETS,
  providerDefaultApiBase,
  providerDefaultKeyEnv,
  providerDisplayName,
  providerRequiresKey,
} from "../state/provider-store";
import type {
  ActiveProviderSelection,
  ProviderProfileInput,
  ProviderProfileRecord,
  SessionRecord,
  WorkspaceRecord,
} from "../state/product-types";
import { SessionsSettings, WorkspaceSettings } from "./CatalogSettings";
import { KeyboardSettings } from "./KeyboardSettings";
import { MemorySettings } from "./MemorySettings";
import { KnowledgeSettings } from "./KnowledgeSettings";
import { SkillsSettings } from "./SkillsSettings";
import { ScheduledTasksSettings } from "./ScheduledTasksSettings";
import { DeliveryCenter } from "../delivery/DeliveryCenter";
import { UsageSettings } from "./UsageSettings";
import { MCPSettings } from "./MCPSettings";
import { ApprovalRulesSettings } from "./ApprovalRulesSettings";
import { ProjectTrustSettings } from "./ProjectTrustSettings";
import { ProviderTrustPrompt } from "./ProviderTrustPrompt";
import {
  ProviderModelPicker,
  type ProviderModelInventoryState,
} from "./ProviderModelPicker";
import { RuntimeSettings } from "./RuntimeSettings";
import { useToast } from "../shell/toast/ToastProvider";
import {
  providerTestToastKind,
  type ProviderTestOutcome,
} from "../shell/toast/notifications";
import { describeProviderProbeFailure, providerDraftIssue } from "./provider-settings-model";
import { FONT_SCALE_DEFAULT, FONT_SCALE_MAX, FONT_SCALE_MIN } from "./font-scale";
import { useFontScalePreference } from "./use-font-scale";
import { useCompletionNotifications } from "./use-completion-notifications";
import { useSuggestFollowups } from "./use-suggest-followups";
import type { SettingsSectionId } from "./sections";
import { SETTINGS_SECTION_COPY_KEYS, SETTINGS_SECTIONS } from "./sections";
import type { SettingsPlatformClient } from "./settings-platform-client";

type MaybePromise = void | Promise<unknown>;

const SILICONFLOW_PROFILE_ID = "siliconflow-deepseek-v3-2";
const SILICONFLOW_LABEL = "SiliconFlow DeepSeek V3.2";
const SILICONFLOW_API_BASE = "https://api.siliconflow.cn/v1";
const SILICONFLOW_MODEL = "deepseek-ai/DeepSeek-V3.2";

type NativeCredentialProviderType = Extract<
  ProviderType,
  "openai" | "openai-responses" | "anthropic"
>;

function isNativeCredentialProvider(
  providerType: ProviderType,
): providerType is NativeCredentialProviderType {
  return providerRequiresKey(providerType);
}

export interface SettingsShellProps {
  section: SettingsSectionId;
  onSectionChange: (section: SettingsSectionId) => void;
  settingsClient: SettingsPlatformClient;
  profiles: ProviderProfileRecord[];
  selection: ActiveProviderSelection;
  defaultApprovalPolicy: ProductApprovalPreference;
  onCreateProfile: (
    profile: ProviderProfileInput,
  ) => Promise<ProviderProfileRecord>;
  onUpdateProfile: (
    profileId: string,
    profile: ProviderProfileInput,
  ) => Promise<ProviderProfileRecord>;
  onDeleteProfile: (profileId: string) => Promise<void>;
  onRefreshProviderProfiles: () => Promise<ProviderProfileRecord[]>;
  onSelectionChange: (selection: ActiveProviderSelection) => Promise<boolean>;
  onDefaultApprovalPolicyChange: (
    policy: ProductApprovalPreference,
  ) => Promise<void>;
  workspaces: readonly WorkspaceRecord[];
  sessions: readonly SessionRecord[];
  activeWorkspaceId: string | null;
  activeSessionId: string | null;
  onSelectWorkspace: (workspaceId: string) => MaybePromise;
  onSelectSession: (workspaceId: string, sessionId: string) => MaybePromise;
  onOpenDeliverySession?: (sessionId: string) => MaybePromise;
  onTogglePin: (workspaceId: string) => MaybePromise;
  onRemoveWorkspace: (workspaceId: string) => MaybePromise;
  onRenameSession: (sessionId: string, title: string) => MaybePromise;
  onDeleteSession: (sessionId: string) => MaybePromise;
  connectionLabel: string;
  theme: "light" | "dark";
  onThemeChange: (theme: "light" | "dark") => void;
  error: string | null;
}

export function SettingsShell(props: SettingsShellProps) {
  const {
    section,
    onSectionChange,
    settingsClient,
    profiles,
    selection,
    defaultApprovalPolicy,
    onCreateProfile,
    onUpdateProfile,
    onDeleteProfile,
    onRefreshProviderProfiles,
    onSelectionChange,
    onDefaultApprovalPolicyChange,
    workspaces,
    sessions,
    activeWorkspaceId,
    activeSessionId,
    onSelectWorkspace,
    onSelectSession,
    onOpenDeliverySession = () => undefined,
    onTogglePin,
    onRemoveWorkspace,
    onRenameSession,
    onDeleteSession,
    connectionLabel,
    theme,
    onThemeChange,
    error,
  } = props;
  const { t } = useCopy();
  const activeWorkspace = workspaces.find((workspace) => workspace.id === activeWorkspaceId);
  const activeSectionRef = useRef<HTMLButtonElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    activeSectionRef.current?.scrollIntoView({
      block: "nearest",
      inline: "center",
    });
  }, [section]);

  // Deep-link landing feedback: the target section gets one brief breathe and
  // is aligned to the top, where its heading is. Re-fires on section switches,
  // which reads as confirmation that the click landed.
  useEffect(() => {
    const content = contentRef.current;
    if (!content) {
      return;
    }
    const panel = content.querySelector<HTMLElement>(".settings-panel");
    if (!panel) {
      return;
    }
    panel.scrollIntoView({ block: "start", inline: "nearest" });
    panel.classList.add("settings-section-breathe");
    const timer = window.setTimeout(
      () => panel.classList.remove("settings-section-breathe"),
      4_000,
    );
    return () => {
      window.clearTimeout(timer);
      panel.classList.remove("settings-section-breathe");
    };
  }, [section]);

  const sectionLabels = Object.fromEntries(
    SETTINGS_SECTIONS.map((item) => [
      item.id,
      t(SETTINGS_SECTION_COPY_KEYS[item.id]),
    ]),
  ) as Record<SettingsSectionId, string>;

  return (
    <div className="settings-shell">
      <nav className="settings-nav" aria-label={t("settings.title")}>
        <h2>{t("settings.title")}</h2>
        {SETTINGS_SECTIONS.filter((item) => item.id !== "advanced").map((item) => (
          <button
            ref={item.id === (section === "advanced" ? "general" : section) ? activeSectionRef : undefined}
            key={item.id}
            type="button"
            data-active={item.id === (section === "advanced" ? "general" : section)}
            aria-current={item.id === (section === "advanced" ? "general" : section) ? "page" : undefined}
            onClick={() => onSectionChange(item.id)}
          >
            {sectionLabels[item.id]}
          </button>
        ))}
      </nav>
      <div className="settings-content" ref={contentRef}>
        {error ? (
          <div className="shell-alert" role="alert">
            {t("chrome.settingsError")}
          </div>
        ) : null}
        {(section === "general" || section === "advanced") ? (
          <GeneralSettings theme={theme} onThemeChange={onThemeChange} />
        ) : null}
        {section === "providers" ? (
          <ProvidersSettings
            profiles={profiles}
            selection={selection}
            onCreateProfile={onCreateProfile}
            onUpdateProfile={onUpdateProfile}
            onDeleteProfile={onDeleteProfile}
            onRefreshProviderProfiles={onRefreshProviderProfiles}
            onSelectionChange={onSelectionChange}
            settingsClient={settingsClient}
            activeWorkspaceId={activeWorkspaceId}
            activeWorkspaceName={activeWorkspace?.displayName}
          />
        ) : null}
        {section === "tools" ? (
          <ToolsSettings
            client={settingsClient}
            workspaceId={activeWorkspaceId}
            selection={selection}
            defaultApprovalPolicy={defaultApprovalPolicy}
            onSelectionChange={onSelectionChange}
            onDefaultApprovalPolicyChange={onDefaultApprovalPolicyChange}
          />
        ) : null}
        {section === "workspace" ? (
          <WorkspaceSettings
            workspaces={workspaces}
            activeWorkspaceId={activeWorkspaceId}
            onSelectWorkspace={onSelectWorkspace}
            onTogglePin={onTogglePin}
            onRemoveWorkspace={onRemoveWorkspace}
            projectTrust={
              <ProjectTrustSettings
                client={settingsClient}
                workspaceId={activeWorkspaceId}
                workspace={activeWorkspace}
              />
            }
          />
        ) : null}
        {section === "memory" ? (
          activeWorkspaceId ? (
            <MemorySettings
              key={activeWorkspaceId}
              client={settingsClient}
              workspaceId={activeWorkspaceId}
            />
          ) : (
            <section className="settings-section" aria-labelledby="memory-heading">
              <h2 id="memory-heading">{t("settings.sectionMemory")}</h2>
              <p className="placeholder-note">
                {t("memory.needWorkspace")}
              </p>
            </section>
          )
        ) : null}
        {section === "knowledge" ? (
          activeWorkspaceId ? (
            <KnowledgeSettings
              key={activeWorkspaceId}
              workspaceId={activeWorkspaceId}
              workspaceRoot={activeWorkspace?.rootPath}
              onOpenSession={(sessionId) => onSelectSession(activeWorkspaceId, sessionId)}
            />
          ) : (
            <section className="settings-section" aria-labelledby="knowledge-heading">
              <h2 id="knowledge-heading">{t("settings.sectionKnowledge")}</h2>
              <p className="placeholder-note">
                {t("memory.needWorkspace")}
              </p>
            </section>
          )
        ) : null}
        {section === "skills" ? (
          activeWorkspaceId ? (
            <SkillsSettings
              key={`${activeWorkspaceId}:${activeSessionId ?? ""}`}
              workspaceId={activeWorkspaceId}
              sessionId={activeSessionId ?? undefined}
              onOpenSession={(sessionId) => onSelectSession(activeWorkspaceId, sessionId)}
            />
          ) : (
            <section className="settings-section" aria-labelledby="skills-heading">
              <h2 id="skills-heading">{t("settings.sectionSkills")}</h2>
              <p className="placeholder-note">
                {t("memory.needWorkspace")}
              </p>
            </section>
          )
        ) : null}
        {section === "sessions" ? (
          <SessionsSettings
            workspaces={workspaces}
            sessions={sessions}
            activeSessionId={activeSessionId}
            onSelectSession={onSelectSession}
            onRenameSession={onRenameSession}
            onDeleteSession={onDeleteSession}
          />
        ) : null}
        {section === "schedule" ? (
          <ScheduledTasksSettings sessions={sessions} workspaces={workspaces} />
        ) : null}
        {section === "delivery" ? (
          <DeliveryCenter
            workspaces={workspaces.filter((workspace) => workspace.kind === "repo" && !workspace.delivery)}
            onOpenSession={(_workspaceId, sessionId) => {
              void onOpenDeliverySession(sessionId);
            }}
          />
        ) : null}
        {section === "usage" ? <UsageSettings /> : null}
        {section === "keyboard" ? <KeyboardSettings /> : null}
        {section === "about" ? (
          <RuntimeSettings
            client={settingsClient}
            connectionLabel={connectionLabel}
            theme={theme}
          />
        ) : null}
      </div>
    </div>
  );
}

/**
 * Desktop-only close-behavior card. Hidden outside the host; the host itself
 * persists the choice in `desktop.json`, so this stays mount-only state.
 */
function DesktopCloseActionSettings() {
  const { t } = useCopy();
  const [action, setAction] = useState<DesktopCloseAction | null>(null);
  const [failed, setFailed] = useState(false);

  useEffect(() => {
    let cancelled = false;
    getDesktopCloseAction()
      .then((value) => {
        if (!cancelled) setAction(value);
      })
      .catch(() => {
        if (!cancelled) setFailed(true);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  async function select(next: DesktopCloseAction) {
    try {
      await setDesktopCloseAction(next);
      setAction(next);
      setFailed(false);
    } catch {
      setFailed(true);
    }
  }

  if (!desktopCloseActionAvailable() || failed) {
    return null;
  }

  return (
    <div className="settings-card">
      <h2>{t("settings.general.closeAction")}</h2>
      <p className="settings-inline-note">{t("settings.general.closeActionDesc")}</p>
      <div
        className="settings-segmented"
        role="group"
        aria-label={t("settings.general.closeAction")}
      >
        <button
          type="button"
          aria-pressed={action === "hide_to_tray"}
          data-active={action === "hide_to_tray"}
          onClick={() => void select("hide_to_tray")}
        >
          {t("settings.general.closeActionTray")}
        </button>
        <button
          type="button"
          aria-pressed={action === "quit"}
          data-active={action === "quit"}
          onClick={() => void select("quit")}
        >
          {t("settings.general.closeActionQuit")}
        </button>
      </div>
    </div>
  );
}

function GeneralSettings({
  theme,
  onThemeChange,
}: {
  theme: "light" | "dark";
  onThemeChange: (theme: "light" | "dark") => void;
}) {
  const { t, locale, setLocale } = useCopy();
  const { skin, setSkin } = useUiSkin();
  const { fontScale, stepFont, resetFont } = useFontScalePreference();
  const completionNotifications = useCompletionNotifications();
  const suggestFollowups = useSuggestFollowups();

  function toggleCompletionNotifications(checked: boolean) {
    completionNotifications.setEnabled(checked);
    // Tier 2 needs the OS grant; ask in the same gesture that turns it on so
    // the browser treats the request as user-initiated.
    if (
      checked &&
      typeof Notification !== "undefined" &&
      Notification.permission === "default"
    ) {
      void Notification.requestPermission().catch(() => undefined);
    }
  }

  return (
    <section className="settings-panel" aria-labelledby="general-settings-title">
      <h1 id="general-settings-title">{t("settings.sectionGeneral")}</h1>
      <p className="lede">{t("settings.generalLede")}</p>
      <BrowserSessionSettings />
      <div className="settings-card">
        <h2>{t("settings.general.theme")}</h2>
        <div className="settings-segmented" role="group" aria-label={t("settings.general.theme")}>
          <button
            type="button"
            aria-pressed={theme === "light"}
            data-active={theme === "light"}
            onClick={() => onThemeChange("light")}
          >
            {t("settings.general.themeLight")}
          </button>
          <button
            type="button"
            aria-pressed={theme === "dark"}
            data-active={theme === "dark"}
            onClick={() => onThemeChange("dark")}
          >
            {t("settings.general.themeDark")}
          </button>
        </div>
      </div>
      <div className="settings-card">
        <h2>{t("settings.general.fontScale")}</h2>
        <p className="settings-inline-note">{t("settings.general.fontScaleDesc")}</p>
        <div className="settings-segmented" role="group" aria-label={t("settings.general.fontScale")}>
          <button
            type="button"
            aria-label={t("settings.general.fontScaleSmaller")}
            disabled={fontScale <= FONT_SCALE_MIN}
            onClick={() => stepFont("down")}
          >
            −
          </button>
          <span data-font-scale-value="true" aria-hidden="true">
            {Math.round(fontScale * 100)}%
          </span>
          <button
            type="button"
            aria-label={t("settings.general.fontScaleLarger")}
            disabled={fontScale >= FONT_SCALE_MAX}
            onClick={() => stepFont("up")}
          >
            +
          </button>
          <button
            type="button"
            className="ghost"
            onClick={resetFont}
            disabled={fontScale === FONT_SCALE_DEFAULT}
          >
            {t("settings.general.fontScaleReset")}
          </button>
        </div>
      </div>
      <div className="settings-card">
        <h2>{t("uiSkin.label")}</h2>
        <p className="settings-inline-note">{t("uiSkin.desc")}</p>
        <div className="settings-segmented" role="group" aria-label={t("uiSkin.label")}>
          <button
            type="button"
            aria-pressed={skin === "graphite"}
            data-active={skin === "graphite"}
            onClick={() => setSkin("graphite")}
          >
            {t("uiSkin.graphite")}
          </button>
          <button
            type="button"
            aria-pressed={skin === "warm"}
            data-active={skin === "warm"}
            onClick={() => setSkin("warm")}
          >
            {t("uiSkin.warm")}
          </button>
        </div>
      </div>
      <div className="settings-card">
        <h2>{t("settings.general.language")}</h2>
        <p className="settings-inline-note">{t("settings.general.languageDesc")}</p>
        <div className="settings-segmented" role="group" aria-label={t("settings.general.language")}>
          <button
            type="button"
            aria-pressed={locale === "zh-CN"}
            data-active={locale === "zh-CN"}
            onClick={() => setLocale("zh-CN")}
          >
            {t("locale.zhCN")}
          </button>
          <button
            type="button"
            aria-pressed={locale === "en-US"}
            data-active={locale === "en-US"}
            onClick={() => setLocale("en-US")}
          >
            {t("locale.enUS")}
          </button>
        </div>
      </div>
      <div className="settings-card">
        <h2>{t("settings.general.completionNotifications")}</h2>
        <p className="settings-inline-note">
          {t("settings.general.completionNotificationsDesc")}
        </p>
        <label
          className="settings-checkbox"
          htmlFor="completion-notifications-enabled"
        >
          <input
            id="completion-notifications-enabled"
            type="checkbox"
            checked={completionNotifications.enabled}
            onChange={(event) =>
              toggleCompletionNotifications(event.target.checked)
            }
          />
          <span>{t("settings.general.completionNotifications")}</span>
        </label>
      </div>
      <div className="settings-card">
        <h2>{t("settings.general.suggestFollowups")}</h2>
        <p className="settings-inline-note">
          {t("settings.general.suggestFollowupsDesc")}
        </p>
        <label
          className="settings-checkbox"
          htmlFor="suggest-followups-enabled"
        >
          <input
            id="suggest-followups-enabled"
            type="checkbox"
            checked={suggestFollowups.enabled}
            onChange={(event) =>
              suggestFollowups.setEnabled(event.target.checked)
            }
          />
          <span>{t("settings.general.suggestFollowups")}</span>
        </label>
      </div>
      <DesktopCloseActionSettings />
    </section>
  );
}

function ToolsSettings({
  client,
  workspaceId,
  selection,
  defaultApprovalPolicy,
  onSelectionChange,
  onDefaultApprovalPolicyChange,
}: {
  client: SettingsPlatformClient;
  workspaceId: string | null;
  selection: ActiveProviderSelection;
  defaultApprovalPolicy: ProductApprovalPreference;
  onSelectionChange: (selection: ActiveProviderSelection) => Promise<boolean>;
  onDefaultApprovalPolicyChange: (
    policy: ProductApprovalPreference,
  ) => Promise<void>;
}) {
  const { t } = useCopy();
  const [maxSteps, setMaxSteps] = useState(String(selection.maxSteps));
  const [approvalBusy, setApprovalBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    setMaxSteps(String(selection.maxSteps));
  }, [selection.maxSteps]);

  async function handleApprovalChange(policy: ProductApprovalPreference) {
    setApprovalBusy(true);
    setError(null);
    try {
      await onDefaultApprovalPolicyChange(policy);
    } catch (approvalError) {
      setError(
        approvalError instanceof Error
          ? approvalError.message
          : String(approvalError),
      );
    } finally {
      setApprovalBusy(false);
    }
  }

  function handleMaxSteps(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const parsed = Number(maxSteps);
    if (!Number.isSafeInteger(parsed) || parsed < 1 || parsed > 4096) {
      setError("Maximum steps must be an integer from 1 to 4096.");
      return;
    }
    setError(null);
    void onSelectionChange({ ...selection, maxSteps: parsed });
  }

  return (
    <section className="settings-panel" aria-labelledby="tools-settings-title">
      <h1 id="tools-settings-title">{t("settings.sectionTools")}</h1>
      <p className="lede">{t("tools.lede")}</p>

      <div className="settings-card">
        <h2>{t("tools.approvalTitle")}</h2>
        <div className="settings-segmented" role="group" aria-label={t("tools.approvalTitle")}>
          {(["ask", "auto", "never"] as const).map((policy) => (
            <button
              key={policy}
              type="button"
              data-active={defaultApprovalPolicy === policy}
              aria-pressed={defaultApprovalPolicy === policy}
              disabled={approvalBusy}
              onClick={() => void handleApprovalChange(policy)}
            >
              {policy === "ask"
                ? t("tools.ask")
                : policy === "auto"
                  ? t("tools.auto")
                  : t("tools.never")}
            </button>
          ))}
        </div>
        <div className="settings-policy-grid">
          <div>
            <strong>{t("tools.ask")}</strong>
            <span>{t("tools.askDesc")}</span>
          </div>
          <div>
            <strong>{t("tools.auto")}</strong>
            <span>{t("tools.autoDesc")}</span>
          </div>
          <div>
            <strong>{t("tools.never")}</strong>
            <span>{t("tools.neverDesc")}</span>
          </div>
        </div>
      </div>

      <form className="settings-card" onSubmit={handleMaxSteps}>
        <h2>{t("tools.maxStepsTitle")}</h2>
        <div className="field settings-number-field">
          <label htmlFor="settings-max-steps">
            {t("tools.maxStepsLabel")}
          </label>
          <input
            id="settings-max-steps"
            type="number"
            min={1}
            max={4096}
            step={1}
            inputMode="numeric"
            value={maxSteps}
            onChange={(event) => setMaxSteps(event.target.value)}
          />
        </div>
        <div className="field-actions">
          <button type="submit">
            <CheckIcon /> {t("tools.saveDefault")}
          </button>
        </div>
      </form>

      {error ? (
        <div className="chat-error" role="alert">
          {t("chrome.settingsError")}
        </div>
      ) : null}

      <ApprovalRulesSettings key={workspaceId ?? "none"} workspaceId={workspaceId} />
      <MCPSettings client={client} workspaceId={workspaceId} />
    </section>
  );
}

interface ProviderSettingsProps {
  profiles: ProviderProfileRecord[];
  selection: ActiveProviderSelection;
  onCreateProfile: (
    profile: ProviderProfileInput,
  ) => Promise<ProviderProfileRecord>;
  onUpdateProfile: (
    profileId: string,
    profile: ProviderProfileInput,
  ) => Promise<ProviderProfileRecord>;
  onDeleteProfile: (profileId: string) => Promise<void>;
  onRefreshProviderProfiles: () => Promise<ProviderProfileRecord[]>;
  onSelectionChange: (selection: ActiveProviderSelection) => Promise<boolean>;
  /** Project Trust client and the workspace a turn would run in. */
  settingsClient: SettingsPlatformClient;
  activeWorkspaceId: string | null;
  activeWorkspaceName?: string;
}

function ProvidersSettings(props: ProviderSettingsProps) {
  return desktopProviderCredentialPromptAvailable() ? (
    <DesktopProvidersSettings {...props} />
  ) : (
    <BrowserProvidersSettings {...props} />
  );
}

/**
 * Whether the current selection would hit the provider-credentials trust
 * gate: a saved profile is selected and it is not the local demo provider.
 */
export function selectedProfileIsRemote(
  profiles: readonly ProviderProfileRecord[],
  selection: { profileId?: string } | null,
): boolean {
  if (!selection?.profileId) {
    return false;
  }
  const selected = profiles.find((profile) => profile.id === selection.profileId);
  return selected !== undefined && selected.providerType !== "fake";
}

function BrowserProvidersSettings({
  profiles,
  selection,
  onCreateProfile,
  onUpdateProfile,
  onDeleteProfile,
  onRefreshProviderProfiles,
  onSelectionChange,
  settingsClient,
  activeWorkspaceId,
  activeWorkspaceName,
}: ProviderSettingsProps) {
  const { t } = useCopy();
  const toast = useToast();
  const client = useMemo(() => createProductApiClient(), []);
  const [label, setLabel] = useState(() => t("settings.providers.draftLabel"));
  const [providerType, setProviderType] = useState<ProviderType>("openai");
  const [apiBase, setApiBase] = useState(providerDefaultApiBase("openai"));
  const [apiKeyEnv, setApiKeyEnv] = useState(providerDefaultKeyEnv("openai"));
  const [defaultModel, setDefaultModel] = useState("gpt-4.1-mini");
  const [selectedModels, setSelectedModels] = useState<string[]>(["gpt-4.1-mini"]);
  const [editingProfileId, setEditingProfileId] = useState<string | null>(null);
  const [confirmingDeleteId, setConfirmingDeleteId] = useState<string | null>(null);
  const [testBusy, setTestBusy] = useState(false);
  const [modelsBusy, setModelsBusy] = useState(false);
  const [saveBusy, setSaveBusy] = useState(false);
  const [savingSelection, setSavingSelection] = useState(false);
  const [deletingProfileId, setDeletingProfileId] = useState<string | null>(null);
  const [testResult, setTestResult] = useState<{ model: string; durationMs: number } | null>(null);
  const [inventory, setInventory] = useState<ProviderModelInventoryState>({ status: "idle" });
  const [error, setError] = useState<string | null>(null);
  const [hasDraftKey, setHasDraftKey] = useState(false);
  const [invalidField, setInvalidField] = useState<string | null>(null);
  const actionBusyRef = useRef(false);
  const [status, setStatus] = useState<string | null>(null);
  // The credential is read from an uncontrolled input at submit time so it
  // never enters React state, props, or the render tree.
  const apiKeyInputRef = useRef<HTMLInputElement>(null);
  // Hydration-safe: the server render and first client render both assume the
  // field is unavailable; mount checks the origin or injected host capability.
  const [credentialEntry, setCredentialEntry] = useState(false);
  const profileDeleteBusy = deletingProfileId !== null;
  const formBusy = saveBusy || testBusy || modelsBusy || savingSelection || profileDeleteBusy;
  const editingProfile = profiles.find((profile) => profile.id === editingProfileId);
  const usesStoredCredential = editingProfile?.credentialSource?.source === "keyring"
    || editingProfile?.credentialSource?.source === "file";
  const credentialCapable = credentialEntry && providerRequiresKey(providerType);
  // The provider test's inline result lives here, so this panel is what decides
  // whether the result still has somewhere to appear.
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => { mountedRef.current = false; };
  }, []);

  useEffect(() => {
    setCredentialEntry(providerCredentialEntryAvailable());
  }, []);

  const activeProfile = useMemo(
    () => profiles.find((profile) => profile.id === selection.profileId) ?? null,
    [profiles, selection.profileId],
  );

  function profileInput(): ProviderProfileInput {
    return {
      label: label.trim() || providerDisplayName(providerType),
      providerType,
      apiBase: apiBase.trim(),
      apiKeyEnv: providerRequiresKey(providerType)
        ? apiKeyEnv.trim() || (usesStoredCredential ? undefined : providerDefaultKeyEnv(providerType))
        : undefined,
      defaultModel: defaultModel.trim() || undefined,
      selectedModels,
    };
  }

  function resetDraft() {
    setEditingProfileId(null);
    setStatus(null);
    setLabel(t("settings.providers.draftLabel"));
    setProviderType("openai");
    setApiBase(providerDefaultApiBase("openai"));
    setApiKeyEnv(providerDefaultKeyEnv("openai"));
    setDefaultModel("gpt-4.1-mini");
    setSelectedModels(["gpt-4.1-mini"]);
    setTestResult(null);
    setInventory({ status: "idle" });
    setError(null);
    setInvalidField(null);
    setHasDraftKey(false);
    if (apiKeyInputRef.current) {
      apiKeyInputRef.current.value = "";
    }
  }

  function startEdit(profile: ProviderProfileRecord) {
    setEditingProfileId(profile.id);
    setLabel(profile.label);
    setProviderType(profile.providerType);
    setApiBase(profile.apiBase);
    setApiKeyEnv(profile.apiKeyEnv ?? (profile.credentialSource?.source === "keyring"
      || profile.credentialSource?.source === "file" ? "" : providerDefaultKeyEnv(profile.providerType)));
    setHasDraftKey(false);
    setInvalidField(null);
    setStatus(null);
    if (apiKeyInputRef.current) apiKeyInputRef.current.value = "";
    setDefaultModel(profile.defaultModel ?? "");
    setSelectedModels(profile.selectedModels?.length
      ? profile.selectedModels
      : (profile.defaultModel ? [profile.defaultModel] : []));
    setTestResult(null);
    setInventory({ status: "idle" });
    setError(null);
  }

  function clearDraftFeedback() {
    setTestResult(null);
    setError(null);
    setInvalidField(null);
    setStatus(null);
  }

  function handleTypeChange(next: ProviderType) {
    setStatus(null);
    setProviderType(next);
    setApiBase(providerDefaultApiBase(next));
    setApiKeyEnv(usesStoredCredential && providerRequiresKey(next) ? "" : providerDefaultKeyEnv(next));
    setDefaultModel(next === "fake" ? "fake" : "");
    setSelectedModels(next === "fake" ? ["fake"] : []);
    setTestResult(null);
    setInventory({ status: "idle" });
    setError(null);
    setInvalidField(null);
    setHasDraftKey(false);
    if (apiKeyInputRef.current) apiKeyInputRef.current.value = "";
  }

  function applyPreset(presetId: string): void {
    const preset = PROVIDER_SERVICE_PRESETS.find((item) => item.id === presetId);
    if (!preset) {
      return;
    }
    setEditingProfileId(null);
    setLabel(preset.label);
    setProviderType(preset.providerType);
    setApiBase(preset.apiBase);
    setApiKeyEnv(preset.apiKeyEnv);
    setDefaultModel(preset.defaultModel);
    setSelectedModels(preset.defaultModel ? [preset.defaultModel] : []);
    setTestResult(null);
    setInventory({ status: "idle" });
    setError(null);
    setStatus(null);
    setInvalidField(null);
    setHasDraftKey(false);
    if (apiKeyInputRef.current) {
      apiKeyInputRef.current.value = "";
    }
  }

  function validateDraft(requireModel = true): boolean {
    const issue = providerDraftIssue(profileInput(), requireModel);
    setInvalidField(issue?.field ?? null);
    if (!issue) {
      return true;
    }
    setError(t(issue.copyKey));
    const field = document.getElementById(`profile-${issue.field}`);
    const disclosure = field?.closest("details");
    if (disclosure) disclosure.open = true;
    field?.focus();
    return false;
  }

  function savedProfileForModelAction(): ProviderProfileRecord | null {
    if (!editingProfile) {
      setError(t("settings.providers.saveBeforeProbe"));
      return null;
    }
    if (hasDraftKey) {
      setError(t("settings.providers.draftKeyHint"));
      return null;
    }
    const savedEnv = editingProfile.apiKeyEnv ?? "";
    const dirtyConnection = providerType !== editingProfile.providerType
      || apiBase.trim().replace(/\/+$/u, "") !== editingProfile.apiBase.replace(/\/+$/u, "")
      || apiKeyEnv.trim() !== savedEnv;
    if (dirtyConnection) {
      setError(t("settings.providers.saveBeforeProbe"));
      return null;
    }
    return editingProfile;
  }

  async function selectSavedProfile(profileId: string, model: string): Promise<boolean> {
    return onSelectionChange({ ...selection, mode: "profile", profileId, model });
  }

  async function handleSave(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (actionBusyRef.current || !validateDraft()) return;
    actionBusyRef.current = true;
    setSaveBusy(true);
    setError(null);
    setStatus(null);
    // Read the secret once and clear the field while the request is in
    // flight. The credential goes back into the (still uncontrolled) input
    // only when verification itself fails, so a rejected key, unreachable
    // endpoint, or unknown model never silently wipes what the user pasted;
    // a confirmed save leaves the field empty.
    const credential = apiKeyInputRef.current?.value.trim() ?? "";
    if (apiKeyInputRef.current) apiKeyInputRef.current.value = "";
    setHasDraftKey(false);
    let credentialRejected = false;
    try {
      if (credential) {
        const editing = editingProfileId
          ? profiles.find((profile) => profile.id === editingProfileId)
          : undefined;
        const receipt = await client.onboardProvider({
          profile_id: editingProfileId ?? undefined,
          label: label.trim() || providerDisplayName(providerType),
          provider_type: providerType,
          api_base: apiBase.trim().replace(/\/+$/u, ""),
          model: defaultModel.trim(),
          make_default: true,
          expected_revision: editing?.catalogRevision,
          credential,
        }).catch((onboardError: unknown) => {
          credentialRejected = true;
          throw onboardError;
        });
        const refreshed = await onRefreshProviderProfiles();
        const saved = refreshed.find((profile) => profile.id === receipt.profile_id);
        const selected = await selectSavedProfile(receipt.profile_id, receipt.model);
        if (saved) startEdit(saved);
        else resetDraft();
        setStatus(t(selected ? "settings.providers.keySaved" : "settings.providers.selectionFailed"));
        return;
      }
      const saved = editingProfileId
        ? await onUpdateProfile(editingProfileId, profileInput())
        : await onCreateProfile(profileInput());
      const selected = editingProfileId && selection.profileId !== saved.id
        ? true
        : await selectSavedProfile(saved.id, saved.defaultModel || selection.model);
      startEdit(saved);
      setStatus(t(selected ? "settings.providers.profileSaved" : "settings.providers.selectionFailed"));
    } catch (saveError) {
      setError(describeProviderProbeFailure(saveError, t));
    } finally {
      if (credentialRejected && apiKeyInputRef.current) {
        apiKeyInputRef.current.value = credential;
        setHasDraftKey(true);
      } else {
        if (apiKeyInputRef.current) {
          apiKeyInputRef.current.value = "";
        }
        setHasDraftKey(false);
      }
      actionBusyRef.current = false;
      setSaveBusy(false);
    }
  }

  async function handleDelete(profileId: string) {
    if (actionBusyRef.current) return;
    actionBusyRef.current = true;
    setDeletingProfileId(profileId);
    setError(null);
    try {
      await onDeleteProfile(profileId);
      if (editingProfileId === profileId) {
        resetDraft();
      }
      setConfirmingDeleteId(null);
    } catch (deleteError) {
      setError(describeProviderProbeFailure(deleteError, t));
    } finally {
      actionBusyRef.current = false;
      setDeletingProfileId(null);
    }
  }

  async function handleTest() {
    if (actionBusyRef.current) return;
    const profile = savedProfileForModelAction();
    if (!profile) return;
    actionBusyRef.current = true;
    setTestBusy(true);
    setError(null);
    setTestResult(null);
    const profileLabel = profile.label;
    let outcome: ProviderTestOutcome = "fail";
    let detail = "";
    try {
      const response = await client.testProviderProfile(profile.id, {
        model: defaultModel.trim() || undefined,
      });
      setTestResult({ model: response.model, durationMs: response.duration_ms });
      outcome = "pass";
    } catch (testError) {
      detail = describeProviderProbeFailure(testError, t);
      setError(detail);
    } finally {
      actionBusyRef.current = false;
      setTestBusy(false);
      const kind = providerTestToastKind(mountedRef.current, outcome);
      if (kind !== null) {
        toast.notify({
          kind,
          message: kind === "success"
            ? t("toast.providerTestPassed", { profile: profileLabel })
            : t("toast.providerTestFailed", { profile: profileLabel, error: detail }),
          ...(kind === "error"
            ? { target: { kind: "settings" as const, section: "providers" as const } }
            : {}),
        });
      }
    }
  }

  async function handleListModels() {
    if (actionBusyRef.current) return;
    const profile = savedProfileForModelAction();
    if (!profile) return;
    actionBusyRef.current = true;
    setModelsBusy(true);
    setError(null);
    setInventory({ status: "loading" });
    try {
      const response = await client.listProviderModels(profile.id);
      setInventory({ status: "ready", models: response.models });
      if (!defaultModel.trim() && response.models[0]) {
        setDefaultModel(response.models[0].id);
      }
      setSelectedModels((current) => {
        if (response.selected_models?.length) return response.selected_models;
        if (current.length > 0) return current;
        const initial = defaultModel.trim() || response.default_model || response.models[0]?.id;
        return initial ? [initial] : [];
      });
    } catch (modelsError) {
      setInventory({
        status: "error",
        message: describeProviderProbeFailure(modelsError, t),
      });
    } finally {
      actionBusyRef.current = false;
      setModelsBusy(false);
    }
  }

  async function handleSaveModelSelection() {
    if (actionBusyRef.current || !editingProfile) {
      if (!editingProfile) setError(t("settings.providers.saveBeforeProbe"));
      return;
    }
    const defaultModelId = defaultModel.trim();
    if (!defaultModelId) {
      setError(t("settings.providers.errors.modelRequired"));
      return;
    }
    actionBusyRef.current = true;
    setSavingSelection(true);
    setError(null);
    try {
      // Use the persisted connection fields, not unrelated unsaved draft edits.
      const saved = await onUpdateProfile(editingProfile.id, {
        label: editingProfile.label,
        providerType: editingProfile.providerType,
        apiBase: editingProfile.apiBase,
        apiKeyEnv: editingProfile.apiKeyEnv,
        defaultModel: defaultModelId,
        selectedModels,
      });
      const selected = await selectSavedProfile(saved.id, defaultModelId);
      setStatus(t(selected
        ? "settings.providers.modelSelectionSaved"
        : "settings.providers.selectionFailed"));
    } catch (saveError) {
      setError(describeProviderProbeFailure(saveError, t));
    } finally {
      actionBusyRef.current = false;
      setSavingSelection(false);
    }
  }

  return (
    <section className="settings-panel" aria-labelledby="providers-settings-title">
      <h1 id="providers-settings-title">{t("settings.providers.title")}</h1>
      <p className="lede">
        {t("settings.providers.desc")}
      </p>

      <div className="settings-card">
        <h2>{t("settings.providers.activeSelection")}</h2>
        <p className="settings-inline-note">{t("settings.providers.selectionHint")}</p>
        <div className="field-grid">
          <div className="field">
            <label htmlFor="provider-mode">{t("settings.providers.mode")}</label>
            <select
              id="provider-mode"
              value={selection.mode}
              disabled={formBusy}
              onChange={(event) =>
                onSelectionChange({
                  ...selection,
                  mode: event.target.value as ActiveProviderSelection["mode"],
                  profileId:
                    event.target.value === "profile"
                      ? selection.profileId ?? profiles[0]?.id
                      : undefined,
                })
              }
            >
              <option value="default">{t("settings.providers.modeRuntimeDefault")}</option>
              <option value="profile">{t("settings.providers.modeSavedProfile")}</option>
            </select>
          </div>
          <div className="field">
            <label htmlFor="provider-profile">{t("settings.providers.profile")}</label>
            <select
              id="provider-profile"
              value={selection.profileId ?? ""}
              disabled={formBusy || selection.mode !== "profile"}
              onChange={(event) => {
                const profile = profiles.find((item) => item.id === event.target.value);
                onSelectionChange({
                  ...selection,
                  mode: "profile",
                  profileId: profile?.id,
                  model: profile?.defaultModel || selection.model,
                });
              }}
            >
              <option value="">{t("settings.providers.selectProfile")}</option>
              {profiles.map((profile) => (
                <option key={profile.id} value={profile.id}>
                  {profile.label}
                </option>
              ))}
            </select>
          </div>
          <div className="field">
            <label htmlFor="provider-model">{t("settings.providers.model")}</label>
            <input
              id="provider-model"
              value={selection.model}
              disabled={formBusy}
              onChange={(event) =>
                onSelectionChange({ ...selection, model: event.target.value })
              }
              placeholder="fake"
            />
          </div>
        </div>
        <p className="settings-inline-note">
          {selection.mode === "profile" && activeProfile
            ? `${activeProfile.label} · ${activeProfile.apiBase}`
            : t("settings.providers.usingRuntimeDefault")}
        </p>
      </div>

      {/* The missing-grant prompt sits next to the selection it blocks: the
          turn fails on `project_trust_required` otherwise, and this is the
          only surface that says so before the queue does. */}
      <ProviderTrustPrompt
        client={settingsClient}
        workspaceId={activeWorkspaceId}
        providerIsRemote={selectedProfileIsRemote(profiles, selection)}
        workspaceName={activeWorkspaceName}
      />

      <form className="settings-card" onSubmit={handleSave} aria-busy={formBusy}>
        <fieldset className="provider-draft-fields" disabled={formBusy}>
          <div className="settings-card__heading">
            <h2>{editingProfileId ? t("settings.providers.editProfile") : t("settings.providers.create")}</h2>
            {editingProfileId ? (
              <button type="button" className="secondary" onClick={resetDraft} disabled={saveBusy}>
                <Cross2Icon /> {t("chrome.cancelEdit")}
              </button>
            ) : null}
          </div>
          <div className="field-grid">
            <div className="field">
              <label htmlFor="provider-preset">{t("settings.providers.preset")}</label>
              <select
                id="provider-preset"
                defaultValue=""
                disabled={formBusy}
                onChange={(event) => applyPreset(event.target.value)}
              >
                <option value="" disabled>{t("settings.providers.presetPlaceholder")}</option>
                {PROVIDER_SERVICE_PRESETS.map((preset) => (
                  <option value={preset.id} key={preset.id}>
                    {preset.id === "custom-openai"
                      ? t("settings.providers.customOpenAi")
                      : preset.label}
                  </option>
                ))}
              </select>
            </div>
            <div className="field">
              <label htmlFor="profile-label">{t("settings.providers.labelField")}</label>
              <input id="profile-label" value={label} onChange={(event) => { setLabel(event.target.value); clearDraftFeedback(); }} />
            </div>
            <div className="field">
              <label htmlFor="profile-type">{t("settings.providers.typeField")}</label>
              <select
                id="profile-type"
                value={providerType}
                onChange={(event) => handleTypeChange(event.target.value as ProviderType)}
              >
                <option value="openai">OpenAI</option>
                <option value="openai-responses">OpenAI Responses</option>
                <option value="anthropic">Anthropic</option>
                <option value="ollama">Ollama</option>
                <option value="fake">{t("settings.providers.localDemo")}</option>
              </select>
            </div>
            <div className="field">
              <label htmlFor="profile-base">{t("settings.providers.apiBase")}</label>
              <input id="profile-base" aria-invalid={invalidField === "base" || undefined} aria-describedby={invalidField === "base" ? "provider-draft-error" : undefined} value={apiBase} onChange={(event) => { setApiBase(event.target.value); clearDraftFeedback(); }} />
            </div>
            <div className="field">
              <label htmlFor="profile-default-model">{t("settings.providers.defaultModel")}</label>
              <input
                id="profile-default-model"
                aria-invalid={invalidField === "default-model" || undefined}
                aria-describedby={invalidField === "default-model" ? "provider-draft-error" : undefined}
                value={defaultModel}
                onChange={(event) => { setDefaultModel(event.target.value); clearDraftFeedback(); }}
              />
            </div>
          </div>
          {providerRequiresKey(providerType) ? (
            <div className="field">
              <label htmlFor="profile-api-key">{t("settings.providers.apiKey")}</label>
              <input
                id="profile-api-key"
                aria-invalid={invalidField === "api-key" || undefined}
                aria-describedby={invalidField === "api-key" ? "provider-draft-error" : undefined}
                ref={apiKeyInputRef}
                type="password"
                autoComplete="off"
                onChange={(event) => { setHasDraftKey(event.currentTarget.value.trim().length > 0); clearDraftFeedback(); }}
                disabled={saveBusy || !credentialCapable}
                placeholder={
                  editingProfileId
                    ? t("settings.providers.apiKeyPlaceholderEdit")
                    : "sk-…"
                }
              />
              <p className="settings-inline-note">
                {credentialCapable
                  ? t("settings.providers.apiKeyHint")
                  : t("settings.providers.apiKeyRemoteHint")}
              </p>
            </div>
          ) : null}
          <details>
            <summary>{t("chrome.advanced")}</summary>
            <div className="field">
              <label htmlFor="profile-key-env">{t("settings.providers.apiKeyEnv")}</label>
              <input
                id="profile-key-env"
                aria-invalid={invalidField === "key-env" || undefined}
                aria-describedby={invalidField === "key-env" ? "provider-draft-error" : undefined}
                value={apiKeyEnv}
                onChange={(event) => { setApiKeyEnv(event.target.value); clearDraftFeedback(); }}
                disabled={!providerRequiresKey(providerType)}
                placeholder={providerRequiresKey(providerType) ? "OPENAI_API_KEY" : t("common.none")}
              />
              <p className="settings-inline-note">{t(usesStoredCredential ? "settings.providers.savedCredentialHint" : "settings.providers.apiKeyEnvHint")}</p>
            </div>
          </details>
          {providerType === "fake" ? <p className="settings-inline-note">{t("settings.providers.localDemoDesc")}</p> : null}
          <p className="settings-inline-note">{t(hasDraftKey ? "settings.providers.draftKeyHint" : "settings.providers.probeSavedHint")}</p>
          <div className="field-actions">
            <button type="submit" disabled={formBusy}>
              <CheckIcon /> {saveBusy ? t("common.saving") : t(hasDraftKey ? "settings.providers.verifySave" : "settings.providers.save")}
            </button>
            <button
              type="button"
              className="secondary"
              disabled={formBusy || hasDraftKey || !editingProfileId}
              title={!editingProfileId ? t("settings.providers.saveBeforeProbe") : undefined}
              onClick={() => void handleTest()}
            >
              {testBusy ? t("common.loading") : t("settings.providers.testCompletion")}
            </button>
            <button
              type="button"
              className="secondary"
              disabled={formBusy || hasDraftKey || !editingProfileId}
              title={!editingProfileId ? t("settings.providers.saveBeforeProbe") : undefined}
              onClick={() => void handleListModels()}
            >
              {modelsBusy ? t("common.loading") : t("settings.providers.listModels")}
            </button>
          </div>
        </fieldset>
        {error ? <div id="provider-draft-error" className="chat-error" role="alert">{error}</div> : null}
        {status ? <div className="placeholder-note" role="status">{status}</div> : null}
        {testResult ? (
          <div className="placeholder-note testline" data-status="pass" role="status">
            {t("settings.providers.completionPassed", {
              model: testResult.model,
              milliseconds: testResult.durationMs,
            })}
          </div>
        ) : null}
        {editingProfile ? (
          <ProviderModelPicker
            inventory={inventory}
            selectedModels={selectedModels}
            defaultModel={defaultModel}
            savingSelection={savingSelection}
            onSelectedModelsChange={setSelectedModels}
            onDefaultModelChange={(model) => {
              setDefaultModel(model);
              setSelectedModels((current) => current.includes(model) ? current : [...current, model]);
              setTestResult(null);
            }}
            onRetry={() => void handleListModels()}
            onSaveSelection={() => void handleSaveModelSelection()}
          />
        ) : (
          <p className="settings-inline-note">{t("settings.providers.saveBeforeModelPicker")}</p>
        )}
      </form>

      <div className="settings-card">
        <h2>{t("settings.providers.savedProfiles")}</h2>
        {profiles.length === 0 ? (
          <p className="settings-inline-note">{t("common.noSavedProfiles")}</p>
        ) : (
          <div className="profile-list">
            {profiles.map((profile) => (
              <div className="profile-row" key={profile.id}>
                <div>
                  <strong>{profile.label}</strong>
                  <span>{providerDisplayName(profile.providerType)} · {profile.apiBase}</span>
                  {confirmingDeleteId === profile.id ? (
                    <div className="settings-inline-confirm" role="alert">
                      <span>{t("chrome.removeProvider")}</span>
                      <div className="field-actions">
                        <button type="button" className="secondary" disabled={formBusy} onClick={() => setConfirmingDeleteId(null)}>
                          <Cross2Icon /> {t("common.cancel")}
                        </button>
                        <button type="button" className="danger" disabled={formBusy} onClick={() => void handleDelete(profile.id)}>
                          <TrashIcon /> {deletingProfileId === profile.id ? t("common.loading") : t("settings.providers.delete")}
                        </button>
                      </div>
                    </div>
                  ) : null}
                </div>
                <div className="field-actions">
                  <button
                    type="button"
                    className="secondary"
                    disabled={formBusy}
                    onClick={() => onSelectionChange({
                      ...selection,
                      mode: "profile",
                      profileId: profile.id,
                      model: profile.defaultModel || selection.model,
                    })}
                  >
                    {t("settings.providers.use")}
                  </button>
                  <button type="button" className="secondary" disabled={formBusy} onClick={() => startEdit(profile)}>
                    <Pencil2Icon /> {t("settings.providers.edit")}
                  </button>
                  <button type="button" className="danger" disabled={profileDeleteBusy || confirmingDeleteId === profile.id} onClick={() => setConfirmingDeleteId(profile.id)}>
                    <TrashIcon /> {t("settings.providers.delete")}
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}
      </div>
    </section>
  );
}

function providerCredentialLabel(profile: ProviderProfileRecord, t: ReturnType<typeof useCopy>["t"]): string {
  switch (profile.credentialSource?.source) {
    case "keyring":
      return t("desktopProviders.credentialKeyring");
    case "env":
      return t("desktopProviders.credentialEnv");
    case "file":
      return t("desktopProviders.credentialFile");
    default:
      return t("desktopProviders.credentialNone");
  }
}

function DesktopProvidersSettings({
  profiles,
  selection,
  onUpdateProfile,
  onDeleteProfile,
  onRefreshProviderProfiles,
  onSelectionChange,
  settingsClient,
  activeWorkspaceId,
  activeWorkspaceName,
}: ProviderSettingsProps) {
  const { t } = useCopy();
  const client = useMemo(() => createProductApiClient(), []);
  const [label, setLabel] = useState(SILICONFLOW_LABEL);
  const [providerType, setProviderType] =
    useState<NativeCredentialProviderType>("openai");
  const [apiBase, setApiBase] = useState(SILICONFLOW_API_BASE);
  const [defaultModel, setDefaultModel] = useState(SILICONFLOW_MODEL);
  const [editingProfileId, setEditingProfileId] = useState<string | null>(null);
  const [confirmingDeleteId, setConfirmingDeleteId] = useState<string | null>(null);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [probeResult, setProbeResult] = useState<{
    profileId: string;
    probe: DesktopProviderProbe;
  } | null>(null);
  const [modelResult, setModelResult] = useState<{
    profileId: string;
    response: ProductProviderModelsResponse;
  } | null>(null);
  const [selectedModels, setSelectedModels] = useState<string[]>([]);
  const [completionResult, setCompletionResult] = useState<{
    profileId: string;
    model: string;
    durationMs: number;
  } | null>(null);
  const [status, setStatus] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const busy = busyAction !== null;

  // A probe and a model list are both requested from a button, so no effect
  // cleanup can drop them: ask for provider A and then B, and A's slow answer
  // used to render as B's result and clear B's in-flight busy state. One gate per
  // request kind, so only the newest answer for that kind may commit
  // (PI `lib/latest-wins.ts`, plan §8.3).
  const probeGate = useMemo(() => new LatestWinsGate(), []);
  const modelsGate = useMemo(() => new LatestWinsGate(), []);

  const activeProfile = useMemo(
    () => profiles.find((profile) => profile.id === selection.profileId) ?? null,
    [profiles, selection.profileId],
  );
  const modelResultProfile = modelResult
    ? profiles.find((profile) => profile.id === modelResult.profileId) ?? null
    : null;

  function clearFeedback(): void {
    setProbeResult(null);
    setModelResult(null);
    setCompletionResult(null);
    setStatus(null);
    setError(null);
  }

  function applySiliconFlowPreset(): void {
    setEditingProfileId(null);
    setLabel(SILICONFLOW_LABEL);
    setProviderType("openai");
    setApiBase(SILICONFLOW_API_BASE);
    setDefaultModel(SILICONFLOW_MODEL);
    clearFeedback();
  }

  function applyServicePreset(presetId: string): void {
    const preset = PROVIDER_SERVICE_PRESETS.find((item) => item.id === presetId);
    if (!preset || !isNativeCredentialProvider(preset.providerType)) {
      return;
    }
    setEditingProfileId(null);
    setLabel(preset.label);
    setProviderType(preset.providerType);
    setApiBase(preset.apiBase);
    setDefaultModel(preset.defaultModel);
    setSelectedModels(preset.defaultModel ? [preset.defaultModel] : []);
    clearFeedback();
  }

  function startReconfigure(profile: ProviderProfileRecord): void {
    if (!isNativeCredentialProvider(profile.providerType)) {
      return;
    }
    setEditingProfileId(profile.id);
    setLabel(profile.label);
    setProviderType(profile.providerType);
    setApiBase(profile.apiBase);
    setDefaultModel(profile.defaultModel ?? selection.model);
    clearFeedback();
  }

  async function persistProductSelection(
    profileId: string,
    model: string,
  ): Promise<void> {
    const persisted = await onSelectionChange({
      ...selection,
      mode: "profile",
      profileId,
      model,
    });
    if (!persisted) {
      throw new Error("Provider was selected in the shared Catalog, but Product preferences did not persist.");
    }
  }

  async function handleSecureSave(event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    setBusyAction("save");
    clearFeedback();
    try {
      const normalizedBase = apiBase.trim().replace(/\/+$/u, "");
      const normalizedModel = defaultModel.trim();
      const isSiliconFlowPreset =
        providerType === "openai" &&
        normalizedBase === SILICONFLOW_API_BASE &&
        normalizedModel === SILICONFLOW_MODEL;
      const receipt = await promptDesktopProviderCredential({
        profileId:
          editingProfileId ?? (isSiliconFlowPreset ? SILICONFLOW_PROFILE_ID : undefined),
        label: label.trim(),
        providerType,
        apiBase: normalizedBase,
        model: normalizedModel,
        makeDefault: true,
        expectedRevision:
          editingProfileId === null
            ? undefined
            : profiles.find((profile) => profile.id === editingProfileId)
                ?.catalogRevision,
      });
      await onRefreshProviderProfiles();
      await persistProductSelection(receipt.profileId, receipt.model);
      setEditingProfileId(null);
      setProbeResult({ profileId: receipt.profileId, probe: receipt.probe });
      setStatus(
        t("desktopProviders.verified", { label: receipt.label, model: receipt.model }),
      );
    } catch (saveError) {
      setError(describeProviderProbeFailure(saveError, t));
    } finally {
      setBusyAction(null);
    }
  }

  async function handleProbe(profile: ProviderProfileRecord): Promise<void> {
    const token = probeGate.begin();
    setBusyAction(`probe:${profile.id}`);
    clearFeedback();
    try {
      const response = await client.testProviderProfile(profile.id, {
        model: profile.defaultModel ?? undefined,
      });
      if (!probeGate.isCurrent(token)) {
        return;
      }
      setCompletionResult({
        profileId: profile.id,
        model: response.model,
        durationMs: response.duration_ms,
      });
      setStatus(t("settings.providers.completionPassed", {
        model: response.model,
        milliseconds: response.duration_ms,
      }));
    } catch (probeError) {
      if (!probeGate.isCurrent(token)) {
        return;
      }
      setError(describeProviderProbeFailure(probeError, t));
    } finally {
      // A newer probe owns the busy key now; clearing it here would hide that one.
      if (probeGate.isCurrent(token)) {
        setBusyAction(null);
      }
    }
  }

  async function handleListModels(profile: ProviderProfileRecord): Promise<void> {
    const token = modelsGate.begin();
    setBusyAction(`models:${profile.id}`);
    clearFeedback();
    try {
      const response = await client.listProviderModels(profile.id);
      if (!modelsGate.isCurrent(token)) {
        return;
      }
      setModelResult({ profileId: profile.id, response });
      const initialSelected = profile.selectedModels?.length
        ? profile.selectedModels
        : [profile.defaultModel ?? response.default_model ?? response.models[0]?.id]
          .filter((id): id is string => Boolean(id));
      setSelectedModels(initialSelected);
      setDefaultModel(profile.defaultModel ?? response.default_model ?? response.models[0]?.id ?? "");
      setStatus(t("desktopProviders.modelsLoaded", { count: response.models.length, label: profile.label }));
    } catch (modelsError) {
      if (!modelsGate.isCurrent(token)) {
        return;
      }
      setError(describeProviderProbeFailure(modelsError, t));
    } finally {
      if (modelsGate.isCurrent(token)) {
        setBusyAction(null);
      }
    }
  }

  async function handleSaveModelSelection(profile: ProviderProfileRecord): Promise<void> {
    const model = defaultModel.trim();
    if (!model) {
      setError(t("settings.providers.errors.modelRequired"));
      return;
    }
    setBusyAction(`selection:${profile.id}`);
    clearFeedback();
    try {
      const saved = await onUpdateProfile(profile.id, {
        label: profile.label,
        providerType: profile.providerType,
        apiBase: profile.apiBase,
        apiKeyEnv: profile.apiKeyEnv,
        defaultModel: model,
        selectedModels,
      });
      await persistProductSelection(saved.id, model);
      setStatus(t("settings.providers.modelSelectionSaved"));
    } catch (saveError) {
      setError(describeProviderProbeFailure(saveError, t));
    } finally {
      setBusyAction(null);
    }
  }

  async function handleUse(profile: ProviderProfileRecord): Promise<void> {
    setBusyAction(`use:${profile.id}`);
    clearFeedback();
    try {
      const receipt = await useDesktopProvider({
        profileId: profile.id,
        model: profile.defaultModel,
        expectedRevision: profile.catalogRevision,
      });
      await onRefreshProviderProfiles();
      await persistProductSelection(receipt.profileId, receipt.model);
      setStatus(t("desktopProviders.selected", { label: profile.label, model: receipt.model }));
    } catch (useError) {
      setError(describeProviderProbeFailure(useError, t));
    } finally {
      setBusyAction(null);
    }
  }

  async function handleDelete(profileId: string): Promise<void> {
    setBusyAction(`delete:${profileId}`);
    clearFeedback();
    try {
      await onDeleteProfile(profileId);
      setConfirmingDeleteId(null);
      if (editingProfileId === profileId) {
        applySiliconFlowPreset();
      }
      setStatus(t("desktopProviders.removed"));
    } catch (deleteError) {
      setError(deleteError instanceof Error ? deleteError.message : String(deleteError));
    } finally {
      setBusyAction(null);
    }
  }

  return (
    <section className="settings-panel" aria-labelledby="providers-settings-title">
      <h1 id="providers-settings-title">{t("settings.providers.title")}</h1>
      <p className="lede">
        {t("desktopProviders.description")}
      </p>

      <div className="settings-card">
        <h2>{t("settings.providers.activeSelection")}</h2>
        <div className="field-grid">
          <div className="field">
            <label htmlFor="provider-mode">{t("settings.providers.mode")}</label>
            <select
              id="provider-mode"
              value={selection.mode}
              disabled={busy}
              onChange={(event) => {
                if (event.target.value === "default") {
                  void onSelectionChange({
                    ...selection,
                    mode: "default",
                    profileId: undefined,
                  });
                  return;
                }
                const profile = activeProfile ?? profiles[0];
                if (profile) {
                  void handleUse(profile);
                }
              }}
            >
              <option value="default">{t("settings.providers.modeRuntimeDefault")}</option>
              <option value="profile">{t("settings.providers.modeSavedProfile")}</option>
            </select>
          </div>
          <div className="field">
            <label htmlFor="provider-profile">{t("settings.providers.profile")}</label>
            <select
              id="provider-profile"
              value={selection.profileId ?? ""}
              disabled={busy || selection.mode !== "profile"}
              onChange={(event) => {
                const profile = profiles.find((item) => item.id === event.target.value);
                if (profile) {
                  void handleUse(profile);
                }
              }}
            >
              <option value="">{t("settings.providers.selectProfile")}</option>
              {profiles.map((profile) => (
                <option key={profile.id} value={profile.id}>
                  {profile.label}
                </option>
              ))}
            </select>
          </div>
          <div className="field">
            <label htmlFor="provider-model">{t("settings.providers.model")}</label>
            <input
              id="provider-model"
              value={selection.model}
              disabled={busy}
              onChange={(event) =>
                void onSelectionChange({ ...selection, model: event.target.value })
              }
            />
          </div>
        </div>
        <p className="settings-inline-note">
          {selection.mode === "profile" && activeProfile
            ? `${activeProfile.label} · ${activeProfile.apiBase} · ${providerCredentialLabel(activeProfile, t)}`
            : t("desktopProviders.defaultSelection")}
        </p>
      </div>

      <ProviderTrustPrompt
        client={settingsClient}
        workspaceId={activeWorkspaceId}
        providerIsRemote={selectedProfileIsRemote(profiles, selection)}
        workspaceName={activeWorkspaceName}
      />

      <form className="settings-card" onSubmit={(event) => void handleSecureSave(event)}>
        <div className="settings-card__heading">
          <div>
            <h2>{editingProfileId ? t("settings.providers.editSecure") : t("settings.providers.secureOnboarding")}</h2>
            <p className="settings-inline-note">
              {t("desktopProviders.onboardingHint")}
            </p>
          </div>
          <button
            type="button"
            className="secondary"
            disabled={busy}
            onClick={applySiliconFlowPreset}
          >
            {t("desktopProviders.preset")}
          </button>
        </div>
        <div className="field-grid">
          <div className="field">
            <label htmlFor="desktop-provider-preset">{t("settings.providers.preset")}</label>
            <select
              id="desktop-provider-preset"
              defaultValue=""
              disabled={busy}
              onChange={(event) => applyServicePreset(event.target.value)}
            >
              <option value="" disabled>{t("settings.providers.presetPlaceholder")}</option>
              {PROVIDER_SERVICE_PRESETS.filter((preset) => isNativeCredentialProvider(preset.providerType))
                .map((preset) => (
                  <option value={preset.id} key={preset.id}>{preset.label}</option>
                ))}
            </select>
          </div>
          <div className="field">
            <label htmlFor="profile-label">{t("settings.providers.labelField")}</label>
            <input
              id="profile-label"
              value={label}
              disabled={busy}
              onChange={(event) => setLabel(event.target.value)}
            />
          </div>
          <div className="field">
            <label htmlFor="profile-type">{t("settings.providers.typeField")}</label>
            <select
              id="profile-type"
              value={providerType}
              disabled={busy}
              onChange={(event) => {
                const next = event.target.value as NativeCredentialProviderType;
                setProviderType(next);
                setApiBase(providerDefaultApiBase(next));
                clearFeedback();
              }}
            >
              <option value="openai">{t("desktopProviders.compatible")}</option>
              <option value="openai-responses">{t("settings.providers.typeOpenaiResponses")}</option>
              <option value="anthropic">{t("settings.providers.typeAnthropic")}</option>
            </select>
          </div>
          <div className="field">
            <label htmlFor="profile-base">{t("settings.providers.apiBase")}</label>
            <input
              id="profile-base"
              value={apiBase}
              disabled={busy}
              onChange={(event) => setApiBase(event.target.value)}
            />
          </div>
          <div className="field">
            <label htmlFor="profile-default-model">{t("settings.providers.modelField")}</label>
            <input
              id="profile-default-model"
              value={defaultModel}
              disabled={busy}
              onChange={(event) => setDefaultModel(event.target.value)}
            />
          </div>
        </div>
        <div className="placeholder-note">
          {t("desktopProviders.credentialHint")}
        </div>
        <div className="field-actions">
          <button type="submit" disabled={busy}>
            <CheckIcon /> {busyAction === "save" ? t("desktopProviders.verifying") : t("desktopProviders.saveVerify")}
          </button>
          {editingProfileId ? (
            <button
              type="button"
              className="secondary"
              disabled={busy}
              onClick={applySiliconFlowPreset}
            >
              <Cross2Icon /> {t("common.cancel")}
            </button>
          ) : null}
        </div>
      </form>

      {error ? <div className="chat-error" role="alert">{t("chrome.settingsError")}</div> : null}
      {status ? <div className="placeholder-note" role="status">{status}</div> : null}
      {probeResult ? (
        <div className="placeholder-note">
          {t("desktopProviders.probeSummary", {
            count: probeResult.probe.inventoryCount,
            streaming: t(probeResult.probe.streamingSupported ? "desktopProviders.supported" : "desktopProviders.unsupported"),
            tools: t(probeResult.probe.nativeToolCallsSupported ? "desktopProviders.supported" : "desktopProviders.unsupported"),
            usage: t(probeResult.probe.usageSupported ? "desktopProviders.supported" : "desktopProviders.unsupported"),
          })}
        </div>
      ) : null}
      {completionResult ? (
        <div className="placeholder-note" role="status">
          {t("settings.providers.completionPassed", {
            model: completionResult.model,
            milliseconds: completionResult.durationMs,
          })}
        </div>
      ) : null}
      {modelResult && modelResultProfile ? (
        <ProviderModelPicker
          inventory={{ status: "ready", models: modelResult.response.models }}
          selectedModels={selectedModels}
          defaultModel={defaultModel}
          savingSelection={busyAction === `selection:${modelResultProfile.id}`}
          onSelectedModelsChange={setSelectedModels}
          onDefaultModelChange={(model) => {
            setDefaultModel(model);
            setSelectedModels((current) => current.includes(model) ? current : [...current, model]);
          }}
          onRetry={() => void handleListModels(modelResultProfile)}
          onSaveSelection={() => void handleSaveModelSelection(modelResultProfile)}
        />
      ) : null}

      <div className="settings-card">
        <h2>{t("settings.providers.catalogProfiles")}</h2>
        {profiles.length === 0 ? (
          <p className="settings-inline-note">
            {t("desktopProviders.empty")}
          </p>
        ) : (
          <div className="profile-list">
            {profiles.map((profile) => {
              const deleting = busyAction === `delete:${profile.id}`;
              return (
                <div className="profile-row" key={profile.id}>
                  <div>
                    <strong>
                      {profile.label}
                      {selection.profileId === profile.id ? t("desktopProviders.active") : ""}
                    </strong>
                    <span>
                      {providerDisplayName(profile.providerType)} · {profile.apiBase} · {" "}
                      {profile.defaultModel ?? t("desktopProviders.noDefaultModel")} · {providerCredentialLabel(profile, t)}
                    </span>
                    {confirmingDeleteId === profile.id ? (
                      <div className="settings-inline-confirm" role="alert">
                        <span>{t("settings.providers.removeCatalogConfirm")}</span>
                        <div className="field-actions">
                          <button
                            type="button"
                            className="secondary"
                            disabled={busy}
                            onClick={() => setConfirmingDeleteId(null)}
                          >
                            <Cross2Icon /> {t("common.cancel")}
                          </button>
                          <button
                            type="button"
                            className="danger"
                            disabled={busy}
                            onClick={() => void handleDelete(profile.id)}
                          >
                            <TrashIcon /> {deleting ? t("common.loading") : t("settings.providers.delete")}
                          </button>
                        </div>
                      </div>
                    ) : null}
                  </div>
                  <div className="field-actions">
                    <button
                      type="button"
                      className="secondary"
                      disabled={busy}
                      onClick={() => void handleProbe(profile)}
                    >
                      {busyAction === `probe:${profile.id}` ? t("common.loading") : t("settings.providers.test")}
                    </button>
                    <button
                      type="button"
                      className="secondary"
                      disabled={busy}
                      onClick={() => void handleListModels(profile)}
                    >
                      {busyAction === `models:${profile.id}` ? t("common.loading") : t("settings.providers.listModels")}
                    </button>
                    <button
                      type="button"
                      className="secondary"
                      disabled={busy}
                      onClick={() => void handleUse(profile)}
                    >
                      {busyAction === `use:${profile.id}` ? t("desktopProviders.selecting") : t("settings.providers.use")}
                    </button>
                    {isNativeCredentialProvider(profile.providerType) ? (
                      <button
                        type="button"
                        className="secondary"
                        disabled={busy}
                        onClick={() => startReconfigure(profile)}
                      >
                        <Pencil2Icon /> {t("desktopProviders.reconfigure")}
                      </button>
                    ) : null}
                    <button
                      type="button"
                      className="danger"
                      disabled={busy || confirmingDeleteId === profile.id}
                      onClick={() => setConfirmingDeleteId(profile.id)}
                    >
                      <TrashIcon /> {t("desktopProviders.remove")}
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </section>
  );
}
