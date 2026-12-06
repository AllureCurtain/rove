"use client";

import {
  type FormEvent,
  type KeyboardEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";

import { useCopy } from "../copy/CopyProvider";
import { createWorkbenchApiClient } from "../product/product-client";
import {
  createEmptySkillDraft,
  describeSkillBlockers,
  parseSkillRef,
  parseSkillSource,
  parseSnapshotResources,
  skillAvailabilityLabel,
  skillBundleFromDraft,
  skillDraftFromBundle,
  skillDraftFromDetail,
  skillDraftFromDraft,
  SKILL_LIMITS,
  SKILL_RESOURCE_TEMPLATES,
  SKILL_SCOPES,
  type FrozenSkillResource,
  type SkillDetail,
  type SkillDraftSaveResponse,
  type SkillDraftView,
  type SkillEditorDraft,
  type SkillResourceInput,
  type SkillRunSnapshot,
  type SkillScope,
  type SkillSnapshotSummary,
  type SkillView,
  type SkillsTranslator,
  type SkillsWorkbenchClient,
} from "./skills-settings-model";

export interface SkillsSettingsProps {
  workspaceId: string;
  sessionId?: string;
  onOpenSession?: (sessionId: string) => void;
}

type LoadState<T> =
  | { status: "loading" }
  | { status: "error"; error: string }
  | { status: "ready"; value: T };

type DetailState =
  | { status: "loading"; reference: string }
  | { status: "error"; reference: string; error: string }
  | { status: "ready"; reference: string; value: SkillDetail };

type SnapshotDetailState =
  | { status: "loading"; key: string }
  | { status: "error"; key: string; error: string }
  | {
      status: "ready";
      key: string;
      snapshot: SkillRunSnapshot;
      resources: FrozenSkillResource[];
    };

interface EditorState {
  kind: "skill" | "draft";
  mode: "create" | "edit" | "import";
  scope: SkillScope;
  skillRef?: string;
  draftId?: string;
  draft: SkillEditorDraft;
  importText: string;
  importParsed: boolean;
  saving: boolean;
  error?: string;
}

interface DraftConfirmationState {
  draft: SkillDraftView;
  scope: SkillScope;
  enable: boolean;
  overwrite: boolean;
  saving: boolean;
  error?: string;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function snapshotKey(snapshot: Pick<SkillSnapshotSummary, "run_id" | "skill_ref">): string {
  return `${snapshot.run_id}\n${snapshot.skill_ref}`;
}

function upsertSkill(skills: SkillView[], saved: SkillView): SkillView[] {
  return [...skills.filter((skill) => skill.skill_ref !== saved.skill_ref), saved].sort(
    (left, right) => left.skill_ref.localeCompare(right.skill_ref),
  );
}

function upsertDraft(drafts: SkillDraftView[], saved: SkillDraftView): SkillDraftView[] {
  return [...drafts.filter((draft) => draft.id !== saved.id), saved].sort((left, right) =>
    right.updated_at.localeCompare(left.updated_at),
  );
}

function SkillsDialog({
  title,
  description,
  busy,
  closeLabel,
  closeAriaLabel,
  onClose,
  children,
}: {
  title: string;
  description: string;
  busy: boolean;
  closeLabel: string;
  closeAriaLabel: string;
  onClose: () => void;
  children: ReactNode;
}) {
  const dialogRef = useRef<HTMLDivElement>(null);
  const titleId = useId();
  const descriptionId = useId();

  useEffect(() => {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const dialog = dialogRef.current;
    const first = dialog?.querySelector<HTMLElement>("[data-skills-autofocus]");
    (first ?? dialog)?.focus();
    return () => previous?.focus();
  }, []);

  function handleKeyDown(event: KeyboardEvent<HTMLDivElement>): void {
    if (event.key === "Escape" && !busy) {
      event.preventDefault();
      onClose();
      return;
    }
    if (event.key !== "Tab") {
      return;
    }
    const focusable = Array.from(
      event.currentTarget.querySelectorAll<HTMLElement>(
        'button:not(:disabled), input:not(:disabled), textarea:not(:disabled), select:not(:disabled), [tabindex="0"]',
      ),
    ).filter((element) => element.getAttribute("aria-hidden") !== "true");
    if (focusable.length === 0) {
      event.preventDefault();
      event.currentTarget.focus();
      return;
    }
    const first = focusable[0];
    const last = focusable[focusable.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  }

  return (
    <div
      className="skills-settings-dialog-backdrop"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !busy) {
          onClose();
        }
      }}
    >
      <div
        ref={dialogRef}
        className="skills-settings-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={descriptionId}
        aria-busy={busy}
        tabIndex={-1}
        onKeyDown={handleKeyDown}
      >
        <header className="skills-settings-dialog-header">
          <div>
            <h3 id={titleId}>{title}</h3>
            <p id={descriptionId}>{description}</p>
          </div>
          <button
            type="button"
            className="skills-settings-button skills-settings-button-quiet"
            aria-label={closeAriaLabel}
            disabled={busy}
            onClick={onClose}
          >
            {closeLabel}
          </button>
        </header>
        {children}
      </div>
    </div>
  );
}

function DataState({
  loading,
  error,
  empty,
  loadingLabel,
  emptyLabel,
  retryLabel,
  onRetry,
  children,
}: {
  loading: boolean;
  error?: string;
  empty: boolean;
  loadingLabel: string;
  emptyLabel: string;
  retryLabel?: string;
  onRetry?: () => void;
  children: ReactNode;
}) {
  if (loading) {
    return (
      <div className="skills-settings-state" role="status">
        <span className="skills-settings-spinner" aria-hidden="true" />
        {loadingLabel}
      </div>
    );
  }
  if (error) {
    return (
      <div className="skills-settings-state skills-settings-state-error" role="alert">
        <p>{error}</p>
        {onRetry ? (
          <button type="button" className="skills-settings-button" onClick={onRetry}>
            {retryLabel ?? "Retry"}
          </button>
        ) : null}
      </div>
    );
  }
  if (empty) {
    return (
      <div className="skills-settings-state" role="status">
        {emptyLabel}
      </div>
    );
  }
  return children;
}

function ResourceList({
  resources,
  frozen = false,
  t,
}: {
  resources: Array<SkillResourceInput & { content_hash?: string }>;
  frozen?: boolean;
  t: SkillsTranslator;
}) {
  if (resources.length === 0) {
    return <p className="skills-settings-muted">{t("skills.settings.noResourcesIncluded")}</p>;
  }
  return (
    <div className="skills-settings-resource-list">
      {resources.map((resource) => (
        <details className="skills-settings-resource" key={resource.path}>
          <summary>
            <code>{resource.path}</code>
            <span>{resource.media_type ?? t("skills.settings.utf8Text")}</span>
          </summary>
          {resource.content_hash ? (
            <p className="skills-settings-meta">
              {frozen ? t("skills.settings.frozenResourceHash") : t("skills.settings.resourceHash")}:{" "}
              <code>{resource.content_hash}</code>
            </p>
          ) : null}
          <pre className="skills-settings-code" tabIndex={0}>
            {resource.content}
          </pre>
        </details>
      ))}
    </div>
  );
}

function SessionLink({
  sessionId,
  openSessionAriaLabel,
  onOpenSession,
}: {
  sessionId: string;
  openSessionAriaLabel: string;
  onOpenSession?: (sessionId: string) => void;
}) {
  if (!onOpenSession) {
    return <code>{sessionId}</code>;
  }
  return (
    <button
      type="button"
      className="skills-settings-link"
      onClick={() => onOpenSession(sessionId)}
      aria-label={openSessionAriaLabel}
    >
      {sessionId}
    </button>
  );
}

/**
 * Skills management is deliberately independent of run attachment. Saving or
 * enabling a Skill changes managed source state only; old runs keep their
 * frozen snapshots and any command still crosses normal tool approvals.
 */
export function SkillsSettings({
  workspaceId,
  sessionId,
  onOpenSession,
}: SkillsSettingsProps) {
  const { t } = useCopy();
  const client = useMemo(
    () => createWorkbenchApiClient() as unknown as SkillsWorkbenchClient,
    [],
  );
  const instanceId = useId();
  const editorId = useId();
  const mountedRef = useRef(true);
  const contextKey = `${workspaceId}\n${sessionId ?? ""}`;
  const contextKeyRef = useRef(contextKey);
  contextKeyRef.current = contextKey;

  const [scope, setScope] = useState<SkillScope>("workspace");
  const [skillsState, setSkillsState] = useState<LoadState<SkillView[]>>({ status: "loading" });
  const [selectedSkillRef, setSelectedSkillRef] = useState<string | null>(null);
  const [detailState, setDetailState] = useState<DetailState | null>(null);
  const [draftsState, setDraftsState] = useState<LoadState<SkillDraftView[]>>({ status: "loading" });
  const [snapshotsState, setSnapshotsState] = useState<LoadState<SkillSnapshotSummary[]>>({
    status: "loading",
  });
  const [snapshotTruncated, setSnapshotTruncated] = useState(false);
  const [snapshotTotal, setSnapshotTotal] = useState(0);
  const [selectedSnapshotKey, setSelectedSnapshotKey] = useState<string | null>(null);
  const [snapshotDetail, setSnapshotDetail] = useState<SnapshotDetailState | null>(null);
  const [editor, setEditor] = useState<EditorState | null>(null);
  const [draftConfirmation, setDraftConfirmation] = useState<DraftConfirmationState | null>(null);
  const [templateId, setTemplateId] = useState(SKILL_RESOURCE_TEMPLATES[0].id);
  const [pendingSkillRef, setPendingSkillRef] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  const listGenerationRef = useRef(0);
  const detailGenerationRef = useRef(0);
  const draftsGenerationRef = useRef(0);
  const snapshotsGenerationRef = useRef(0);
  const snapshotDetailGenerationRef = useRef(0);
  const listAbortRef = useRef<AbortController | null>(null);
  const detailAbortRef = useRef<AbortController | null>(null);
  const draftsAbortRef = useRef<AbortController | null>(null);
  const snapshotsAbortRef = useRef<AbortController | null>(null);
  const snapshotDetailAbortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      listGenerationRef.current += 1;
      detailGenerationRef.current += 1;
      draftsGenerationRef.current += 1;
      snapshotsGenerationRef.current += 1;
      snapshotDetailGenerationRef.current += 1;
      listAbortRef.current?.abort();
      detailAbortRef.current?.abort();
      draftsAbortRef.current?.abort();
      snapshotsAbortRef.current?.abort();
      snapshotDetailAbortRef.current?.abort();
    };
  }, []);

  const loadSkills = useCallback(async () => {
    const generation = ++listGenerationRef.current;
    listAbortRef.current?.abort();
    const controller = new AbortController();
    listAbortRef.current = controller;
    const expectedWorkspace = workspaceId;
    setSkillsState({ status: "loading" });
    try {
      const response = await client.listSkills(workspaceId, { signal: controller.signal });
      if (
        mountedRef.current &&
        generation === listGenerationRef.current &&
        contextKeyRef.current.split("\n")[0] === expectedWorkspace &&
        !controller.signal.aborted
      ) {
        setSkillsState({ status: "ready", value: response.skills });
      }
    } catch (error) {
      if (
        mountedRef.current &&
        generation === listGenerationRef.current &&
        !controller.signal.aborted
      ) {
        setSkillsState({ status: "error", error: errorText(error) });
      }
    } finally {
      if (listAbortRef.current === controller) {
        listAbortRef.current = null;
      }
    }
  }, [client, workspaceId]);

  const loadDrafts = useCallback(async () => {
    const generation = ++draftsGenerationRef.current;
    draftsAbortRef.current?.abort();
    if (!sessionId) {
      setDraftsState({ status: "ready", value: [] });
      return;
    }
    const controller = new AbortController();
    draftsAbortRef.current = controller;
    const expectedContext = contextKey;
    setDraftsState({ status: "loading" });
    try {
      const response = await client.listSkillDrafts(sessionId, { signal: controller.signal });
      if (
        mountedRef.current &&
        generation === draftsGenerationRef.current &&
        contextKeyRef.current === expectedContext &&
        !controller.signal.aborted
      ) {
        setDraftsState({
          status: "ready",
          value: response.drafts.filter((draft) => draft.workspace_id === workspaceId),
        });
      }
    } catch (error) {
      if (
        mountedRef.current &&
        generation === draftsGenerationRef.current &&
        !controller.signal.aborted
      ) {
        setDraftsState({ status: "error", error: errorText(error) });
      }
    } finally {
      if (draftsAbortRef.current === controller) {
        draftsAbortRef.current = null;
      }
    }
  }, [client, contextKey, sessionId, workspaceId]);

  const loadSnapshots = useCallback(async () => {
    const generation = ++snapshotsGenerationRef.current;
    snapshotsAbortRef.current?.abort();
    if (!sessionId) {
      setSnapshotsState({ status: "ready", value: [] });
      setSnapshotTotal(0);
      setSnapshotTruncated(false);
      return;
    }
    const controller = new AbortController();
    snapshotsAbortRef.current = controller;
    const expectedContext = contextKeyRef.current;
    setSnapshotsState({ status: "loading" });
    try {
      const response = await client.listSkillSnapshots(sessionId, undefined, {
        signal: controller.signal,
      });
      if (
        mountedRef.current &&
        generation === snapshotsGenerationRef.current &&
        contextKeyRef.current === expectedContext &&
        !controller.signal.aborted
      ) {
        setSnapshotsState({ status: "ready", value: response.snapshots });
        setSnapshotTotal(response.total);
        setSnapshotTruncated(response.truncated);
      }
    } catch (error) {
      if (
        mountedRef.current &&
        generation === snapshotsGenerationRef.current &&
        !controller.signal.aborted
      ) {
        setSnapshotsState({ status: "error", error: errorText(error) });
      }
    } finally {
      if (snapshotsAbortRef.current === controller) {
        snapshotsAbortRef.current = null;
      }
    }
  }, [client, sessionId]);

  useEffect(() => {
    void loadSkills();
    return () => {
      listGenerationRef.current += 1;
      listAbortRef.current?.abort();
    };
  }, [loadSkills]);

  useEffect(() => {
    setSelectedSkillRef(null);
    setDetailState(null);
    detailGenerationRef.current += 1;
    detailAbortRef.current?.abort();
    setEditor(null);
    setDraftConfirmation(null);
    setNotice(null);
    setActionError(null);
    setPendingSkillRef(null);
  }, [workspaceId]);

  useEffect(() => {
    void loadDrafts();
    return () => {
      draftsGenerationRef.current += 1;
      draftsAbortRef.current?.abort();
    };
  }, [loadDrafts]);

  useEffect(() => {
    setSelectedSnapshotKey(null);
    setSnapshotDetail(null);
    snapshotDetailGenerationRef.current += 1;
    snapshotDetailAbortRef.current?.abort();
    void loadSnapshots();
    return () => {
      snapshotsGenerationRef.current += 1;
      snapshotsAbortRef.current?.abort();
      snapshotDetailGenerationRef.current += 1;
      snapshotDetailAbortRef.current?.abort();
    };
  }, [loadSnapshots]);

  const loadSkillDetail = useCallback(
    async (reference: string) => {
      const generation = ++detailGenerationRef.current;
      detailAbortRef.current?.abort();
      const controller = new AbortController();
      detailAbortRef.current = controller;
      const expectedContext = contextKeyRef.current;
      setDetailState({ status: "loading", reference });
      try {
        const parsed = parseSkillRef(reference);
        const detail = await client.getSkill(workspaceId, parsed.scope, parsed.name, {
          signal: controller.signal,
        });
        if (
          mountedRef.current &&
          generation === detailGenerationRef.current &&
          contextKeyRef.current === expectedContext &&
          !controller.signal.aborted
        ) {
          setDetailState({ status: "ready", reference, value: detail });
        }
      } catch (error) {
        if (
          mountedRef.current &&
          generation === detailGenerationRef.current &&
          !controller.signal.aborted
        ) {
          setDetailState({ status: "error", reference, error: errorText(error) });
        }
      } finally {
        if (detailAbortRef.current === controller) {
          detailAbortRef.current = null;
        }
      }
    },
    [client, workspaceId],
  );

  function selectSkill(reference: string): void {
    setSelectedSkillRef(reference);
    void loadSkillDetail(reference);
  }

  function changeScope(nextScope: SkillScope): void {
    if (nextScope === scope) {
      return;
    }
    setScope(nextScope);
    setSelectedSkillRef(null);
    setDetailState(null);
    detailGenerationRef.current += 1;
    detailAbortRef.current?.abort();
  }

  function handleScopeKeys(event: KeyboardEvent<HTMLButtonElement>): void {
    const current = SKILL_SCOPES.indexOf(scope);
    let next: number | null = null;
    if (event.key === "ArrowRight" || event.key === "ArrowDown") {
      next = (current + 1) % SKILL_SCOPES.length;
    } else if (event.key === "ArrowLeft" || event.key === "ArrowUp") {
      next = (current - 1 + SKILL_SCOPES.length) % SKILL_SCOPES.length;
    } else if (event.key === "Home") {
      next = 0;
    } else if (event.key === "End") {
      next = SKILL_SCOPES.length - 1;
    }
    if (next !== null) {
      event.preventDefault();
      const nextScope = SKILL_SCOPES[next];
      changeScope(nextScope);
      document.getElementById(`${instanceId}-scope-${nextScope}`)?.focus();
    }
  }

  async function toggleSkill(skill: SkillView): Promise<void> {
    if (pendingSkillRef) {
      return;
    }
    const expectedContext = contextKeyRef.current;
    const parsed = parseSkillRef(skill.skill_ref);
    setPendingSkillRef(skill.skill_ref);
    setActionError(null);
    setNotice(null);
    try {
      const saved = await client.setSkillEnabled(
        workspaceId,
        parsed.scope,
        parsed.name,
        { enabled: !skill.enabled },
      );
      if (!mountedRef.current || contextKeyRef.current !== expectedContext) {
        return;
      }
      setSkillsState((current) =>
        current.status === "ready"
          ? { status: "ready", value: upsertSkill(current.value, saved) }
          : current,
      );
      setDetailState((current) =>
        current?.status === "ready" && current.reference === saved.skill_ref
          ? {
              ...current,
              value: { ...current.value, skill: saved },
            }
          : current,
      );
      const blockers = describeSkillBlockers(saved, t);
      setNotice(
        blockers.length > 0
          ? t("skills.settings.enablementBlockedNotice", {
              ref: saved.skill_ref,
              blockers: blockers.join(" "),
            })
          : saved.enabled
            ? t("skills.settings.enablementSavedEnabled", { ref: saved.skill_ref })
            : t("skills.settings.enablementSavedDisabled", { ref: saved.skill_ref }),
      );
    } catch (error) {
      if (mountedRef.current && contextKeyRef.current === expectedContext) {
        setActionError(errorText(error));
      }
    } finally {
      if (mountedRef.current && contextKeyRef.current === expectedContext) {
        setPendingSkillRef(null);
      }
    }
  }

  function openSkillEditor(mode: "create" | "edit" | "import", detail?: SkillDetail): void {
    setTemplateId(SKILL_RESOURCE_TEMPLATES[0].id);
    setEditor({
      kind: "skill",
      mode,
      scope,
      skillRef: detail?.skill.skill_ref,
      draft: detail ? skillDraftFromDetail(detail) : createEmptySkillDraft(),
      importText: "",
      importParsed: false,
      saving: false,
    });
  }

  function openDraftEditor(draft?: SkillDraftView): void {
    if (!sessionId) {
      return;
    }
    setTemplateId(SKILL_RESOURCE_TEMPLATES[0].id);
    setEditor({
      kind: "draft",
      mode: draft ? "edit" : "create",
      scope: "workspace",
      draftId: draft?.id,
      draft: draft ? skillDraftFromDraft(draft) : createEmptySkillDraft(),
      importText: "",
      importParsed: true,
      saving: false,
    });
  }

  function updateEditorDraft(patch: Partial<SkillEditorDraft>): void {
    setEditor((current) =>
      current ? { ...current, draft: { ...current.draft, ...patch }, error: undefined } : current,
    );
  }

  function updateResource(index: number, patch: Partial<SkillResourceInput>): void {
    if (!editor) {
      return;
    }
    updateEditorDraft({
      resources: editor.draft.resources.map((resource, resourceIndex) =>
        resourceIndex === index ? { ...resource, ...patch } : resource,
      ),
    });
  }

  function addResource(): void {
    if (!editor || editor.draft.resources.length >= SKILL_LIMITS.resources) {
      return;
    }
    const template =
      SKILL_RESOURCE_TEMPLATES.find((candidate) => candidate.id === templateId) ??
      SKILL_RESOURCE_TEMPLATES[0];
    let path = template.path;
    let suffix = 2;
    while (editor.draft.resources.some((resource) => resource.path === path)) {
      const dot = template.path.lastIndexOf(".");
      path = `${template.path.slice(0, dot)}-${suffix}${template.path.slice(dot)}`;
      suffix += 1;
    }
    updateEditorDraft({
      resources: [
        ...editor.draft.resources,
        { path, content: template.content, media_type: template.mediaType },
      ],
    });
  }

  function parseImportIntoForm(): void {
    if (!editor) {
      return;
    }
    try {
      const parsed = skillDraftFromBundle(parseSkillSource(editor.importText));
      setEditor({ ...editor, draft: parsed, importParsed: true, error: undefined });
    } catch (error) {
      setEditor({ ...editor, error: errorText(error) });
    }
  }

  async function handleImportFile(file: File | undefined): Promise<void> {
    if (!file || !editor || editor.kind !== "skill" || editor.mode !== "import") {
      return;
    }
    if (file.size > SKILL_LIMITS.importBytes) {
      setEditor({ ...editor, error: t("skills.settings.importFileTooLarge") });
      return;
    }
    try {
      const text = await file.text();
      if (mountedRef.current) {
        setEditor((current) =>
          current?.mode === "import"
            ? { ...current, importText: text, importParsed: false, error: undefined }
            : current,
        );
      }
    } catch (error) {
      if (mountedRef.current) {
        setEditor((current) =>
          current?.mode === "import" ? { ...current, error: errorText(error) } : current,
        );
      }
    }
  }

  function applySavedDetail(detail: SkillDetail): void {
    setSkillsState((current) => ({
      status: "ready",
      value: upsertSkill(current.status === "ready" ? current.value : [], detail.skill),
    }));
    setSelectedSkillRef(detail.skill.skill_ref);
    detailGenerationRef.current += 1;
    detailAbortRef.current?.abort();
    setDetailState({
      status: "ready",
      reference: detail.skill.skill_ref,
      value: detail,
    });
  }

  async function submitEditor(event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    if (!editor || editor.saving) {
      return;
    }
    const operation = editor;
    const expectedContext = contextKeyRef.current;
    let sourceDraft = operation.draft;
    if (operation.kind === "skill" && operation.mode === "import" && !operation.importParsed) {
      try {
        sourceDraft = skillDraftFromBundle(parseSkillSource(operation.importText));
      } catch (error) {
        setEditor({ ...operation, error: errorText(error) });
        return;
      }
    }
    let bundle;
    try {
      bundle = skillBundleFromDraft(sourceDraft);
    } catch (error) {
      setEditor({ ...operation, error: errorText(error) });
      return;
    }
    setEditor({ ...operation, draft: sourceDraft, saving: true, error: undefined });
    setActionError(null);
    setNotice(null);
    try {
      if (operation.kind === "skill") {
        const request = {
          ...bundle,
          scope: operation.scope,
          overwrite: operation.mode === "edit",
        };
        let saved: SkillDetail;
        if (operation.mode === "edit" && operation.skillRef) {
          const original = parseSkillRef(operation.skillRef);
          saved = await client.updateSkill(
            workspaceId,
            original.scope,
            original.name,
            request,
          );
        } else if (operation.mode === "import") {
          saved = await client.importSkill(workspaceId, request);
        } else {
          saved = await client.createSkill(workspaceId, request);
        }
        if (!mountedRef.current || contextKeyRef.current !== expectedContext) {
          return;
        }
        applySavedDetail(saved);
        setEditor(null);
        setNotice(
          t("skills.settings.savedSkillNotice", {
            ref: saved.skill.skill_ref,
            verb:
              operation.mode === "edit"
                ? t("skills.settings.verbUpdated")
                : operation.mode === "import"
                  ? t("skills.settings.verbImported")
                  : t("skills.settings.verbCreated"),
          }),
        );
      } else {
        if (!sessionId) {
          throw new Error(t("skills.settings.missingSessionForDraft"));
        }
        const saved =
          operation.mode === "edit" && operation.draftId
            ? await client.updateSkillDraft(operation.draftId, bundle)
            : await client.createSkillDraft(sessionId, bundle);
        if (!mountedRef.current || contextKeyRef.current !== expectedContext) {
          return;
        }
        setDraftsState((current) => ({
          status: "ready",
          value: upsertDraft(current.status === "ready" ? current.value : [], saved),
        }));
        setEditor(null);
        setNotice(t("skills.settings.draftSavedNotice"));
      }
    } catch (error) {
      if (mountedRef.current && contextKeyRef.current === expectedContext) {
        setEditor((current) =>
          current ? { ...current, saving: false, error: errorText(error) } : current,
        );
      }
    }
  }

  async function confirmDraftSave(event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    if (!draftConfirmation || draftConfirmation.saving) {
      return;
    }
    const confirmation = draftConfirmation;
    const expectedContext = contextKeyRef.current;
    setDraftConfirmation({ ...confirmation, saving: true, error: undefined });
    setActionError(null);
    setNotice(null);
    try {
      const response: SkillDraftSaveResponse = await client.saveSkillDraft(confirmation.draft.id, {
        scope: confirmation.scope,
        enable: confirmation.enable,
        overwrite: confirmation.overwrite,
      });
      if (!mountedRef.current || contextKeyRef.current !== expectedContext) {
        return;
      }
      setDraftsState((current) => ({
        status: "ready",
        value: upsertDraft(current.status === "ready" ? current.value : [], response.draft),
      }));
      applySavedDetail(response.skill);
      setScope(confirmation.scope);
      setDraftConfirmation(null);
      const blockers = describeSkillBlockers(response.skill.skill, t);
      const scopeLabel =
        confirmation.scope === "global"
          ? t("skills.settings.scopeGlobal")
          : t("skills.settings.scopeWorkspace");
      setNotice(
        blockers.length > 0
          ? t("skills.settings.draftSavedToScopeBlocked", {
              scope: scopeLabel,
              blockers: blockers.join(" "),
            })
          : t("skills.settings.draftSavedToScopeReady", {
              scope: scopeLabel,
              availability: confirmation.enable
                ? t("skills.settings.draftAvailabilityEnabled")
                : t("skills.settings.draftAvailabilityDisabled"),
            }),
      );
    } catch (error) {
      if (mountedRef.current && contextKeyRef.current === expectedContext) {
        setDraftConfirmation((current) =>
          current ? { ...current, saving: false, error: errorText(error) } : current,
        );
      }
    }
  }

  async function selectSnapshot(summary: SkillSnapshotSummary): Promise<void> {
    if (!sessionId) {
      return;
    }
    const key = snapshotKey(summary);
    const generation = ++snapshotDetailGenerationRef.current;
    snapshotDetailAbortRef.current?.abort();
    const controller = new AbortController();
    snapshotDetailAbortRef.current = controller;
    const expectedContext = contextKeyRef.current;
    setSelectedSnapshotKey(key);
    setSnapshotDetail({ status: "loading", key });
    try {
      const snapshot = await client.getSkillSnapshot(
        sessionId,
        summary.skill_ref,
        { runId: summary.run_id },
        { signal: controller.signal },
      );
      const resources = parseSnapshotResources(snapshot.resources_json);
      if (
        mountedRef.current &&
        generation === snapshotDetailGenerationRef.current &&
        contextKeyRef.current === expectedContext &&
        !controller.signal.aborted
      ) {
        setSnapshotDetail({ status: "ready", key, snapshot, resources });
      }
    } catch (error) {
      if (
        mountedRef.current &&
        generation === snapshotDetailGenerationRef.current &&
        !controller.signal.aborted
      ) {
        setSnapshotDetail({ status: "error", key, error: errorText(error) });
      }
    } finally {
      if (snapshotDetailAbortRef.current === controller) {
        snapshotDetailAbortRef.current = null;
      }
    }
  }

  const skills = skillsState.status === "ready" ? skillsState.value : [];
  const scopedSkills = useMemo(
    () =>
      skills.filter((skill) => {
        try {
          return parseSkillRef(skill.skill_ref).scope === scope;
        } catch {
          return false;
        }
      }),
    [skills, scope],
  );
  const drafts = draftsState.status === "ready" ? draftsState.value : [];
  const snapshots = snapshotsState.status === "ready" ? snapshotsState.value : [];
  const selectedSnapshot = snapshots.find((snapshot) => snapshotKey(snapshot) === selectedSnapshotKey);
  const refreshing =
    skillsState.status === "loading" ||
    draftsState.status === "loading" ||
    snapshotsState.status === "loading";

  return (
    <section className="skills-settings" aria-labelledby={`${instanceId}-title`}>
      <header className="skills-settings-header">
        <div>
          <p className="skills-settings-eyebrow">{t("skills.settings.eyebrow")}</p>
          <h2 id={`${instanceId}-title`}>{t("skills.settings.title")}</h2>
          <p className="skills-settings-description">
            {t("skills.settings.description")}
          </p>
        </div>
        <button
          type="button"
          className="skills-settings-button"
          disabled={refreshing}
          onClick={() => {
            void loadSkills();
            void loadDrafts();
            void loadSnapshots();
            if (selectedSkillRef) {
              void loadSkillDetail(selectedSkillRef);
            }
          }}
        >
          {refreshing ? t("skills.settings.refreshing") : t("skills.settings.refreshAll")}
        </button>
      </header>

      <p className="skills-settings-note">
        <strong>{t("skills.settings.safetyLead")}</strong> {t("skills.settings.safetyBody")}
      </p>
      {notice ? (
        <div className="skills-settings-notice" role="status" aria-live="polite">
          {notice}
        </div>
      ) : null}
      {actionError ? (
        <div className="skills-settings-error" role="alert">
          {actionError}
        </div>
      ) : null}

      <div className="skills-settings-toolbar">
        <div className="skills-settings-tabs" role="tablist" aria-label={t("skills.settings.scopeAriaLabel")}>
          {SKILL_SCOPES.map((tabScope) => (
            <button
              type="button"
              role="tab"
              id={`${instanceId}-scope-${tabScope}`}
              key={tabScope}
              className="skills-settings-tab"
              aria-selected={scope === tabScope}
              aria-controls={`${instanceId}-catalog`}
              tabIndex={scope === tabScope ? 0 : -1}
              onKeyDown={handleScopeKeys}
              onClick={() => changeScope(tabScope)}
            >
              {tabScope === "global"
                ? t("skills.settings.scopeGlobal")
                : t("skills.settings.scopeWorkspace")}
            </button>
          ))}
        </div>
        <button
          type="button"
          className="skills-settings-button skills-settings-button-primary"
          onClick={() => openSkillEditor("create")}
        >
          {t("skills.settings.newSkill")}
        </button>
        <button
          type="button"
          className="skills-settings-button"
          onClick={() => openSkillEditor("import")}
        >
          {t("skills.settings.importSkill")}
        </button>
      </div>

      <div
        className="skills-settings-workspace"
        role="tabpanel"
        id={`${instanceId}-catalog`}
        aria-labelledby={`${instanceId}-scope-${scope}`}
      >
        <section className="skills-settings-panel" aria-labelledby={`${instanceId}-catalog-title`}>
          <div className="skills-settings-section-heading">
            <div>
              <h3 id={`${instanceId}-catalog-title`}>
                {scope === "global"
                  ? t("skills.settings.scopeGlobalCatalogTitle")
                  : t("skills.settings.scopeWorkspaceCatalogTitle")}
              </h3>
              <p className="skills-settings-description">
                {scopedSkills.length === 1
                  ? t("skills.settings.packageCountOne", { count: scopedSkills.length })
                  : t("skills.settings.packageCountMany", { count: scopedSkills.length })}
              </p>
            </div>
          </div>
          <DataState
            loading={skillsState.status === "loading"}
            error={skillsState.status === "error" ? skillsState.error : undefined}
            empty={skillsState.status === "ready" && scopedSkills.length === 0}
            loadingLabel={t("skills.settings.loadingCatalog")}
            emptyLabel={
              scope === "global"
                ? t("skills.settings.emptyCatalogGlobal")
                : t("skills.settings.emptyCatalogWorkspace")
            }
            retryLabel={t("skills.settings.retry")}
            onRetry={() => void loadSkills()}
          >
            <ul
              className="skills-settings-list"
              aria-label={
                scope === "global"
                  ? t("skills.settings.catalogAriaGlobal")
                  : t("skills.settings.catalogAriaWorkspace")
              }
            >
              {scopedSkills.map((skill) => {
                const summary = skill.summary;
                const name = summary?.name ?? skill.skill_ref;
                const blockers = describeSkillBlockers(skill, t);
                const pending = pendingSkillRef === skill.skill_ref;
                return (
                  <li
                    className="skills-settings-skill-row"
                    key={skill.skill_ref}
                    data-selected={selectedSkillRef === skill.skill_ref}
                    aria-busy={pending}
                  >
                    <button
                      type="button"
                      className="skills-settings-skill-select"
                      aria-pressed={selectedSkillRef === skill.skill_ref}
                      onClick={() => selectSkill(skill.skill_ref)}
                    >
                      <strong>{summary?.title || name}</strong>
                      <code>{skill.skill_ref}</code>
                      <span>{summary?.description ?? skill.error ?? t("skills.settings.invalidPackage")}</span>
                      {summary ? (
                        <small className="skills-settings-meta">
                          {t("skills.settings.resourceMetaSummary", {
                            version: summary.version,
                            count: skill.resources.length,
                            trust: summary.trust,
                          })}
                        </small>
                      ) : null}
                    </button>
                    {blockers.length > 0 ? (
                      <div className="skills-settings-blockers">
                        {blockers.map((reason) => (
                          <p key={reason}>{reason}</p>
                        ))}
                      </div>
                    ) : null}
                    <div className="skills-settings-row-footer">
                      <span
                        className={`skills-settings-badge${blockers.length > 0 ? " skills-settings-badge-blocked" : ""}`}
                      >
                        {skillAvailabilityLabel(skill, t)}
                      </span>
                      <button
                        type="button"
                        className="skills-settings-button"
                        disabled={pendingSkillRef !== null || !summary}
                        onClick={() => void toggleSkill(skill)}
                      >
                        {pending
                          ? t("skills.settings.savingEnablement")
                          : skill.enabled
                            ? t("skills.settings.disableAction", { name })
                            : t("skills.settings.enableAction", { name })}
                      </button>
                    </div>
                  </li>
                );
              })}
            </ul>
          </DataState>
        </section>

        <section className="skills-settings-panel" aria-labelledby={`${instanceId}-detail-title`}>
          <div className="skills-settings-section-heading">
            <div>
              <h3 id={`${instanceId}-detail-title`}>{t("skills.settings.detailTitle")}</h3>
              <p className="skills-settings-description">
                {t("skills.settings.detailDescription")}
              </p>
            </div>
            {detailState?.status === "ready" && detailState.value.skill.summary ? (
              <button
                type="button"
                className="skills-settings-button"
                onClick={() => openSkillEditor("edit", detailState.value)}
              >
                {t("skills.settings.editSkill")}
              </button>
            ) : null}
          </div>
          {!detailState ? (
            <div className="skills-settings-state" role="status">
              {t("skills.settings.detailEmptyPrompt")}
            </div>
          ) : (
            <DataState
              loading={detailState.status === "loading"}
              error={detailState.status === "error" ? detailState.error : undefined}
              empty={false}
              loadingLabel={t("skills.settings.detailLoading")}
              emptyLabel={t("skills.settings.detailEmpty")}
              retryLabel={t("skills.settings.retry")}
              onRetry={() => void loadSkillDetail(detailState.reference)}
            >
              {detailState.status === "ready" ? (
                <article className="skills-settings-detail">
                  <header className="skills-settings-detail-header">
                    <h4>{detailState.value.skill.summary?.title ?? detailState.reference}</h4>
                    <code>{detailState.reference}</code>
                    <p className="skills-settings-description">
                      {detailState.value.skill.summary?.description}
                    </p>
                  </header>
                  {detailState.value.skill.summary ? (
                    <dl className="skills-settings-facts">
                      <dt>{t("skills.settings.factVersionHash")}</dt>
                      <dd>
                        {detailState.value.skill.summary.version} · <code>{detailState.value.skill.summary.content_hash}</code>
                      </dd>
                      <dt>{t("skills.settings.factSource")}</dt>
                      <dd><code>{detailState.value.skill.summary.source_path}</code></dd>
                      <dt>{t("skills.settings.factTags")}</dt>
                      <dd>{detailState.value.skill.summary.tags.join(", ") || t("skills.settings.none")}</dd>
                      <dt>{t("skills.settings.factReferences")}</dt>
                      <dd>{detailState.value.skill.summary.references.join(", ") || t("skills.settings.none")}</dd>
                    </dl>
                  ) : null}
                  {describeSkillBlockers(detailState.value.skill, t).map((reason) => (
                    <p className="skills-settings-blockers" key={reason}>{reason}</p>
                  ))}
                  <section className="skills-settings-subsection" aria-labelledby={`${instanceId}-body-title`}>
                    <h4 id={`${instanceId}-body-title`}>{t("skills.settings.bodyHeading")}</h4>
                    <pre className="skills-settings-code" tabIndex={0}>{detailState.value.body}</pre>
                  </section>
                  <section className="skills-settings-subsection" aria-labelledby={`${instanceId}-resources-title`}>
                    <h4 id={`${instanceId}-resources-title`}>{t("skills.settings.resourcesHeading")}</h4>
                    <ResourceList resources={detailState.value.resources} t={t} />
                  </section>
                </article>
              ) : null}
            </DataState>
          )}
        </section>
      </div>

      <section className="skills-settings-section" aria-labelledby={`${instanceId}-drafts-title`}>
        <div className="skills-settings-section-heading">
          <div>
            <h3 id={`${instanceId}-drafts-title`}>{t("skills.settings.draftsTitle")}</h3>
            <p className="skills-settings-description">
              {t("skills.settings.draftsDescription")}
            </p>
          </div>
          <button
            type="button"
            className="skills-settings-button"
            disabled={!sessionId}
            onClick={() => openDraftEditor()}
          >
            {t("skills.settings.newDraft")}
          </button>
        </div>
        {!sessionId ? (
          <div className="skills-settings-state" role="status">
            {t("skills.settings.draftsNeedSession")}
          </div>
        ) : (
          <DataState
            loading={draftsState.status === "loading"}
            error={draftsState.status === "error" ? draftsState.error : undefined}
            empty={draftsState.status === "ready" && drafts.length === 0}
            loadingLabel={t("skills.settings.draftsLoading")}
            emptyLabel={t("skills.settings.draftsEmpty")}
            retryLabel={t("skills.settings.retry")}
            onRetry={() => void loadDrafts()}
          >
            <ul className="skills-settings-draft-list">
              {drafts.map((draft) => (
                <li className="skills-settings-draft-row" key={draft.id}>
                  <div className="skills-settings-section-heading">
                    <div>
                      <strong>{draft.title || draft.name}</strong>
                      <p className="skills-settings-description">{draft.description}</p>
                    </div>
                    <span className="skills-settings-badge">
                      {draft.status === "saved"
                        ? t("skills.settings.draftStatusSaved")
                        : t("skills.settings.draftStatusDraft")}
                    </span>
                  </div>
                  <p className="skills-settings-meta">
                    <code>{draft.name}</code> ·{" "}
                    {t("skills.settings.draftMeta", {
                      count: draft.resources.length,
                      updatedAt: draft.updated_at,
                    })}{" "}
                    <SessionLink
                      sessionId={draft.session_id}
                      openSessionAriaLabel={t("skills.settings.openSessionAria", {
                        sessionId: draft.session_id,
                      })}
                      onOpenSession={onOpenSession}
                    />
                  </p>
                  <div className="skills-settings-actions">
                    <button
                      type="button"
                      className="skills-settings-button"
                      onClick={() => openDraftEditor(draft)}
                    >
                      {t("skills.settings.editDraft")}
                    </button>
                    <button
                      type="button"
                      className="skills-settings-button skills-settings-button-primary"
                      onClick={() =>
                        setDraftConfirmation({
                          draft,
                          scope,
                          enable: true,
                          overwrite: false,
                          saving: false,
                        })
                      }
                    >
                      {t("skills.settings.saveToLibrary")}
                    </button>
                  </div>
                </li>
              ))}
            </ul>
          </DataState>
        )}
      </section>

      <section className="skills-settings-section" aria-labelledby={`${instanceId}-snapshots-title`}>
        <div className="skills-settings-section-heading">
          <div>
            <h3 id={`${instanceId}-snapshots-title`}>{t("skills.settings.snapshotsTitle")}</h3>
            <p className="skills-settings-description">
              {t("skills.settings.snapshotsDescription")}
            </p>
          </div>
        </div>
        {!sessionId ? (
          <div className="skills-settings-state" role="status">
            {t("skills.settings.snapshotsNeedSession")}
          </div>
        ) : (
          <DataState
            loading={snapshotsState.status === "loading"}
            error={snapshotsState.status === "error" ? snapshotsState.error : undefined}
            empty={snapshotsState.status === "ready" && snapshots.length === 0}
            loadingLabel={t("skills.settings.snapshotsLoading")}
            emptyLabel={t("skills.settings.snapshotsEmpty")}
            retryLabel={t("skills.settings.retry")}
            onRetry={() => void loadSnapshots()}
          >
            <>
              <p className="skills-settings-meta">
                {t("skills.settings.snapshotCount", {
                  total: snapshotTotal,
                  truncated: snapshotTruncated ? t("skills.settings.snapshotTruncatedSuffix") : "",
                })}
              </p>
              <div className="skills-settings-workspace">
                <ul className="skills-settings-snapshot-list" aria-label={t("skills.settings.snapshotsListAria")}>
                  {snapshots.map((snapshot) => {
                    const key = snapshotKey(snapshot);
                    return (
                      <li
                        className="skills-settings-snapshot-row"
                        key={key}
                        data-selected={selectedSnapshotKey === key}
                      >
                        <button
                          type="button"
                          className="skills-settings-skill-select skills-settings-snapshot-summary"
                          aria-pressed={selectedSnapshotKey === key}
                          onClick={() => void selectSnapshot(snapshot)}
                        >
                          <strong>{snapshot.name}</strong>
                          <code>{snapshot.skill_ref}</code>
                          <small>
                            {t("skills.settings.snapshotRunSummary", {
                              runId: snapshot.run_id,
                              version: snapshot.version,
                            })}
                          </small>
                          <span className="skills-settings-badge">
                            {snapshot.load_count > 0 || snapshot.loaded_at
                              ? t("skills.settings.snapshotAttachedLoaded")
                              : t("skills.settings.snapshotAttachedNotLoaded")}
                          </span>
                          <small>
                            {t("skills.settings.snapshotLoadSummary", {
                              loads: snapshot.load_count,
                              resources: snapshot.resource_count,
                            })}
                          </small>
                        </button>
                      </li>
                    );
                  })}
                </ul>
                <div className="skills-settings-panel">
                  {!snapshotDetail ? (
                    <div className="skills-settings-state" role="status">
                      {t("skills.settings.snapshotSelectPrompt")}
                    </div>
                  ) : (
                    <DataState
                      loading={snapshotDetail.status === "loading"}
                      error={snapshotDetail.status === "error" ? snapshotDetail.error : undefined}
                      empty={false}
                      loadingLabel={t("skills.settings.snapshotDetailLoading")}
                      emptyLabel={t("skills.settings.snapshotDetailEmpty")}
                      retryLabel={t("skills.settings.retry")}
                      onRetry={() => selectedSnapshot && void selectSnapshot(selectedSnapshot)}
                    >
                      {snapshotDetail.status === "ready" ? (
                        <article className="skills-settings-detail skills-settings-frozen">
                          <header className="skills-settings-detail-header">
                            <h4>
                              {t("skills.settings.snapshotDetailHeading", {
                                name: snapshotDetail.snapshot.name,
                              })}
                            </h4>
                            <p className="skills-settings-note">
                              {t("skills.settings.snapshotReadOnlyNote")}
                            </p>
                          </header>
                          <dl className="skills-settings-facts">
                            <dt>{t("skills.settings.snapshotFactRunSkill")}</dt>
                            <dd><code>{snapshotDetail.snapshot.run_id} · {snapshotDetail.snapshot.skill_ref}</code></dd>
                            <dt>{t("skills.settings.snapshotFactAttachment")}</dt>
                            <dd>{snapshotDetail.snapshot.attached_at}</dd>
                            <dt>{t("skills.settings.snapshotFactLoadState")}</dt>
                            <dd>
                              {snapshotDetail.snapshot.load_count > 0 || snapshotDetail.snapshot.loaded_at
                                ? t("skills.settings.snapshotLoadedState", {
                                    count: snapshotDetail.snapshot.load_count,
                                    last: snapshotDetail.snapshot.loaded_at
                                      ? t("skills.settings.snapshotLastLoadedSuffix", {
                                          loadedAt: snapshotDetail.snapshot.loaded_at,
                                        })
                                      : "",
                                  })
                                : t("skills.settings.snapshotNotLoadedState", {
                                    count: snapshotDetail.snapshot.load_count,
                                  })}
                            </dd>
                            <dt>{t("skills.settings.factVersionHash")}</dt>
                            <dd>{snapshotDetail.snapshot.version} · <code>{snapshotDetail.snapshot.content_hash}</code></dd>
                            <dt>{t("skills.settings.snapshotFactSource")}</dt>
                            <dd><code>{snapshotDetail.snapshot.source_label}</code></dd>
                            <dt>{t("skills.settings.snapshotFactBindingReason")}</dt>
                            <dd>{snapshotDetail.snapshot.binding_reason}</dd>
                            <dt>{t("skills.settings.snapshotFactSourceSession")}</dt>
                            <dd>
                              <SessionLink
                                sessionId={snapshotDetail.snapshot.session_id}
                                openSessionAriaLabel={t("skills.settings.openSessionAria", {
                                  sessionId: snapshotDetail.snapshot.session_id,
                                })}
                                onOpenSession={onOpenSession}
                              />
                            </dd>
                          </dl>
                          <section className="skills-settings-subsection">
                            <h4>{t("skills.settings.snapshotFrozenBody")}</h4>
                            <pre className="skills-settings-code" tabIndex={0}>{snapshotDetail.snapshot.body}</pre>
                          </section>
                          <section className="skills-settings-subsection">
                            <h4>{t("skills.settings.snapshotFrozenResources")}</h4>
                            <ResourceList resources={snapshotDetail.resources} frozen t={t} />
                          </section>
                        </article>
                      ) : null}
                    </DataState>
                  )}
                </div>
              </div>
            </>
          </DataState>
        )}
      </section>

      {editor ? (
        <SkillsDialog
          title={
            editor.kind === "draft"
              ? editor.mode === "edit"
                ? t("skills.settings.editorDraftEditTitle")
                : t("skills.settings.editorDraftCreateTitle")
              : editor.mode === "edit"
                ? t("skills.settings.editorSkillEditTitle")
                : editor.mode === "import"
                  ? t("skills.settings.editorSkillImportTitle")
                  : t("skills.settings.editorSkillCreateTitle")
          }
          description={
            editor.kind === "draft"
              ? t("skills.settings.editorDraftDescription")
              : editor.scope === "global"
                ? t("skills.settings.editorSkillDescriptionGlobal")
                : t("skills.settings.editorSkillDescriptionWorkspace")
          }
          busy={editor.saving}
          closeLabel={t("skills.settings.close")}
          closeAriaLabel={t("skills.settings.closeDialogAria")}
          onClose={() => setEditor(null)}
        >
          <form className="skills-settings-form" onSubmit={submitEditor}>
            <fieldset className="skills-settings-fieldset" disabled={editor.saving}>
              {editor.kind === "skill" && editor.mode === "import" ? (
                <>
                  <label className="skills-settings-field" htmlFor={`${editorId}-import-file`}>
                    {t("skills.settings.importFileLabel")}
                    <input
                      id={`${editorId}-import-file`}
                      type="file"
                      accept=".rove-skill.json,.md,text/markdown,application/json"
                      onChange={(event) => void handleImportFile(event.target.files?.[0])}
                    />
                  </label>
                  <label className="skills-settings-field" htmlFor={`${editorId}-import-text`}>
                    {t("skills.settings.importTextLabel")}
                    <textarea
                      id={`${editorId}-import-text`}
                      data-skills-autofocus
                      className="skills-settings-body-input"
                      value={editor.importText}
                      maxLength={SKILL_LIMITS.importBytes}
                      placeholder={t("skills.settings.importPlaceholder")}
                      onChange={(event) =>
                        setEditor((current) =>
                          current
                            ? { ...current, importText: event.target.value, importParsed: false, error: undefined }
                            : current,
                        )
                      }
                    />
                    <small>{t("skills.settings.importHint")}</small>
                  </label>
                  <div className="skills-settings-actions">
                    <button type="button" className="skills-settings-button" onClick={parseImportIntoForm}>
                      {editor.importParsed
                        ? t("skills.settings.importReloadFields")
                        : t("skills.settings.importReviewFields")}
                    </button>
                  </div>
                </>
              ) : null}

              {editor.mode !== "import" || editor.importParsed ? (
                <>
                  <div className="skills-settings-form-grid">
                    <label className="skills-settings-field" htmlFor={`${editorId}-name`}>
                      {t("skills.settings.fieldName")}
                      <input
                        id={`${editorId}-name`}
                        data-skills-autofocus={editor.mode === "import" ? undefined : true}
                        value={editor.draft.name}
                        readOnly={editor.kind === "skill" && editor.mode === "edit"}
                        maxLength={SKILL_LIMITS.nameChars}
                        autoComplete="off"
                        required
                        pattern="[a-z0-9]+(?:-[a-z0-9]+)*"
                        onChange={(event) => updateEditorDraft({ name: event.target.value })}
                      />
                      <small>{t("skills.settings.fieldNameHint")}</small>
                    </label>
                    <label className="skills-settings-field" htmlFor={`${editorId}-title`}>
                      {t("skills.settings.fieldTitle")}
                      <input
                        id={`${editorId}-title`}
                        value={editor.draft.title}
                        maxLength={SKILL_LIMITS.titleChars}
                        onChange={(event) => updateEditorDraft({ title: event.target.value })}
                      />
                    </label>
                  </div>
                  <label className="skills-settings-field" htmlFor={`${editorId}-description`}>
                    {t("skills.settings.fieldDescription")}
                    <textarea
                      id={`${editorId}-description`}
                      value={editor.draft.description}
                      maxLength={SKILL_LIMITS.descriptionChars}
                      required
                      onChange={(event) => updateEditorDraft({ description: event.target.value })}
                    />
                    <small>{t("skills.settings.fieldDescriptionHint")}</small>
                  </label>
                  <div className="skills-settings-form-grid">
                    <label className="skills-settings-field" htmlFor={`${editorId}-version`}>
                      {t("skills.settings.fieldVersion")}
                      <input
                        id={`${editorId}-version`}
                        value={editor.draft.version}
                        maxLength={SKILL_LIMITS.versionChars}
                        placeholder="0.0.0"
                        onChange={(event) => updateEditorDraft({ version: event.target.value })}
                      />
                    </label>
                    <label className="skills-settings-field" htmlFor={`${editorId}-tags`}>
                      {t("skills.settings.fieldTags")}
                      <input
                        id={`${editorId}-tags`}
                        value={editor.draft.tagsText}
                        onChange={(event) => updateEditorDraft({ tagsText: event.target.value })}
                      />
                    </label>
                  </div>
                  <label className="skills-settings-field" htmlFor={`${editorId}-body`}>
                    {t("skills.settings.fieldBody")}
                    <textarea
                      id={`${editorId}-body`}
                      className="skills-settings-body-input"
                      value={editor.draft.body}
                      maxLength={SKILL_LIMITS.bodyBytes}
                      required
                      onChange={(event) => updateEditorDraft({ body: event.target.value })}
                    />
                    <small>{t("skills.settings.fieldBodyHint")}</small>
                  </label>
                  <label className="skills-settings-field" htmlFor={`${editorId}-references`}>
                    {t("skills.settings.fieldReferences")}
                    <textarea
                      id={`${editorId}-references`}
                      value={editor.draft.referencesText}
                      placeholder="references/checklist.md"
                      onChange={(event) => updateEditorDraft({ referencesText: event.target.value })}
                    />
                  </label>

                  <section className="skills-settings-subsection" aria-label={t("skills.settings.resourcesTitle")}>
                    <h4>{t("skills.settings.resourcesTitle")}</h4>
                    <p className="skills-settings-description">
                      {t("skills.settings.resourcesDescription")}
                    </p>
                    <div className="skills-settings-template">
                      <label className="skills-settings-field" htmlFor={`${editorId}-template`}>
                        {t("skills.settings.resourceTemplateLabel")}
                        <select
                          id={`${editorId}-template`}
                          value={templateId}
                          onChange={(event) => setTemplateId(event.target.value)}
                        >
                          {SKILL_RESOURCE_TEMPLATES.map((template) => (
                            <option value={template.id} key={template.id}>
                              {template.id === "markdown"
                                ? t("skills.settings.templateMarkdown")
                                : template.id === "checklist"
                                  ? t("skills.settings.templateChecklist")
                                  : template.id === "json"
                                    ? t("skills.settings.templateJson")
                                    : template.id === "text"
                                      ? t("skills.settings.templatePlainText")
                                      : template.label}
                            </option>
                          ))}
                        </select>
                      </label>
                      <button
                        type="button"
                        className="skills-settings-button"
                        disabled={editor.draft.resources.length >= SKILL_LIMITS.resources}
                        onClick={addResource}
                      >
                        {t("skills.settings.addResourceFromTemplate")}
                      </button>
                    </div>
                    {editor.draft.resources.length === 0 ? (
                      <p className="skills-settings-muted">{t("skills.settings.noEditorResources")}</p>
                    ) : null}
                    {editor.draft.resources.map((resource, index) => (
                      <fieldset className="skills-settings-resource-editor" key={index}>
                        <div className="skills-settings-resource-editor-heading">
                          <strong>{t("skills.settings.resourceItemHeading", { index: index + 1 })}</strong>
                          <button
                            type="button"
                            className="skills-settings-button"
                            onClick={() =>
                              updateEditorDraft({
                                resources: editor.draft.resources.filter((_, resourceIndex) => resourceIndex !== index),
                              })
                            }
                          >
                            {t("skills.settings.removeResourceItem", { index: index + 1 })}
                          </button>
                        </div>
                        <label className="skills-settings-field" htmlFor={`${editorId}-resource-${index}-path`}>
                          {t("skills.settings.resourcePathLabel")}
                          <input
                            id={`${editorId}-resource-${index}-path`}
                            value={resource.path}
                            maxLength={SKILL_LIMITS.resourcePathBytes}
                            required
                            onChange={(event) => updateResource(index, { path: event.target.value })}
                          />
                        </label>
                        <label className="skills-settings-field" htmlFor={`${editorId}-resource-${index}-media`}>
                          {t("skills.settings.resourceMediaTypeLabel")}
                          <input
                            id={`${editorId}-resource-${index}-media`}
                            value={resource.media_type ?? ""}
                            maxLength={255}
                            placeholder="text/markdown"
                            onChange={(event) => updateResource(index, { media_type: event.target.value })}
                          />
                        </label>
                        <label className="skills-settings-field" htmlFor={`${editorId}-resource-${index}-content`}>
                          {t("skills.settings.resourceContentLabel")}
                          <textarea
                            id={`${editorId}-resource-${index}-content`}
                            className="skills-settings-body-input"
                            value={resource.content}
                            maxLength={SKILL_LIMITS.resourceBytes}
                            onChange={(event) => updateResource(index, { content: event.target.value })}
                          />
                        </label>
                      </fieldset>
                    ))}
                  </section>
                </>
              ) : null}
            </fieldset>
            {editor.error ? <div className="skills-settings-error" role="alert">{editor.error}</div> : null}
            <div className="skills-settings-form-actions">
              <button
                type="button"
                className="skills-settings-button"
                disabled={editor.saving}
                onClick={() => setEditor(null)}
              >
                {t("skills.settings.cancel")}
              </button>
              <button
                type="submit"
                className="skills-settings-button skills-settings-button-primary"
                disabled={editor.saving}
              >
                {editor.saving
                  ? t("skills.settings.saving")
                  : editor.kind === "draft"
                    ? t("skills.settings.submitSaveDraft")
                    : editor.mode === "edit"
                      ? t("skills.settings.submitSaveSkill")
                      : editor.mode === "import"
                        ? t("skills.settings.submitImportSkill")
                        : t("skills.settings.submitCreateSkill")}
              </button>
            </div>
          </form>
        </SkillsDialog>
      ) : null}

      {draftConfirmation ? (
        <SkillsDialog
          title={t("skills.settings.confirmDraftTitle")}
          description={t("skills.settings.confirmDraftDescription")}
          busy={draftConfirmation.saving}
          closeLabel={t("skills.settings.close")}
          closeAriaLabel={t("skills.settings.closeDialogAria")}
          onClose={() => setDraftConfirmation(null)}
        >
          <form className="skills-settings-form" onSubmit={confirmDraftSave}>
            <fieldset className="skills-settings-fieldset" disabled={draftConfirmation.saving}>
              <p className="skills-settings-note">
                <strong>{draftConfirmation.draft.name}</strong> {t("skills.settings.confirmDraftNoteBefore")}
              </p>
              <fieldset className="skills-settings-choice">
                <legend>{t("skills.settings.libraryScopeLegend")}</legend>
                {SKILL_SCOPES.map((choice) => (
                  <label key={choice}>
                    <input
                      type="radio"
                      name="skill-draft-scope"
                      value={choice}
                      checked={draftConfirmation.scope === choice}
                      onChange={() =>
                        setDraftConfirmation((current) =>
                          current ? { ...current, scope: choice } : current,
                        )
                      }
                    />
                    {choice === "global"
                      ? t("skills.settings.scopeChoiceGlobal")
                      : t("skills.settings.scopeChoiceWorkspace")}
                  </label>
                ))}
              </fieldset>
              <label className="skills-settings-check">
                <input
                  type="checkbox"
                  checked={draftConfirmation.enable}
                  onChange={(event) =>
                    setDraftConfirmation((current) =>
                      current ? { ...current, enable: event.target.checked } : current,
                    )
                  }
                />
                {t("skills.settings.confirmEnableCheckbox")}
              </label>
              <label className="skills-settings-check">
                <input
                  type="checkbox"
                  checked={draftConfirmation.overwrite}
                  onChange={(event) =>
                    setDraftConfirmation((current) =>
                      current ? { ...current, overwrite: event.target.checked } : current,
                    )
                  }
                />
                {t("skills.settings.confirmOverwriteCheckbox")}
              </label>
            </fieldset>
            {draftConfirmation.error ? (
              <div className="skills-settings-error" role="alert">{draftConfirmation.error}</div>
            ) : null}
            <div className="skills-settings-form-actions">
              <button
                type="button"
                className="skills-settings-button"
                disabled={draftConfirmation.saving}
                onClick={() => setDraftConfirmation(null)}
              >
                {t("skills.settings.cancel")}
              </button>
              <button
                type="submit"
                className="skills-settings-button skills-settings-button-primary"
                disabled={draftConfirmation.saving}
              >
                {draftConfirmation.saving
                  ? t("skills.settings.savingToLibrary")
                  : t("skills.settings.confirmSaveToLibrary")}
              </button>
            </div>
          </form>
        </SkillsDialog>
      ) : null}
    </section>
  );
}
