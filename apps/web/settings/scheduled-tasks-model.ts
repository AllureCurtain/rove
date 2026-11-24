import {
  isValidTaskCronExpression,
  type ProductTaskSchedule,
  type ProductTaskScheduleKind,
} from "../product/product-api-types";

export const TASK_SCHEDULE_KINDS: readonly ProductTaskScheduleKind[] = [
  "once",
  "interval",
  "daily",
  "weekly",
  "cron",
];

export type TaskTranslator = (
  path: string,
  params?: Record<string, string | number>,
) => string;

export const WEEKDAY_ORDER = [0, 1, 2, 3, 4, 5, 6] as const;

const INTERVAL_PRESETS_MINUTES = [15, 30, 60, 120, 360, 720, 1440] as const;

export function pad2(value: number): string {
  return String(value).padStart(2, "0");
}

/**
 * What the picker edits: the schedule fields in *local* wall-clock terms plus
 * the raw `once`/`cron` text. The wire spec is UTC; the conversion lives in
 * `draftFromSchedule`/`scheduleFromDraft` so a form never touches timezones
 * itself and the round-trip stays exact for daily/weekly kinds (their local
 * clock reading is a different UTC clock reading, not a different spec).
 */
export interface ScheduleDraft {
  kind: ProductTaskScheduleKind;
  /** `datetime-local` value for `once`, local time. */
  onceLocal: string;
  intervalMinutes: number;
  hour: number;
  minute: number;
  weekdays: number[];
  cronExpression: string;
}

export const DEFAULT_SCHEDULE_DRAFT: ScheduleDraft = {
  kind: "daily",
  onceLocal: "",
  intervalMinutes: 60,
  hour: 9,
  minute: 0,
  weekdays: [1],
  cronExpression: "0 9 * * *",
};

function localClockToUtc(
  weekdayLocal: number | null,
  hour: number,
  minute: number,
  reference: Date,
): { hour: number; minute: number; weekdayUtc: number | null } {
  const probe = new Date(reference);
  probe.setHours(hour, minute, 0, 0);
  const utcHour = probe.getUTCHours();
  const utcMinute = probe.getUTCMinutes();
  if (weekdayLocal === null) {
    return { hour: utcHour, minute: utcMinute, weekdayUtc: null };
  }
  // The weekday can shift by one day across the zone boundary: map the local
  // weekday to the UTC weekday of the next matching local day.
  const shift = (weekdayLocal - probe.getDay() + 7) % 7;
  probe.setDate(probe.getDate() + shift);
  return {
    hour: utcHour,
    minute: utcMinute,
    weekdayUtc: probe.getUTCDay(),
  };
}

function utcClockToLocal(
  weekdayUtc: number | null,
  hour: number,
  minute: number,
  reference: Date,
): { hour: number; minute: number; weekdayLocal: number | null } {
  // Build the next UTC instant on the requested clock, then read it locally.
  const probe = new Date(
    Date.UTC(
      reference.getUTCFullYear(),
      reference.getUTCMonth(),
      reference.getUTCDate(),
      hour,
      minute,
    ),
  );
  if (weekdayUtc !== null) {
    const shift = (weekdayUtc - probe.getUTCDay() + 7) % 7;
    probe.setUTCDate(probe.getUTCDate() + shift);
  }
  return {
    hour: probe.getHours(),
    minute: probe.getMinutes(),
    weekdayLocal: weekdayUtc === null ? null : probe.getDay(),
  };
}

/**
 * Spec → draft. `weekly` weekdays arrive in UTC weekday numbering; each maps
 * back to the local weekday the same UTC instant lands on, deduplicated (two
 * UTC weekdays can collapse onto one local day near a zone boundary).
 */
export function draftFromSchedule(
  schedule: ProductTaskSchedule,
  reference: Date = new Date(),
): ScheduleDraft {
  const draft: ScheduleDraft = { ...DEFAULT_SCHEDULE_DRAFT, kind: schedule.kind };
  switch (schedule.kind) {
    case "once": {
      const instant = new Date(schedule.at);
      if (!Number.isNaN(instant.getTime())) {
        draft.onceLocal = `${instant.getFullYear()}-${pad2(instant.getMonth() + 1)}-${pad2(instant.getDate())}T${pad2(instant.getHours())}:${pad2(instant.getMinutes())}`;
        draft.hour = instant.getHours();
        draft.minute = instant.getMinutes();
      }
      return draft;
    }
    case "interval":
      draft.intervalMinutes = schedule.every_minutes;
      return draft;
    case "daily": {
      const local = utcClockToLocal(null, schedule.hour, schedule.minute, reference);
      draft.hour = local.hour;
      draft.minute = local.minute;
      return draft;
    }
    case "weekly": {
      const weekdays = new Set<number>();
      let hour = draft.hour;
      let minute = draft.minute;
      for (const weekdayUtc of schedule.weekdays) {
        const local = utcClockToLocal(weekdayUtc, schedule.hour, schedule.minute, reference);
        hour = local.hour;
        minute = local.minute;
        weekdays.add(local.weekdayLocal ?? weekdayUtc);
      }
      draft.hour = hour;
      draft.minute = minute;
      draft.weekdays = [...weekdays].sort((a, b) => a - b);
      return draft;
    }
    case "cron":
      draft.cronExpression = schedule.expression;
      return draft;
  }
}

export type ScheduleDraftResult =
  | { ok: true; schedule: ProductTaskSchedule }
  | { ok: false; field: "once" | "interval" | "weekdays" | "cron" };

/**
 * Draft → wire spec. The result is `ok: false` with the field to flag when the
 * draft cannot produce a spec the API would accept — an unparsable `once`
 * datetime, an out-of-range interval, an empty weekday set, or a cron
 * expression outside the documented subset.
 */
export function scheduleFromDraft(draft: ScheduleDraft): ScheduleDraftResult {
  switch (draft.kind) {
    case "once": {
      const instant = new Date(draft.onceLocal);
      if (!draft.onceLocal || Number.isNaN(instant.getTime())) {
        return { ok: false, field: "once" };
      }
      return { ok: true, schedule: { kind: "once", at: instant.toISOString() } };
    }
    case "interval": {
      const every = Math.trunc(draft.intervalMinutes);
      if (!Number.isSafeInteger(every) || every < 1 || every > 366 * 24 * 60) {
        return { ok: false, field: "interval" };
      }
      return {
        ok: true,
        schedule: { kind: "interval", every_minutes: every },
      };
    }
    case "daily": {
      const utc = localClockToUtc(null, draft.hour, draft.minute, new Date());
      return {
        ok: true,
        schedule: { kind: "daily", hour: utc.hour, minute: utc.minute },
      };
    }
    case "weekly": {
      if (draft.weekdays.length === 0) {
        return { ok: false, field: "weekdays" };
      }
      const weekdays = new Set<number>();
      let hour = 0;
      let minute = 0;
      for (const weekdayLocal of draft.weekdays) {
        const utc = localClockToUtc(weekdayLocal, draft.hour, draft.minute, new Date());
        hour = utc.hour;
        minute = utc.minute;
        weekdays.add(utc.weekdayUtc ?? weekdayLocal);
      }
      return {
        ok: true,
        schedule: {
          kind: "weekly",
          hour,
          minute,
          weekdays: [...weekdays].sort((a, b) => a - b),
        },
      };
    }
    case "cron": {
      const expression = draft.cronExpression.trim();
      if (!isValidTaskCronExpression(expression)) {
        return { ok: false, field: "cron" };
      }
      return { ok: true, schedule: { kind: "cron", expression } };
    }
  }
}

/**
 * The picker's draft when the kind changes: keep the clock reading the reader
 * already sees, so flipping `daily` → `weekly` only adds the weekday choice
 * rather than resetting the time.
 */
export function draftForKind(
  kind: ProductTaskScheduleKind,
  previous: ScheduleDraft,
): ScheduleDraft {
  return { ...previous, kind };
}

export function intervalPresetMinutes(
  value: number,
): number | null {
  return (INTERVAL_PRESETS_MINUTES as readonly number[]).includes(value)
    ? value
    : null;
}

export { INTERVAL_PRESETS_MINUTES };

/**
 * One-line human description of a wire spec for the task list. Every clock
 * reading is rendered in the viewer's local timezone; the stored spec stays
 * UTC, which is what keeps "the same task" the same instant wherever the
 * console is opened (docs/decisions.md, U9+U14).
 */
export function describeTaskSchedule(
  schedule: ProductTaskSchedule,
  t: TaskTranslator,
): string {
  switch (schedule.kind) {
    case "once": {
      const instant = new Date(schedule.at);
      if (Number.isNaN(instant.getTime())) {
        return t("schedule.onceInvalid");
      }
      const date = `${instant.getFullYear()}-${pad2(instant.getMonth() + 1)}-${pad2(instant.getDate())}`;
      const time = `${pad2(instant.getHours())}:${pad2(instant.getMinutes())}`;
      return t("schedule.once", { date, time });
    }
    case "interval": {
      const minutes = schedule.every_minutes;
      if (minutes % 1440 === 0) {
        return t("schedule.intervalDays", { days: minutes / 1440 });
      }
      if (minutes % 60 === 0) {
        return t("schedule.intervalHours", { hours: minutes / 60 });
      }
      return t("schedule.intervalMinutes", { minutes });
    }
    case "daily": {
      const local = utcClockToLocal(null, schedule.hour, schedule.minute, new Date());
      return t("schedule.daily", {
        time: `${pad2(local.hour)}:${pad2(local.minute)}`,
      });
    }
    case "weekly": {
      const names = WEEKDAY_ORDER.map((day) => t(`schedule.weekday.${day}`));
      const days = schedule.weekdays
        .map((weekdayUtc) => {
          const local = utcClockToLocal(
            weekdayUtc,
            schedule.hour,
            schedule.minute,
            new Date(),
          );
          return local.weekdayLocal ?? weekdayUtc;
        })
        .filter((day, index, all) => all.indexOf(day) === index)
        .sort((a, b) => a - b)
        .map((day) => names[day]);
      const local = utcClockToLocal(null, schedule.hour, schedule.minute, new Date());
      return t("schedule.weekly", {
        days: days.join(t("schedule.weekdayJoin")),
        time: `${pad2(local.hour)}:${pad2(local.minute)}`,
      });
    }
    case "cron":
      return t("schedule.cron", { expression: schedule.expression });
  }
}
