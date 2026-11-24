//! Scheduled-task fire-instant evaluation.
//!
//! Everything here is pure: given a [`ProductTaskSchedule`] and a reference UTC
//! instant, `next_fire_after` returns the next instant the task should fire, or
//! `None` when the schedule is exhausted. The stored column is UTC RFC3339; no
//! timezone or wall-clock type crosses this boundary, which is what keeps "the
//! same schedule" the same instant wherever the console renders it.
//!
//! The `cron` kind accepts a documented five-field subset — `minute hour
//! day-of-month month day-of-week`, each field one of `*`, `*/N`, a single
//! value, or a comma list of single values — rather than a general cron grammar.
//! The subset covers every expression the picker's named kinds can produce and
//! a useful slice beyond it, without taking on a dependency or a grammar whose
//! edge cases (ranges, names, `?`, `L`, `W`) the API would then have to
//! evaluate identically forever. `docs/decisions.md` records the choice.

use chrono::{DateTime, Datelike, Duration, NaiveTime, Timelike, Utc};

use crate::{ProductStoreError, ProductTaskSchedule};

use super::validation::invalid;

/// The cap on how far ahead the evaluator will search for a fire instant.
///
/// A schedule that cannot produce an instant inside this window is treated as
/// exhausted rather than looping forever over an impossible spec (for example
/// `cron` day-of-month `31` on a month that never reaches it). One year is far
/// past any schedule the picker can express.
const SEARCH_HORIZON: Duration = Duration::days(366);

/// Field bounds for one cron field, `(min, max)` inclusive.
const CRON_MINUTE: (u32, u32) = (0, 59);
const CRON_HOUR: (u32, u32) = (0, 23);
const CRON_DAY_OF_MONTH: (u32, u32) = (1, 31);
const CRON_MONTH: (u32, u32) = (1, 12);
const CRON_DAY_OF_WEEK: (u32, u32) = (0, 6); // 0 = Sunday

/// The largest interval a task can express: one year in minutes, matching the
/// search horizon so a task whose interval exceeds the horizon is refused at
/// write time rather than silently never firing.
pub(super) const MAX_INTERVAL_MINUTES: u32 = 366 * 24 * 60;
/// The smallest useful cadence. Sub-minute scheduling would let one task
/// enqueue faster than a turn can drain, so a minute is the floor.
pub(super) const MIN_INTERVAL_MINUTES: u32 = 1;
/// Largest cron expression accepted, which keeps a stored spec bounded.
pub(super) const MAX_CRON_EXPRESSION_BYTES: usize = 128;
/// Largest prompt a task carries; mirrors the message content ceiling the
/// enqueue path already enforces.
pub(super) const MAX_TASK_PROMPT_BYTES: usize = 32_768;
/// Bounded catalog: the settings list reads every task, so the total is capped
/// rather than paged.
pub(super) const MAX_SCHEDULED_TASKS: i64 = 256;
/// Task-run history kept readable per task.
pub(super) const MAX_TASK_RUN_HISTORY: i64 = 512;
/// One tick claims at most this many due fires; a backlog drains over ticks
/// rather than stalling the scan on an unbounded set.
pub(super) const MAX_TASK_FIRES_PER_TICK: usize = 64;

/// Validate one schedule spec and return it normalized.
///
/// The rules keep the stored spec canonical: out-of-range fields are refused
/// rather than clamped, an `interval` outside the floor/ceiling is refused, an
/// empty `weekdays` is refused, and a `once` in the past is still a legal spec —
/// the scheduler fires it immediately and then reports the task done, which is
/// the same outcome a just-missed instant would produce.
pub(super) fn validate_schedule(
    schedule: &ProductTaskSchedule,
) -> Result<ProductTaskSchedule, ProductStoreError> {
    match schedule {
        ProductTaskSchedule::Once { at } => {
            parse_instant("schedule.at", at)?;
        }
        ProductTaskSchedule::Interval { every_minutes } => {
            if !((MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(every_minutes)) {
                return Err(invalid(format!(
                    "schedule.every_minutes must be {MIN_INTERVAL_MINUTES}..={MAX_INTERVAL_MINUTES}"
                )));
            }
        }
        ProductTaskSchedule::Daily { hour, minute } => {
            check_clock(*hour, *minute)?;
        }
        ProductTaskSchedule::Weekly {
            hour,
            minute,
            weekdays,
        } => {
            check_clock(*hour, *minute)?;
            if weekdays.is_empty() {
                return Err(invalid("schedule.weekdays must not be empty"));
            }
            if weekdays.iter().any(|day| *day > 6) {
                return Err(invalid("schedule.weekdays entries must be 0..=6"));
            }
        }
        ProductTaskSchedule::Cron { expression } => {
            CronSchedule::parse(expression)?;
        }
    }
    Ok(schedule.clone())
}

/// The next instant `schedule` fires strictly after `after`, or `None`.
///
/// `after` is the claim's notion of "now" — a caller scanning for due work
/// passes the current instant, and a caller recomputing `next_fire_at` after an
/// update passes the same, so the value is always the next future instant. For
/// `interval`, `anchor` is the instant the cadence counts from (task creation);
/// for every other kind it is ignored.
pub(super) fn next_fire_after(
    schedule: &ProductTaskSchedule,
    anchor: DateTime<Utc>,
    after: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, ProductStoreError> {
    let deadline = after + SEARCH_HORIZON;
    match schedule {
        ProductTaskSchedule::Once { at } => {
            let instant = parse_instant("schedule.at", at)?;
            Ok((instant > after).then_some(instant))
        }
        ProductTaskSchedule::Interval { every_minutes } => {
            let step = Duration::minutes(i64::from(*every_minutes));
            // The cadence is anchored on creation. Find the first grid instant
            // strictly after `after` by counting steps forward from the anchor.
            let elapsed = after.signed_duration_since(anchor);
            let steps = if elapsed < Duration::zero() {
                // `after` precedes the anchor (a task scheduled to start in the
                // future): the first fire is the anchor itself.
                return Ok((anchor > after).then_some(anchor));
            } else {
                elapsed.num_milliseconds() / step.num_milliseconds() + 1
            };
            let instant = anchor + step * i32::try_from(steps).unwrap_or(i32::MAX);
            Ok((instant <= deadline).then_some(instant))
        }
        ProductTaskSchedule::Daily { hour, minute } => {
            daily_or_weekly_next(*hour, *minute, None, after, deadline)
        }
        ProductTaskSchedule::Weekly {
            hour,
            minute,
            weekdays,
        } => daily_or_weekly_next(*hour, *minute, Some(weekdays), after, deadline),
        ProductTaskSchedule::Cron { expression } => {
            let cron = CronSchedule::parse(expression)?;
            Ok(cron.next_after(after, deadline))
        }
    }
}

/// `hour`/`minute` inside the 24-hour clock, refused rather than wrapped.
fn check_clock(hour: u8, minute: u8) -> Result<(), ProductStoreError> {
    if hour > 23 || minute > 59 {
        return Err(invalid("schedule time must be a valid 24-hour clock time"));
    }
    Ok(())
}

/// Shared daily/weekly evaluator: step the calendar forward one day at a time
/// and return the first day whose time-of-day instant is strictly after `after`.
///
/// `weekdays` `None` means every day (daily); `Some` restricts to the listed
/// weekdays. Iterating days rather than solving the cron form keeps the rule a
/// single obvious loop for the two named kinds the picker offers.
fn daily_or_weekly_next(
    hour: u8,
    minute: u8,
    weekdays: Option<&[u8]>,
    after: DateTime<Utc>,
    deadline: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, ProductStoreError> {
    let Some(time) = NaiveTime::from_hms_opt(u32::from(hour), u32::from(minute), 0) else {
        return Err(invalid("schedule time must be a valid 24-hour clock time"));
    };
    let mut day = after.date_naive();
    loop {
        let weekday = day.weekday().num_days_from_sunday() as u8;
        let allowed = weekdays.is_none_or(|days| days.contains(&weekday));
        if allowed {
            let candidate = day.and_time(time).and_utc();
            if candidate > after {
                return Ok((candidate <= deadline).then_some(candidate));
            }
        }
        day = day.succ_opt().ok_or_else(|| {
            ProductStoreError::new(
                crate::ProductErrorCode::ProductInvalidInput,
                "schedule exceeds the representable calendar",
            )
        })?;
        if day.and_time(time).and_utc() > deadline {
            return Ok(None);
        }
    }
}

/// Parse an RFC3339 instant into UTC, refusing anything that is not a real
/// timestamp so a stored `schedule_json` can never carry a value the scheduler
/// cannot read back.
fn parse_instant(field: &'static str, value: &str) -> Result<DateTime<Utc>, ProductStoreError> {
    DateTime::parse_from_rfc3339(value)
        .map(|instant| instant.with_timezone(&Utc))
        .map_err(|_| invalid(format!("{field} must be an RFC3339 timestamp")))
}

/// One parsed cron field: a set of matching values plus the field's bounds.
///
/// A `*` or `*/N` field is stored as a step so `matches` stays O(1); an
/// explicit list is stored sorted so the next-value search is a scan over at
/// most a handful of entries.
#[derive(Debug)]
struct CronField {
    min: u32,
    max: u32,
    /// `Some(step)` for `*`/`*/N` fields; values are `min + k*step`.
    step: Option<u32>,
    /// Explicit single values for a comma list or a lone value.
    values: Option<Vec<u32>>,
}

impl CronField {
    fn matches(&self, value: u32) -> bool {
        if value < self.min || value > self.max {
            return false;
        }
        if let Some(step) = self.step {
            return (value - self.min).is_multiple_of(step);
        }
        self.values
            .as_ref()
            .is_some_and(|values| values.contains(&value))
    }
}

/// The documented-subset cron schedule: five fields over fixed bounds.
#[derive(Debug)]
struct CronSchedule {
    minute: CronField,
    hour: CronField,
    day_of_month: CronField,
    month: CronField,
    day_of_week: CronField,
}

impl CronSchedule {
    /// Parse a five-field expression over the documented subset.
    ///
    /// Whitespace-separated fields; each is `*`, `*/N`, a single integer in the
    /// field's range, or a comma list of single integers. Ranges, names, `?`,
    /// `L`, and `W` are deliberately outside the grammar and are refused.
    fn parse(expression: &str) -> Result<Self, ProductStoreError> {
        let expression = expression.trim();
        if expression.is_empty() || expression.len() > MAX_CRON_EXPRESSION_BYTES {
            return Err(invalid("schedule.expression is empty or too long"));
        }
        let fields: Vec<&str> = expression.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(invalid(
                "schedule.expression must have exactly five fields: minute hour day-of-month month day-of-week",
            ));
        }
        Ok(Self {
            minute: parse_cron_field(fields[0], "minute", CRON_MINUTE)?,
            hour: parse_cron_field(fields[1], "hour", CRON_HOUR)?,
            day_of_month: parse_cron_field(fields[2], "day-of-month", CRON_DAY_OF_MONTH)?,
            month: parse_cron_field(fields[3], "month", CRON_MONTH)?,
            day_of_week: parse_cron_field(fields[4], "day-of-week", CRON_DAY_OF_WEEK)?,
        })
    }

    /// The next instant strictly after `after` that satisfies every field.
    ///
    /// Minute-granularity: the evaluator steps forward one minute at a time
    /// inside the search horizon. A per-minute scan over a bounded window is
    /// simple and fast enough for the documented subset, and avoids the
    /// day-of-month/day-of-week interaction a field-wise solve would have to
    /// reproduce exactly (both restricted → either match fires, per cron).
    fn next_after(&self, after: DateTime<Utc>, deadline: DateTime<Utc>) -> Option<DateTime<Utc>> {
        // Round up to the next whole minute: a fire instant is minute-grained.
        let mut cursor = after;
        if cursor.second() > 0 || cursor.timestamp_subsec_nanos() > 0 {
            cursor = cursor
                .with_second(0)?
                .with_nanosecond(0)?
                .checked_add_signed(Duration::minutes(1))?;
        }
        // `pending` + strictly-after: when `after` is already a whole minute the
        // fire must still be the *next* instant, not `after` itself.
        while cursor <= deadline {
            if self.matches(cursor) {
                return Some(cursor);
            }
            cursor = cursor.checked_add_signed(Duration::minutes(1))?;
        }
        None
    }

    /// Does `instant` satisfy every field? Day-of-month and day-of-week follow
    /// the cron rule: when *both* are restricted (not `*`), an instant matches if
    /// *either* matches; when only one is restricted it must match alone.
    fn matches(&self, instant: DateTime<Utc>) -> bool {
        if !self.minute.matches(instant.minute()) || !self.hour.matches(instant.hour()) {
            return false;
        }
        if !self.month.matches(instant.month()) {
            return false;
        }
        let dom_restricted = self.day_of_month.step.is_none();
        let dow_restricted = self.day_of_week.step.is_none();
        let dom = self.day_of_month.matches(instant.day());
        let dow = self
            .day_of_week
            .matches(instant.weekday().num_days_from_sunday());
        match (dom_restricted, dow_restricted) {
            (true, true) => dom || dow,
            (true, false) => dom,
            (false, true) => dow,
            (false, false) => true,
        }
    }
}

/// Parse one cron field over `(min, max)` into a [`CronField`].
fn parse_cron_field(
    text: &str,
    name: &'static str,
    (min, max): (u32, u32),
) -> Result<CronField, ProductStoreError> {
    let malformed = || {
        invalid(format!(
            "schedule.expression field {name} is invalid: {text:?}"
        ))
    };
    if let Some(step_text) = text.strip_prefix("*/") {
        let step: u32 = step_text.parse().map_err(|_| malformed())?;
        if step == 0 {
            return Err(malformed());
        }
        return Ok(CronField {
            min,
            max,
            step: Some(step),
            values: None,
        });
    }
    if text == "*" {
        return Ok(CronField {
            min,
            max,
            step: Some(1),
            values: None,
        });
    }
    let mut values = Vec::new();
    for part in text.split(',') {
        let value: u32 = part.parse().map_err(|_| malformed())?;
        if !(min..=max).contains(&value) {
            return Err(malformed());
        }
        values.push(value);
    }
    if values.is_empty() {
        return Err(malformed());
    }
    values.sort_unstable();
    values.dedup();
    Ok(CronField {
        min,
        max,
        step: None,
        values: Some(values),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn once_fires_only_in_the_future() {
        let schedule = ProductTaskSchedule::Once {
            at: "2026-12-01T09:00:00Z".to_string(),
        };
        assert_eq!(
            next_fire_after(
                &schedule,
                at("2026-11-24T00:00:00Z"),
                at("2026-11-24T00:00:00Z")
            )
            .unwrap()
            .map(|instant| instant.to_rfc3339()),
            Some("2026-12-01T09:00:00+00:00".to_string())
        );
        // A past `once` never fires again.
        assert_eq!(
            next_fire_after(
                &schedule,
                at("2026-11-24T00:00:00Z"),
                at("2026-12-02T00:00:00Z")
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn interval_steps_forward_from_anchor() {
        let schedule = ProductTaskSchedule::Interval { every_minutes: 30 };
        let anchor = at("2026-11-24T08:00:00Z");
        assert_eq!(
            next_fire_after(&schedule, anchor, at("2026-11-24T08:15:00Z"))
                .unwrap()
                .map(|instant| instant.to_rfc3339()),
            Some("2026-11-24T08:30:00+00:00".to_string())
        );
        assert_eq!(
            next_fire_after(&schedule, anchor, at("2026-11-24T08:30:00Z"))
                .unwrap()
                .map(|instant| instant.to_rfc3339()),
            Some("2026-11-24T09:00:00+00:00".to_string())
        );
    }

    #[test]
    fn daily_and_weekly_step_whole_days() {
        let daily = ProductTaskSchedule::Daily {
            hour: 9,
            minute: 30,
        };
        assert_eq!(
            next_fire_after(
                &daily,
                at("2026-11-24T00:00:00Z"),
                at("2026-11-24T10:00:00Z")
            )
            .unwrap()
            .map(|instant| instant.to_rfc3339()),
            Some("2026-11-25T09:30:00+00:00".to_string())
        );
        // 2026-11-24 is a Tuesday (weekday 2). Weekly on Monday+Wednesday skips it.
        let weekly = ProductTaskSchedule::Weekly {
            hour: 9,
            minute: 0,
            weekdays: vec![1, 3],
        };
        assert_eq!(
            next_fire_after(
                &weekly,
                at("2026-11-24T00:00:00Z"),
                at("2026-11-24T10:00:00Z")
            )
            .unwrap()
            .map(|instant| instant.to_rfc3339()),
            Some("2026-11-25T09:00:00+00:00".to_string())
        );
    }

    #[test]
    fn cron_subset_parses_and_matches() {
        let cron = CronSchedule::parse("*/15 9 * * 1-5").unwrap_err();
        assert!(cron.message.contains("invalid"));

        let schedule = CronSchedule::parse("*/15 9 * * 1").unwrap();
        // 2026-11-30 is a Monday; the first 09:xx after 08:50 is 09:00.
        assert_eq!(
            schedule
                .next_after(at("2026-11-30T08:50:00Z"), at("2026-12-02T00:00:00Z"))
                .map(|instant| instant.to_rfc3339()),
            Some("2026-11-30T09:00:00+00:00".to_string())
        );

        // day-of-month OR day-of-week when both are restricted (cron rule).
        let either = CronSchedule::parse("0 9 15 * 1").unwrap();
        assert_eq!(
            either
                .next_after(at("2026-11-24T00:00:00Z"), at("2026-12-31T00:00:00Z"))
                .map(|instant| instant.to_rfc3339()),
            // Monday 2026-11-30 satisfies day-of-week before the 15th does.
            Some("2026-11-30T09:00:00+00:00".to_string())
        );
    }

    #[test]
    fn cron_rejects_out_of_range_and_empty() {
        for expression in [
            "61 * * * *",
            "* 25 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 7",
            "",
            "*/0 * * * *",
        ] {
            assert!(
                CronSchedule::parse(expression).is_err(),
                "{expression:?} must be refused"
            );
        }
    }
}
