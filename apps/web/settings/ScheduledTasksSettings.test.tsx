// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { createTranslator } from "../copy";
import type { ProductApiClient } from "../product/product-client";
import type {
  ProductScheduledTask,
  ProductTaskRun,
  ProductTaskSchedule,
} from "../product/product-api-types";
import type { SessionRecord, WorkspaceRecord } from "../state/product-types";
import { ScheduledTasksSettings } from "./ScheduledTasksSettings";
import {
  describeTaskSchedule,
  draftFromSchedule,
  scheduleFromDraft,
  DEFAULT_SCHEDULE_DRAFT,
} from "./scheduled-tasks-model";

const t = createTranslator("zh-CN");

function makeTask(
  overrides: Partial<ProductScheduledTask> = {},
): ProductScheduledTask {
  return {
    id: "01JTASK0000000000000000000",
    product_session_id: "session-1",
    workspace_id: "ws-1",
    prompt: "Summarize the open pull requests",
    schedule: { kind: "daily", hour: 9, minute: 0 },
    enabled: true,
    notify: false,
    revision: 3,
    next_fire_at: "2026-11-25T09:00:00Z",
    last_fired_at: "2026-11-24T09:00:00Z",
    created_at: "2026-11-20T00:00:00Z",
    updated_at: "2026-11-24T00:00:00Z",
    ...overrides,
  };
}

function makeSessions(): SessionRecord[] {
  return [
    {
      id: "session-1",
      workspaceId: "ws-1",
      title: "Triage inbox",
      createdAt: "2026-11-01T00:00:00Z",
      updatedAt: "2026-11-01T00:00:00Z",
      status: "idle",
      archived: false,
      hasDurableTurn: true,
    } as SessionRecord,
  ];
}

function makeWorkspaces(): WorkspaceRecord[] {
  return [
    {
      id: "ws-1",
      rootPath: "/repo",
      kind: "repo",
      displayName: "repo",
      pinned: false,
      lastOpenedAt: "2026-11-01T00:00:00Z",
    },
  ];
}

function clientReturning(
  tasks: ProductScheduledTask[] | Error,
  overrides: Partial<ProductApiClient> = {},
): ProductApiClient {
  return {
    listScheduledTasks: vi.fn(() =>
      tasks instanceof Error
        ? Promise.reject(tasks)
        : Promise.resolve({ tasks }),
    ),
    createScheduledTask: vi.fn((request: unknown) =>
      Promise.resolve(makeTask({ prompt: (request as { prompt: string }).prompt })),
    ),
    updateScheduledTask: vi.fn((taskId: string, request: { enabled?: boolean }) =>
      Promise.resolve(
        makeTask({ id: taskId, enabled: request.enabled ?? true }),
      ),
    ),
    deleteScheduledTask: vi.fn(() => Promise.resolve()),
    runScheduledTaskNow: vi.fn((taskId: string) =>
      Promise.resolve({
        id: "01JRUN00000000000000000000",
        task_id: taskId,
        product_session_id: "session-1",
        fire_at: "2026-11-24T12:00:00Z",
        status: "enqueued",
        created_at: "2026-11-24T12:00:00Z",
      } satisfies ProductTaskRun),
    ),
    listScheduledTaskRuns: vi.fn(() =>
      Promise.resolve({
        runs: [
          {
            id: "01JRUN00000000000000000000",
            task_id: "01JTASK0000000000000000000",
            product_session_id: "session-1",
            fire_at: "2026-11-24T09:00:00Z",
            status: "enqueued",
            created_at: "2026-11-24T09:00:00Z",
          } satisfies ProductTaskRun,
        ],
      }),
    ),
    ...overrides,
  } as unknown as ProductApiClient;
}

describe("scheduled-tasks-model", () => {
  it("describes every named kind in local time", () => {
    expect(
      describeTaskSchedule(
        { kind: "once", at: "2026-12-01T09:30:00Z" },
        t,
      ),
    ).toContain("2026-12-01");
    expect(
      describeTaskSchedule({ kind: "interval", every_minutes: 90 }, t),
    ).toBe(t("schedule.intervalMinutes", { minutes: 90 }));
    expect(
      describeTaskSchedule({ kind: "interval", every_minutes: 120 }, t),
    ).toBe(t("schedule.intervalHours", { hours: 2 }));
    expect(
      describeTaskSchedule({ kind: "interval", every_minutes: 2880 }, t),
    ).toBe(t("schedule.intervalDays", { days: 2 }));
    expect(
      describeTaskSchedule({ kind: "daily", hour: 9, minute: 30 }, t),
    ).toContain(t("schedule.daily", { time: "09:30" }).slice(0, 3));
    expect(
      describeTaskSchedule(
        { kind: "weekly", hour: 9, minute: 0, weekdays: [1, 3] },
        t,
      ),
    ).toContain(t("schedule.weekday.1"));
    expect(
      describeTaskSchedule(
        { kind: "weekly", hour: 9, minute: 0, weekdays: [1, 3] },
        t,
      ),
    ).toContain(t("schedule.weekday.3"));
    expect(
      describeTaskSchedule({ kind: "cron", expression: "0 9 * * *" }, t),
    ).toContain("0 9 * * *");
  });

  it("maps a daily draft into UTC and back without drift", () => {
    const schedule: ProductTaskSchedule = { kind: "daily", hour: 9, minute: 30 };
    const draft = draftFromSchedule(schedule);
    expect(draft.kind).toBe("daily");
    const result = scheduleFromDraft(draft);
    expect(result.ok).toBe(true);
    if (result.ok) {
      // The round-trip is through local time: the UTC clock reading must be
      // the same instant, so the fields are identical.
      expect(result.schedule).toEqual(schedule);
    }
  });

  it("maps weekly weekdays through the zone boundary deduplicated", () => {
    const draft = {
      ...DEFAULT_SCHEDULE_DRAFT,
      kind: "weekly" as const,
      hour: 12,
      minute: 0,
      weekdays: [1, 3],
    };
    const result = scheduleFromDraft(draft);
    expect(result.ok).toBe(true);
    if (result.ok && result.schedule.kind === "weekly") {
      expect(result.schedule.weekdays.length).toBeGreaterThan(0);
      expect(
        new Set(result.schedule.weekdays).size,
      ).toBe(result.schedule.weekdays.length);
      const back = draftFromSchedule(result.schedule);
      expect(back.weekdays).toEqual([1, 3]);
    }
  });

  it("round-trips once through the datetime-local field", () => {
    const schedule: ProductTaskSchedule = {
      kind: "once",
      at: "2026-12-01T09:30:00.000Z",
    };
    const draft = draftFromSchedule(schedule);
    expect(draft.onceLocal).toMatch(/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}$/u);
    const result = scheduleFromDraft(draft);
    expect(result.ok).toBe(true);
    if (result.ok && result.schedule.kind === "once") {
      expect(result.schedule.at).toBe(schedule.at);
    }
  });

  it("refuses drafts the API would refuse", () => {
    expect(
      scheduleFromDraft({
        ...DEFAULT_SCHEDULE_DRAFT,
        kind: "once",
        onceLocal: "",
      }).ok,
    ).toBe(false);
    expect(
      scheduleFromDraft({
        ...DEFAULT_SCHEDULE_DRAFT,
        kind: "interval",
        intervalMinutes: 0,
      }).ok,
    ).toBe(false);
    expect(
      scheduleFromDraft({
        ...DEFAULT_SCHEDULE_DRAFT,
        kind: "weekly",
        weekdays: [],
      }).ok,
    ).toBe(false);
    expect(
      scheduleFromDraft({
        ...DEFAULT_SCHEDULE_DRAFT,
        kind: "cron",
        cronExpression: "61 * * * *",
      }).ok,
    ).toBe(false);
    expect(
      scheduleFromDraft({
        ...DEFAULT_SCHEDULE_DRAFT,
        kind: "cron",
        cronExpression: "0 9 * *",
      }).ok,
    ).toBe(false);
    expect(
      scheduleFromDraft({
        ...DEFAULT_SCHEDULE_DRAFT,
        kind: "cron",
        cronExpression: "*/15 9 * * 1",
      }).ok,
    ).toBe(true);
  });
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
    true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
});

async function render(
  client: ProductApiClient,
  sessions: SessionRecord[] = makeSessions(),
) {
  await act(async () => {
    root.render(
      <CopyProvider>
        <ScheduledTasksSettings
          client={client}
          sessions={sessions}
          workspaces={makeWorkspaces()}
        />
      </CopyProvider>,
    );
  });
}

describe("ScheduledTasksSettings", () => {
  it("renders the task list with schedule, session and next fire", async () => {
    await render(clientReturning([makeTask()]));
    expect(container.textContent).toContain(t("settings.sectionSchedule"));
    expect(container.textContent).toContain("Summarize the open pull requests");
    expect(container.textContent).toContain("Triage inbox");
    expect(container.textContent).toContain("repo");
    expect(container.textContent).toContain(
      t("settings.schedule.nextFire", {
        at: "2026-11-25 09:00:00 UTC",
      }),
    );
  });

  it("renders the empty state and an error state", async () => {
    await render(clientReturning([]));
    expect(container.textContent).toContain(t("settings.schedule.empty"));
    await act(async () => {
      root.unmount();
    });
    container.remove();
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
    await render(clientReturning(new Error("boom")));
    expect(container.textContent).toContain(
      t("settings.schedule.loadError"),
    );
  });

  it("toggles a task with its current revision", async () => {
    const client = clientReturning([makeTask()]);
    await render(client);
    const toggle = [...container.querySelectorAll("button")].find(
      (button) => button.textContent === t("settings.schedule.disable"),
    );
    expect(toggle).toBeDefined();
    await act(async () => {
      toggle!.click();
    });
    expect(client.updateScheduledTask).toHaveBeenCalledWith(
      "01JTASK0000000000000000000",
      { expected_revision: 3, enabled: false },
    );
  });

  it("runs a task now and requires arming before delete", async () => {
    const client = clientReturning([makeTask()]);
    await render(client);
    const runNow = [...container.querySelectorAll("button")].find(
      (button) => button.textContent === t("settings.schedule.runNow"),
    );
    await act(async () => {
      runNow!.click();
    });
    expect(client.runScheduledTaskNow).toHaveBeenCalledWith(
      "01JTASK0000000000000000000",
    );

    const deleteButton = [...container.querySelectorAll("button")].find(
      (button) => button.textContent?.includes(t("settings.schedule.delete")),
    );
    await act(async () => {
      deleteButton!.click();
    });
    // Armed: the confirm row is up; the task is not deleted yet.
    expect(client.deleteScheduledTask).not.toHaveBeenCalled();
    expect(container.textContent).toContain(
      t("settings.schedule.deleteConfirm"),
    );
    const confirm = [...container.querySelectorAll("button")].find(
      (button) =>
        button.textContent?.includes(t("settings.schedule.delete")) &&
        button.classList.contains("danger"),
    );
    await act(async () => {
      confirm!.click();
    });
    expect(client.deleteScheduledTask).toHaveBeenCalledWith(
      "01JTASK0000000000000000000",
    );
  });

  it("opens run history on demand", async () => {
    const client = clientReturning([makeTask()]);
    await render(client);
    const history = [...container.querySelectorAll("button")].find(
      (button) => button.textContent === t("settings.schedule.history"),
    );
    await act(async () => {
      history!.click();
    });
    expect(client.listScheduledTaskRuns).toHaveBeenCalledWith(
      "01JTASK0000000000000000000",
      { limit: 50 },
    );
    expect(container.textContent).toContain("2026-11-24 09:00:00 UTC");
    expect(container.textContent).toContain(
      t("settings.schedule.runStatus.enqueued"),
    );
  });

  it("creates a task through the form", async () => {
    const client = clientReturning([]);
    await render(client);
    const createButton = [...container.querySelectorAll("button")].find(
      (button) => button.textContent === t("settings.schedule.create"),
    );
    await act(async () => {
      createButton!.click();
    });
    const prompt = container.querySelector<HTMLTextAreaElement>("#task-prompt");
    expect(prompt).not.toBeNull();
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(
        HTMLTextAreaElement.prototype,
        "value",
      )!.set!;
      setter.call(prompt!, "Daily standup summary");
      prompt!.dispatchEvent(new Event("input", { bubbles: true }));
    });
    // React 19 listens to `input` for controlled textareas; fall back to a
    // native change event when the property descriptor path did not take.
    await act(async () => {
      prompt!.dispatchEvent(new Event("change", { bubbles: true }));
    });
    const form = container.querySelector("form");
    expect(form).not.toBeNull();
    await act(async () => {
      form!.dispatchEvent(
        new Event("submit", { bubbles: true, cancelable: true }),
      );
    });
    expect(client.createScheduledTask).toHaveBeenCalled();
    const request = (client.createScheduledTask as ReturnType<typeof vi.fn>)
      .mock.calls[0][0] as {
      product_session_id: string;
      prompt: string;
      schedule: ProductTaskSchedule;
    };
    expect(request.product_session_id).toBe("session-1");
    expect(request.schedule.kind).toBe("daily");
  });
});
