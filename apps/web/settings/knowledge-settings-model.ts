export const MIN_KNOWLEDGE_INTERVAL_SECONDS = 15;
export const MAX_KNOWLEDGE_INTERVAL_SECONDS = 86_400;
export const DEFAULT_KNOWLEDGE_INTERVAL_SECONDS = 300;

export type KnowledgeSourceStatus =
  | "pending"
  | "extracting"
  | "ready"
  | "needs_attention"
  | "failed"
  | "interrupted"
  | "deleted";

export type KnowledgeJobStatus =
  | "queued"
  | "running"
  | "done"
  | "failed"
  | "interrupted"
  | "cancelled"
  | "skipped";

export interface KnowledgeSource {
  source_id: string;
  workspace_id: string;
  group_name: string;
  display_name: string;
  storage_kind: "managed" | "linked";
  path: string;
  format: "markdown" | "plain_text" | "html" | "json" | "csv" | "tsv" | "pdf" | "binary";
  media_kind: "document" | "image" | "audio" | "video" | "archive" | "binary";
  sha256: string;
  byte_size: number;
  current_revision: number;
  current_hash: string;
  processed_revision?: number | null;
  processed_hash?: string | null;
  status: KnowledgeSourceStatus;
  parser: string;
  error_code?: string | null;
  error_message?: string | null;
  created_at: string;
  updated_at: string;
  processed_at?: string | null;
}

export interface KnowledgeSourceFailure {
  code: string;
  reason: string;
  job_id?: string | null;
  item_id?: string | null;
  attempt_id?: string | null;
  session_id?: string | null;
  run_id?: string | null;
}

export interface KnowledgeSourceView {
  source: KnowledgeSource;
  dirty: boolean;
  failure?: KnowledgeSourceFailure | null;
}

export interface KnowledgeSourceGroup {
  workspace_id: string;
  group_name: string;
  display_name: string;
  created_at: string;
  updated_at: string;
}

export interface KnowledgeSourceGroupView {
  group: KnowledgeSourceGroup;
  sources: KnowledgeSourceView[];
}

export interface KnowledgeTruncation {
  max_output_bytes: number;
  omitted_bytes: number;
  omitted_chars: number;
}

export interface KnowledgeExtraction {
  source_id: string;
  source_hash: string;
  source_revision: number;
  text?: string | null;
  status: "pending" | "ready" | "error";
  parser: string;
  error_code?: string | null;
  error_message?: string | null;
  updated_at: string;
  /** Additive extraction diagnostics; older API responses omit this field. */
  truncation?: KnowledgeTruncation | null;
  warnings?: string[];
}

export interface KnowledgeSourceDetail {
  source: KnowledgeSourceView;
  extraction?: KnowledgeExtraction | null;
}

export interface KnowledgePageDescriptor {
  page_id: string;
  key: string;
  title: string;
  summary: string;
  path: string;
  tags: string[];
  source_ids: string[];
  section: string;
  revision: number;
  updated_at: string;
}

export interface KnowledgePage extends KnowledgePageDescriptor {
  body_markdown: string;
  metadata: Record<string, string>;
  created_at: string;
}

export interface KnowledgeLink {
  source_page_id: string;
  source_key: string;
  target_key: string;
}

export interface KnowledgeBacklink {
  target_key: string;
  source_page_id: string;
  source_key: string;
}

export interface KnowledgePageDetail {
  page: KnowledgePage;
  outgoing: KnowledgeLink[];
  backlinks: KnowledgeBacklink[];
}

export interface KnowledgeNavigationEntry {
  page_id: string;
  key: string;
  title: string;
  summary: string;
  path: string;
  tags: string[];
  section: string;
}

export interface KnowledgeNavigationSection {
  name: string;
  entries: KnowledgeNavigationEntry[];
}

export interface KnowledgeJob {
  job_id: string;
  workspace_id: string;
  status: KnowledgeJobStatus;
  total_items: number;
  finished_items: number;
  error_code?: string | null;
  error_message?: string | null;
  created_at: string;
  updated_at: string;
  started_at?: string | null;
  finished_at?: string | null;
}

export interface KnowledgeJobItem {
  item_id: string;
  job_id: string;
  source_id: string;
  source_revision: number;
  source_hash: string;
  status: KnowledgeJobStatus;
  attempt_count: number;
  error_code?: string | null;
  error_message?: string | null;
  created_at: string;
  updated_at: string;
  started_at?: string | null;
  finished_at?: string | null;
}

export interface KnowledgeJobAttempt {
  attempt_id: string;
  job_id: string;
  attempt_number: number;
  status: KnowledgeJobStatus;
  session_id?: string | null;
  run_id?: string | null;
  error_code?: string | null;
  error_message?: string | null;
  created_at: string;
  started_at?: string | null;
  finished_at?: string | null;
}

export interface KnowledgeJobDetail {
  job: KnowledgeJob;
  items: KnowledgeJobItem[];
  attempts: KnowledgeJobAttempt[];
}

export interface KnowledgeSettings {
  workspace_id: string;
  auto_enabled: boolean;
  interval_seconds: number;
  last_scan_at?: string | null;
}

export interface KnowledgeDashboard {
  workspace_id: string;
  groups: KnowledgeSourceGroupView[];
  pages: KnowledgePageDescriptor[];
  navigation: KnowledgeNavigationSection[];
  jobs: KnowledgeJobDetail[];
  settings: KnowledgeSettings;
  partial: boolean;
}

export interface KnowledgeSearchHit {
  page: KnowledgePageDescriptor;
  snippet: string;
}

export interface KnowledgeSearchResponse {
  hits: KnowledgeSearchHit[];
  limit: number;
}

export interface KnowledgeSessionLink {
  session_id: string;
  title: string;
  api_path: string;
}

export interface KnowledgeProcessResponse {
  job: KnowledgeJobDetail;
  attempt?: KnowledgeJobAttempt | null;
  session?: KnowledgeSessionLink | null;
  message_id?: string | null;
  manifest: Array<{
    source_id: string;
    source_revision: number;
    source_sha256: string;
  }>;
  manifest_sha256: string;
}

export interface KnowledgeTreeNode {
  name: string;
  path: string;
  pages: KnowledgePageDescriptor[];
  children: KnowledgeTreeNode[];
}

interface MutableKnowledgeTreeNode extends KnowledgeTreeNode {
  children: MutableKnowledgeTreeNode[];
  byName: Map<string, MutableKnowledgeTreeNode>;
}

/** Regroup by the source's authoritative group, not by a stale parent array. */
export function groupKnowledgeSources(
  groups: readonly KnowledgeSourceGroupView[],
): KnowledgeSourceGroupView[] {
  const byName = new Map<string, KnowledgeSourceGroupView>();
  for (const entry of groups) {
    const existing = byName.get(entry.group.group_name);
    if (existing) {
      existing.sources.push(...entry.sources);
    } else {
      byName.set(entry.group.group_name, {
        group: { ...entry.group },
        sources: [...entry.sources],
      });
    }
  }
  for (const entry of groups) {
    for (const view of entry.sources) {
      if (view.source.group_name === entry.group.group_name) {
        continue;
      }
      const parent = byName.get(entry.group.group_name);
      if (parent) {
        parent.sources = parent.sources.filter(
          (candidate) => candidate.source.source_id !== view.source.source_id,
        );
      }
      const groupName = view.source.group_name;
      const target = byName.get(groupName) ?? {
        group: {
          ...entry.group,
          group_name: groupName,
          display_name: groupName,
        },
        sources: [],
      };
      if (!target.sources.some((candidate) => candidate.source.source_id === view.source.source_id)) {
        target.sources.push(view);
      }
      byName.set(groupName, target);
    }
  }
  return [...byName.values()]
    .map((entry) => ({
      ...entry,
      sources: entry.sources.sort((left, right) =>
        left.source.display_name.localeCompare(right.source.display_name) ||
        left.source.path.localeCompare(right.source.path) ||
        left.source.source_id.localeCompare(right.source.source_id),
      ),
    }))
    .sort((left, right) =>
      left.group.display_name.localeCompare(right.group.display_name) ||
      left.group.group_name.localeCompare(right.group.group_name),
    );
}

/** Build a stable, logical-path tree without making the path the page identity. */
export function buildKnowledgeTree(
  pages: readonly KnowledgePageDescriptor[],
): KnowledgeTreeNode[] {
  const root: MutableKnowledgeTreeNode = {
    name: "",
    path: "",
    pages: [],
    children: [],
    byName: new Map(),
  };
  const ordered = [...pages].sort((left, right) =>
    left.path.localeCompare(right.path) || left.page_id.localeCompare(right.page_id),
  );
  for (const page of ordered) {
    const segments = page.path.split("/").filter(Boolean);
    let parent = root;
    let path = "";
    for (const segment of segments) {
      path = path ? `${path}/${segment}` : segment;
      let child = parent.byName.get(segment);
      if (!child) {
        child = { name: segment, path, pages: [], children: [], byName: new Map() };
        parent.byName.set(segment, child);
        parent.children.push(child);
      }
      parent = child;
    }
    parent.pages.push(page);
  }
  function freeze(node: MutableKnowledgeTreeNode): KnowledgeTreeNode {
    return {
      name: node.name,
      path: node.path,
      pages: [...node.pages],
      children: node.children.map(freeze),
    };
  }
  return root.children.map(freeze);
}

export function collectKnowledgeTags(
  pages: readonly Pick<KnowledgePageDescriptor, "tags">[],
): string[] {
  return [...new Set(pages.flatMap((page) => page.tags))]
    .filter((tag) => tag.trim().length > 0)
    .sort((left, right) => left.localeCompare(right));
}

export function parseKnowledgeIntervalSeconds(value: string): number | null {
  if (!/^\d+$/u.test(value.trim())) {
    return null;
  }
  const parsed = Number(value);
  if (
    !Number.isSafeInteger(parsed) ||
    parsed < MIN_KNOWLEDGE_INTERVAL_SECONDS ||
    parsed > MAX_KNOWLEDGE_INTERVAL_SECONDS
  ) {
    return null;
  }
  return parsed;
}

export function isKnowledgeLogicalPath(value: string): boolean {
  return (
    value.length > 0 &&
    new TextEncoder().encode(value).length <= 1_024 &&
    value === value.trim() &&
    !value.startsWith("/") &&
    !/[\\:\u0000-\u001f\u007f]/u.test(value) &&
    !value.split("/").some((part) => part.length === 0 || part === "." || part === "..")
  );
}

export type KnowledgeWatchDirectoriesParseResult =
  | { ok: true; directories: string[] }
  | { ok: false; error: string };

/** Empty input is meaningful: no directory is auto-discovered by default. */
export function parseKnowledgeWatchDirectories(
  value: string,
): KnowledgeWatchDirectoriesParseResult {
  const directories: string[] = [];
  const seen = new Set<string>();
  const entries = value.split(/[,\r\n]/u);
  for (const [index, entry] of entries.entries()) {
    const directory = entry.trim();
    if (!directory) continue;
    if (!isKnowledgeLogicalPath(directory)) {
      return {
        ok: false,
        error: `第 ${index + 1} 个目录无效：${directory}。请输入安全的工作区相对目录。`,
      };
    }
    if (!seen.has(directory)) {
      seen.add(directory);
      directories.push(directory);
    }
  }
  if (directories.length > 64) {
    return { ok: false, error: "最多配置 64 个自动发现目录。" };
  }
  return { ok: true, directories };
}

export function hasActiveKnowledgeJobs(jobs: readonly KnowledgeJobDetail[]): boolean {
  return jobs.some((detail) =>
    detail.job.status === "queued" || detail.job.status === "running",
  );
}

export function canResumeKnowledgeJob(detail: KnowledgeJobDetail): boolean {
  return (
    (detail.job.status === "queued" ||
      detail.job.status === "interrupted" ||
      detail.job.status === "failed" ||
      detail.job.status === "cancelled") &&
    detail.items.some((item) => item.status !== "done")
  );
}

export function upsertKnowledgeJob(
  jobs: readonly KnowledgeJobDetail[],
  next: KnowledgeJobDetail,
): KnowledgeJobDetail[] {
  const exists = jobs.some((detail) => detail.job.job_id === next.job.job_id);
  const updated = exists
    ? jobs.map((detail) => detail.job.job_id === next.job.job_id ? next : detail)
    : [next, ...jobs];
  return [...updated].sort((left, right) =>
    right.job.created_at.localeCompare(left.job.created_at) ||
    right.job.job_id.localeCompare(left.job.job_id),
  );
}

export function knowledgeErrorLabel(code: string): string {
  switch (code) {
    case "corrupt_pdf":
      return "PDF 已损坏";
    case "no_extractable_text":
      return "没有可提取文本";
    case "encrypted_pdf":
      return "PDF 已加密";
    case "invalid_utf8":
      return "文本编码无效";
    case "malformed_structured_text":
      return "结构化文本格式错误";
    case "unsupported_extension":
      return "不支持的格式";
    case "too_large":
    case "knowledge_source_too_large":
      return "文件过大";
    default:
      return "处理失败";
  }
}

export function describeKnowledgeError(error: unknown): string {
  if (typeof error === "object" && error !== null) {
    const code = "code" in error && typeof error.code === "string" ? error.code : "";
    const message = error instanceof Error
      ? error.message
      : "message" in error && typeof error.message === "string"
        ? error.message
        : String(error);
    return code ? `${code}: ${message}` : message;
  }
  return String(error);
}
