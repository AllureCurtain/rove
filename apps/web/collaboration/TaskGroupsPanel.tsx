"use client";

import {
  ChevronDownIcon,
  ChevronRightIcon,
  ExclamationTriangleIcon,
  FileIcon,
  ReloadIcon,
  StopIcon,
  UpdateIcon,
} from "@radix-ui/react-icons";
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type FormEvent,
} from "react";

import {
  collaborationErrorMessage,
  getSubtask,
  listSessionTaskGroups,
  retrySubtask,
  stopSubtask,
  stopTaskGroup,
  type Subtask,
  type TaskGroup,
} from "../product/collaboration-client";
import {
  canStopSubtask,
  firstLine,
  groupPollInterval,
  isSubtaskActive,
  latestToolActivity,
  needsCorrection,
  nextIdempotencyKey,
  projectTaskGroup,
  roleVersionLabel,
  subtaskStatusLabel,
  subtaskStatusTone,
  taskActivity,
  taskModelLabel,
  taskResultSummary,
} from "./model";
import { useChildTranscript } from "./use-child-transcript";

export function TaskGroupsPanel({
  sessionId,
  refreshToken = 0,
  onOpenTask,
  onOpenFile,
  onMutated,
}: {
  sessionId: string;
  refreshToken?: number;
  onOpenTask: (taskId: string, taskLabel: string, trigger?: HTMLElement | null) => void;
  onOpenFile: (path: string) => void;
  onMutated?: () => void;
}) {
  const [groups, setGroups] = useState<TaskGroup[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  const [retryTaskId, setRetryTaskId] = useState<string | null>(null);
  const [manualRefresh, setManualRefresh] = useState(0);
  const groupsRef = useRef<TaskGroup[]>([]);
  groupsRef.current = groups;

  const replaceGroup = useCallback((next: TaskGroup) => {
    setGroups((current) =>
      current.map((group) => (group.id === next.id ? next : group)),
    );
  }, []);

  const replaceTask = useCallback((task: Subtask) => {
    setGroups((current) =>
      current.map((group) =>
        group.id === task.group_id
          ? {
              ...group,
              tasks: group.tasks.map((item) =>
                item.id === task.id ? task : item,
              ),
            }
          : group,
      ),
    );
  }, []);

  useEffect(() => {
    let disposed = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let inFlight = false;
    setLoading(true);
    setError(null);

    async function load(initial = false) {
      if (inFlight || disposed) return;
      inFlight = true;
      try {
        const response = await listSessionTaskGroups(sessionId);
        if (disposed) return;
        setGroups(response.groups);
        setError(null);
      } catch (caught) {
        if (!disposed) {
          setError(collaborationErrorMessage(caught));
        }
      } finally {
        inFlight = false;
        if (!disposed) {
          setLoading(false);
          timer = setTimeout(
            () => void load(),
            initial ? 1_000 : groupPollInterval(groupsRef.current),
          );
        }
      }
    }

    void load(true);
    return () => {
      disposed = true;
      if (timer) clearTimeout(timer);
    };
  }, [sessionId, refreshToken, manualRefresh]);

  async function stopGroup(group: TaskGroup) {
    const key = `group:${group.id}`;
    setBusyKey(key);
    setActionError(null);
    setNotice(`正在停止「${group.title}」的活动子任务…`);
    try {
      replaceGroup(await stopTaskGroup(group.id));
      setNotice(`已请求停止「${group.title}」；运行结束后状态会更新。`);
      onMutated?.();
    } catch (caught) {
      setActionError(collaborationErrorMessage(caught));
      setNotice(null);
    } finally {
      setBusyKey(null);
    }
  }

  async function stopTask(task: Subtask) {
    const key = `task:${task.id}`;
    setBusyKey(key);
    setActionError(null);
    try {
      replaceTask(await stopSubtask(task.id));
      setNotice(`已请求停止「${task.title}」。`);
      onMutated?.();
    } catch (caught) {
      setActionError(collaborationErrorMessage(caught));
    } finally {
      setBusyKey(null);
    }
  }

  async function retryTask(task: Subtask, instructions: string, idempotencyKey: string) {
    const key = `retry:${task.id}`;
    setBusyKey(key);
    setActionError(null);
    try {
      const result = await retrySubtask(task.id, idempotencyKey, instructions);
      if (result.detail) {
        const detail = result.detail;
        replaceTask(detail.task);
        setGroups((current) =>
          current.map((group) =>
            group.id === detail.group_id
              ? {
                  ...group,
                  tasks: group.tasks.map((item) =>
                    item.id === detail.task.id ? detail.task : item,
                  ),
                }
              : group,
          ),
        );
      } else {
        const detail = await getSubtask(task.id);
        replaceTask(detail.task);
      }
      setRetryTaskId(null);
      setNotice(
        result.replayed
          ? "重试请求已接收；相同幂等键不会创建第二次尝试。"
          : "已创建新的重试尝试，旧尝试和结果均已保留。",
      );
      onMutated?.();
    } catch (caught) {
      setActionError(collaborationErrorMessage(caught));
      throw caught;
    } finally {
      setBusyKey(null);
    }
  }

  if (!loading && groups.length === 0 && !error) {
    return null;
  }

  const activeGroups = groups.filter((group) =>
    group.tasks.some((task) => isSubtaskActive(task.status)),
  ).length;

  return (
    <section
      className="collaboration-groups"
      aria-label="多 Agent 协作任务"
      aria-busy={loading}
    >
      <div className="collaboration-groups__header">
        <div>
          <h2>协作任务</h2>
          {activeGroups > 0 ? (
            <span className="collaboration-live-dot" role="status">
              {activeGroups} 个活动组 · 约每秒刷新
            </span>
          ) : (
            <span className="collaboration-muted">按真实执行状态更新</span>
          )}
        </div>
        <button
          type="button"
          className="ghost icon-button"
          aria-label="刷新协作任务"
          title="刷新协作任务"
          onClick={() => {
            setManualRefresh((value) => value + 1);
            onMutated?.();
          }}
          disabled={loading}
        >
          <ReloadIcon className={loading ? "collaboration-spin" : undefined} />
        </button>
      </div>

      {error ? (
        <p className="collaboration-inline-error" role="alert">
          协作状态刷新失败：{error}
          <button
            type="button"
            className="ghost"
            onClick={() => setManualRefresh((value) => value + 1)}
          >
            立即重试
          </button>
        </p>
      ) : null}
      {actionError ? <p role="alert" className="collaboration-inline-error">{actionError}</p> : null}
      <p className="collaboration-sr-only" role="status" aria-live="polite">
        {notice ?? ""}
      </p>

      {groups.map((group) => {
        const projection = projectTaskGroup(group);
        const isCollapsed = collapsed[group.id] ?? false;
        const stoppingGroup = busyKey === `group:${group.id}`;
        return (
          <article className="collaboration-group" key={group.id} data-tone={projection.tone}>
            <div className="collaboration-group__head">
              <button
                type="button"
                className="collaboration-group__toggle"
                aria-expanded={!isCollapsed}
                onClick={() =>
                  setCollapsed((current) => ({
                    ...current,
                    [group.id]: !isCollapsed,
                  }))
                }
              >
                {isCollapsed ? (
                  <ChevronRightIcon aria-hidden="true" />
                ) : (
                  <ChevronDownIcon aria-hidden="true" />
                )}
                <span className="collaboration-group__title">
                  {group.title || "未命名任务组"}
                </span>
                <span className="collaboration-badge" data-tone={projection.tone}>
                  {projection.waitingApproval > 0
                    ? `等待审批 · ${projection.waitingApproval}`
                    : projection.statusLabel}
                </span>
                <small>{projection.summary}</small>
              </button>
              <button
                type="button"
                className="secondary collaboration-stop-button"
                onClick={() => void stopGroup(group)}
                disabled={!projection.canStop || stoppingGroup}
                title="停止组内所有活动子任务"
              >
                <StopIcon aria-hidden="true" />
                {stoppingGroup || projection.stopping > 0 ? "停止中" : "整组停止"}
              </button>
            </div>

            {!isCollapsed ? (
              <ul className="collaboration-task-list">
                {group.tasks.map((task) => (
                  <TaskRow
                    key={task.id}
                    task={task}
                    busy={busyKey === `task:${task.id}` || busyKey === `retry:${task.id}`}
                    retryOpen={retryTaskId === task.id}
                    onOpenTask={onOpenTask}
                    onOpenFile={onOpenFile}
                    onStop={() => void stopTask(task)}
                    onToggleRetry={() =>
                      setRetryTaskId((current) =>
                        current === task.id ? null : task.id,
                      )
                    }
                    onRetry={(instructions, key) =>
                      retryTask(task, instructions, key)
                    }
                  />
                ))}
              </ul>
            ) : null}
          </article>
        );
      })}
    </section>
  );
}

function TaskRow({
  task,
  busy,
  retryOpen,
  onOpenTask,
  onOpenFile,
  onStop,
  onToggleRetry,
  onRetry,
}: {
  task: Subtask;
  busy: boolean;
  retryOpen: boolean;
  onOpenTask: (taskId: string, taskLabel: string, trigger?: HTMLElement | null) => void;
  onOpenFile: (path: string) => void;
  onStop: () => void;
  onToggleRetry: () => void;
  onRetry: (instructions: string, key: string) => Promise<void>;
}) {
  const statusTone = subtaskStatusTone(task.status);
  const result = taskResultSummary(task);
  const active = isSubtaskActive(task.status);
  const canStop = canStopSubtask(task);
  const transcriptActive =
    task.status === "running" || task.status === "waiting_approval";
  const { transcript } = useChildTranscript({
    childSessionId: transcriptActive ? task.child_session_id : null,
    active: transcriptActive,
    pollMs: 2_000,
  });
  const planPending = Boolean(transcript?.pendingPlanApproval);
  const activity =
    task.status === "waiting_approval" && planPending
      ? "等待计划确认后继续"
      : taskActivity(task, transcript?.tools ?? [], transcript?.messages ?? []);
  return (
    <li className="collaboration-task" data-status={task.status}>
      <div className="collaboration-task__main">
        <button
          type="button"
          className="collaboration-task__open"
          onClick={(event) => onOpenTask(task.id, task.role_name, event.currentTarget)}
          aria-label={`打开子任务详情：${task.title}`}
        >
          <span className="collaboration-task__title">{task.title}</span>
          <span className="collaboration-task__meta">
            <code>{roleVersionLabel(task)}</code>
            <span>{taskModelLabel(task)}</span>
            <span>尝试 #{task.current_attempt_no}</span>
          </span>
          <span className="collaboration-task__prompt">
            {firstLine(task.prompt, 220) || "未提供任务摘要"}
          </span>
        </button>
        <div className="collaboration-task__side">
          <span className="collaboration-badge" data-tone={statusTone}>
            {task.status === "stopping" || (task.desired_stop && active)
              ? "停止中"
              : task.status === "waiting_approval" && planPending
                ? "等待计划确认"
                : subtaskStatusLabel(task.status)}
          </span>
          <span className="collaboration-task__activity" role="status">
            {transcriptActive ? (
              <span className="collaboration-pulse" aria-hidden="true" />
            ) : null}
            {activity}
          </span>
        </div>
      </div>

      {result ? (
        <p
          className="collaboration-task__result"
          data-error={task.error_message ? "true" : undefined}
        >
          {task.error_message ? (
            <ExclamationTriangleIcon aria-hidden="true" />
          ) : null}
          {result}
        </p>
      ) : null}

      {task.files.length > 0 ? (
        <ul className="collaboration-file-list" aria-label="子任务文件">
          {task.files.slice(0, 6).map((path) => (
            <li key={path}>
              <button type="button" onClick={() => onOpenFile(path)} title={path}>
                <FileIcon aria-hidden="true" />
                {path}
              </button>
            </li>
          ))}
          {task.files.length > 6 ? <li>+{task.files.length - 6}</li> : null}
        </ul>
      ) : null}

      <div className="collaboration-task__actions">
        <button
          type="button"
          className="secondary"
          onClick={(event) => onOpenTask(task.id, task.role_name, event.currentTarget)}
        >
          查看对话与尝试
        </button>
        {canStop ? (
          <button
            type="button"
            className="danger secondary"
            onClick={onStop}
            disabled={busy}
          >
            <StopIcon aria-hidden="true" />
            {task.desired_stop || task.status === "stopping" ? "停止中" : "停止"}
          </button>
        ) : null}
        {needsCorrection(task.status) ? (
          <button
            type="button"
            className="secondary"
            onClick={onToggleRetry}
            aria-expanded={retryOpen}
            disabled={busy}
          >
            <UpdateIcon aria-hidden="true" />
            修正并重试
          </button>
        ) : null}
      </div>

      {retryOpen ? (
        <GroupRetryForm
          task={task}
          busy={busy}
          onCancel={onToggleRetry}
          onSubmit={onRetry}
        />
      ) : null}
      {active && task.desired_stop ? (
        <p className="collaboration-muted" role="status">
          已请求停止，等待子任务运行结束；此期间不能重复停止。
        </p>
      ) : null}
    </li>
  );
}

function GroupRetryForm({
  task,
  busy,
  onCancel,
  onSubmit,
}: {
  task: Subtask;
  busy: boolean;
  onCancel: () => void;
  onSubmit: (instructions: string, key: string) => Promise<void>;
}) {
  const [instructions, setInstructions] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const keyRef = useRef<string | null>(null);
  const inputId = `collaboration-retry-${task.id}`;

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (submitting) return;
    keyRef.current = nextIdempotencyKey(keyRef.current);
    setSubmitting(true);
    try {
      await onSubmit(instructions, keyRef.current);
      keyRef.current = null;
      setInstructions("");
    } catch {
      // Keep both the draft and key so retrying the click cannot duplicate work.
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <form className="collaboration-retry-form" onSubmit={(event) => void submit(event)}>
      <label htmlFor={inputId}>补充修正要求（可选）</label>
      <textarea
        id={inputId}
        rows={2}
        value={instructions}
        onChange={(event) => setInstructions(event.target.value)}
        placeholder="说明需要核对的文件、失败原因或希望采用的修正方式"
        disabled={submitting || busy}
      />
      <div className="collaboration-task__actions">
        <button type="submit" disabled={submitting || busy}>
          {submitting ? "正在创建新尝试…" : "确认重试"}
        </button>
        <button type="button" className="ghost" onClick={onCancel} disabled={submitting}>
          取消
        </button>
      </div>
      <small>旧 attempt、对话和结果会完整保留，并切换到新的 child session。</small>
    </form>
  );
}
