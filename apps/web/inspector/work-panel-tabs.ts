/**
 * Work panel tab model.
 *
 * Tabs are a *dynamic* set (open, close, reorder, replace, per-session
 * contexts) identified by id, not a fixed set of always-present tabs, and there
 * is no plugin-view machinery: every kind here is host-owned. Singleton kinds
 * use their kind as the id; a `file` tab carries the workspace-relative path it
 * views, so every opened file is its own tab (design §8). The pure state
 * helpers keep the tab logic testable without a DOM.
 */

export const WORK_PANEL_TAB_KINDS = [
  /** Launcher page created by the `+` action. */
  "new",
  "pending",
  "status",
  /** Directory browser; opening a file spawns a `file` tab. */
  "files",
  /** One file's viewer. `path` carries the workspace-relative path. */
  "file",
  /**
   * Embedded workspace HTML preview (issue #28): an iframe hosting the
   * isolated preview origin the API issues for one workspace entry. `path`
   * carries the workspace-relative entry path it frames.
   */
  "preview",
  /** Aggregated diff — the evidence surface and the default tab. */
  "changes",
  /** Code-review findings for the session. */
  "review",
  /** Subagent transcripts. */
  "subagents",
  /** One durable collaboration subtask; `taskId` is its stable identity. */
  "subtask",
  /** Session Canvas index and individual versioned Canvas document. */
  "canvases",
  "canvas",
  /** One Wiki page or Knowledge source; `resourceId` is stable. */
  "wiki",
  "knowledge_source",
] as const;

export type WorkPanelTabKind = (typeof WORK_PANEL_TAB_KINDS)[number];

export type WorkPanelTab = {
  /** Stable identity: the kind for singleton views, `file:<path>` for files. */
  id: string;
  kind: WorkPanelTabKind;
  /** File and preview tabs only: the workspace-relative path this tab views. */
  path?: string;
  /** Subtask tabs only: durable subtask id, never the child session id. */
  taskId?: string;
  /** Subtask tabs only: the snapshotted role name for readable tab labels. */
  taskLabel?: string;
  /** Canvas/Wiki/Knowledge source tabs only: server-owned stable identity. */
  resourceId?: string;
};

export type WorkPanelTabsState = {
  tabs: WorkPanelTab[];
  activeId: string | null;
};

/** Kinds the launcher offers; `new` and `file` are never offered. */
export const WORK_PANEL_LAUNCHER_KINDS = [
  "pending",
  "status",
  "files",
  "changes",
  "review",
  "subagents",
  "canvases",
] as const satisfies readonly WorkPanelTabKind[];

/**
 * A tab's id is its identity: singleton kinds are unique by kind, while a file
 * or preview tab is unique by the path it views, so reopening the same file
 * reuses its tab.
 */
export function workPanelTabId(
  kind: WorkPanelTabKind,
  path?: string,
  taskId?: string,
  resourceId?: string,
): string {
  if ((kind === "file" || kind === "preview") && path) {
    return `${kind}:${path}`;
  }
  if (kind === "subtask" && taskId) {
    return `subtask:${taskId}`;
  }
  if (isWorkPanelResourceKind(kind) && resourceId) {
    const prefix = kind === "knowledge_source" ? "source" : kind;
    return `${prefix}:${resourceId}`;
  }
  return kind;
}

function isWorkPanelResourceKind(
  kind: WorkPanelTabKind,
): kind is "canvas" | "wiki" | "knowledge_source" {
  return kind === "canvas" || kind === "wiki" || kind === "knowledge_source";
}

/**
 * Default context for a session: the aggregated diff, because the panel's
 * first job is to show evidence of what the run changed (design §8, §2.2).
 */
export function defaultWorkPanelTabs(): WorkPanelTabsState {
  return {
    tabs: [{ id: "changes", kind: "changes" }],
    activeId: "changes",
  };
}

export function isWorkPanelTabKind(value: unknown): value is WorkPanelTabKind {
  return (
    typeof value === "string" &&
    (WORK_PANEL_TAB_KINDS as readonly string[]).includes(value)
  );
}

/** Drops unknown kinds, malformed tabs, and duplicates, then repairs the active tab. */
export function sanitizeWorkPanelTabs(state: WorkPanelTabsState): WorkPanelTabsState {
  const tabs: WorkPanelTab[] = [];
  for (const tab of state.tabs) {
    if (!tab || !isWorkPanelTabKind(tab.kind)) {
      continue;
    }
    const path = (tab.kind === "file" || tab.kind === "preview") &&
      typeof tab.path === "string" && tab.path !== ""
      ? tab.path
      : undefined;
    if ((tab.kind === "file" || tab.kind === "preview") && !path) {
      continue;
    }
    const taskId = tab.kind === "subtask" &&
      typeof tab.taskId === "string" && tab.taskId !== ""
      ? tab.taskId
      : undefined;
    const taskLabel = tab.kind === "subtask" &&
      typeof tab.taskLabel === "string" && tab.taskLabel !== ""
      ? tab.taskLabel
      : undefined;
    if (tab.kind === "subtask" && !taskId) {
      continue;
    }
    const resourceId = isWorkPanelResourceKind(tab.kind) &&
      typeof tab.resourceId === "string" && tab.resourceId !== ""
      ? tab.resourceId
      : undefined;
    if (isWorkPanelResourceKind(tab.kind) && !resourceId) {
      continue;
    }
    const id = workPanelTabId(tab.kind, path, taskId, resourceId);
    if (tabs.some((existing) => existing.id === id)) {
      continue;
    }
    tabs.push({
      id,
      kind: tab.kind,
      ...(path ? { path } : {}),
      ...(taskId ? { taskId } : {}),
      ...(taskLabel ? { taskLabel } : {}),
      ...(resourceId ? { resourceId } : {}),
    });
  }
  const activeId =
    state.activeId && tabs.some((tab) => tab.id === state.activeId)
      ? state.activeId
      : (tabs.at(-1)?.id ?? null);
  return { tabs, activeId };
}

/** Opens a kind, reusing the tab when it is already open. */
export function openWorkPanelTab(
  state: WorkPanelTabsState,
  kind: WorkPanelTabKind,
): WorkPanelTabsState {
  const id = workPanelTabId(kind);
  if (state.tabs.some((tab) => tab.id === id)) {
    return { ...state, activeId: id };
  }
  return { tabs: [...state.tabs, { id, kind }], activeId: id };
}

/**
 * Opens a file's viewer tab, reusing it when the file is already open so the
 * strip never stacks duplicates for one path.
 */
export function openWorkPanelFileTab(
  state: WorkPanelTabsState,
  path: string,
): WorkPanelTabsState {
  return openWorkPanelPathTab(state, "file", path);
}

/**
 * Opens a workspace HTML preview tab, reusing it when the entry is already
 * open so the strip never stacks duplicates for one path (issue #28).
 */
export function openWorkPanelPreviewTab(
  state: WorkPanelTabsState,
  path: string,
): WorkPanelTabsState {
  return openWorkPanelPathTab(state, "preview", path);
}

/** Opens one durable subtask tab, keyed by task id rather than child session. */
export function openWorkPanelSubtaskTab(
  state: WorkPanelTabsState,
  taskId: string,
  taskLabel?: string,
): WorkPanelTabsState {
  const id = workPanelTabId("subtask", undefined, taskId);
  if (state.tabs.some((tab) => tab.id === id)) {
    return { ...state, activeId: id };
  }
  return {
    tabs: [...state.tabs, {
      id,
      kind: "subtask",
      taskId,
      ...(taskLabel ? { taskLabel } : {}),
    }],
    activeId: id,
  };
}

export function openWorkPanelCanvasTab(
  state: WorkPanelTabsState,
  canvasId: string,
): WorkPanelTabsState {
  return openWorkPanelResourceTab(state, "canvas", canvasId);
}

export function openWorkPanelWikiPageTab(
  state: WorkPanelTabsState,
  pageId: string,
): WorkPanelTabsState {
  return openWorkPanelResourceTab(state, "wiki", pageId);
}

export function openWorkPanelKnowledgeSourceTab(
  state: WorkPanelTabsState,
  sourceId: string,
): WorkPanelTabsState {
  return openWorkPanelResourceTab(state, "knowledge_source", sourceId);
}

function openWorkPanelResourceTab(
  state: WorkPanelTabsState,
  kind: "canvas" | "wiki" | "knowledge_source",
  resourceId: string,
): WorkPanelTabsState {
  const id = workPanelTabId(kind, undefined, undefined, resourceId);
  const existing = state.tabs.find((tab) => tab.id === id);
  if (existing) return { ...state, activeId: id };
  return {
    tabs: [...state.tabs, { id, kind, resourceId }],
    activeId: id,
  };
}

/** Shared opener for the path-keyed kinds (`file`, `preview`). */
function openWorkPanelPathTab(
  state: WorkPanelTabsState,
  kind: "file" | "preview",
  path: string,
): WorkPanelTabsState {
  const id = workPanelTabId(kind, path);
  const existing = state.tabs.find((tab) => tab.id === id);
  if (existing) {
    return { ...state, activeId: id };
  }
  return {
    tabs: [...state.tabs, { id, kind, path }],
    activeId: id,
  };
}

export function activateWorkPanelTab(
  state: WorkPanelTabsState,
  id: string,
): WorkPanelTabsState {
  return state.tabs.some((tab) => tab.id === id)
    ? { ...state, activeId: id }
    : state;
}

/**
 * Closes a tab and activates its successor (the next tab, else the previous),
 * so the strip never leaves focus on a closed tab.
 */
export function closeWorkPanelTab(
  state: WorkPanelTabsState,
  id: string,
): WorkPanelTabsState {
  const index = state.tabs.findIndex((tab) => tab.id === id);
  if (index === -1) {
    return state;
  }
  const tabs = state.tabs.filter((tab) => tab.id !== id);
  if (state.activeId !== id) {
    return { tabs, activeId: state.activeId };
  }
  return { tabs, activeId: tabs[Math.min(index, tabs.length - 1)]?.id ?? null };
}

/**
 * Closes every tab except `id` and activates it (design §8, issue #32's
 * close-others affordance). Closing a tab that is not the active one must not
 * move the selection — the survivor is always `id`.
 */
export function closeOtherWorkPanelTabs(
  state: WorkPanelTabsState,
  id: string,
): WorkPanelTabsState {
  const kept = state.tabs.filter((tab) => tab.id === id);
  if (kept.length === 0) {
    return state;
  }
  return { tabs: kept, activeId: id };
}

/**
 * Closes every tab. The strip can legitimately go empty — `activeId` is null,
 * which the panel already handles as its "no tab selected" state.
 */
export function closeAllWorkPanelTabs(
  state: WorkPanelTabsState,
): WorkPanelTabsState {
  if (state.tabs.length === 0) {
    return state;
  }
  return { tabs: [], activeId: null };
}

/** Replaces a launcher tab with the chosen kind, reusing an open tab. */
export function replaceWorkPanelTab(
  state: WorkPanelTabsState,
  sourceId: string,
  kind: WorkPanelTabKind,
): WorkPanelTabsState {
  const sourceIndex = state.tabs.findIndex((tab) => tab.id === sourceId);
  if (sourceIndex < 0) {
    return openWorkPanelTab(state, kind);
  }
  const id = workPanelTabId(kind);
  if (sourceId === id) {
    return { ...state, activeId: id };
  }
  const tabs = [...state.tabs];
  tabs[sourceIndex] = { id, kind };
  const deduped = tabs.filter(
    (tab, position) =>
      tab.id !== id || tabs.findIndex((other) => other.id === id) === position,
  );
  return { tabs: deduped, activeId: id };
}

/**
 * Reorders a tab to an absolute index (design §8: drag reorder and
 * Alt+Left/Alt+Right). Out-of-range indices clamp; a no-op returns `state`.
 */
export function moveWorkPanelTab(
  state: WorkPanelTabsState,
  id: string,
  toIndex: number,
): WorkPanelTabsState {
  const fromIndex = state.tabs.findIndex((tab) => tab.id === id);
  if (fromIndex === -1) {
    return state;
  }
  const target = Math.max(0, Math.min(state.tabs.length - 1, Math.round(toIndex)));
  if (target === fromIndex) {
    return state;
  }
  const tabs = [...state.tabs];
  const [moved] = tabs.splice(fromIndex, 1);
  tabs.splice(target, 0, moved!);
  return { ...state, tabs };
}

/**
 * Serializes the strip for storage (design §8: tab order persists and a refresh
 * restores exactly what was left). The shape is deliberately small — id, kind,
 * and the file path — so a stale payload can never rehydrate foreign state.
 */
export function serializeWorkPanelTabs(state: WorkPanelTabsState): string {
  return JSON.stringify({
    tabs: state.tabs.map((tab) => ({
      id: tab.id,
      kind: tab.kind,
      ...(tab.path ? { path: tab.path } : {}),
      ...(tab.taskId ? { taskId: tab.taskId } : {}),
      ...(tab.taskLabel ? { taskLabel: tab.taskLabel } : {}),
      ...(tab.resourceId ? { resourceId: tab.resourceId } : {}),
    })),
    activeId: state.activeId,
  });
}

/** Parses a stored strip; `null` means "no usable preference". */
export function parseStoredWorkPanelTabs(input: unknown): WorkPanelTabsState | null {
  if (typeof input !== "string" || input.trim() === "") {
    return null;
  }
  try {
    const parsed = JSON.parse(input) as { tabs?: unknown; activeId?: unknown };
    if (!Array.isArray(parsed?.tabs)) {
      return null;
    }
    const candidate: WorkPanelTabsState = {
      tabs: parsed.tabs.flatMap((tab): WorkPanelTab[] => {
        if (!tab || typeof tab !== "object") {
          return [];
        }
        const record = tab as Record<string, unknown>;
        if (!isWorkPanelTabKind(record.kind)) {
          return [];
        }
        const path =
          typeof record.path === "string" && record.path !== ""
            ? record.path
            : undefined;
        const taskId =
          typeof record.taskId === "string" && record.taskId !== ""
            ? record.taskId
            : undefined;
        const taskLabel =
          typeof record.taskLabel === "string" && record.taskLabel !== ""
            ? record.taskLabel
            : undefined;
        const resourceId =
          typeof record.resourceId === "string" && record.resourceId !== ""
            ? record.resourceId
            : undefined;
        if (record.kind === "subtask" && !taskId) {
          return [];
        }
        if (isWorkPanelResourceKind(record.kind) && !resourceId) {
          return [];
        }
        return [
          {
            id: workPanelTabId(record.kind, path, taskId, resourceId),
            kind: record.kind,
            ...(path ? { path } : {}),
            ...(taskId ? { taskId } : {}),
            ...(taskLabel ? { taskLabel } : {}),
            ...(resourceId ? { resourceId } : {}),
          },
        ];
      }),
      activeId: typeof parsed.activeId === "string" ? parsed.activeId : null,
    };
    return sanitizeWorkPanelTabs(candidate);
  } catch {
    return null;
  }
}

/** Step for the tab strip's arrow keys; wraps around. */
export function workPanelTabStep(
  event: { key: string },
  index: number,
  count: number,
): number | null {
  if (count <= 0 || index < 0) {
    return null;
  }
  switch (event.key) {
    case "ArrowLeft":
      return (index - 1 + count) % count;
    case "ArrowRight":
      return (index + 1) % count;
    case "Home":
      return 0;
    case "End":
      return count - 1;
    default:
      return null;
  }
}
