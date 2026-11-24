"use client";

import { CheckIcon, Cross2Icon, Pencil2Icon, TrashIcon } from "@radix-ui/react-icons";
import {
  type FormEvent,
  useCallback,
  useEffect,
  useMemo,
  useState,
} from "react";

import { useCopy } from "../copy/CopyProvider";
import {
  createProductApiClient,
  type ProductApiClient,
} from "../product/product-client";
import type {
  ProductScheduledTask,
  ProductTaskRun,
} from "../product/product-api-types";
import type { SessionRecord, WorkspaceRecord } from "../state/product-types";
import { formatUtcTimestamp } from "../lib/format-timestamp";
import {
  describeTaskSchedule,
  draftForKind,
  draftFromSchedule,
  intervalPresetMinutes,
  scheduleFromDraft,
  INTERVAL_PRESETS_MINUTES,
  TASK_SCHEDULE_KINDS,
  WEEKDAY_ORDER,
  type ScheduleDraft,
} from "./scheduled-tasks-model";

type TasksLoadState =
  | { status: "loading" }
  | { status: "error" }
  | { status: "ready"; tasks: ProductScheduledTask[] };

interface TaskEditorState {
  /** `null` id means the form is creating a new task. */
  taskId: string | null;
  /** Revision the edit started from; submitted back as `expected_revision`. */
  revision: number;
  draft: ScheduleDraft;
  sessionId: string;
  prompt: string;
  enabled: boolean;
  notify: boolean;
}

const EMPTY_EDITOR: TaskEditorState = {
  taskId: null,
  revision: 0,
  draft: draftFromSchedule({ kind: "daily", hour: 9, minute: 0 }),
  sessionId: "",
  prompt: "",
  enabled: true,
  notify: false,
};

/**
 * Settings "Scheduled tasks" section (U9+U14): the durable-task catalog — a
 * list with enable/disable, run-now, armed delete and a run-history drill-in —
 * plus the create/edit form whose schedule picker round-trips the wire spec
 * through `scheduled-tasks-model`'s two-way local↔UTC mapping.
 */
export function ScheduledTasksSettings({
  sessions,
  workspaces,
  client: injected,
}: {
  sessions: readonly SessionRecord[];
  workspaces: readonly WorkspaceRecord[];
  /** Tests inject a stub; production leaves the default product client. */
  client?: ProductApiClient;
}) {
  const { t } = useCopy();
  const client = useMemo(
    () => injected ?? createProductApiClient(),
    [injected],
  );
  const [state, setState] = useState<TasksLoadState>({ status: "loading" });
  const [editor, setEditor] = useState<TaskEditorState | null>(null);
  const [editorError, setEditorError] = useState<string | null>(null);
  const [invalidField, setInvalidField] = useState<string | null>(null);
  const [busyTaskId, setBusyTaskId] = useState<string | null>(null);
  const [confirmingDeleteId, setConfirmingDeleteId] = useState<string | null>(null);
  const [historyTaskId, setHistoryTaskId] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  const sessionTitle = useMemo(() => {
    const map = new Map<string, string>();
    for (const session of sessions) {
      map.set(session.id, session.title);
    }
    return map;
  }, [sessions]);
  const workspaceName = useMemo(() => {
    const map = new Map<string, string>();
    for (const workspace of workspaces) {
      map.set(workspace.id, workspace.displayName);
    }
    return map;
  }, [workspaces]);
  const sessionWorkspace = useMemo(() => {
    const map = new Map<string, string>();
    for (const session of sessions) {
      map.set(session.id, session.workspaceId);
    }
    return map;
  }, [sessions]);

  const refresh = useCallback(() => {
    let cancelled = false;
    client
      .listScheduledTasks()
      .then((response) => {
        if (!cancelled) {
          setState({ status: "ready", tasks: response.tasks });
        }
      })
      .catch(() => {
        if (!cancelled) {
          setState({ status: "error" });
        }
      });
    return () => {
      cancelled = true;
    };
  }, [client]);

  useEffect(() => refresh(), [refresh]);

  function startCreate() {
    const activeSessions = sessions.filter((session) => !session.archived);
    setEditor({
      ...EMPTY_EDITOR,
      sessionId: activeSessions[0]?.id ?? "",
      draft: draftFromSchedule({ kind: "daily", hour: 9, minute: 0 }),
    });
    setEditorError(null);
    setInvalidField(null);
  }

  function startEdit(task: ProductScheduledTask) {
    setEditor({
      taskId: task.id,
      revision: task.revision,
      draft: draftFromSchedule(task.schedule),
      sessionId: task.product_session_id,
      prompt: task.prompt,
      enabled: task.enabled,
      notify: task.notify,
    });
    setEditorError(null);
    setInvalidField(null);
  }

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!editor || busyTaskId !== null) {
      return;
    }
    const schedule = scheduleFromDraft(editor.draft);
    if (!schedule.ok) {
      setInvalidField(schedule.field);
      setEditorError(t(`settings.schedule.errors.${schedule.field}`));
      return;
    }
    if (!editor.sessionId) {
      setInvalidField("session");
      setEditorError(t("settings.schedule.errors.session"));
      return;
    }
    if (!editor.prompt.trim()) {
      setInvalidField("prompt");
      setEditorError(t("settings.schedule.errors.prompt"));
      return;
    }
    setInvalidField(null);
    setEditorError(null);
    setBusyTaskId(editor.taskId ?? "new");
    try {
      if (editor.taskId === null) {
        await client.createScheduledTask({
          product_session_id: editor.sessionId,
          prompt: editor.prompt,
          schedule: schedule.schedule,
          enabled: editor.enabled,
          notify: editor.notify,
        });
      } else {
        await client.updateScheduledTask(editor.taskId, {
          expected_revision: editor.revision,
          prompt: editor.prompt,
          schedule: schedule.schedule,
          enabled: editor.enabled,
          notify: editor.notify,
        });
      }
      setEditor(null);
      refresh();
    } catch (error) {
      setEditorError(
        error instanceof Error ? error.message : String(error),
      );
    } finally {
      setBusyTaskId(null);
    }
  }

  async function handleToggle(task: ProductScheduledTask) {
    if (busyTaskId !== null) {
      return;
    }
    setBusyTaskId(task.id);
    setActionError(null);
    try {
      await client.updateScheduledTask(task.id, {
        expected_revision: task.revision,
        enabled: !task.enabled,
      });
      refresh();
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyTaskId(null);
    }
  }

  async function handleRunNow(task: ProductScheduledTask) {
    if (busyTaskId !== null) {
      return;
    }
    setBusyTaskId(task.id);
    setActionError(null);
    try {
      await client.runScheduledTaskNow(task.id);
      refresh();
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyTaskId(null);
    }
  }

  async function handleDelete(taskId: string) {
    if (busyTaskId !== null) {
      return;
    }
    setBusyTaskId(taskId);
    setActionError(null);
    try {
      await client.deleteScheduledTask(taskId);
      setConfirmingDeleteId(null);
      if (editor?.taskId === taskId) {
        setEditor(null);
      }
      if (historyTaskId === taskId) {
        setHistoryTaskId(null);
      }
      refresh();
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusyTaskId(null);
    }
  }

  const tasks = state.status === "ready" ? state.tasks : [];
  const busy = busyTaskId !== null;

  return (
    <section
      className="settings-panel"
      aria-labelledby="scheduled-tasks-title"
    >
      <h1 id="scheduled-tasks-title">{t("settings.sectionSchedule")}</h1>
      <p className="lede">{t("settings.schedule.lede")}</p>

      <div className="settings-card">
        <div className="settings-card__heading">
          <h2>{t("settings.schedule.listTitle")}</h2>
          <button
            type="button"
            className="secondary"
            disabled={busy || sessions.length === 0}
            onClick={startCreate}
          >
            {t("settings.schedule.create")}
          </button>
        </div>

        {state.status === "loading" ? (
          <p className="settings-inline-note" role="status">
            {t("settings.schedule.loading")}
          </p>
        ) : null}
        {state.status === "error" ? (
          <div className="chat-error" role="alert">
            {t("settings.schedule.loadError")}
          </div>
        ) : null}
        {state.status === "ready" && tasks.length === 0 ? (
          <p className="settings-inline-note">{t("settings.schedule.empty")}</p>
        ) : null}
        {sessions.length === 0 && state.status === "ready" ? (
          <p className="settings-inline-note">
            {t("settings.schedule.noSessions")}
          </p>
        ) : null}
        {actionError ? (
          <div className="chat-error" role="alert">
            {actionError}
          </div>
        ) : null}

        {tasks.length > 0 ? (
          <div className="profile-list">
            {tasks.map((task) => (
              <div className="profile-row profile-row--top" key={task.id}>
                <div>
                  <strong>{task.prompt}</strong>
                  <span>
                    {describeTaskSchedule(task.schedule, t)}
                    {" · "}
                    {sessionTitle.get(task.product_session_id) ??
                      task.product_session_id}
                    {" · "}
                    {workspaceName.get(
                      sessionWorkspace.get(task.product_session_id) ??
                        task.workspace_id,
                    ) ?? task.workspace_id}
                  </span>
                  <span>
                    {task.enabled
                      ? task.next_fire_at
                        ? t("settings.schedule.nextFire", {
                            at: formatUtcTimestamp(task.next_fire_at),
                          })
                        : t("settings.schedule.exhausted")
                      : t("settings.schedule.disabled")}
                    {task.last_fired_at
                      ? ` · ${t("settings.schedule.lastFired", {
                          at: formatUtcTimestamp(task.last_fired_at),
                        })}`
                      : ""}
                    {task.notify ? ` · ${t("settings.schedule.notifyOn")}` : ""}
                  </span>
                  {confirmingDeleteId === task.id ? (
                    <div className="settings-inline-confirm" role="alert">
                      <span>{t("settings.schedule.deleteConfirm")}</span>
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
                          onClick={() => void handleDelete(task.id)}
                        >
                          <TrashIcon />
                          {busyTaskId === task.id
                            ? t("common.loading")
                            : t("settings.schedule.delete")}
                        </button>
                      </div>
                    </div>
                  ) : null}
                  {historyTaskId === task.id ? (
                    <TaskRunHistory
                      client={client}
                      taskId={task.id}
                    />
                  ) : null}
                </div>
                <div className="field-actions">
                  <button
                    type="button"
                    className="secondary"
                    disabled={busy}
                    aria-pressed={task.enabled}
                    onClick={() => void handleToggle(task)}
                  >
                    {task.enabled
                      ? t("settings.schedule.disable")
                      : t("settings.schedule.enable")}
                  </button>
                  <button
                    type="button"
                    className="secondary"
                    disabled={busy}
                    onClick={() => void handleRunNow(task)}
                  >
                    {busyTaskId === task.id
                      ? t("common.loading")
                      : t("settings.schedule.runNow")}
                  </button>
                  <button
                    type="button"
                    className="secondary"
                    disabled={busy}
                    onClick={() =>
                      setHistoryTaskId(
                        historyTaskId === task.id ? null : task.id,
                      )
                    }
                  >
                    {t("settings.schedule.history")}
                  </button>
                  <button
                    type="button"
                    className="secondary"
                    disabled={busy}
                    onClick={() => startEdit(task)}
                  >
                    <Pencil2Icon /> {t("settings.schedule.edit")}
                  </button>
                  <button
                    type="button"
                    className="danger"
                    disabled={busy || confirmingDeleteId === task.id}
                    onClick={() => setConfirmingDeleteId(task.id)}
                  >
                    <TrashIcon /> {t("settings.schedule.delete")}
                  </button>
                </div>
              </div>
            ))}
          </div>
        ) : null}
      </div>

      {editor ? (
        <form
          className="settings-card"
          onSubmit={(event) => void handleSubmit(event)}
          aria-busy={busy}
        >
          <div className="settings-card__heading">
            <h2>
              {editor.taskId
                ? t("settings.schedule.editTask")
                : t("settings.schedule.newTask")}
            </h2>
            <button
              type="button"
              className="secondary"
              disabled={busy}
              onClick={() => setEditor(null)}
            >
              <Cross2Icon /> {t("common.cancel")}
            </button>
          </div>
          <fieldset className="provider-draft-fields" disabled={busy}>
            <div className="field">
              <label htmlFor="task-session">
                {t("settings.schedule.sessionField")}
              </label>
              <select
                id="task-session"
                value={editor.sessionId}
                aria-invalid={invalidField === "session" || undefined}
                disabled={editor.taskId !== null}
                onChange={(event) =>
                  setEditor({ ...editor, sessionId: event.target.value })
                }
              >
                <option value="">{t("settings.schedule.selectSession")}</option>
                {sessions
                  .filter((session) => !session.archived)
                  .map((session) => (
                    <option key={session.id} value={session.id}>
                      {session.title}
                    </option>
                  ))}
              </select>
            </div>
            <div className="field">
              <label htmlFor="task-prompt">
                {t("settings.schedule.promptField")}
              </label>
              <textarea
                id="task-prompt"
                rows={3}
                value={editor.prompt}
                aria-invalid={invalidField === "prompt" || undefined}
                onChange={(event) =>
                  setEditor({ ...editor, prompt: event.target.value })
                }
              />
              <p className="settings-inline-note">
                {t("settings.schedule.promptHint")}
              </p>
            </div>

            <div className="field">
              <label htmlFor="task-schedule-kind">
                {t("settings.schedule.kindField")}
              </label>
              <select
                id="task-schedule-kind"
                value={editor.draft.kind}
                onChange={(event) =>
                  setEditor({
                    ...editor,
                    draft: draftForKind(
                      event.target.value as ScheduleDraft["kind"],
                      editor.draft,
                    ),
                  })
                }
              >
                {TASK_SCHEDULE_KINDS.map((kind) => (
                  <option key={kind} value={kind}>
                    {t(`settings.schedule.kind.${kind}`)}
                  </option>
                ))}
              </select>
            </div>

            {editor.draft.kind === "once" ? (
              <div className="field">
                <label htmlFor="task-once">
                  {t("settings.schedule.onceField")}
                </label>
                <input
                  id="task-once"
                  type="datetime-local"
                  value={editor.draft.onceLocal}
                  aria-invalid={invalidField === "once" || undefined}
                  onChange={(event) =>
                    setEditor({
                      ...editor,
                      draft: { ...editor.draft, onceLocal: event.target.value },
                    })
                  }
                />
              </div>
            ) : null}

            {editor.draft.kind === "interval" ? (
              <div className="field">
                <label htmlFor="task-interval">
                  {t("settings.schedule.intervalField")}
                </label>
                <div className="settings-segmented" role="group">
                  {INTERVAL_PRESETS_MINUTES.map((minutes) => (
                    <button
                      key={minutes}
                      type="button"
                      aria-pressed={
                        intervalPresetMinutes(editor.draft.intervalMinutes) ===
                        minutes
                      }
                      data-active={
                        intervalPresetMinutes(editor.draft.intervalMinutes) ===
                        minutes
                      }
                      onClick={() =>
                        setEditor({
                          ...editor,
                          draft: { ...editor.draft, intervalMinutes: minutes },
                        })
                      }
                    >
                      {describeIntervalPreset(minutes, t)}
                    </button>
                  ))}
                </div>
                <input
                  id="task-interval"
                  type="number"
                  min={1}
                  max={366 * 24 * 60}
                  step={1}
                  inputMode="numeric"
                  value={editor.draft.intervalMinutes}
                  aria-invalid={invalidField === "interval" || undefined}
                  onChange={(event) =>
                    setEditor({
                      ...editor,
                      draft: {
                        ...editor.draft,
                        intervalMinutes: Number(event.target.value),
                      },
                    })
                  }
                />
                <p className="settings-inline-note">
                  {t("settings.schedule.intervalHint")}
                </p>
              </div>
            ) : null}

            {editor.draft.kind === "daily" || editor.draft.kind === "weekly" ? (
              <div className="field">
                <label htmlFor="task-time">
                  {t("settings.schedule.timeField")}
                </label>
                <input
                  id="task-time"
                  type="time"
                  value={`${String(editor.draft.hour).padStart(2, "0")}:${String(editor.draft.minute).padStart(2, "0")}`}
                  onChange={(event) => {
                    const [hour, minute] = event.target.value
                      .split(":")
                      .map((part) => Number(part));
                    if (Number.isInteger(hour) && Number.isInteger(minute)) {
                      setEditor({
                        ...editor,
                        draft: { ...editor.draft, hour, minute },
                      });
                    }
                  }}
                />
                <p className="settings-inline-note">
                  {t("settings.schedule.localTimeHint")}
                </p>
              </div>
            ) : null}

            {editor.draft.kind === "weekly" ? (
              <div className="field">
                <label>{t("settings.schedule.weekdaysField")}</label>
                <div
                  className="settings-segmented"
                  role="group"
                  aria-label={t("settings.schedule.weekdaysField")}
                >
                  {WEEKDAY_ORDER.map((day) => (
                    <button
                      key={day}
                      type="button"
                      aria-pressed={editor.draft.weekdays.includes(day)}
                      data-active={editor.draft.weekdays.includes(day)}
                      aria-invalid={
                        invalidField === "weekdays" || undefined
                      }
                      onClick={() => {
                        const weekdays = editor.draft.weekdays.includes(day)
                          ? editor.draft.weekdays.filter(
                              (entry) => entry !== day,
                            )
                          : [...editor.draft.weekdays, day].sort(
                              (a, b) => a - b,
                            );
                        setEditor({
                          ...editor,
                          draft: { ...editor.draft, weekdays },
                        });
                      }}
                    >
                      {t(`schedule.weekday.${day}`)}
                    </button>
                  ))}
                </div>
              </div>
            ) : null}

            {editor.draft.kind === "cron" ? (
              <div className="field">
                <label htmlFor="task-cron">
                  {t("settings.schedule.cronField")}
                </label>
                <input
                  id="task-cron"
                  value={editor.draft.cronExpression}
                  aria-invalid={invalidField === "cron" || undefined}
                  placeholder="0 9 * * *"
                  onChange={(event) =>
                    setEditor({
                      ...editor,
                      draft: {
                        ...editor.draft,
                        cronExpression: event.target.value,
                      },
                    })
                  }
                />
                <p className="settings-inline-note">
                  {t("settings.schedule.cronHint")}
                </p>
              </div>
            ) : null}

            <label className="settings-checkbox" htmlFor="task-enabled">
              <input
                id="task-enabled"
                type="checkbox"
                checked={editor.enabled}
                onChange={(event) =>
                  setEditor({ ...editor, enabled: event.target.checked })
                }
              />
              <span>{t("settings.schedule.enabledField")}</span>
            </label>
            <label className="settings-checkbox" htmlFor="task-notify">
              <input
                id="task-notify"
                type="checkbox"
                checked={editor.notify}
                onChange={(event) =>
                  setEditor({ ...editor, notify: event.target.checked })
                }
              />
              <span>{t("settings.schedule.notifyField")}</span>
            </label>
            <p className="settings-inline-note">
              {t("settings.schedule.notifyHint")}
            </p>

            <div className="field-actions">
              <button type="submit" disabled={busy}>
                <CheckIcon />
                {busy
                  ? t("common.saving")
                  : editor.taskId
                    ? t("settings.schedule.save")
                    : t("settings.schedule.createTask")}
              </button>
            </div>
          </fieldset>
          {editorError ? (
            <div className="chat-error" role="alert">
              {editorError}
            </div>
          ) : null}
        </form>
      ) : null}
    </section>
  );
}

function describeIntervalPreset(
  minutes: number,
  t: (path: string, params?: Record<string, string | number>) => string,
): string {
  if (minutes % 1440 === 0) {
    return t("schedule.intervalDays", { days: minutes / 1440 });
  }
  if (minutes % 60 === 0) {
    return t("schedule.intervalHours", { hours: minutes / 60 });
  }
  return t("schedule.intervalMinutes", { minutes });
}

type RunsLoadState =
  | { status: "loading" }
  | { status: "error" }
  | { status: "ready"; runs: ProductTaskRun[] };

/**
 * Run-history drill-in for one task: fire instant → resolution, newest first.
 * Bounded by the server's history cap; the list is a record of claims, not a
 * live view, so it loads once per open rather than polling.
 */
function TaskRunHistory({
  client,
  taskId,
}: {
  client: ProductApiClient;
  taskId: string;
}) {
  const { t } = useCopy();
  const [state, setState] = useState<RunsLoadState>({ status: "loading" });

  useEffect(() => {
    let cancelled = false;
    client
      .listScheduledTaskRuns(taskId, { limit: 50 })
      .then((response) => {
        if (!cancelled) {
          setState({ status: "ready", runs: response.runs });
        }
      })
      .catch(() => {
        if (!cancelled) {
          setState({ status: "error" });
        }
      });
    return () => {
      cancelled = true;
    };
  }, [client, taskId]);

  if (state.status === "loading") {
    return (
      <p className="settings-inline-note" role="status">
        {t("settings.schedule.historyLoading")}
      </p>
    );
  }
  if (state.status === "error") {
    return (
      <div className="chat-error" role="alert">
        {t("settings.schedule.historyError")}
      </div>
    );
  }
  if (state.runs.length === 0) {
    return (
      <p className="settings-inline-note">
        {t("settings.schedule.historyEmpty")}
      </p>
    );
  }
  return (
    <div className="profile-list">
      {state.runs.map((run) => (
        <div className="profile-row" key={run.id}>
          <div>
            <strong>{formatUtcTimestamp(run.fire_at)}</strong>
            <span>
              {t(`settings.schedule.runStatus.${run.status}`)}
              {run.error ? ` · ${run.error}` : ""}
            </span>
          </div>
        </div>
      ))}
    </div>
  );
}
