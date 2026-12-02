//! Editable scheduling fields, calendar projection, and checked local-time resolution.

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeDelta, TimeZone, Timelike};
use muxdock_core::scheduled_input::MAX_REPEAT_SENDS;
use muxdock_ui::i18n::tr;
use muxdock_ui::scheduled_input::{
    CalendarDate, CalendarView, DelayUnit, RepeatEnd, ScheduleFrequency, ScheduleTimeView,
    TimeAction, TimeField, TimeMode,
};

/// A local date and 24-hour time being edited, with its calendar popup.
struct DateTimeDraft {
    date: NaiveDate,
    hour: String,
    minute: String,
    calendar_month: NaiveDate,
    calendar_open: bool,
}

impl DateTimeDraft {
    fn new(date: NaiveDate, hour: &str) -> Self {
        Self {
            date,
            hour: hour.into(),
            minute: "00".into(),
            calendar_month: date.with_day(1).unwrap_or(date),
            calendar_open: false,
        }
    }

    /// A draft showing an existing local time, for editing a task.
    fn at(time: &DateTime<Local>) -> Self {
        let mut draft = Self::new(time.date_naive(), &format!("{:02}", time.hour()));
        draft.minute = format!("{:02}", time.minute());
        draft
    }

    fn set_date(&mut self, date: NaiveDate) {
        self.date = date;
        self.calendar_month = date.with_day(1).unwrap_or(date);
        self.calendar_open = false;
    }

    /// Invalid, nonexistent and ambiguous local times stay editable errors.
    fn resolve<Tz: TimeZone>(&self, zone: &Tz) -> Result<DateTime<Tz>, &'static str> {
        let hour = self
            .hour
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|value| *value < 24)
            .ok_or("Enter an hour from 0 to 23")?;
        let minute = self
            .minute
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|value| *value < 60)
            .ok_or("Enter a minute from 0 to 59")?;
        let local = self
            .date
            .and_hms_opt(hour, minute, 0)
            .ok_or("Choose a valid date and time")?;
        match zone.from_local_datetime(&local) {
            chrono::LocalResult::Single(time) => Ok(time),
            chrono::LocalResult::Ambiguous(_, _) => {
                Err("That time occurs twice; choose another time")
            }
            chrono::LocalResult::None => Err("That local time does not exist"),
        }
    }

    fn calendar(&self, today: NaiveDate) -> Option<CalendarView> {
        self.calendar_open.then(|| {
            let mut days =
                vec![None; self.calendar_month.weekday().num_days_from_monday() as usize];
            let mut date = self.calendar_month;
            while date.month() == self.calendar_month.month() {
                days.push(Some(calendar_date(date)));
                let Some(next) = date.succ_opt() else { break };
                date = next;
            }
            CalendarView {
                month_label: self.calendar_month.format("%Y-%m").to_string(),
                days,
                selected: calendar_date(self.date),
                today: calendar_date(today),
            }
        })
    }
}

/// How a repeating plan is bounded: a number of sends and/or an end time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RepeatLimit {
    pub max_sends: Option<u64>,
    pub until_ms: Option<i64>,
}

pub struct ScheduleTimeForm {
    frequency: ScheduleFrequency,
    interval: String,
    interval_unit: DelayUnit,
    immediately: bool,
    end: RepeatEnd,
    count: String,
    /// Repeat end time; independent from the one-shot time draft.
    until: DateTimeDraft,
    mode: TimeMode,
    delay: String,
    unit: DelayUnit,
    at: DateTimeDraft,
}

impl ScheduleTimeForm {
    pub fn new(now: DateTime<Local>) -> Self {
        let today = now.date_naive();
        let tomorrow = today.succ_opt().unwrap_or(today);
        Self {
            frequency: ScheduleFrequency::Once,
            interval: "3".into(),
            interval_unit: DelayUnit::Hours,
            immediately: false,
            end: RepeatEnd::Never,
            count: "5".into(),
            until: DateTimeDraft::new(tomorrow, "08"),
            mode: TimeMode::Delay,
            delay: "30".into(),
            unit: DelayUnit::Minutes,
            at: DateTimeDraft::new(tomorrow, "02"),
        }
    }

    /// The fields of an existing task, for editing it (ADR-0251). A one-shot
    /// shows its time as a set time; a plan shows its cadence and its end.
    pub fn for_schedule(
        schedule: &muxdock_core::scheduled_input::ScheduledInput,
        now: DateTime<Local>,
    ) -> Self {
        let mut form = Self::new(now);
        let local = |ms: i64| Local.timestamp_millis_opt(ms).single();
        let Some(repeat) = &schedule.repeat else {
            if let Some(due) = local(schedule.due_at_ms) {
                form.mode = TimeMode::AtTime;
                form.at = DateTimeDraft::at(&due);
            }
            return form;
        };
        form.frequency = ScheduleFrequency::Repeat;
        let (quantity, unit) = if repeat.interval_ms % 3_600_000 == 0 {
            (repeat.interval_ms / 3_600_000, DelayUnit::Hours)
        } else {
            (repeat.interval_ms / 60_000, DelayUnit::Minutes)
        };
        form.interval = quantity.to_string();
        form.interval_unit = unit;
        if let Some(max) = repeat.max_sends {
            form.end = RepeatEnd::AfterCount;
            form.count = max.to_string();
        } else if let Some(until) = repeat.until_ms.and_then(local) {
            form.end = RepeatEnd::AtTime;
            form.until = DateTimeDraft::at(&until);
        }
        form
    }

    /// The draft the shared date/time controls edit: the one-shot time for
    /// `Once`, the end time for `Repeat`.
    fn date_draft_mut(&mut self) -> &mut DateTimeDraft {
        if self.frequency == ScheduleFrequency::Repeat {
            &mut self.until
        } else {
            &mut self.at
        }
    }

    fn date_draft(&self) -> &DateTimeDraft {
        if self.frequency == ScheduleFrequency::Repeat {
            &self.until
        } else {
            &self.at
        }
    }

    pub fn apply(&mut self, action: TimeAction, today: NaiveDate) {
        match action {
            TimeAction::Frequency(frequency) => {
                self.frequency = frequency;
                self.at.calendar_open = false;
                self.until.calendar_open = false;
            }
            TimeAction::RepeatEnd(end) => {
                self.end = end;
                self.until.calendar_open = false;
            }
            TimeAction::RepeatImmediately(value) => self.immediately = value,
            TimeAction::RepeatPreset(minutes) => {
                self.frequency = ScheduleFrequency::Repeat;
                self.interval_unit = if minutes.is_multiple_of(60) {
                    DelayUnit::Hours
                } else {
                    DelayUnit::Minutes
                };
                self.interval = if self.interval_unit == DelayUnit::Hours {
                    minutes / 60
                } else {
                    minutes
                }
                .to_string();
                self.at.calendar_open = false;
            }
            TimeAction::Mode(mode) => {
                self.mode = mode;
                self.at.calendar_open = false;
            }
            TimeAction::Unit(unit) => {
                if self.frequency == ScheduleFrequency::Repeat {
                    self.interval_unit = unit;
                } else {
                    self.unit = unit;
                }
            }
            TimeAction::Draft(field, value) => *self.field_mut(field) = value,
            TimeAction::Step(field, delta) => {
                let (min, max, default) = match field {
                    TimeField::Delay => (1, 10_080, 30),
                    TimeField::Interval => (1, 10_080, 3),
                    TimeField::Count => (1, 999, 5),
                    TimeField::Hour => (0, 23, 2),
                    TimeField::Minute => (0, 59, 0),
                };
                let value = self.field_mut(field).parse::<i32>().unwrap_or(default);
                let next = value.saturating_add(delta).clamp(min, max);
                *self.field_mut(field) = if matches!(
                    field,
                    TimeField::Delay | TimeField::Interval | TimeField::Count
                ) {
                    next.to_string()
                } else {
                    format!("{next:02}")
                };
            }
            TimeAction::DelayPreset(minutes) => {
                self.mode = TimeMode::Delay;
                self.unit = DelayUnit::Minutes;
                self.delay = minutes.to_string();
                self.at.calendar_open = false;
            }
            TimeAction::TomorrowAtTwo => {
                self.mode = TimeMode::AtTime;
                self.at.set_date(today.succ_opt().unwrap_or(today));
                "02".clone_into(&mut self.at.hour);
                "00".clone_into(&mut self.at.minute);
            }
            TimeAction::Today => self.date_draft_mut().set_date(today),
            TimeAction::Tomorrow => self
                .date_draft_mut()
                .set_date(today.succ_opt().unwrap_or(today)),
            TimeAction::ToggleCalendar => {
                let draft = self.date_draft_mut();
                draft.calendar_open = !draft.calendar_open;
            }
            TimeAction::ShiftMonth(delta) => {
                let draft = self.date_draft_mut();
                let shifted = if delta < 0 {
                    draft
                        .calendar_month
                        .checked_sub_months(chrono::Months::new(delta.unsigned_abs()))
                } else {
                    draft
                        .calendar_month
                        .checked_add_months(chrono::Months::new(delta.unsigned_abs()))
                };
                if let Some(month) = shifted {
                    draft.calendar_month = month;
                }
            }
            TimeAction::SelectDate(date) => {
                if let Some(date) = NaiveDate::from_ymd_opt(date.year, date.month, date.day) {
                    self.date_draft_mut().set_date(date);
                }
            }
        }
    }

    fn field_mut(&mut self, field: TimeField) -> &mut String {
        match field {
            TimeField::Delay => &mut self.delay,
            TimeField::Hour => &mut self.date_draft_mut().hour,
            TimeField::Minute => &mut self.date_draft_mut().minute,
            TimeField::Interval => &mut self.interval,
            TimeField::Count => &mut self.count,
        }
    }

    /// Relative times are resolved from the supplied clock, never a second
    /// implicit clock read. Invalid/ambiguous local times remain editable.
    pub fn resolve<Tz: TimeZone>(&self, now: &DateTime<Tz>) -> Result<DateTime<Tz>, &'static str> {
        if let Some(interval) = self.repeat_interval_ms()? {
            return if self.immediately {
                Ok(now.clone())
            } else {
                now.clone()
                    .checked_add_signed(TimeDelta::milliseconds(interval))
                    .ok_or("Choose a shorter delay")
            };
        }
        match self.mode {
            TimeMode::Delay => {
                let quantity = self
                    .delay
                    .trim()
                    .parse::<i64>()
                    .ok()
                    .filter(|value| (1..=10_080).contains(value))
                    .ok_or("Enter a delay between 1 and 10080")?;
                let seconds = match self.unit {
                    DelayUnit::Minutes => quantity.checked_mul(60),
                    DelayUnit::Hours => quantity.checked_mul(3_600),
                }
                .ok_or("Choose a shorter delay")?;
                now.clone()
                    .checked_add_signed(TimeDelta::seconds(seconds))
                    .ok_or("Choose a shorter delay")
            }
            TimeMode::AtTime => {
                let due = self.at.resolve(&now.timezone())?;
                (due > *now).then_some(due).ok_or("Choose a future time")
            }
        }
    }

    /// The end condition of a repeating plan whose first send `resolve`
    /// derives from the same `now`. One-shot and unbounded plans have none.
    pub fn repeat_limit<Tz: TimeZone>(
        &self,
        now: &DateTime<Tz>,
    ) -> Result<RepeatLimit, &'static str> {
        if self.frequency == ScheduleFrequency::Once {
            return Ok(RepeatLimit::default());
        }
        match self.end {
            RepeatEnd::Never => Ok(RepeatLimit::default()),
            RepeatEnd::AfterCount => self
                .count
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|value| (1..=MAX_REPEAT_SENDS).contains(value))
                .map(|max| RepeatLimit {
                    max_sends: Some(max),
                    until_ms: None,
                })
                .ok_or("Enter a number of sends between 1 and 999"),
            RepeatEnd::AtTime => {
                let until = self.until.resolve(&now.timezone())?;
                if until < self.resolve(now)? {
                    return Err("The end time must be after the first send");
                }
                Ok(RepeatLimit {
                    max_sends: None,
                    until_ms: Some(until.timestamp_millis()),
                })
            }
        }
    }

    /// Where a bounded plan ends if no round is skipped.
    fn repeat_end_summary(&self, now: &DateTime<Local>) -> Option<String> {
        let interval = self.repeat_interval_ms().ok()??;
        let first = self.resolve(now).ok()?.timestamp_millis();
        let limit = self.repeat_limit(now).ok()?;
        let local = |ms: i64| {
            Local
                .timestamp_millis_opt(ms)
                .single()
                .map(|time| time.format("%Y-%m-%d %H:%M").to_string())
        };
        if let Some(max) = limit.max_sends {
            let rounds = i64::try_from(max).ok()?.checked_sub(1)?;
            let last = first.checked_add(rounds.checked_mul(interval)?)?;
            return Some(format!(
                "{} {max} · {} {}",
                tr("Sends:"),
                tr("Last send around:"),
                local(last)?
            ));
        }
        let until = limit.until_ms?;
        let rounds = until.checked_sub(first)? / interval + 1;
        Some(format!(
            "{} {rounds} · {} {}",
            tr("Sends, at most:"),
            tr("Ends at:"),
            local(until)?
        ))
    }

    pub fn view(&self, now: &DateTime<Local>) -> ScheduleTimeView {
        let today = now.date_naive();
        let resolved = self.resolve(now);
        let draft = self.date_draft();
        // The end-time calendar belongs to the "At a set time" end choice.
        let date_fields_shown = match self.frequency {
            ScheduleFrequency::Once => true,
            ScheduleFrequency::Repeat => self.end == RepeatEnd::AtTime,
        };
        ScheduleTimeView {
            frequency: self.frequency,
            repeat_interval: self.interval.clone(),
            repeat_unit: self.interval_unit,
            repeat_immediately: self.immediately,
            repeat_end: self.end,
            repeat_count: self.count.clone(),
            repeat_end_summary: self.repeat_end_summary(now),
            mode: self.mode,
            delay: self.delay.clone(),
            unit: self.unit,
            date_label: draft.date.format("%Y-%m-%d").to_string(),
            date: calendar_date(draft.date),
            tomorrow: calendar_date(today.succ_opt().unwrap_or(today)),
            hour: draft.hour.clone(),
            minute: draft.minute.clone(),
            calendar: date_fields_shown.then(|| draft.calendar(today)).flatten(),
            resolved_label: resolved
                .as_ref()
                .ok()
                .map(|due| due.format("%Y-%m-%d %H:%M · UTC%:z").to_string()),
            error: resolved
                .err()
                .or_else(|| self.repeat_limit(now).err())
                .map(str::to_owned),
        }
    }

    pub fn repeat_interval_ms(&self) -> Result<Option<i64>, &'static str> {
        if self.frequency == ScheduleFrequency::Once {
            return Ok(None);
        }
        let quantity = self
            .interval
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|value| (1..=10_080).contains(value))
            .ok_or("Enter a repeat interval between 1 and 10080")?;
        let factor = if self.interval_unit == DelayUnit::Hours {
            3_600_000
        } else {
            60_000
        };
        quantity
            .checked_mul(factor)
            .map(Some)
            .ok_or("Choose a shorter delay")
    }
}

fn calendar_date(date: NaiveDate) -> CalendarDate {
    CalendarDate {
        year: date.year(),
        month: date.month(),
        day: date.day(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use chrono::Timelike;

    fn clock() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 10, 7, 23, 45, 0).unwrap()
    }

    #[test]
    fn delay_uses_supplied_clock_and_crosses_midnight() {
        let now = clock();
        let form = ScheduleTimeForm::new(now);
        let due = form.resolve(&now).unwrap();
        assert_eq!(due - now, TimeDelta::minutes(30));
        assert_eq!(due.date_naive(), now.date_naive().succ_opt().unwrap());
    }

    #[test]
    fn quick_preset_sets_tomorrow_at_two_without_text_syntax() {
        let now = clock();
        let mut form = ScheduleTimeForm::new(now);
        form.apply(TimeAction::TomorrowAtTwo, now.date_naive());
        let due = form.resolve(&now).unwrap();
        assert_eq!(due.date_naive(), now.date_naive().succ_opt().unwrap());
        assert_eq!((due.hour(), due.minute()), (2, 0));
    }

    #[test]
    fn incomplete_drafts_are_preserved_and_invalid_fields_do_not_schedule() {
        let now = clock();
        let mut form = ScheduleTimeForm::new(now);
        form.apply(
            TimeAction::Draft(TimeField::Delay, String::new()),
            now.date_naive(),
        );
        assert!(form.resolve(&now).is_err());
        assert!(form.view(&now).delay.is_empty());
        form.apply(TimeAction::TomorrowAtTwo, now.date_naive());
        form.apply(
            TimeAction::Draft(TimeField::Hour, "24".into()),
            now.date_naive(),
        );
        assert!(form.resolve(&now).is_err());
        form.apply(
            TimeAction::Draft(TimeField::Hour, "02".into()),
            now.date_naive(),
        );
        form.apply(
            TimeAction::Draft(TimeField::Minute, "60".into()),
            now.date_naive(),
        );
        assert!(form.resolve(&now).is_err());
    }

    #[test]
    fn calendar_handles_leap_year_and_changing_months() {
        let now = clock();
        let mut form = ScheduleTimeForm::new(now);
        form.apply(
            TimeAction::SelectDate(CalendarDate {
                year: 2028,
                month: 2,
                day: 29,
            }),
            now.date_naive(),
        );
        form.apply(TimeAction::ToggleCalendar, now.date_naive());
        let view = form.view(&now);
        let calendar = view.calendar.unwrap();
        assert_eq!(calendar.days.iter().flatten().count(), 29);
        assert_eq!(calendar.days.iter().position(Option::is_some), Some(1));
        form.apply(TimeAction::ShiftMonth(-2), now.date_naive());
        assert_eq!(
            form.at.calendar_month,
            NaiveDate::from_ymd_opt(2027, 12, 1).unwrap()
        );
    }

    #[test]
    fn unit_changes_and_steppers_are_checked() {
        let now = clock();
        let mut form = ScheduleTimeForm::new(now);
        form.apply(TimeAction::DelayPreset(60), now.date_naive());
        assert_eq!(form.resolve(&now).unwrap() - now, TimeDelta::hours(1));
        form.apply(
            TimeAction::Draft(TimeField::Delay, "2".into()),
            now.date_naive(),
        );
        form.apply(TimeAction::Unit(DelayUnit::Hours), now.date_naive());
        assert_eq!(form.resolve(&now).unwrap() - now, TimeDelta::hours(2));
        form.apply(TimeAction::TomorrowAtTwo, now.date_naive());
        form.apply(TimeAction::Step(TimeField::Hour, -20), now.date_naive());
        assert_eq!(form.at.hour, "00");
        form.apply(TimeAction::Step(TimeField::Minute, 100), now.date_naive());
        assert_eq!(form.at.minute, "59");
    }

    #[test]
    fn past_absolute_time_is_not_silently_moved_to_tomorrow() {
        let now = clock();
        let mut form = ScheduleTimeForm::new(now);
        form.apply(TimeAction::TomorrowAtTwo, now.date_naive());
        form.apply(TimeAction::Today, now.date_naive());
        form.apply(
            TimeAction::Draft(TimeField::Hour, "00".into()),
            now.date_naive(),
        );
        assert!(form.resolve(&now).is_err());
    }

    #[test]
    fn preset_selection_tracks_equivalent_units_and_manual_edits() {
        let now = clock();
        let mut form = ScheduleTimeForm::new(now);
        assert!(
            form.view(&now)
                .is_preset_selected(&TimeAction::DelayPreset(30))
        );
        form.apply(TimeAction::Unit(DelayUnit::Hours), now.date_naive());
        form.apply(
            TimeAction::Draft(TimeField::Delay, "1".into()),
            now.date_naive(),
        );
        assert!(
            form.view(&now)
                .is_preset_selected(&TimeAction::DelayPreset(60))
        );
        assert!(
            !form
                .view(&now)
                .is_preset_selected(&TimeAction::DelayPreset(30))
        );
        form.apply(
            TimeAction::Draft(TimeField::Delay, String::new()),
            now.date_naive(),
        );
        assert!(
            !form
                .view(&now)
                .is_preset_selected(&TimeAction::DelayPreset(60))
        );
    }

    #[test]
    fn tomorrow_preset_selection_crosses_year_and_clears_on_time_edit() {
        let now = Local.with_ymd_and_hms(2026, 12, 31, 23, 45, 0).unwrap();
        let mut form = ScheduleTimeForm::new(now);
        form.apply(TimeAction::TomorrowAtTwo, now.date_naive());
        assert!(
            form.view(&now)
                .is_preset_selected(&TimeAction::TomorrowAtTwo)
        );
        assert_eq!(
            form.view(&now).tomorrow,
            CalendarDate {
                year: 2027,
                month: 1,
                day: 1
            }
        );
        form.apply(TimeAction::Step(TimeField::Minute, 1), now.date_naive());
        assert!(
            !form
                .view(&now)
                .is_preset_selected(&TimeAction::TomorrowAtTwo)
        );
        form.apply(TimeAction::DelayPreset(30), now.date_naive());
        assert!(
            !form
                .view(&now)
                .is_preset_selected(&TimeAction::TomorrowAtTwo)
        );
    }

    #[test]
    fn repeat_defaults_to_three_hours_and_can_send_first_round_immediately() {
        let now = clock();
        let mut form = ScheduleTimeForm::new(now);
        form.apply(
            TimeAction::Frequency(ScheduleFrequency::Repeat),
            now.date_naive(),
        );
        assert_eq!(form.repeat_interval_ms().unwrap(), Some(3 * 3_600_000));
        assert_eq!(form.resolve(&now).unwrap() - now, TimeDelta::hours(3));
        assert!(
            form.view(&now)
                .is_preset_selected(&TimeAction::RepeatPreset(180))
        );
        form.apply(TimeAction::RepeatImmediately(true), now.date_naive());
        assert_eq!(form.resolve(&now).unwrap(), now);
        form.apply(
            TimeAction::Draft(TimeField::Interval, String::new()),
            now.date_naive(),
        );
        assert!(form.resolve(&now).is_err());
        assert!(form.view(&now).repeat_interval.is_empty());
    }

    #[test]
    fn repeat_unit_changes_are_checked_and_frequency_switch_preserves_both_drafts() {
        let now = clock();
        let mut form = ScheduleTimeForm::new(now);
        form.apply(TimeAction::RepeatPreset(60), now.date_naive());
        assert_eq!(form.repeat_interval_ms().unwrap(), Some(3_600_000));
        form.apply(TimeAction::Unit(DelayUnit::Minutes), now.date_naive());
        assert_eq!(form.repeat_interval_ms().unwrap(), Some(60_000));
        form.apply(
            TimeAction::Draft(TimeField::Interval, "45".into()),
            now.date_naive(),
        );
        form.apply(
            TimeAction::Frequency(ScheduleFrequency::Once),
            now.date_naive(),
        );
        assert_eq!(form.resolve(&now).unwrap() - now, TimeDelta::minutes(30));
        assert_eq!(form.repeat_interval_ms().unwrap(), None);
        form.apply(
            TimeAction::Frequency(ScheduleFrequency::Repeat),
            now.date_naive(),
        );
        assert_eq!(form.resolve(&now).unwrap() - now, TimeDelta::minutes(45));
        form.apply(TimeAction::Step(TimeField::Interval, -99), now.date_naive());
        assert_eq!(form.view(&now).repeat_interval, "1");
    }

    #[test]
    fn editing_fills_the_form_from_the_task() {
        let now = clock();
        let due = now + TimeDelta::minutes(90);
        let mut one_shot = muxdock_core::scheduled_input::ScheduledInput::new(
            "id".into(),
            0,
            "token".into(),
            "claude".into(),
            "label".into(),
            "text".into(),
            true,
            true,
            due.timestamp_millis(),
            now.timestamp_millis(),
        );
        let form = ScheduleTimeForm::for_schedule(&one_shot, now);
        let shown = form.resolve(&now).unwrap();
        assert_eq!(
            shown.format("%F %H:%M").to_string(),
            due.format("%F %H:%M").to_string()
        );
        assert_eq!(form.repeat_interval_ms(), Ok(None));

        one_shot.set_repeat(90 * 60_000).unwrap();
        one_shot.limit_repeat(Some(4), None).unwrap();
        let form = ScheduleTimeForm::for_schedule(&one_shot, now);
        assert_eq!(form.repeat_interval_ms(), Ok(Some(90 * 60_000)));
        assert_eq!(
            form.repeat_limit(&now).unwrap(),
            RepeatLimit {
                max_sends: Some(4),
                until_ms: None
            }
        );
    }

    fn repeat_form(now: DateTime<Local>) -> ScheduleTimeForm {
        let mut form = ScheduleTimeForm::new(now);
        form.apply(TimeAction::RepeatPreset(60), now.date_naive());
        form
    }

    #[test]
    fn repeat_ends_never_by_default_and_once_has_no_limit() {
        let now = clock();
        let mut form = ScheduleTimeForm::new(now);
        assert_eq!(form.repeat_limit(&now).unwrap(), RepeatLimit::default());
        form.apply(
            TimeAction::RepeatEnd(RepeatEnd::AfterCount),
            now.date_naive(),
        );
        // The end choice applies to repeat plans only.
        assert_eq!(form.repeat_limit(&now).unwrap(), RepeatLimit::default());
        form.apply(
            TimeAction::Frequency(ScheduleFrequency::Repeat),
            now.date_naive(),
        );
        form.apply(TimeAction::RepeatEnd(RepeatEnd::Never), now.date_naive());
        assert_eq!(form.repeat_limit(&now).unwrap(), RepeatLimit::default());
        assert!(form.view(&now).repeat_end_summary.is_none());
    }

    #[test]
    fn count_limit_is_checked_and_summarised() {
        let now = clock();
        let mut form = repeat_form(now);
        form.apply(
            TimeAction::RepeatEnd(RepeatEnd::AfterCount),
            now.date_naive(),
        );
        assert_eq!(form.repeat_limit(&now).unwrap().max_sends, Some(5));
        let view = form.view(&now);
        assert_eq!(view.repeat_count, "5");
        // First send at 00:45 tomorrow, then hourly: the fifth is at 04:45.
        assert!(
            view.repeat_end_summary
                .unwrap()
                .ends_with("2026-10-08 04:45")
        );
        form.apply(TimeAction::Step(TimeField::Count, -99), now.date_naive());
        assert_eq!(form.repeat_limit(&now).unwrap().max_sends, Some(1));
        form.apply(
            TimeAction::Draft(TimeField::Count, "1000".into()),
            now.date_naive(),
        );
        assert!(form.repeat_limit(&now).is_err());
        assert!(form.view(&now).error.is_some());
        form.apply(
            TimeAction::Draft(TimeField::Count, String::new()),
            now.date_naive(),
        );
        assert!(form.view(&now).repeat_count.is_empty());
        assert!(form.view(&now).error.is_some());
    }

    #[test]
    fn end_time_has_its_own_draft_and_must_follow_the_first_send() {
        let now = clock();
        let mut form = repeat_form(now);
        form.apply(TimeAction::RepeatEnd(RepeatEnd::AtTime), now.date_naive());
        // Default end: tomorrow 08:00, which leaves 8 hourly sends from 00:45.
        let limit = form.repeat_limit(&now).unwrap();
        let until = Local.timestamp_millis_opt(limit.until_ms.unwrap()).unwrap();
        assert_eq!(until.date_naive(), now.date_naive().succ_opt().unwrap());
        assert_eq!((until.hour(), until.minute()), (8, 0));
        let summary = form.view(&now).repeat_end_summary.unwrap();
        assert!(summary.contains(" 8 · "), "{summary}");
        // Editing the end time leaves the one-shot time untouched.
        form.apply(TimeAction::Today, now.date_naive());
        form.apply(
            TimeAction::Draft(TimeField::Hour, "23".into()),
            now.date_naive(),
        );
        assert_eq!(form.view(&now).hour, "23");
        assert_eq!(form.at.hour, "02");
        assert_eq!(
            form.repeat_limit(&now).unwrap_err(),
            "The end time must be after the first send"
        );
        form.apply(TimeAction::RepeatImmediately(true), now.date_naive());
        form.apply(
            TimeAction::Draft(TimeField::Minute, "50".into()),
            now.date_naive(),
        );
        assert!(form.repeat_limit(&now).is_ok());
        form.apply(TimeAction::ToggleCalendar, now.date_naive());
        assert!(form.view(&now).calendar.is_some());
        form.apply(
            TimeAction::Frequency(ScheduleFrequency::Once),
            now.date_naive(),
        );
        let once = form.view(&now);
        assert!(once.calendar.is_none());
        assert_eq!(once.hour, "02");
    }
}
