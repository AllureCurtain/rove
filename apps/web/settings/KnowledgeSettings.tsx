"use client";

import {
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type FormEvent,
} from "react";

import { useCopy } from "../copy/CopyProvider";
import { createWorkbenchApiClient } from "../product/product-client";
import {
  DEFAULT_KNOWLEDGE_INTERVAL_SECONDS,
  MAX_KNOWLEDGE_INTERVAL_SECONDS,
  MIN_KNOWLEDGE_INTERVAL_SECONDS,
  buildKnowledgeTree,
  canResumeKnowledgeJob,
  collectKnowledgeTags,
  describeKnowledgeError,
  groupKnowledgeSources,
  hasActiveKnowledgeJobs,
  isKnowledgeLogicalPath,
  knowledgeErrorLabel,
  parseKnowledgeIntervalSeconds,
  parseKnowledgeWatchDirectories,
  upsertKnowledgeJob,
  type KnowledgeDashboard,
  type KnowledgeJobDetail,
  type KnowledgePageDescriptor,
  type KnowledgePageDetail,
  type KnowledgeProcessResponse,
  type KnowledgeSearchResponse,
  type KnowledgeSourceDetail,
  type KnowledgeSourceView,
  type KnowledgeTreeNode,
  type KnowledgeTruncation,
} from "./knowledge-settings-model";

export interface KnowledgeSettingsProps {
  workspaceId: string;
  workspaceRoot?: string;
  onOpenSession?: (sessionId: string) => void;
  onOpenWikiPage?: (pageId: string) => void;
}

type PendingAction =
  | "process"
  | "settings"
  | "watch-directories"
  | `link:${string}`
  | `import:${string}`
  | `source:${string}`
  | `replace:${string}`
  | `delete:${string}`
  | `download:${string}`
  | "move-page"
  | `resume:${string}`;

interface SourceDraft {
  groupName: string;
  displayName: string;
  path: string;
}

interface LinkDraft {
  path: string;
  displayName: string;
}

interface ImportFailure {
  filename: string;
  error: string;
}

interface ImportResult {
  groupName: string;
  total: number;
  finished: number;
  succeeded: number;
  failures: ImportFailure[];
}

const KNOWLEDGE_FILE_ACCEPT = [
  ".md", ".markdown", ".mdown", ".mkd", ".txt", ".csv", ".tsv", ".tab",
  ".json", ".html", ".htm", ".xhtml", ".pdf", ".js", ".jsx", ".ts", ".tsx",
  ".py", ".rs", ".go", ".java", ".c", ".cc", ".cpp", ".h", ".hpp", ".css",
  ".sql", ".sh", ".xml", ".yaml", ".yml", ".toml",
].join(",");

const STATUS_LABELS: Record<string, string> = {
  queued: "排队中",
  running: "运行中",
  done: "已完成",
  failed: "失败",
  interrupted: "已中断",
  cancelled: "已取消",
  skipped: "已跳过",
  pending: "待提取",
  extracting: "提取中",
  ready: "就绪",
  needs_attention: "需要注意",
  deleted: "已删除",
  error: "错误",
};

function statusLabel(status: string): string {
  return STATUS_LABELS[status] ?? status;
}

function StatusBadge({ status }: { status: string }) {
  const modifier = status === "running" || status === "queued" || status === "extracting"
    ? "running"
    : status === "done" || status === "ready"
      ? "passed"
      : status === "failed" || status === "error" || status === "needs_attention" || status === "interrupted"
        ? "failed"
        : "idle";
  return (
    <span className={`status-chip status-chip--${modifier} knowledge-settings-status`}>
      {statusLabel(status)} <code>{status}</code>
    </span>
  );
}

function ErrorBadge({ code, reason }: { code: string; reason?: string | null }) {
  return (
    <div className="knowledge-settings-error-badge" role="alert">
      <strong>{knowledgeErrorLabel(code)}</strong> <code>{code}</code>
      {reason ? <span className="knowledge-settings-error-reason">{reason}</span> : null}
    </div>
  );
}

function TruncationValue({ truncation }: { truncation?: KnowledgeTruncation | null }) {
  if (truncation === undefined) {
    return <>未报告（当前 API 未返回截断元数据）</>;
  }
  if (truncation === null) {
    return <>未截断</>;
  }
  return (
    <>
      已截断：省略 {truncation.omitted_bytes} 字节 / {truncation.omitted_chars} 字符；
      输出上限 {truncation.max_output_bytes} 字节
    </>
  );
}

function KnowledgeTreeView({
  nodes,
  selectedPageId,
  onSelect,
  disabled,
}: {
  nodes: readonly KnowledgeTreeNode[];
  selectedPageId: string | null;
  onSelect: (pageId: string) => void;
  disabled: boolean;
}) {
  return (
    <ul className="knowledge-settings-tree">
      {nodes.map((node) => (
        <li key={node.path} className="knowledge-settings-tree-node">
          {node.children.length > 0 ? (
            <details open className="knowledge-settings-tree-folder">
              <summary>{node.name}</summary>
              {node.pages.map((page) => (
                <button
                  type="button"
                  key={page.page_id}
                  className="knowledge-settings-tree-page"
                  aria-pressed={selectedPageId === page.page_id}
                  disabled={disabled}
                  title={page.path}
                  onClick={() => onSelect(page.page_id)}
                >
                  {page.title}
                </button>
              ))}
              <KnowledgeTreeView
                nodes={node.children}
                selectedPageId={selectedPageId}
                onSelect={onSelect}
                disabled={disabled}
              />
            </details>
          ) : (
            node.pages.map((page) => (
              <button
                type="button"
                key={page.page_id}
                className="knowledge-settings-tree-page"
                aria-pressed={selectedPageId === page.page_id}
                disabled={disabled}
                title={page.path}
                onClick={() => onSelect(page.page_id)}
              >
                {page.title}
              </button>
            ))
          )}
        </li>
      ))}
    </ul>
  );
}

function sourceFilename(path: string): string {
  const name = path.split("/").filter(Boolean).at(-1) ?? "source.bin";
  return name.replace(/[^A-Za-z0-9._-]/g, "_").slice(0, 160) || "source.bin";
}

function downloadSourceBlob(blob: Blob, path: string): void {
  if (typeof document === "undefined" || typeof URL === "undefined") {
    throw new Error("当前环境不支持下载");
  }
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = sourceFilename(path);
  anchor.rel = "noopener";
  anchor.hidden = true;
  document.body.append(anchor);
  try {
    anchor.click();
  } finally {
    anchor.remove();
    URL.revokeObjectURL(url);
  }
}

export function KnowledgeSettings({
  workspaceId,
  workspaceRoot,
  onOpenSession,
  onOpenWikiPage,
}: KnowledgeSettingsProps) {
  const { t } = useCopy();
  const client = useMemo(() => createWorkbenchApiClient(), []);
  const idPrefix = useId().replace(/:/g, "");
  const id = useCallback((name: string) => {
    const encoded = Array.from(name).map((character) => character.codePointAt(0)!.toString(16)).join("x");
    return `${idPrefix}-knowledge-${encoded}`;
  }, [idPrefix]);

  const mountedRef = useRef(false);
  const workspaceRef = useRef(workspaceId);
  workspaceRef.current = workspaceId;
  const dashboardGenerationRef = useRef(0);
  const sourceGenerationRef = useRef(0);
  const pageGenerationRef = useRef(0);
  const searchGenerationRef = useRef(0);
  const watchGenerationRef = useRef(0);
  const dashboardAbortRef = useRef<AbortController | null>(null);
  const sourceAbortRef = useRef<AbortController | null>(null);
  const pageAbortRef = useRef<AbortController | null>(null);
  const searchAbortRef = useRef<AbortController | null>(null);
  const watchAbortRef = useRef<AbortController | null>(null);
  const mutationAbortRef = useRef<AbortController | null>(null);
  const pendingRef = useRef<PendingAction | null>(null);
  const settingsWorkspaceRef = useRef<string | null>(null);

  const [dashboard, setDashboard] = useState<KnowledgeDashboard | null>(null);
  const [dashboardLoading, setDashboardLoading] = useState(true);
  const [dashboardRefreshing, setDashboardRefreshing] = useState(false);
  const [dashboardError, setDashboardError] = useState<string | null>(null);
  const [pending, setPending] = useState<PendingAction | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [processOutcome, setProcessOutcome] = useState<{
    kind: "manual" | "resume";
    response: KnowledgeProcessResponse;
  } | null>(null);

  const [autoEnabled, setAutoEnabled] = useState(false);
  const [intervalSeconds, setIntervalSeconds] = useState(String(DEFAULT_KNOWLEDGE_INTERVAL_SECONDS));
  const [watchPaths, setWatchPaths] = useState<string[] | null>(null);
  const [watchDraft, setWatchDraft] = useState("");
  const [watchLoading, setWatchLoading] = useState(true);
  const [watchLoadError, setWatchLoadError] = useState<string | null>(null);
  const [watchSaveError, setWatchSaveError] = useState<string | null>(null);
  const [linkDrafts, setLinkDrafts] = useState<Record<string, LinkDraft>>({});
  const [importResult, setImportResult] = useState<ImportResult | null>(null);
  const [selectedSourceId, setSelectedSourceId] = useState<string | null>(null);
  const [sourceDetail, setSourceDetail] = useState<KnowledgeSourceDetail | null>(null);
  const [sourceLoading, setSourceLoading] = useState(false);
  const [sourceError, setSourceError] = useState<string | null>(null);
  const [sourceReloadVersion, setSourceReloadVersion] = useState(0);
  const [sourceDraft, setSourceDraft] = useState<SourceDraft | null>(null);
  const [deleteSourceId, setDeleteSourceId] = useState<string | null>(null);

  const [selectedPageId, setSelectedPageId] = useState<string | null>(null);
  const [pageDetail, setPageDetail] = useState<KnowledgePageDetail | null>(null);
  const [pageLoading, setPageLoading] = useState(false);
  const [pageError, setPageError] = useState<string | null>(null);
  const [pagePath, setPagePath] = useState("");
  const [searchDraft, setSearchDraft] = useState("");
  const [activeSearch, setActiveSearch] = useState("");
  const [selectedTags, setSelectedTags] = useState<string[]>([]);
  const [searchResults, setSearchResults] = useState<KnowledgeSearchResponse | null>(null);
  const [searchLoading, setSearchLoading] = useState(false);
  const [searchError, setSearchError] = useState<string | null>(null);

  const parsedInterval = parseKnowledgeIntervalSeconds(intervalSeconds);
  const parsedWatchDirectories = parseKnowledgeWatchDirectories(watchDraft);
  const busy = pending !== null;
  const groups = useMemo(
    () => groupKnowledgeSources(dashboard?.groups ?? []),
    [dashboard?.groups],
  );
  const dirtyCount = useMemo(
    () => groups.flatMap((group) => group.sources).filter((view) => view.dirty).length,
    [groups],
  );
  const activeJobs = useMemo(
    () => hasActiveKnowledgeJobs(dashboard?.jobs ?? []),
    [dashboard?.jobs],
  );
  const tags = useMemo(
    () => collectKnowledgeTags(dashboard?.pages ?? []),
    [dashboard?.pages],
  );
  const searchActive = activeSearch.trim().length > 0 || selectedTags.length > 0;
  const visiblePages = searchActive && searchResults
    ? searchResults.hits.map((hit) => hit.page)
    : dashboard?.pages ?? [];
  const tree = useMemo(() => buildKnowledgeTree(visiblePages), [visiblePages]);

  const isLive = useCallback((workspace: string, signal?: AbortSignal): boolean => {
    return mountedRef.current && workspaceRef.current === workspace && !signal?.aborted;
  }, []);

  const refreshDashboard = useCallback(async (background = false): Promise<boolean> => {
    const workspace = workspaceId;
    const generation = ++dashboardGenerationRef.current;
    dashboardAbortRef.current?.abort();
    const controller = new AbortController();
    dashboardAbortRef.current = controller;
    if (!background) {
      setDashboardLoading(true);
    }
    setDashboardRefreshing(true);
    setDashboardError(null);
    try {
      const response = await client.getKnowledgeDashboard(workspace, { signal: controller.signal });
      if (!isLive(workspace, controller.signal) || generation !== dashboardGenerationRef.current) {
        return false;
      }
      if (response.workspace_id !== workspace) {
        throw new Error("Knowledge 响应的工作区与请求不一致");
      }
      const next = response as unknown as KnowledgeDashboard;
      setDashboard(next);
      if (settingsWorkspaceRef.current !== workspace) {
        settingsWorkspaceRef.current = workspace;
        setAutoEnabled(next.settings.auto_enabled);
        setIntervalSeconds(String(next.settings.interval_seconds));
      }
      return true;
    } catch (error) {
      if (!isLive(workspace, controller.signal) || generation !== dashboardGenerationRef.current) {
        return false;
      }
      setDashboardError(describeKnowledgeError(error));
      return false;
    } finally {
      if (dashboardAbortRef.current === controller) {
        dashboardAbortRef.current = null;
      }
      if (isLive(workspace) && generation === dashboardGenerationRef.current) {
        setDashboardLoading(false);
        setDashboardRefreshing(false);
      }
    }
  }, [client, isLive, workspaceId]);

  const loadWatchDirectories = useCallback(async (): Promise<void> => {
    const workspace = workspaceId;
    const generation = ++watchGenerationRef.current;
    watchAbortRef.current?.abort();
    const controller = new AbortController();
    watchAbortRef.current = controller;
    setWatchLoading(true);
    setWatchLoadError(null);
    try {
      const response = await client.getKnowledgeWatchDirectories(workspace, { signal: controller.signal });
      if (!isLive(workspace, controller.signal) || generation !== watchGenerationRef.current) {
        return;
      }
      if (
        response.paths.length > 64 ||
        response.paths.some((path) => !isKnowledgeLogicalPath(path))
      ) {
        throw new Error("自动发现目录响应包含无效或过多的路径");
      }
      const paths = [...response.paths];
      setWatchPaths(paths);
      setWatchDraft(paths.join("\n"));
      setWatchSaveError(null);
    } catch (error) {
      if (!isLive(workspace, controller.signal) || generation !== watchGenerationRef.current) {
        return;
      }
      setWatchLoadError(describeKnowledgeError(error));
    } finally {
      if (watchAbortRef.current === controller) {
        watchAbortRef.current = null;
      }
      if (isLive(workspace) && generation === watchGenerationRef.current) {
        setWatchLoading(false);
      }
    }
  }, [client, isLive, workspaceId]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      dashboardGenerationRef.current += 1;
      sourceGenerationRef.current += 1;
      pageGenerationRef.current += 1;
      searchGenerationRef.current += 1;
      watchGenerationRef.current += 1;
      dashboardAbortRef.current?.abort();
      sourceAbortRef.current?.abort();
      pageAbortRef.current?.abort();
      searchAbortRef.current?.abort();
      watchAbortRef.current?.abort();
      mutationAbortRef.current?.abort();
    };
  }, []);

  useEffect(() => {
    settingsWorkspaceRef.current = null;
    setWatchPaths(null);
    setWatchDraft("");
    setWatchLoading(true);
    setWatchLoadError(null);
    setWatchSaveError(null);
    setDashboard(null);
    setDashboardError(null);
    setDashboardLoading(true);
    setActionError(null);
    setNotice(null);
    setProcessOutcome(null);
    setSelectedSourceId(null);
    setSourceDetail(null);
    setSourceError(null);
    setSourceDraft(null);
    setDeleteSourceId(null);
    setImportResult(null);
    setLinkDrafts({});
    setSelectedPageId(null);
    setPageDetail(null);
    setPageError(null);
    setSearchDraft("");
    setActiveSearch("");
    setSelectedTags([]);
    setSearchResults(null);
    setSearchError(null);
    pendingRef.current = null;
    setPending(null);
    mutationAbortRef.current?.abort();
    mutationAbortRef.current = null;
    void refreshDashboard(false);
    void loadWatchDirectories();
    return () => {
      dashboardGenerationRef.current += 1;
      sourceGenerationRef.current += 1;
      pageGenerationRef.current += 1;
      searchGenerationRef.current += 1;
      watchGenerationRef.current += 1;
      dashboardAbortRef.current?.abort();
      sourceAbortRef.current?.abort();
      pageAbortRef.current?.abort();
      searchAbortRef.current?.abort();
      watchAbortRef.current?.abort();
      mutationAbortRef.current?.abort();
    };
  }, [loadWatchDirectories, refreshDashboard, workspaceId]);

  useEffect(() => {
    if (!activeJobs) {
      return;
    }
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const poll = async () => {
      await refreshDashboard(true);
      if (!stopped) {
        timer = setTimeout(() => void poll(), 2_000);
      }
    };
    timer = setTimeout(() => void poll(), 2_000);
    return () => {
      stopped = true;
      if (timer !== null) {
        clearTimeout(timer);
      }
    };
  }, [activeJobs, refreshDashboard]);

  useEffect(() => {
    if (!selectedSourceId) {
      setSourceDetail(null);
      setSourceLoading(false);
      return;
    }
    const workspace = workspaceId;
    const sourceId = selectedSourceId;
    const generation = ++sourceGenerationRef.current;
    sourceAbortRef.current?.abort();
    const controller = new AbortController();
    sourceAbortRef.current = controller;
    setSourceLoading(true);
    setSourceError(null);
    setSourceDetail(null);
    void (async () => {
      try {
        const response = await client.getKnowledgeSource(workspace, sourceId, { signal: controller.signal });
        if (!isLive(workspace, controller.signal) || generation !== sourceGenerationRef.current) {
          return;
        }
        if (response.source.source.source_id !== sourceId) {
          throw new Error("来源详情响应与请求不一致");
        }
        setSourceDetail(response as unknown as KnowledgeSourceDetail);
      } catch (error) {
        if (!isLive(workspace, controller.signal) || generation !== sourceGenerationRef.current) {
          return;
        }
        setSourceError(describeKnowledgeError(error));
      } finally {
        if (sourceAbortRef.current === controller) {
          sourceAbortRef.current = null;
        }
        if (isLive(workspace) && generation === sourceGenerationRef.current) {
          setSourceLoading(false);
        }
      }
    })();
    return () => controller.abort();
  }, [client, isLive, selectedSourceId, sourceReloadVersion, workspaceId]);

  useEffect(() => {
    if (!selectedPageId) {
      setPageDetail(null);
      setPageLoading(false);
      return;
    }
    const workspace = workspaceId;
    const pageId = selectedPageId;
    const generation = ++pageGenerationRef.current;
    pageAbortRef.current?.abort();
    const controller = new AbortController();
    pageAbortRef.current = controller;
    setPageLoading(true);
    setPageError(null);
    setPageDetail(null);
    void (async () => {
      try {
        const response = await client.getKnowledgePage(workspace, pageId, { signal: controller.signal });
        if (!isLive(workspace, controller.signal) || generation !== pageGenerationRef.current) {
          return;
        }
        if (response.page.page_id !== pageId) {
          throw new Error("Wiki 页面响应与请求不一致");
        }
        const detail = response as unknown as KnowledgePageDetail;
        setPageDetail(detail);
        setPagePath(detail.page.path);
      } catch (error) {
        if (!isLive(workspace, controller.signal) || generation !== pageGenerationRef.current) {
          return;
        }
        setPageError(describeKnowledgeError(error));
      } finally {
        if (pageAbortRef.current === controller) {
          pageAbortRef.current = null;
        }
        if (isLive(workspace) && generation === pageGenerationRef.current) {
          setPageLoading(false);
        }
      }
    })();
    return () => controller.abort();
  }, [client, isLive, selectedPageId, workspaceId]);

  useEffect(() => {
    if (!dashboard || !searchActive) {
      setSearchResults(null);
      setSearchLoading(false);
      setSearchError(null);
      return;
    }
    const workspace = workspaceId;
    const generation = ++searchGenerationRef.current;
    searchAbortRef.current?.abort();
    const controller = new AbortController();
    searchAbortRef.current = controller;
    setSearchLoading(true);
    setSearchError(null);
    const q = activeSearch.trim();
    void (async () => {
      try {
        const response = await client.searchKnowledge(workspace, {
          ...(q ? { q } : {}),
          ...(selectedTags.length ? { tags_all: selectedTags } : {}),
          limit: 50,
        }, { signal: controller.signal });
        if (!isLive(workspace, controller.signal) || generation !== searchGenerationRef.current) {
          return;
        }
        setSearchResults(response as unknown as KnowledgeSearchResponse);
      } catch (error) {
        if (!isLive(workspace, controller.signal) || generation !== searchGenerationRef.current) {
          return;
        }
        setSearchError(describeKnowledgeError(error));
      } finally {
        if (searchAbortRef.current === controller) {
          searchAbortRef.current = null;
        }
        if (isLive(workspace) && generation === searchGenerationRef.current) {
          setSearchLoading(false);
        }
      }
    })();
    return () => controller.abort();
  }, [activeSearch, client, dashboard, isLive, searchActive, selectedTags, workspaceId]);

  function beginAction(action: PendingAction): { workspace: string; controller: AbortController } | null {
    const workspace = workspaceId;
    if (pendingRef.current !== null || workspaceRef.current !== workspace || !mountedRef.current) {
      return null;
    }
    const controller = new AbortController();
    mutationAbortRef.current = controller;
    pendingRef.current = action;
    setPending(action);
    setActionError(null);
    setNotice(null);
    return { workspace, controller };
  }

  function finishAction(controller: AbortController): void {
    if (mutationAbortRef.current !== controller) {
      return;
    }
    mutationAbortRef.current = null;
    pendingRef.current = null;
    if (mountedRef.current) {
      setPending(null);
    }
  }

  function failAction(error: unknown, workspace: string, controller: AbortController): void {
    if (isLive(workspace, controller.signal)) {
      setActionError(describeKnowledgeError(error));
    }
  }

  function recordProcessResponse(kind: "manual" | "resume", response: KnowledgeProcessResponse): void {
    setProcessOutcome({ kind, response });
    setDashboard((current) => current ? {
      ...current,
      jobs: upsertKnowledgeJob(current.jobs, response.job),
    } : current);
      if (response.manifest.length === 0) {
        setNotice(t("knowledge.settings.noticeEmptyBatch"));
      } else if (!response.session) {
        setNotice(t("knowledge.settings.noticeMissingSession"));
      } else {
        setNotice(kind === "resume"
          ? t("knowledge.settings.noticeResumed")
          : t("knowledge.settings.noticeProcessed"));
      }
  }

  async function processDirty(): Promise<void> {
    const action = beginAction("process");
    if (!action) return;
    const { workspace, controller } = action;
    try {
      const response = await client.processKnowledge(workspace, { source_ids: [] }, { signal: controller.signal });
      if (!isLive(workspace, controller.signal)) return;
      recordProcessResponse("manual", response as unknown as KnowledgeProcessResponse);
      await refreshDashboard(true);
    } catch (error) {
      failAction(error, workspace, controller);
    } finally {
      finishAction(controller);
    }
  }

  async function resumeJob(jobId: string): Promise<void> {
    const action = beginAction(`resume:${jobId}`);
    if (!action) return;
    const { workspace, controller } = action;
    try {
      const response = await client.resumeKnowledgeJob(workspace, jobId, { signal: controller.signal });
      if (!isLive(workspace, controller.signal)) return;
      recordProcessResponse("resume", response as unknown as KnowledgeProcessResponse);
      await refreshDashboard(true);
    } catch (error) {
      failAction(error, workspace, controller);
    } finally {
      finishAction(controller);
    }
  }

  async function saveSettings(nextAutoEnabled = autoEnabled): Promise<void> {
    if (parsedInterval === null) {
      setActionError(`扫描间隔必须是 ${MIN_KNOWLEDGE_INTERVAL_SECONDS}–${MAX_KNOWLEDGE_INTERVAL_SECONDS} 秒的整数`);
      return;
    }
    const action = beginAction("settings");
    if (!action) return;
    const { workspace, controller } = action;
    try {
      const response = await client.setKnowledgeSettings(workspace, {
        auto_enabled: nextAutoEnabled,
        interval_seconds: parsedInterval,
      }, { signal: controller.signal });
      if (!isLive(workspace, controller.signal)) return;
      if (response.workspace_id !== workspace) {
        throw new Error("自动处理设置响应的工作区与请求不一致");
      }
      setAutoEnabled(response.auto_enabled);
      setIntervalSeconds(String(response.interval_seconds));
      setDashboard((current) => current ? { ...current, settings: response } : current);
      setNotice("自动增量处理设置已保存。");
      await refreshDashboard(true);
    } catch (error) {
      if (isLive(workspace, controller.signal) && dashboard) {
        setAutoEnabled(dashboard.settings.auto_enabled);
      }
      failAction(error, workspace, controller);
    } finally {
      finishAction(controller);
    }
  }

  async function saveWatchDirectories(event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    if (!parsedWatchDirectories.ok) {
      setNotice(null);
      return;
    }
    const action = beginAction("watch-directories");
    if (!action) return;
    const { workspace, controller } = action;
    setWatchSaveError(null);
    try {
      const response = await client.setKnowledgeWatchDirectories(workspace, {
        paths: parsedWatchDirectories.directories,
      }, { signal: controller.signal });
      if (!isLive(workspace, controller.signal)) return;
      if (
        response.paths.length > 64 ||
        response.paths.some((path) => !isKnowledgeLogicalPath(path))
      ) {
        throw new Error("保存响应包含无效或过多的自动发现目录");
      }
      const paths = [...response.paths];
      setWatchPaths(paths);
      setWatchDraft(paths.join("\n"));
      setNotice(paths.length === 0
        ? "自动发现目录已保存为空；不会扫描整个工作区。"
        : `已保存 ${paths.length} 个自动发现目录；仅这些目录参与后续新增/删除来源检测。`);
      await refreshDashboard(true);
    } catch (error) {
      if (isLive(workspace, controller.signal)) {
        setWatchSaveError(describeKnowledgeError(error));
      }
    } finally {
      finishAction(controller);
    }
  }

  async function linkSource(groupName: string, event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    const draft = linkDrafts[groupName] ?? { path: "", displayName: "" };
    if (!isKnowledgeLogicalPath(draft.path)) {
      setActionError("链接路径必须是安全的工作区相对路径，不能包含绝对路径、冒号、反斜杠或 ..");
      return;
    }
    const displayName = draft.displayName.trim();
    const action = beginAction(`link:${groupName}`);
    if (!action) return;
    const { workspace, controller } = action;
    try {
      await client.linkKnowledgeSource(workspace, {
        path: draft.path,
        group_name: groupName,
        ...(displayName ? { display_name: displayName } : {}),
      }, { signal: controller.signal });
      if (!isLive(workspace, controller.signal)) return;
      setLinkDrafts((current) => ({ ...current, [groupName]: { path: "", displayName: "" } }));
      setNotice(`已链接 ${draft.path}；尚未加工的内容会标记为待处理。`);
      await refreshDashboard(true);
    } catch (error) {
      failAction(error, workspace, controller);
    } finally {
      finishAction(controller);
    }
  }

  async function importFiles(groupName: string, files: readonly File[]): Promise<void> {
    if (files.length === 0) return;
    const action = beginAction(`import:${groupName}`);
    if (!action) return;
    const { workspace, controller } = action;
    let finished = 0;
    let succeeded = 0;
    const failures: ImportFailure[] = [];
    setImportResult({ groupName, total: files.length, finished, succeeded, failures: [] });
    try {
      for (const file of files) {
        if (!isLive(workspace, controller.signal)) return;
        try {
          await client.importKnowledgeSource(workspace, file, {
            filename: file.name,
            group_name: groupName,
          }, { signal: controller.signal });
          if (!isLive(workspace, controller.signal)) return;
          succeeded += 1;
        } catch (error) {
          if (!isLive(workspace, controller.signal)) return;
          failures.push({ filename: file.name, error: describeKnowledgeError(error) });
        }
        finished += 1;
        setImportResult({ groupName, total: files.length, finished, succeeded, failures: [...failures] });
      }
      if (succeeded > 0) {
        setNotice(`已实际导入 ${succeeded}/${files.length} 个文件${failures.length ? `；${failures.length} 个失败` : ""}。`);
        await refreshDashboard(true);
      } else {
        setActionError(`没有文件导入成功；${failures.length} 个错误如下。`);
      }
    } catch (error) {
      failAction(error, workspace, controller);
    } finally {
      finishAction(controller);
    }
  }

  async function updateSource(event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    if (!sourceDraft || !selectedSourceId) return;
    const groupName = sourceDraft.groupName.trim();
    const displayName = sourceDraft.displayName.trim();
    if (!groupName || !displayName || !isKnowledgeLogicalPath(sourceDraft.path)) {
      setActionError("分组和名称不能为空；路径必须是安全的工作区相对路径。 ");
      return;
    }
    const sourceId = selectedSourceId;
    const action = beginAction(`source:${sourceId}`);
    if (!action) return;
    const { workspace, controller } = action;
    try {
      await client.updateKnowledgeSource(workspace, sourceId, {
        group_name: groupName,
        display_name: displayName,
        path: sourceDraft.path,
      }, { signal: controller.signal });
      if (!isLive(workspace, controller.signal)) return;
      setSourceDraft(null);
      setNotice("来源分组、名称和逻辑路径已更新。");
      setSourceReloadVersion((value) => value + 1);
      await refreshDashboard(true);
    } catch (error) {
      failAction(error, workspace, controller);
    } finally {
      finishAction(controller);
    }
  }

  async function replaceSource(file: File): Promise<void> {
    if (!selectedSourceId || !sourceDetail) return;
    const sourceId = selectedSourceId;
    const previous = sourceDetail.source.source;
    const action = beginAction(`replace:${sourceId}`);
    if (!action) return;
    const { workspace, controller } = action;
    try {
      const response = await client.replaceKnowledgeSourceContent(workspace, sourceId, file, { signal: controller.signal });
      if (!isLive(workspace, controller.signal)) return;
      const unchanged = response.source.current_revision === previous.current_revision &&
        response.source.current_hash === previous.current_hash;
      setNotice(unchanged ? "文件内容相同；未产生新修订。" : "来源字节已替换；新修订等待加工。");
      setSourceReloadVersion((value) => value + 1);
      await refreshDashboard(true);
    } catch (error) {
      failAction(error, workspace, controller);
    } finally {
      finishAction(controller);
    }
  }

  async function deleteSource(source: KnowledgeSourceView): Promise<void> {
    const sourceId = source.source.source_id;
    const action = beginAction(`delete:${sourceId}`);
    if (!action) return;
    const { workspace, controller } = action;
    try {
      const response = await client.deleteKnowledgeSource(workspace, sourceId, { signal: controller.signal });
      if (!isLive(workspace, controller.signal)) return;
      if (!response.deleted || response.source_id !== sourceId) {
        throw new Error("API 未确认来源已删除");
      }
      setDeleteSourceId(null);
      if (selectedSourceId === sourceId) {
        setSelectedSourceId(null);
      }
      setNotice(response.workspace_file_preserved
        ? t("knowledge.settings.deleteSuccessPreserved")
        : t("knowledge.settings.deleteSuccess"));
      await refreshDashboard(true);
    } catch (error) {
      failAction(error, workspace, controller);
    } finally {
      finishAction(controller);
    }
  }

  async function downloadSource(source: KnowledgeSourceView): Promise<void> {
    const sourceId = source.source.source_id;
    const action = beginAction(`download:${sourceId}`);
    if (!action) return;
    const { workspace, controller } = action;
    try {
      const blob = await client.downloadKnowledgeSource(workspace, sourceId, { signal: controller.signal });
      if (!isLive(workspace, controller.signal)) return;
      downloadSourceBlob(blob, source.source.path);
      setNotice("已从 API 获取原始字节并触发下载。");
    } catch (error) {
      failAction(error, workspace, controller);
    } finally {
      finishAction(controller);
    }
  }

  function selectPage(pageId: string): void {
    if (pendingRef.current !== null) return;
    setSelectedPageId(pageId);
    onOpenWikiPage?.(pageId);
  }

  async function movePage(event: FormEvent<HTMLFormElement>): Promise<void> {
    event.preventDefault();
    if (!pageDetail || !isKnowledgeLogicalPath(pagePath)) {
      setActionError("Wiki 逻辑路径不能为空，且不能包含绝对路径、冒号、反斜杠、空段或 ..");
      return;
    }
    const original = pageDetail.page;
    const action = beginAction("move-page");
    if (!action) return;
    const { workspace, controller } = action;
    try {
      const response = await client.moveKnowledgePage(workspace, original.page_id, { path: pagePath }, { signal: controller.signal });
      if (!isLive(workspace, controller.signal)) return;
      const moved = response as unknown as KnowledgePageDetail;
      if (moved.page.page_id !== original.page_id || moved.page.key !== original.key) {
        throw new Error("移动响应改变了稳定页面 ID 或 key，已拒绝应用");
      }
      setPageDetail(moved);
      setPagePath(moved.page.path);
      setDashboard((current) => current ? {
        ...current,
        pages: current.pages.map((page) => page.page_id === moved.page.page_id ? {
          ...page,
          path: moved.page.path,
          revision: moved.page.revision,
          updated_at: moved.page.updated_at,
        } : page),
        navigation: current.navigation.map((section) => ({
          ...section,
          entries: section.entries.map((entry) => entry.page_id === moved.page.page_id ? {
            ...entry,
            path: moved.page.path,
          } : entry),
        })),
      } : current);
      setNotice(moved.page.path === original.path
        ? "逻辑路径未变化；稳定 ID、key 和链接保持不变。"
        : "逻辑路径已移动；稳定 ID、key、出链和反向链接保持不变。");
      await refreshDashboard(true);
    } catch (error) {
      failAction(error, workspace, controller);
    } finally {
      finishAction(controller);
    }
  }

  function applySearch(event: FormEvent<HTMLFormElement>): void {
    event.preventDefault();
    setActiveSearch(searchDraft.trim());
  }

  function clearSearch(): void {
    setSearchDraft("");
    setActiveSearch("");
    setSelectedTags([]);
    setSearchResults(null);
    setSearchError(null);
  }

  const pageKeyIndex = useMemo(() => {
    const index = new Map<string, string>();
    for (const page of dashboard?.pages ?? []) index.set(page.key, page.page_id);
    for (const hit of searchResults?.hits ?? []) index.set(hit.page.key, hit.page.page_id);
    for (const section of dashboard?.navigation ?? []) {
      for (const entry of section.entries) index.set(entry.key, entry.page_id);
    }
    return index;
  }, [dashboard?.navigation, dashboard?.pages, searchResults]);

  const displayGroups = groups.length > 0 ? groups : [{
    group: {
      workspace_id: workspaceId,
      group_name: "default",
      display_name: "默认分组",
      created_at: "",
      updated_at: "",
    },
    sources: [],
  }];

  return (
    <div className="settings-panel knowledge-settings-root" data-workspace-id={workspaceId}>
      <header className="knowledge-settings-header">
        <div>
          <h1>{t("knowledge.settings.title")}</h1>
          <p className="lede">{t("knowledge.settings.lede")}</p>
        </div>
        <div className="field-actions knowledge-settings-header-actions">
          <button
            type="button"
            className="secondary"
            disabled={dashboardLoading || busy}
            onClick={() => void refreshDashboard(false)}
          >
            {dashboardRefreshing ? t("knowledge.settings.refreshing") : t("knowledge.settings.refresh")}
          </button>
          <button
            type="button"
            disabled={!dashboard || dashboardLoading || busy || activeJobs}
            title={
              activeJobs
                ? t("knowledge.settings.processDirtyActiveTitle")
                : t("knowledge.settings.processDirtyReadyTitle", { count: dirtyCount })
            }
            onClick={() => void processDirty()}
          >
            {pending === "process"
              ? t("knowledge.settings.creatingBatch")
              : t("knowledge.settings.processDirty", { count: dirtyCount })}
          </button>
        </div>
      </header>

      {dashboardError ? (
        <div className="chat-error knowledge-settings-error" role="alert">
          {t("knowledge.settings.loadFailed", { error: dashboardError })}
          {dashboard ? t("knowledge.settings.staleCacheSuffix") : ""}
        </div>
      ) : null}
      {dashboard?.partial ? (
        <div className="placeholder-note knowledge-settings-partial" role="note">
          {t("knowledge.settings.partialBanner")}
        </div>
      ) : null}
      {actionError ? <div className="chat-error knowledge-settings-error" role="alert">{actionError}</div> : null}
      <div className="knowledge-settings-live" role="status" aria-live="polite">
        {notice}
        {pending ? t("knowledge.settings.pendingPrefix", { pending }) : ""}
      </div>

      {processOutcome ? (
        <section className="settings-card knowledge-settings-process-outcome" aria-labelledby={id("process-outcome")}>
          <h2 id={id("process-outcome")}>
            {processOutcome.kind === "resume"
              ? t("knowledge.settings.resumeOutcomeTitle")
              : t("knowledge.settings.manualOutcomeTitle")}
          </h2>
          <p className="settings-text">
            {t("knowledge.settings.batchSummaryPrefix")}
            <code>{processOutcome.response.job.job.job_id}</code>
            {t("knowledge.settings.batchManifestCount", { count: processOutcome.response.manifest.length })}
            {processOutcome.response.session
              ? t("knowledge.settings.outcomeHasSession")
              : processOutcome.response.manifest.length === 0
                ? t("knowledge.settings.outcomeNoChange")
                : t("knowledge.settings.outcomeMissingSession")}
          </p>
          {processOutcome.response.session ? (
            <div className="field-actions">
              <button
                type="button"
                disabled={!onOpenSession}
                onClick={() => onOpenSession?.(processOutcome.response.session!.session_id)}
              >
                {t("knowledge.settings.openSession")}
              </button>
              <code>{processOutcome.response.session.api_path}</code>
            </div>
          ) : null}
        </section>
      ) : null}

      <form
        className="settings-card knowledge-settings-auto"
        aria-labelledby={id("auto-heading")}
        aria-busy={pending === "settings"}
        onSubmit={(event) => {
          event.preventDefault();
          void saveSettings();
        }}
      >
        <h2 id={id("auto-heading")}>自动增量处理</h2>
        <div className="field knowledge-settings-auto-toggle">
          <label htmlFor={id("auto-enabled")}>启用自动扫描与增量加工</label>
          <input
            id={id("auto-enabled")}
            type="checkbox"
            role="switch"
            checked={autoEnabled}
            disabled={!dashboard || busy || parsedInterval === null}
            onChange={(event) => void saveSettings(event.target.checked)}
          />
        </div>
        <div className="field">
          <label htmlFor={id("interval")}>扫描间隔（秒）</label>
          <input
            id={id("interval")}
            type="number"
            min={MIN_KNOWLEDGE_INTERVAL_SECONDS}
            max={MAX_KNOWLEDGE_INTERVAL_SECONDS}
            step={1}
            required
            value={intervalSeconds}
            disabled={!dashboard || busy}
            aria-invalid={parsedInterval === null}
            aria-describedby={id("interval-help")}
            onChange={(event) => setIntervalSeconds(event.target.value)}
          />
          <span id={id("interval-help")} className="settings-text settings-text--caption">
            {MIN_KNOWLEDGE_INTERVAL_SECONDS}–{MAX_KNOWLEDGE_INTERVAL_SECONDS} 秒的整数；默认 {DEFAULT_KNOWLEDGE_INTERVAL_SECONDS} 秒。
            {parsedInterval === null ? " 当前值无效，不能保存或启用。" : ""}
          </span>
        </div>
        {dashboard?.settings.last_scan_at ? (
          <p className="settings-text settings-text--caption">上次扫描：{dashboard.settings.last_scan_at}</p>
        ) : null}
        <div className="field-actions">
          <button type="submit" disabled={!dashboard || busy || parsedInterval === null}>
            {pending === "settings" ? "正在保存…" : "保存自动设置"}
          </button>
        </div>
      </form>

      <form
        className="settings-card knowledge-settings-source-group"
        aria-labelledby={id("watch-heading")}
        aria-busy={pending === "watch-directories" || watchLoading}
        onSubmit={(event) => void saveWatchDirectories(event)}
      >
        <div>
          <h2 id={id("watch-heading")}>自动发现目录（可选）</h2>
          <p className="settings-text settings-text--caption">
            默认留空。只有明确列出的目录才参与后续自动扫描中的新增/删除来源检测；不会隐式扫描整个工作区。目录可以稍后再创建。
          </p>
        </div>
        <div className="field">
          <label htmlFor={id("watch-paths")}>工作区相对目录（逗号或换行分隔）</label>
          <textarea
            id={id("watch-paths")}
            rows={4}
            value={watchDraft}
            placeholder={"docs\nreferences/guides"}
            disabled={watchLoading || busy || watchPaths === null || watchLoadError !== null}
            aria-invalid={!parsedWatchDirectories.ok}
            aria-describedby={`${id("watch-help")}${!parsedWatchDirectories.ok || watchSaveError ? ` ${id("watch-error")}` : ""}`}
            onChange={(event) => {
              setWatchDraft(event.target.value);
              setWatchSaveError(null);
            }}
          />
          <span id={id("watch-help")} className="settings-text settings-text--caption">
            最多 64 个目录；禁止绝对路径、..、反斜杠、冒号、空路径段和末尾斜杠。重复目录会由服务端去重排序。保存不会立即运行扫描。
          </span>
        </div>
        <p className="settings-text settings-text--caption">
          {watchPaths === null
            ? "尚未加载服务器目录配置。"
            : watchPaths.length === 0
              ? "服务器当前配置为空：自动发现已停用。"
              : `服务器当前保存 ${watchPaths.length} 个目录。`}
        </p>
        {watchLoading ? <div className="placeholder-note" role="status">正在加载自动发现目录…</div> : null}
        {watchLoadError ? (
          <div className="chat-error" role="alert">
            自动发现目录加载失败：{watchLoadError}
            <div className="field-actions settings-stack-8">
              <button type="button" className="secondary" disabled={busy || watchLoading} onClick={() => void loadWatchDirectories()}>
                重试加载目录
              </button>
            </div>
          </div>
        ) : null}
        {!parsedWatchDirectories.ok ? (
          <div id={id("watch-error")} className="chat-error" role="alert">{parsedWatchDirectories.error}</div>
        ) : null}
        {watchSaveError ? (
          <div id={id("watch-error")} className="chat-error" role="alert">自动发现目录保存失败：{watchSaveError}</div>
        ) : null}
        <div className="field-actions">
          <button
            type="submit"
            disabled={watchLoading || busy || watchPaths === null || watchLoadError !== null || !parsedWatchDirectories.ok}
          >
            {pending === "watch-directories" ? "正在保存目录…" : "保存自动发现目录"}
          </button>
        </div>
      </form>

      <section className="knowledge-settings-sources" aria-labelledby={id("sources-heading")}>
        <div className="settings-card__heading">
          <h2 id={id("sources-heading")}>来源（按分组）</h2>
          <span className="settings-text settings-text--caption">工作区：{workspaceRoot ?? workspaceId}</span>
        </div>
        {dashboardLoading && !dashboard ? (
          <div className="placeholder-note" role="status">{t("knowledge.settings.loadingSources")}</div>
        ) : null}
        {!dashboardLoading && !dashboard && dashboardError ? (
          <div className="placeholder-note">来源不可用；请处理上方错误后重试。</div>
        ) : null}
        {dashboard ? displayGroups.map((group) => {
          const groupName = group.group.group_name;
          const linkDraft = linkDrafts[groupName] ?? { path: "", displayName: "" };
          const groupImport = importResult?.groupName === groupName ? importResult : null;
          return (
            <section className="settings-card knowledge-settings-source-group" key={groupName} aria-labelledby={id(`group-${groupName}`)}>
              <div className="settings-card__heading">
                <div>
                  <h3 id={id(`group-${groupName}`)}>{group.group.display_name || groupName}</h3>
                  <p className="settings-text settings-text--caption"><code>{groupName}</code> · {group.sources.length} 个来源</p>
                </div>
                <button
                  type="button"
                  className="secondary"
                  disabled={busy || activeJobs}
                  onClick={() => {
                    const action = beginAction("process");
                    if (!action) return;
                    const { workspace, controller } = action;
                    void (async () => {
                      try {
                        const response = await client.processKnowledge(workspace, {
                          source_ids: [],
                          group_name: groupName,
                        }, { signal: controller.signal });
                        if (!isLive(workspace, controller.signal)) return;
                        recordProcessResponse("manual", response as unknown as KnowledgeProcessResponse);
                        await refreshDashboard(true);
                      } catch (error) {
                        failAction(error, workspace, controller);
                      } finally {
                        finishAction(controller);
                      }
                    })();
                  }}
                >
                  处理此分组
                </button>
              </div>

              <details className="knowledge-settings-add-source">
                <summary>添加工作区链接路径 / 导入本地文件</summary>
                <form className="knowledge-settings-link-form" onSubmit={(event) => void linkSource(groupName, event)}>
                  <div className="field-grid">
                    <div className="field">
                      <label htmlFor={id(`link-path-${groupName}`)}>工作区相对路径</label>
                      <input
                        id={id(`link-path-${groupName}`)}
                        value={linkDraft.path}
                        required
                        disabled={busy}
                        placeholder="docs/guide.md"
                        onChange={(event) => setLinkDrafts((current) => ({
                          ...current,
                          [groupName]: { ...linkDraft, path: event.target.value },
                        }))}
                      />
                    </div>
                    <div className="field">
                      <label htmlFor={id(`link-name-${groupName}`)}>显示名称（可选）</label>
                      <input
                        id={id(`link-name-${groupName}`)}
                        value={linkDraft.displayName}
                        disabled={busy}
                        onChange={(event) => setLinkDrafts((current) => ({
                          ...current,
                          [groupName]: { ...linkDraft, displayName: event.target.value },
                        }))}
                      />
                    </div>
                  </div>
                  <div className="field-actions">
                    <button type="submit" disabled={busy || !linkDraft.path}>
                      {pending === `link:${groupName}` ? "正在链接…" : "添加链接来源"}
                    </button>
                  </div>
                </form>
                <div className="field knowledge-settings-import">
                  <label htmlFor={id(`import-${groupName}`)}>导入多个本地文件（原始字节）</label>
                  <input
                    id={id(`import-${groupName}`)}
                    type="file"
                    multiple
                    accept={KNOWLEDGE_FILE_ACCEPT}
                    disabled={busy}
                    onChange={(event) => {
                      const files = Array.from(event.currentTarget.files ?? []);
                      event.currentTarget.value = "";
                      void importFiles(groupName, files);
                    }}
                  />
                  <span className="settings-text settings-text--caption">
                    支持 Markdown、TXT、CSV、TSV、JSON、常见代码、HTML、PDF 等；单文件上限 32 MiB。
                  </span>
                </div>
                {groupImport ? (
                  <div className="knowledge-settings-import-result" aria-live="polite">
                    <p className="settings-text">导入进度 {groupImport.finished}/{groupImport.total}；成功 {groupImport.succeeded}；失败 {groupImport.failures.length}。</p>
                    {groupImport.failures.map((failure) => (
                      <div className="chat-error" role="alert" key={`${failure.filename}:${failure.error}`}>
                        {failure.filename}：{failure.error}
                      </div>
                    ))}
                  </div>
                ) : null}
              </details>

              {group.sources.length === 0 ? (
                <p className="settings-text">此分组还没有来源。添加链接或导入文件后才会创建真实数据。</p>
              ) : (
                <ul className="profile-list settings-list-plain knowledge-settings-source-list">
                  {group.sources.map((view) => {
                    const source = view.source;
                    const failure = view.failure ?? (source.error_code ? {
                      code: source.error_code,
                      reason: source.error_message ?? "未提供原因",
                    } : null);
                    return (
                      <li className="profile-row profile-row--top knowledge-settings-source" key={source.source_id}>
                        <div className="profile-row__body">
                          <div className="profile-row__title">
                            <strong>{source.display_name}</strong>
                            <StatusBadge status={source.status} />
                            <span className={view.dirty ? "status-chip status-chip--running" : "status-chip status-chip--passed"}>
                              {view.dirty ? "待加工" : "已同步"}
                            </span>
                          </div>
                          <span className="profile-row__meta" title={source.path}>{source.path}</span>
                          <span className="profile-row__meta">
                            当前修订 {source.current_revision} · 已加工修订 {source.processed_revision ?? "无"} · {source.storage_kind} · {source.format} · {source.byte_size} 字节
                          </span>
                          <code className="knowledge-settings-source-id">{source.source_id}</code>
                          {failure ? <ErrorBadge code={failure.code} reason={failure.reason} /> : null}
                          {deleteSourceId === source.source_id ? (
                            <div
                              className="placeholder-note knowledge-settings-delete-confirm"
                              role="group"
                              aria-label={t("knowledge.settings.deleteConfirmAria", { name: source.display_name })}
                            >
                              <strong>{t("knowledge.settings.deleteConfirmTitle")}</strong>
                              <p>
                                {source.storage_kind === "linked"
                                  ? t("knowledge.settings.deleteLinkedHint")
                                  : t("knowledge.settings.deleteManagedHint")}
                              </p>
                              <div className="field-actions">
                                <button type="button" className="secondary" autoFocus disabled={busy} onClick={() => setDeleteSourceId(null)}>取消</button>
                                <button type="button" className="danger" disabled={busy} onClick={() => void deleteSource(view)}>
                                  {pending === `delete:${source.source_id}` ? "正在删除…" : "确认删除"}
                                </button>
                              </div>
                            </div>
                          ) : null}
                        </div>
                        <div className="field-actions field-actions--end">
                          <button type="button" className="secondary" disabled={busy} onClick={() => setSelectedSourceId(source.source_id)}>来源详情</button>
                          <button
                            type="button"
                            className="secondary"
                            disabled={busy}
                            onClick={() => {
                              setSelectedSourceId(source.source_id);
                              setSourceDraft({ groupName: source.group_name, displayName: source.display_name, path: source.path });
                            }}
                          >
                            编辑分组/名称/路径
                          </button>
                          <button type="button" className="danger" disabled={busy} onClick={() => setDeleteSourceId(source.source_id)}>删除</button>
                        </div>
                      </li>
                    );
                  })}
                </ul>
              )}
            </section>
          );
        }) : null}
      </section>

      {selectedSourceId ? (
        <section className="settings-card knowledge-settings-source-detail" aria-labelledby={id("source-detail-heading")} aria-busy={sourceLoading}>
          <div className="settings-card-head">
            <h2 id={id("source-detail-heading")}>来源详情</h2>
            <button type="button" className="secondary" disabled={busy} onClick={() => setSelectedSourceId(null)}>关闭</button>
          </div>
          {sourceLoading ? <p role="status">正在读取来源与提取详情…</p> : null}
          {sourceError ? <div className="chat-error" role="alert">来源详情失败：{sourceError}</div> : null}
          {sourceDetail ? (
            <>
              <h3>{sourceDetail.source.source.display_name}</h3>
              <dl className="inspector-kv knowledge-settings-source-metadata">
                <div><dt>稳定来源 ID</dt><dd><code>{sourceDetail.source.source.source_id}</code></dd></div>
                <div><dt>状态</dt><dd><StatusBadge status={sourceDetail.source.source.status} /></dd></div>
                <div><dt>解析器（来源）</dt><dd>{sourceDetail.source.source.parser || "未报告"}</dd></div>
                <div><dt>当前 / 已加工修订</dt><dd>{sourceDetail.source.source.current_revision} / {sourceDetail.source.source.processed_revision ?? "无"}</dd></div>
                <div><dt>当前 SHA-256</dt><dd><code>{sourceDetail.source.source.current_hash}</code></dd></div>
              </dl>
              {sourceDetail.source.failure ? <ErrorBadge code={sourceDetail.source.failure.code} reason={sourceDetail.source.failure.reason} /> : null}
              <div className="field-actions">
                <button type="button" className="secondary" disabled={busy} onClick={() => void downloadSource(sourceDetail.source)}>下载原始文件</button>
              </div>
              {sourceDetail.source.source.storage_kind === "managed" ? (
                <div className="field knowledge-settings-replace">
                  <label htmlFor={id("replace-source")}>以本地文件替换来源内容</label>
                  <input
                    id={id("replace-source")}
                    type="file"
                    accept={KNOWLEDGE_FILE_ACCEPT}
                    disabled={busy}
                    onChange={(event) => {
                      const file = event.currentTarget.files?.[0];
                      event.currentTarget.value = "";
                      if (file) void replaceSource(file);
                    }}
                  />
                </div>
              ) : (
                <p className="settings-text">链接来源的字节由工作区文件维护；此处不会伪造替换。可修改链接路径后重新处理。</p>
              )}
              <section className="knowledge-settings-extraction" aria-labelledby={id("extraction-heading")}>
                <h4 id={id("extraction-heading")}>提取诊断</h4>
                {sourceDetail.extraction ? (
                  <dl className="inspector-kv">
                    <div><dt>提取状态</dt><dd><StatusBadge status={sourceDetail.extraction.status} /></dd></div>
                    <div><dt>解析器</dt><dd>{sourceDetail.extraction.parser || "未报告"}</dd></div>
                    <div><dt>来源修订</dt><dd>{sourceDetail.extraction.source_revision}</dd></div>
                    <div><dt>截断</dt><dd><TruncationValue truncation={sourceDetail.extraction.truncation} /></dd></div>
                    <div><dt>错误代码</dt><dd><code>{sourceDetail.extraction.error_code ?? "无"}</code></dd></div>
                    <div><dt>错误原因</dt><dd>{sourceDetail.extraction.error_message ?? "无"}</dd></div>
                  </dl>
                ) : <p className="settings-text">尚无提取结果；这不等于提取成功。</p>}
                {sourceDetail.extraction?.error_code ? (
                  <ErrorBadge code={sourceDetail.extraction.error_code} reason={sourceDetail.extraction.error_message} />
                ) : null}
                {sourceDetail.extraction?.warnings?.map((warning) => <p role="note" key={warning}>{warning}</p>)}
                {sourceDetail.extraction?.text ? (
                  <pre className="memory-content knowledge-settings-extracted-text">{sourceDetail.extraction.text}</pre>
                ) : null}
              </section>
            </>
          ) : null}
          {sourceDraft ? (
            <form className="knowledge-settings-source-editor" onSubmit={(event) => void updateSource(event)}>
              <h3>编辑来源元数据</h3>
              <div className="field-grid">
                <div className="field">
                  <label htmlFor={id("source-group")}>分组</label>
                  <input id={id("source-group")} required autoFocus disabled={busy} value={sourceDraft.groupName} onChange={(event) => setSourceDraft((current) => current ? { ...current, groupName: event.target.value } : current)} />
                </div>
                <div className="field">
                  <label htmlFor={id("source-name")}>来源显示名称</label>
                  <input id={id("source-name")} required disabled={busy} value={sourceDraft.displayName} onChange={(event) => setSourceDraft((current) => current ? { ...current, displayName: event.target.value } : current)} />
                </div>
                <div className="field">
                  <label htmlFor={id("source-path")}>逻辑/工作区相对路径</label>
                  <input id={id("source-path")} required disabled={busy} value={sourceDraft.path} aria-invalid={!isKnowledgeLogicalPath(sourceDraft.path)} onChange={(event) => setSourceDraft((current) => current ? { ...current, path: event.target.value } : current)} />
                </div>
              </div>
              <div className="field-actions">
                <button type="submit" disabled={busy}>{pending?.startsWith("source:") ? "正在保存…" : "保存来源修改"}</button>
                <button type="button" className="secondary" disabled={busy} onClick={() => setSourceDraft(null)}>取消编辑</button>
              </div>
            </form>
          ) : null}
        </section>
      ) : null}

      <section className="settings-card knowledge-settings-wiki" aria-labelledby={id("wiki-heading")}>
        <div className="settings-card__heading">
          <h2 id={id("wiki-heading")}>Wiki 导航与全文搜索</h2>
          {searchActive ? <button type="button" className="secondary" onClick={clearSearch}>清除筛选</button> : null}
        </div>
        <form className="knowledge-settings-search" role="search" onSubmit={applySearch}>
          <div className="field">
            <label htmlFor={id("search")}>全文搜索</label>
            <input id={id("search")} type="search" value={searchDraft} onChange={(event) => setSearchDraft(event.target.value)} placeholder="搜索标题、摘要与正文" />
          </div>
          <button type="submit" disabled={searchLoading || !dashboard}>搜索</button>
        </form>
        <div className="knowledge-settings-tags" aria-label="按标签筛选">
          <span>标签（须全部匹配）：</span>
          {tags.length === 0 ? <span className="settings-text settings-text--caption">暂无标签</span> : tags.map((tag) => (
            <button
              type="button"
              key={tag}
              className="status-chip knowledge-settings-tag"
              aria-pressed={selectedTags.includes(tag)}
              disabled={!dashboard}
              onClick={() => setSelectedTags((current) => current.includes(tag)
                ? current.filter((value) => value !== tag)
                : [...current, tag].sort())}
            >
              {tag}
            </button>
          ))}
        </div>
        {searchLoading ? <p role="status">正在搜索本地全文索引…</p> : null}
        {searchError ? <div className="chat-error" role="alert">搜索失败：{searchError}；保留上次结果。</div> : null}
        {searchActive && searchResults ? (
          <div className="knowledge-settings-search-results" aria-label="搜索结果">
            <p className="settings-text">搜索命中 {searchResults.hits.length} 项。</p>
            {searchResults.hits.map((hit) => (
              <button type="button" key={hit.page.page_id} disabled={busy} onClick={() => selectPage(hit.page.page_id)}>
                <strong>{hit.page.title}</strong> <code>{hit.page.path}</code>
                {hit.snippet ? <span>{hit.snippet}</span> : null}
              </button>
            ))}
          </div>
        ) : null}
        <div className="knowledge-settings-wiki-browser">
          <section aria-labelledby={id("tree-heading")}>
            <h3 id={id("tree-heading")}>逻辑路径树</h3>
            {tree.length ? (
              <KnowledgeTreeView nodes={tree} selectedPageId={selectedPageId} onSelect={selectPage} disabled={!dashboard || busy} />
            ) : (
              <p className="settings-text">{searchActive ? "没有匹配页面。" : "暂无 Wiki 页面；加工来源后由实际结果生成。"}</p>
            )}
          </section>
          <section aria-labelledby={id("navigation-heading")}>
            <h3 id={id("navigation-heading")}>语义导航</h3>
            {dashboard?.navigation.length ? dashboard.navigation.map((section) => (
              <details open key={section.name} className="knowledge-settings-navigation-section">
                <summary>{section.name || "未分组"} ({section.entries.length})</summary>
                <ul>
                  {section.entries.map((entry) => (
                    <li key={entry.page_id}>
                      <button type="button" disabled={busy} onClick={() => selectPage(entry.page_id)} aria-pressed={selectedPageId === entry.page_id}>
                        {entry.title}
                      </button>
                      {entry.summary ? <p className="settings-text settings-text--caption">{entry.summary}</p> : null}
                    </li>
                  ))}
                </ul>
              </details>
            )) : <p className="settings-text">暂无语义导航。</p>}
          </section>
        </div>
      </section>

      {selectedPageId ? (
        <section className="settings-card knowledge-settings-page-detail" aria-labelledby={id("page-heading")} aria-busy={pageLoading}>
          <div className="settings-card-head">
            <h2 id={id("page-heading")}>Wiki 页面详情</h2>
            <button type="button" className="secondary" disabled={busy} onClick={() => setSelectedPageId(null)}>关闭</button>
          </div>
          {pageLoading ? <p role="status">正在读取页面正文与链接…</p> : null}
          {pageError ? <div className="chat-error" role="alert">页面读取失败：{pageError}</div> : null}
          {pageDetail ? (
            <>
              <h3>{pageDetail.page.title}</h3>
              <p className="settings-text">{pageDetail.page.summary || "无摘要"}</p>
              <dl className="inspector-kv">
                <div><dt>稳定页面 ID</dt><dd><code data-testid="knowledge-page-id">{pageDetail.page.page_id}</code></dd></div>
                <div><dt>稳定 key</dt><dd><code>{pageDetail.page.key}</code></dd></div>
                <div><dt>修订</dt><dd>{pageDetail.page.revision}</dd></div>
                <div><dt>语义分区</dt><dd>{pageDetail.page.section || "无"}</dd></div>
                <div><dt>更新时间</dt><dd>{pageDetail.page.updated_at}</dd></div>
              </dl>
              <form className="knowledge-settings-page-move" onSubmit={(event) => void movePage(event)}>
                <div className="field">
                  <label htmlFor={id("page-path")}>编辑逻辑路径（不改变稳定 ID/key/链接）</label>
                  <input id={id("page-path")} value={pagePath} required disabled={busy} aria-invalid={!isKnowledgeLogicalPath(pagePath)} onChange={(event) => setPagePath(event.target.value)} />
                </div>
                <button type="submit" disabled={busy || pagePath === pageDetail.page.path || !isKnowledgeLogicalPath(pagePath)}>
                  {pending === "move-page" ? "正在移动…" : "移动逻辑路径"}
                </button>
              </form>
              <section>
                <h4>正文（Markdown 原文）</h4>
                {pageDetail.page.body_markdown ? <pre className="memory-content knowledge-settings-page-body">{pageDetail.page.body_markdown}</pre> : <p>正文为空。</p>}
              </section>
              <section>
                <h4>元数据</h4>
                {Object.keys(pageDetail.page.metadata).length ? (
                  <dl className="inspector-kv">{Object.entries(pageDetail.page.metadata).map(([key, value]) => <div key={key}><dt>{key}</dt><dd>{value}</dd></div>)}</dl>
                ) : <p className="settings-text">无元数据。</p>}
              </section>
              <section>
                <h4>来源引用</h4>
                {pageDetail.page.source_ids.length ? <ul>{pageDetail.page.source_ids.map((sourceId) => <li key={sourceId}><button type="button" className="secondary" onClick={() => setSelectedSourceId(sourceId)}><code>{sourceId}</code></button></li>)}</ul> : <p>无来源引用。</p>}
              </section>
              <section>
                <h4>出链</h4>
                {pageDetail.outgoing.length ? <ul>{pageDetail.outgoing.map((link) => {
                  const targetId = pageKeyIndex.get(link.target_key);
                  return <li key={`${link.source_key}:${link.target_key}`}>{targetId ? <button type="button" disabled={busy} onClick={() => selectPage(targetId)}><code>{link.target_key}</code></button> : <span><code>{link.target_key}</code>（目标不在当前有界列表）</span>}</li>;
                })}</ul> : <p>无出链。</p>}
              </section>
              <section>
                <h4>反向链接</h4>
                {pageDetail.backlinks.length ? <ul>{pageDetail.backlinks.map((link) => <li key={`${link.source_page_id}:${link.target_key}`}><button type="button" disabled={busy} onClick={() => selectPage(link.source_page_id)}><code>{link.source_key}</code></button></li>)}</ul> : <p>无反向链接。</p>}
              </section>
            </>
          ) : null}
        </section>
      ) : null}

      <section className="settings-card knowledge-settings-jobs" aria-labelledby={id("jobs-heading")}>
        <div className="settings-card__heading">
          <h2 id={id("jobs-heading")}>加工批次与尝试</h2>
          {activeJobs ? <span role="status">有活动批次；每 2 秒刷新，结束后停止轮询。</span> : <span>无活动批次；不轮询。</span>}
        </div>
        {dashboard?.jobs.length ? dashboard.jobs.map((detail: KnowledgeJobDetail) => (
          <article className="knowledge-settings-job" key={detail.job.job_id} aria-labelledby={id(`job-${detail.job.job_id}`)}>
            <div className="settings-card__heading">
              <div>
                <h3 id={id(`job-${detail.job.job_id}`)}><code>{detail.job.job_id}</code></h3>
                <p>进度 {detail.job.finished_items}/{detail.job.total_items}</p>
              </div>
              <StatusBadge status={detail.job.status} />
            </div>
            {detail.job.total_items === 0 ? <p className="placeholder-note">空批次：没有变更，未创建会话或模型调用。</p> : null}
            {detail.job.error_code ? <ErrorBadge code={detail.job.error_code} reason={detail.job.error_message} /> : null}
            <h4>来源项（完成项保留）</h4>
            {detail.items.length ? <ul className="knowledge-settings-job-items">{detail.items.map((item) => (
              <li key={item.item_id}>
                <code>{item.source_id}</code> · 修订 {item.source_revision} · 尝试 {item.attempt_count} · <StatusBadge status={item.status} />
                {item.error_code ? <ErrorBadge code={item.error_code} reason={item.error_message} /> : null}
              </li>
            ))}</ul> : <p>无来源项。</p>}
            <h4>{t("knowledge.settings.runsHeading")}</h4>
            {detail.attempts.length ? <ol className="knowledge-settings-job-attempts">{[...detail.attempts].sort((a, b) => b.attempt_number - a.attempt_number).map((attempt) => (
              <li key={attempt.attempt_id}>
                尝试 #{attempt.attempt_number} · <StatusBadge status={attempt.status} /> · <code>{attempt.attempt_id}</code>
                {attempt.run_id ? <> · {t("knowledge.settings.runLabel")} <code>{attempt.run_id}</code></> : null}
                {attempt.session_id ? (
                  <div className="field-actions">
                    <span>{t("knowledge.settings.sessionLabel")} <code>{attempt.session_id}</code></span>
                    <button type="button" className="secondary" disabled={!onOpenSession} onClick={() => onOpenSession?.(attempt.session_id!)}>{t("knowledge.settings.openSession")}</button>
                  </div>
                ) : <span>{t("knowledge.settings.noSessionYet")}</span>}
                {attempt.error_code ? <ErrorBadge code={attempt.error_code} reason={attempt.error_message} /> : null}
              </li>
            ))}</ol> : <p>尚无执行尝试。</p>}
            {canResumeKnowledgeJob(detail) ? (
              <button type="button" disabled={busy} onClick={() => void resumeJob(detail.job.job_id)}>
                {pending === `resume:${detail.job.job_id}` ? "正在恢复…" : "恢复未完成项（保留完成项）"}
              </button>
            ) : (
              <p className="settings-text settings-text--caption">此批次不可恢复：仅排队/中断/失败/取消且仍有未完成项的批次可恢复。</p>
            )}
          </article>
        )) : <p className="settings-text">{dashboardLoading ? "正在加载批次…" : "暂无加工批次。"}</p>}
      </section>
    </div>
  );
}
