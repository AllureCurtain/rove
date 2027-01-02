"use client";
import type { ApprovalRuleChoice } from "../lib/rove-types";


import {
  ArrowDownIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  Cross2Icon,
  ExclamationTriangleIcon,
  FileIcon,
  ReloadIcon,
  StopIcon,
  UpdateIcon,
} from "@radix-ui/react-icons";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
} from "react";

import { ApprovalCard } from "../chat/Transcript";
import { PlanApprovalBar, type PlanApprovalDecisionTarget } from "../chat/PlanApprovalBar";
import { ThinkingRegion } from "../chat/thinking-region";
import { ToolCard } from "../chat/tool-card";
import {
  fetchJobState,
  submitApproval,
  submitInput,
  submitPlanApproval,
} from "../lib/rove-client";
import type { JobStateResponse, PlanApprovalAction } from "../lib/rove-types";
import {
  createWorkbenchState,
  selectTranscriptTimeline,
  type ChatMessage,
  type ToolCallView,
  type TranscriptRunGroup,
  type TranscriptTimelineItem,
} from "../lib/rove-state";
import { RichText } from "../product-v2/RichText";
import { DiffPanel } from "../inspector/DiffPanel";
import {
  appendSubtaskMessage,
  collaborationErrorMessage,
  getSubtask,
  retrySubtask,
  stopSubtask,
  type AgentRole,
  type Subtask,
  type SubtaskAttempt,
  type SubtaskDetail,
} from "../product/collaboration-client";
import {
  attemptLabel,
  canAppendSubtask,
  canStopSubtask,
  formatUsage,
  isSubtaskActive,
  needsCorrection,
  nextIdempotencyKey,
  roleSkillRefs,
  roleVersionLabel,
  selectAttempt,
  subtaskStatusLabel,
  subtaskStatusTone,
  taskActivity,
  taskModelLabel,
} from "./model";
import {
  nextFollowState,
  readingPositionKey,
  subtaskReadingPositions,
} from "./reading-position";
import { useChildTranscript } from "./use-child-transcript";
import { AppendComposer } from "./AppendComposer";

const INITIAL_VISIBLE_ROWS = 80;
const VISIBLE_ROW_STEP = 80;
const EMPTY_WORKBENCH_STATE = createWorkbenchState();

export function SubtaskTab({
  taskId,
  parentSessionId,
  refreshToken = 0,
  onOpenFile,
  onMutated,
}: {
  taskId: string;
  parentSessionId: string;
  refreshToken?: number;
  onOpenFile: (path: string) => void;
  onMutated?: () => void;
}) {
  const [detail, setDetail] = useState<SubtaskDetail | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [selectedAttemptNo, setSelectedAttemptNo] = useState<number | null>(null);
  const [detailNonce, setDetailNonce] = useState(0);
  const [transcriptNonce, setTranscriptNonce] = useState(0);
  const [actionBusy, setActionBusy] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [showRetry, setShowRetry] = useState(false);
  const [changesOpen, setChangesOpen] = useState(false);
  const detailRef = useRef<SubtaskDetail | null>(null);
  detailRef.current = detail;

  useEffect(() => {
    setSelectedAttemptNo(null);
    setDetail(null);
    setLoading(true);
    setError(null);
    setShowRetry(false);
  }, [taskId]);

  useEffect(() => {
    let disposed = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let inFlight = false;

    async function load() {
      if (inFlight || disposed) return;
      inFlight = true;
      try {
        const next = await getSubtask(taskId);
        if (disposed) return;
        setDetail(next);
        setError(null);
      } catch (caught) {
        if (!disposed) setError(collaborationErrorMessage(caught));
      } finally {
        inFlight = false;
        if (!disposed) {
          setLoading(false);
          const current = detailRef.current;
          const active = current?.task.status
            ? isSubtaskActive(current.task.status)
            : true;
          timer = setTimeout(() => void load(), active ? 1_000 : 4_000);
        }
      }
    }

    void load();
    return () => {
      disposed = true;
      if (timer) clearTimeout(timer);
    };
  }, [taskId, refreshToken, detailNonce]);

  const attempt = selectAttempt(detail, selectedAttemptNo);
  const activeAttempt = detail?.attempts.find((candidate) =>
    candidate.job_id && isSubtaskActive(candidate.status),
  );
  const task = detail?.task ?? null;
  const attemptActive = attempt ? isSubtaskActive(attempt.status) : false;
  const { transcript, restore } = useChildTranscript({
    childSessionId: attempt?.child_session_id ?? null,
    active: attemptActive,
    pollMs: 1_500,
    refreshToken: refreshToken + transcriptNonce,
  });
  const transcriptReady =
    Boolean(transcript) &&
    restore.status !== "idle" &&
    restore.status !== "loading" &&
    "sessionId" in restore &&
    restore.sessionId === attempt?.child_session_id;

  const refreshAfterMutation = useCallback(() => {
    setDetailNonce((value) => value + 1);
    setTranscriptNonce((value) => value + 1);
    onMutated?.();
  }, [onMutated]);

  async function stop() {
    if (!task || actionBusy) return;
    setActionBusy("stop");
    setActionError(null);
    try {
      const updated = await stopSubtask(task.id);
      setDetail((current) =>
        current ? { ...current, task: updated } : current,
      );
      setNotice("已请求停止，等待运行结束。");
      refreshAfterMutation();
    } catch (caught) {
      setActionError(collaborationErrorMessage(caught));
    } finally {
      setActionBusy(null);
    }
  }

  async function retry(instructions: string, key: string) {
    if (!task) return;
    setActionBusy("retry");
    setActionError(null);
    try {
      const result = await retrySubtask(task.id, key, instructions);
      if (result.detail) setDetail(result.detail);
      setSelectedAttemptNo(null);
      setShowRetry(false);
      setNotice(
        result.replayed
          ? "相同重试请求已安全重放，没有创建重复尝试。"
          : "新尝试已创建；已切换到新的 child session。",
      );
      refreshAfterMutation();
    } catch (caught) {
      setActionError(collaborationErrorMessage(caught));
      throw caught;
    } finally {
      setActionBusy(null);
    }
  }

  if (loading && !detail) {
    return (
      <div className="collaboration-subtask" role="status">
        <p className="collaboration-muted">正在加载子任务与尝试记录…</p>
      </div>
    );
  }
  if (!task || !attempt || !detail) {
    return (
      <div className="collaboration-subtask">
        <p className="collaboration-inline-error" role="alert">
          {error ?? "子任务不存在或暂时无法读取。"}
        </p>
        <button type="button" className="secondary" onClick={() => setDetailNonce((v) => v + 1)}>
          <ReloadIcon aria-hidden="true" /> 重试
        </button>
      </div>
    );
  }

  const files = [...new Set([...task.files, ...attempt.files])];
  const currentAttempt = attempt.attempt_no === task.current_attempt_no;

  return (
    <div className="collaboration-subtask" data-status={task.status}>
      <header className="collaboration-subtask__header">
        <div className="collaboration-subtask__title-row">
          <h2>{task.title}</h2>
          <span className="collaboration-badge" data-tone={subtaskStatusTone(task.status)}>
            {subtaskStatusLabel(task.status)}
          </span>
        </div>
        <p className="collaboration-subtask__meta">
          <code>{roleVersionLabel(task)}</code>
          <span>{taskModelLabel(task)}</span>
          <span>当前 #{task.current_attempt_no}</span>
          <span>{formatUsage(task.usage)}</span>
        </p>
        <p className="collaboration-muted" role="status">
          {taskActivity(task, transcript?.tools ?? [], transcript?.messages ?? [])}
        </p>
        <div className="collaboration-task__actions">
          {canStopSubtask(task) ? (
            <button
              type="button"
              className="danger secondary"
              onClick={() => void stop()}
              disabled={actionBusy === "stop"}
            >
              <StopIcon aria-hidden="true" />
              {actionBusy === "stop" || task.desired_stop ? "停止中" : "停止子任务"}
            </button>
          ) : null}
          {needsCorrection(task.status) ? (
            <button
              type="button"
              className="secondary"
              onClick={() => setShowRetry((value) => !value)}
              aria-expanded={showRetry}
            >
              <UpdateIcon aria-hidden="true" />
              修正并重试
            </button>
          ) : null}
          <button
            type="button"
            className="ghost"
            onClick={refreshAfterMutation}
            aria-label="刷新子任务详情"
            title="刷新"
          >
            <ReloadIcon />
          </button>
        </div>
        {task.desired_stop && isSubtaskActive(task.status) ? (
          <p className="collaboration-inline-note" role="status">
            停止请求已记录，正在等待运行结束；不会重复发送停止请求。
          </p>
        ) : null}
        {actionError ? <p role="alert" className="collaboration-inline-error">{actionError}</p> : null}
        <p className="collaboration-sr-only" role="status" aria-live="polite">{notice ?? ""}</p>
      </header>

      <RoleSkillSnapshot role={task.role} />

      <section className="collaboration-subtask__section" aria-label="任务要求">
        <h3>任务要求</h3>
        <p className="collaboration-prewrap">{task.prompt}</p>
      </section>

      {task.error_message || task.result_text ? (
        <section
          className="collaboration-subtask__section collaboration-result"
          data-error={task.error_message ? "true" : undefined}
          aria-label="当前结果或错误"
        >
          <h3>{task.error_message ? "错误" : "当前结果"}</h3>
          {task.error_code ? <code>{task.error_code}</code> : null}
          <p className="collaboration-prewrap">
            {task.error_message || task.result_text}
          </p>
        </section>
      ) : null}

      <JobInteractions
        key={activeAttempt?.id ?? attempt.id}
        jobId={activeAttempt?.job_id ?? null}
        active={Boolean(activeAttempt)}
        onMutated={refreshAfterMutation}
        onError={setActionError}
      />

      <AttemptHistory
        detail={detail}
        selectedAttemptNo={attempt.attempt_no}
        followingCurrent={selectedAttemptNo === null}
        onSelect={setSelectedAttemptNo}
      />

      {!currentAttempt ? (
        <p className="collaboration-inline-note">
          正在查看历史尝试 #{attempt.attempt_no}（{attempt.child_session_id}）。
          <button type="button" className="ghost" onClick={() => setSelectedAttemptNo(null)}>
            回到当前尝试 #{task.current_attempt_no}
          </button>
        </p>
      ) : null}

      <section className="collaboration-subtask__section" aria-label="尝试结果">
        <h3>尝试 #{attempt.attempt_no} 的结果</h3>
        {attempt.error_message ? (
          <p className="collaboration-prewrap" role="alert">
            {attempt.error_code ? `[${attempt.error_code}] ` : ""}
            {attempt.error_message}
          </p>
        ) : null}
        {attempt.result_text ? (
          <div className="collaboration-attempt-result">
            <RichText content={attempt.result_text} />
          </div>
        ) : null}
        {!attempt.result_text && !attempt.error_message ? (
          <p className="collaboration-muted">该尝试尚未留下最终结果。</p>
        ) : null}
        <small>{formatUsage(attempt.usage)}</small>
      </section>

      <TranscriptLog
        sessionId={detail.parent_session_id || parentSessionId}
        attempt={attempt}
        groups={selectTranscriptTimeline(transcript ?? EMPTY_WORKBENCH_STATE)}
        ready={transcriptReady}
        restoreError={
          restore.status === "error" ? restore.error : null
        }
        restorePartial={restore.status === "partial"}
      />

      <section className="collaboration-subtask__section" aria-label="相关文件">
        <h3>文件</h3>
        {files.length === 0 ? (
          <p className="collaboration-muted">暂无记录到的文件。</p>
        ) : (
          <ul className="collaboration-file-list collaboration-file-list--wrap">
            {files.map((path) => (
              <li key={path}>
                <button type="button" onClick={() => onOpenFile(path)} title={`打开 ${path}`}>
                  <FileIcon aria-hidden="true" />
                  {path}
                </button>
              </li>
            ))}
          </ul>
        )}
      </section>

      <section className="collaboration-subtask__section collaboration-changes">
        <button
          type="button"
          className="collaboration-section-toggle"
          aria-expanded={changesOpen}
          onClick={() => setChangesOpen((value) => !value)}
        >
          {changesOpen ? <ChevronDownIcon /> : <ChevronRightIcon />}
          <h3>变更</h3>
        </button>
        {changesOpen ? (
          <DiffPanel
            sessionId={attempt.child_session_id}
            refreshToken={refreshToken + transcriptNonce}
          />
        ) : null}
      </section>

      {showRetry ? (
        <RetryComposer
          task={task}
          busy={actionBusy === "retry"}
          onSubmit={retry}
          onCancel={() => setShowRetry(false)}
        />
      ) : canAppendSubtask(task.status) ? (
        <AppendComposer
          task={task}
          attempts={detail.attempts}
          disabled={Boolean(actionBusy)}
          onSubmit={async (content, key) => {
            setActionError(null);
            try {
              const result = await appendSubtaskMessage(task.id, content, key);
              if (result.detail) setDetail(result.detail);
              else if (result.task) {
                setDetail((current) =>
                  current ? { ...current, task: result.task! } : current,
                );
              }
              setNotice(
                result.replayed
                  ? "相同消息已安全重放。"
                  : "追加要求已接收；状态会随实际执行更新。",
              );
              refreshAfterMutation();
              return result.attempt;
            } catch (caught) {
              const message = collaborationErrorMessage(caught);
              setActionError(message);
              throw new Error(message);
            }
          }}
        />
      ) : (
        <p className="collaboration-muted collaboration-subtask__footer">
          当前状态不能追加消息；请等待停止完成或使用重试。
        </p>
      )}
    </div>
  );
}

/** Display the task's frozen role binding, never a later role-manager edit. */
export function RoleSkillSnapshot({ role }: { role: AgentRole }) {
  const refs = roleSkillRefs(role);
  return (
    <section
      className="collaboration-subtask__section collaboration-role-skill-snapshot"
      aria-label="不可变角色 Skill 绑定"
    >
      <h3>角色 Skill 快照</h3>
      <p className="collaboration-muted">
        {role.name}@v{role.revision} 在任务创建时冻结；角色管理中的后续修改不会改变这里的绑定。
      </p>
      {refs.length === 0 ? (
        <p className="collaboration-muted">此角色快照未绑定 Skill。</p>
      ) : (
        <ul className="collaboration-file-list collaboration-file-list--wrap">
          {refs.map((ref) => (
            <li key={ref}><code>{ref}</code></li>
          ))}
        </ul>
      )}
    </section>
  );
}

function TranscriptLog({
  sessionId,
  attempt,
  groups,
  ready,
  restoreError,
  restorePartial,
}: {
  sessionId: string;
  attempt: SubtaskAttempt;
  groups: TranscriptRunGroup[];
  ready: boolean;
  restoreError: string | null;
  restorePartial: boolean;
}) {
  const rows = useMemo(() => flattenRows(groups), [groups]);
  const [visibleCount, setVisibleCount] = useState(INITIAL_VISIBLE_ROWS);
  const [showJump, setShowJump] = useState(false);
  const scrollRef = useRef<HTMLDivElement>(null);
  const followRef = useRef(true);
  const previousTopRef = useRef(0);
  const restoredForRef = useRef<string | null>(null);
  const prependAnchorRef = useRef<{ height: number; top: number } | null>(null);
  const positionKey = readingPositionKey(
    sessionId,
    attempt.task_id,
    attempt.attempt_no,
  );

  useEffect(() => {
    setVisibleCount(INITIAL_VISIBLE_ROWS);
  }, [positionKey]);

  const savePosition = useCallback(() => {
    const element = scrollRef.current;
    if (!element) return;
    previousTopRef.current = element.scrollTop;
    subtaskReadingPositions.save(positionKey, {
      scrollTop: element.scrollTop,
      follow: followRef.current,
    });
  }, [positionKey]);

  useEffect(() => savePosition, [savePosition]);

  useLayoutEffect(() => {
    const element = scrollRef.current;
    if (!element || !ready) return;

    if (prependAnchorRef.current) {
      const anchor = prependAnchorRef.current;
      prependAnchorRef.current = null;
      element.scrollTop = Math.max(
        0,
        anchor.top + (element.scrollHeight - anchor.height),
      );
      previousTopRef.current = element.scrollTop;
      savePosition();
      return;
    }

    if (restoredForRef.current !== positionKey) {
      const saved = subtaskReadingPositions.load(positionKey);
      if (saved && !saved.follow) {
        element.scrollTop = Math.min(
          saved.scrollTop,
          Math.max(0, element.scrollHeight - element.clientHeight),
        );
        followRef.current = false;
        setShowJump(true);
      } else {
        element.scrollTop = element.scrollHeight;
        followRef.current = true;
        setShowJump(false);
      }
      previousTopRef.current = element.scrollTop;
      restoredForRef.current = positionKey;
      savePosition();
      return;
    }

    if (followRef.current) {
      element.scrollTop = element.scrollHeight;
      previousTopRef.current = element.scrollTop;
    }
  }, [positionKey, ready, rows, visibleCount, savePosition]);

  function onScroll() {
    const element = scrollRef.current;
    if (!element) return;
    const nextFollow = nextFollowState({
      previousTop: previousTopRef.current,
      scrollTop: element.scrollTop,
      scrollHeight: element.scrollHeight,
      clientHeight: element.clientHeight,
      follow: followRef.current,
    });
    followRef.current = nextFollow;
    previousTopRef.current = element.scrollTop;
    setShowJump(!nextFollow);
    subtaskReadingPositions.save(positionKey, {
      scrollTop: element.scrollTop,
      follow: nextFollow,
    });
  }

  function jumpToLatest() {
    const element = scrollRef.current;
    if (!element) return;
    followRef.current = true;
    element.scrollTop = element.scrollHeight;
    previousTopRef.current = element.scrollTop;
    setShowJump(false);
    savePosition();
  }

  const hiddenRows = Math.max(0, rows.length - visibleCount);
  const visibleRows = rows.slice(-visibleCount);

  return (
    <section className="collaboration-subtask__section collaboration-transcript-section" aria-label="子任务对话">
      <div className="collaboration-section-heading-row">
        <h3>对话与工具调用</h3>
        <span className="collaboration-muted">{rows.length} 条记录</span>
      </div>
      {restoreError ? (
        <p className="collaboration-inline-error" role="alert">
          对话恢复失败：{restoreError}。任务状态仍会继续刷新。
        </p>
      ) : null}
      {restorePartial ? (
        <p className="collaboration-inline-note" role="status">
          服务端仅恢复了可用的近期记录，部分更早或损坏的事件未显示；任务状态和 attempt 历史不受影响。
        </p>
      ) : null}
      {hiddenRows > 0 ? (
        <div className="collaboration-load-earlier">
          <button
            type="button"
            className="secondary"
            onClick={() => {
              const element = scrollRef.current;
              if (element) {
                prependAnchorRef.current = {
                  height: element.scrollHeight,
                  top: element.scrollTop,
                };
              }
              setVisibleCount((count) => count + VISIBLE_ROW_STEP);
            }}
          >
            加载更早（还有 {hiddenRows} 条）
          </button>
          <small>当前仅渲染最近 {visibleRows.length} 条，避免长对话一次渲染过多。</small>
        </div>
      ) : rows.length > INITIAL_VISIBLE_ROWS ? (
        <p className="collaboration-muted">已显示全部 {rows.length} 条已加载记录。</p>
      ) : null}
      <div className="collaboration-transcript-wrap">
        <div
          ref={scrollRef}
          className="collaboration-transcript"
          role="log"
          aria-live="polite"
          aria-label="子任务实时对话"
          onScroll={onScroll}
        >
          {!ready && rows.length === 0 ? (
            <p className="collaboration-muted" role="status">正在读取 child session 对话…</p>
          ) : null}
          {ready && rows.length === 0 ? (
            <p className="collaboration-muted">该尝试还没有可见对话事件。</p>
          ) : null}
          {visibleRows.map((row) => (
            <TranscriptRow key={row.key} item={row.item} runOrdinal={row.runOrdinal} />
          ))}
        </div>
        {showJump ? (
          <button
            type="button"
            className="secondary collaboration-jump-latest"
            onClick={jumpToLatest}
          >
            <ArrowDownIcon aria-hidden="true" />
            回到最新
          </button>
        ) : null}
      </div>
    </section>
  );
}

function flattenRows(groups: TranscriptRunGroup[]): Array<{
  key: string;
  runOrdinal: number | null;
  item: TranscriptTimelineItem;
}> {
  return groups.flatMap((group) =>
    group.items.map((item) => ({
      key: `${group.id}:${item.entry.id}`,
      runOrdinal: group.runOrdinal,
      item,
    })),
  );
}

function TranscriptRow({
  item,
  runOrdinal,
}: {
  item: TranscriptTimelineItem;
  runOrdinal: number | null;
}) {
  if (item.kind === "tool") {
    return <ToolCard tool={item.tool} />;
  }
  if (item.kind === "input") {
    return (
      <article className="collaboration-transcript-input" data-status={item.input.status}>
        <strong>向用户提问</strong>
        <p className="collaboration-prewrap">{item.input.prompt}</p>
        <small>{item.input.status === "waiting" ? "等待回答" : item.input.status === "submitted" ? "已提交" : "已关闭"}</small>
      </article>
    );
  }
  return <MessageRow message={item.message} runOrdinal={runOrdinal} />;
}

function MessageRow({
  message,
  runOrdinal,
}: {
  message: ChatMessage;
  runOrdinal: number | null;
}) {
  const user = message.role === "user";
  const streaming = message.status === "streaming";
  return (
    <div className="transcript-item" data-kind="message" data-role={message.role}>
      <div className="transcript-item__col" data-role={message.role}>
        <article className="chat-bubble" data-role={message.role} data-status={message.status}>
          {runOrdinal !== null ? (
            <small className="collaboration-run-marker">运行 #{runOrdinal}</small>
          ) : null}
          {message.thinking ? (
            <ThinkingRegion thinking={message.thinking} streaming={streaming && !message.content} />
          ) : null}
          {message.content ? (
            user ? (
              <p className="collaboration-prewrap">{message.content}</p>
            ) : (
              <RichText content={message.content} />
            )
          ) : null}
        </article>
      </div>
    </div>
  );
}

function AttemptHistory({
  detail,
  selectedAttemptNo,
  followingCurrent,
  onSelect,
}: {
  detail: SubtaskDetail;
  selectedAttemptNo: number;
  followingCurrent: boolean;
  onSelect: (attemptNo: number | null) => void;
}) {
  return (
    <section className="collaboration-subtask__section" aria-label="尝试历史">
      <div className="collaboration-section-heading-row">
        <h3>尝试历史</h3>
        {!followingCurrent ? (
          <button type="button" className="ghost" onClick={() => onSelect(null)}>
            跟随当前
          </button>
        ) : null}
      </div>
      <ol className="collaboration-attempt-list">
        {[...detail.attempts].reverse().map((attempt) => (
          <li key={attempt.id}>
            <button
              type="button"
              data-active={attempt.attempt_no === selectedAttemptNo ? "true" : undefined}
              aria-pressed={attempt.attempt_no === selectedAttemptNo}
              onClick={() => onSelect(attempt.attempt_no)}
            >
              <span>{attemptLabel(attempt)}</span>
              <span className="collaboration-badge" data-tone={subtaskStatusTone(attempt.status)}>
                {subtaskStatusLabel(attempt.status)}
              </span>
              <small>{attempt.finished_at ?? attempt.started_at ?? attempt.created_at}</small>
            </button>
          </li>
        ))}
      </ol>
    </section>
  );
}

function JobInteractions({
  jobId,
  active,
  onMutated,
  onError,
}: {
  jobId: string | null;
  active: boolean;
  onMutated: () => void;
  onError: (message: string | null) => void;
}) {
  const [job, setJob] = useState<JobStateResponse | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  useEffect(() => {
    setJob(null);
    if (!jobId) return;
    let disposed = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let inFlight = false;
    async function load() {
      if (inFlight || disposed || !jobId) return;
      inFlight = true;
      try {
        const next = await fetchJobState(jobId);
        if (!disposed) setJob(next);
      } catch {
        // Transient job-state errors leave the durable task status visible.
      } finally {
        inFlight = false;
        if (!disposed && active) timer = setTimeout(() => void load(), 1_000);
      }
    }
    void load();
    return () => {
      disposed = true;
      if (timer) clearTimeout(timer);
    };
  }, [jobId, active]);

  const planApprovals = job?.pending_plan_approvals ?? [];
  if (
    !job ||
    (job.pending_approvals.length === 0 &&
      job.pending_inputs.length === 0 &&
      planApprovals.length === 0)
  ) {
    return null;
  }

  async function decide(tool: ToolCallView, decision: "approve" | "reject", rule?: ApprovalRuleChoice, feedback?: string) {
    if (!jobId || !tool.pendingApproval || busy) return;
    setBusy(tool.id);
    onError(null);
    try {
      const next = await submitApproval(jobId, tool.id, decision, rule, feedback);
      setJob(next);
      onMutated();
    } catch (caught) {
      onError(collaborationErrorMessage(caught));
    } finally {
      setBusy(null);
    }
  }

  async function decidePlan(
    approvalId: string,
    mode: PlanApprovalDecisionTarget,
    review?: { feedback?: string; stepComments?: Array<{ step_id: string; comment: string }> },
    _persist?: boolean,
    action?: PlanApprovalAction,
  ) {
    if (!jobId || busy) return;
    setBusy(`plan:${approvalId}`);
    onError(null);
    try {
      const next = await submitPlanApproval(
        jobId,
        approvalId,
        mode,
        review
          ? {
              ...(review.feedback ? { feedback: review.feedback } : {}),
              ...(review.stepComments ? { stepComments: review.stepComments } : {}),
            }
          : undefined,
        action,
      );
      setJob(next);
      onMutated();
    } catch (caught) {
      onError(collaborationErrorMessage(caught));
    } finally {
      setBusy(null);
    }
  }

  return (
    <section className="collaboration-interactions" aria-label="待处理交互">
      {planApprovals.map((pending) => (
        <PlanApprovalBar
          key={pending.approval_id}
          gate={{
            approvalId: pending.approval_id,
            plan: pending.plan,
            offeredModes: pending.offered_modes,
            ...(pending.actions?.length ? { actions: pending.actions } : {}),
          }}
          busy={busy === `plan:${pending.approval_id}`}
          onDecision={(approvalId, mode, review, persist, action) =>
            void decidePlan(approvalId, mode, review, persist, action)
          }
        />
      ))}
      {job.pending_approvals.map((pending) => {
        const tool: ToolCallView = {
          id: pending.call_id,
          name: pending.name,
          status: "waiting",
          details: pending.reason,
          reason: pending.reason,
          args: pending.args,
          pendingApproval: pending,
        };
        return (
          <ApprovalCard
            key={pending.call_id}
            tool={tool}
            busy={busy === pending.call_id}
            onApproval={(selected, decision, rule, feedback) => void decide(selected, decision, rule, feedback)}
          />
        );
      })}
      {job.pending_inputs.map((pending) => (
        <PendingInputCard
          key={pending.input_id}
          input={pending}
          busy={busy === pending.input_id}
          onSubmit={async (answer) => {
            if (!jobId || busy) return;
            setBusy(pending.input_id);
            onError(null);
            try {
              const next = await submitInput(jobId, pending.input_id, answer);
              setJob(next);
              onMutated();
            } catch (caught) {
              onError(collaborationErrorMessage(caught));
            } finally {
              setBusy(null);
            }
          }}
        />
      ))}
    </section>
  );
}

function PendingInputCard({
  input,
  busy,
  onSubmit,
}: {
  input: JobStateResponse["pending_inputs"][number];
  busy: boolean;
  onSubmit: (answer: string) => Promise<void>;
}) {
  const [answer, setAnswer] = useState("");
  const inputId = `subtask-input-${input.input_id}`;
  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!answer.trim() || busy) return;
    await onSubmit(answer.trim());
    setAnswer("");
  }
  return (
    <form className="approval-card collaboration-input-card" onSubmit={(event) => void submit(event)}>
      <label htmlFor={inputId}>
        <ExclamationTriangleIcon aria-hidden="true" />
        子任务等待你的回答
      </label>
      <p className="collaboration-prewrap">{input.prompt}</p>
      {input.options && input.options.length > 0 ? (
        <div className="collaboration-input-options">
          {input.options.map((option) => (
            <button
              type="button"
              key={option.id}
              className="secondary"
              onClick={() => setAnswer(option.label)}
              aria-pressed={answer === option.label}
            >
              {option.label}
              {option.description ? <small>{option.description}</small> : null}
            </button>
          ))}
        </div>
      ) : null}
      <textarea
        id={inputId}
        rows={3}
        value={answer}
        onChange={(event) => setAnswer(event.target.value)}
        disabled={busy}
        required
      />
      <div className="field-actions">
        <button type="submit" disabled={busy || !answer.trim()}>
          <CheckIcon aria-hidden="true" />
          {busy ? "提交中…" : "提交回答"}
        </button>
      </div>
    </form>
  );
}

function RetryComposer({
  task,
  busy,
  onSubmit,
  onCancel,
}: {
  task: Subtask;
  busy: boolean;
  onSubmit: (instructions: string, key: string) => Promise<void>;
  onCancel: () => void;
}) {
  const [instructions, setInstructions] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [status, setStatus] = useState<string | null>(null);
  const keyRef = useRef<string | null>(null);
  const inputId = `subtask-retry-${task.id}`;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (submitting) return;
    keyRef.current = nextIdempotencyKey(keyRef.current);
    setSubmitting(true);
    setStatus("正在创建新尝试…");
    try {
      await onSubmit(instructions, keyRef.current);
      keyRef.current = null;
      setInstructions("");
      setStatus("已创建新尝试。");
    } catch (caught) {
      setStatus(
        `重试失败：${caught instanceof Error ? caught.message : "请重试"}。再次提交会复用同一幂等键。`,
      );
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <form className="collaboration-composer collaboration-retry-form" onSubmit={(event) => void submit(event)}>
      <label htmlFor={inputId}>修正要求（可选）</label>
      <textarea
        id={inputId}
        rows={3}
        value={instructions}
        onChange={(event) => setInstructions(event.target.value)}
        disabled={submitting || busy}
        placeholder="先核对已有修改，再说明需要修正的内容；旧尝试不会被覆盖"
      />
      <div className="collaboration-composer__actions">
        <span role="status" aria-live="polite">{status ?? "将创建新的 child session，并保留全部旧尝试。"}</span>
        <div>
          <button type="submit" disabled={submitting || busy}>
            <UpdateIcon aria-hidden="true" />
            {submitting ? "提交中…" : "确认重试"}
          </button>
          <button type="button" className="ghost" onClick={onCancel} disabled={submitting}>
            <Cross2Icon aria-hidden="true" />
            取消
          </button>
        </div>
      </div>
    </form>
  );
}
