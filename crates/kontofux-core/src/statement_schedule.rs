/* statement_schedule.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! When an account's electronic statements are fetched with a sync: the
//! schedule the user chose, the last attempt, and whether a fetch is due.
//!
//! Only calendar days are compared, so the time of day, daylight saving and
//! the number of syncs on a day make no difference. A day the app wasn't
//! used is made up for by the next sync, once, however many were missed.
//!
//! The types are part of the on-disk format, like those in `crate::model`.

use serde::{Deserialize, Serialize};

use crate::Date;

/// A day of the week.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Weekday {
    /// From Monday on, as ISO 8601 counts them.
    pub const ALL: [Weekday; 7] = [
        Weekday::Monday,
        Weekday::Tuesday,
        Weekday::Wednesday,
        Weekday::Thursday,
        Weekday::Friday,
        Weekday::Saturday,
        Weekday::Sunday,
    ];

    /// The weekday of `date`.
    pub fn of(date: Date) -> Weekday {
        // `Date::weekday` counts from 1 to 7.
        Self::ALL[(date.weekday() as usize).saturating_sub(1) % Self::ALL.len()]
    }
}

/// How often an account's statements are fetched. The numbers are limited
/// where they are used, so a file with others in it does no harm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StatementSchedule {
    /// Every so many days after the last fetch, 1 (daily) to
    /// [`Self::MAX_DAYS`].
    EveryDays(u8),
    /// On this day of every week.
    Weekly(Weekday),
    /// On this day of every month, 1 to 31; a shorter month's last day
    /// where it has no such day.
    Monthly(u8),
}

impl StatementSchedule {
    /// The most days of [`Self::EveryDays`].
    pub const MAX_DAYS: u8 = 30;

    /// The first scheduled day after a fetch on `last`.
    fn next_after(self, last: Date) -> Date {
        match self {
            StatementSchedule::EveryDays(days) => last.add_days(i64::from(days.clamp(1, Self::MAX_DAYS))),
            StatementSchedule::Weekly(weekday) => {
                (1..=7).map(|days| last.add_days(days)).find(|day| Weekday::of(*day) == weekday).unwrap_or(last)
            }
            StatementSchedule::Monthly(day) => {
                let this_month = day_in_month(last, day);
                if this_month > last {
                    this_month
                } else {
                    let next_month = last.add_days(i64::from(last.days_in_month() - last.day()) + 1);
                    day_in_month(next_month, day)
                }
            }
        }
    }
}

/// The given day of `date`'s month, or the month's last one if it is
/// shorter.
fn day_in_month(date: Date, day: u8) -> Date {
    let day = u32::from(day).clamp(1, date.days_in_month());
    Date::new(date.year(), date.month(), day).unwrap_or(date)
}

/// How an attempt to fetch an account's statements ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StatementOutcome {
    /// The bank answered, with or without new statements.
    Done,
    /// The bank answered with an error.
    Failed,
    /// The bank asked for a TAN, which a scheduled fetch doesn't enter.
    NeedsTan,
}

/// The last attempt to fetch an account's statements, by a sync or by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatementAttempt {
    /// The local day it started on.
    pub day: Date,
    pub outcome: StatementOutcome,
}

/// The automatic fetching of a linked account's statements.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatementFetch {
    /// `None`: only fetched by hand (the default).
    pub schedule: Option<StatementSchedule>,
    pub last: Option<StatementAttempt>,
}

impl StatementFetch {
    /// Whether a sync on the local day `today` fetches the statements.
    pub fn is_due(&self, today: Date) -> bool {
        self.next_due(today).is_some_and(|day| day <= today)
    }

    /// The first day from `today` on at which a sync fetches the
    /// statements; `None` without a schedule, or while it is paused because
    /// the bank asked for a TAN (until a fetch by hand succeeds).
    pub fn next_due(&self, today: Date) -> Option<Date> {
        let schedule = self.schedule?;
        let Some(last) = self.last else {
            return Some(today);
        };
        let next = match last.outcome {
            StatementOutcome::NeedsTan => return None,
            // The clock was wrong: without this, nothing would be fetched
            // until that day. One day is a journey to another time zone.
            _ if last.day > today.add_days(1) => today,
            StatementOutcome::Failed => last.day.add_days(1),
            StatementOutcome::Done => schedule.next_after(last.day),
        };
        Some(next.max(today))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    fn fetched(schedule: StatementSchedule, last: Date, outcome: StatementOutcome) -> StatementFetch {
        StatementFetch { schedule: Some(schedule), last: Some(StatementAttempt { day: last, outcome }) }
    }

    fn done(schedule: StatementSchedule, last: Date) -> StatementFetch {
        fetched(schedule, last, StatementOutcome::Done)
    }

    const DAILY: StatementSchedule = StatementSchedule::EveryDays(1);
    const MONDAYS: StatementSchedule = StatementSchedule::Weekly(Weekday::Monday);

    #[test]
    fn weekdays_are_those_of_the_calendar() {
        // 14 December 2026 is a Monday.
        for (offset, weekday) in (0..).zip(Weekday::ALL) {
            assert_eq!(Weekday::of(day(2026, 12, 14).add_days(offset)), weekday);
        }
    }

    #[test]
    fn nothing_is_due_without_a_schedule() {
        let today = day(2026, 12, 17);
        let by_hand = StatementFetch {
            schedule: None,
            last: Some(StatementAttempt { day: day(2020, 1, 1), outcome: StatementOutcome::Done }),
        };
        for fetch in [StatementFetch::default(), by_hand] {
            assert!(!fetch.is_due(today));
            assert_eq!(fetch.next_due(today), None);
        }
    }

    #[test]
    fn the_first_sync_after_switching_it_on_fetches() {
        for schedule in [DAILY, MONDAYS, StatementSchedule::Monthly(1)] {
            let fetch = StatementFetch { schedule: Some(schedule), last: None };
            assert!(fetch.is_due(day(2026, 12, 17)), "{schedule:?}");
        }
    }

    /// (schedule, last fetch, the day before it is due again, that day).
    #[test]
    fn a_schedule_is_due_again_from_its_next_day_on() {
        let monthly = StatementSchedule::Monthly;
        let cases = [
            (DAILY, day(2026, 12, 17), day(2026, 12, 18)),
            (StatementSchedule::EveryDays(3), day(2026, 12, 30), day(2027, 1, 2)),
            (MONDAYS, day(2026, 12, 14), day(2026, 12, 21)),
            // Missed on Monday, made up for on Thursday: next from Monday.
            (MONDAYS, day(2026, 12, 17), day(2026, 12, 21)),
            (StatementSchedule::Weekly(Weekday::Sunday), day(2026, 12, 19), day(2026, 12, 20)),
            (monthly(5), day(2026, 12, 4), day(2026, 12, 5)),
            (monthly(5), day(2026, 12, 5), day(2027, 1, 5)),
            (monthly(31), day(2026, 3, 31), day(2026, 4, 30)),
            (monthly(31), day(2026, 4, 30), day(2026, 5, 31)),
            (monthly(31), day(2026, 1, 31), day(2026, 2, 28)),
            (monthly(31), day(2028, 1, 31), day(2028, 2, 29)),
            (monthly(29), day(2026, 2, 28), day(2026, 3, 29)),
        ];
        for (schedule, last, due) in cases {
            let fetch = done(schedule, last);
            let before = due.add_days(-1);
            assert!(!fetch.is_due(last), "{schedule:?} again on {last}");
            assert!(!fetch.is_due(before), "{schedule:?} after {last}: already on {before}");
            assert_eq!(fetch.next_due(before), Some(due), "{schedule:?} after {last}");
            assert!(fetch.is_due(due), "{schedule:?} after {last}: on {due}");
            assert!(fetch.is_due(due.add_days(60)), "{schedule:?} after {last}: not used for two months");
        }
    }

    #[test]
    fn a_failed_fetch_is_tried_again_on_the_next_day() {
        let last = day(2026, 12, 17);
        let fetch = fetched(StatementSchedule::Monthly(1), last, StatementOutcome::Failed);
        assert!(!fetch.is_due(last));
        assert_eq!(fetch.next_due(last), Some(day(2026, 12, 18)));
        assert!(fetch.is_due(day(2026, 12, 18)));
    }

    #[test]
    fn a_tan_request_pauses_the_schedule() {
        let last = day(2026, 12, 17);
        let fetch = fetched(DAILY, last, StatementOutcome::NeedsTan);
        for today in [day(2026, 12, 10), last, day(2027, 12, 17)] {
            assert!(!fetch.is_due(today), "on {today}");
            assert_eq!(fetch.next_due(today), None);
        }
    }

    #[test]
    fn a_last_attempt_in_the_future_does_not_stop_the_fetching() {
        let today = day(2026, 12, 17);
        for outcome in [StatementOutcome::Done, StatementOutcome::Failed] {
            // One day ahead is only another time zone: not fetched twice.
            assert!(!fetched(DAILY, day(2026, 12, 18), outcome).is_due(today));
            assert!(fetched(DAILY, day(2026, 12, 19), outcome).is_due(today));
            assert!(fetched(DAILY, Date::MAX, outcome).is_due(today));
        }
    }

    #[test]
    fn numbers_out_of_range_are_limited() {
        let last = day(2026, 12, 17);
        for (schedule, due) in [
            (StatementSchedule::EveryDays(0), day(2026, 12, 18)),
            (StatementSchedule::EveryDays(255), day(2027, 1, 16)),
            (StatementSchedule::Monthly(0), day(2027, 1, 1)),
            (StatementSchedule::Monthly(255), day(2026, 12, 31)),
        ] {
            assert_eq!(done(schedule, last).next_due(last), Some(due), "{schedule:?}");
        }
        assert!(done(MONDAYS, Date::MAX).is_due(Date::MAX), "nothing to add to the last date");
    }

    /// Two syncs a day for a leap year, every fetch successful.
    #[test]
    fn a_year_of_syncs_fetches_as_often_as_the_schedule_says() {
        let (first, days) = (day(2028, 1, 1), 366);
        for (schedule, expected) in [
            (DAILY, 366),
            (StatementSchedule::EveryDays(3), 122),
            // The first sync (a Saturday), then 52 Mondays.
            (MONDAYS, 53),
            // The first sync, then the 31st or last day of 12 months.
            (StatementSchedule::Monthly(31), 13),
            // The first sync is on the 1st.
            (StatementSchedule::Monthly(1), 12),
        ] {
            let mut fetch = StatementFetch { schedule: Some(schedule), last: None };
            let mut fetches = 0;
            for today in (0..days).flat_map(|offset| [first.add_days(offset); 2]) {
                if fetch.is_due(today) {
                    fetches += 1;
                    fetch.last = Some(StatementAttempt { day: today, outcome: StatementOutcome::Done });
                }
            }
            assert_eq!(fetches, expected, "{schedule:?}");
        }
    }

    /// What the tab announces is what the sync does: the first day from
    /// today on at which a fetch is due.
    #[test]
    fn the_next_day_is_the_first_one_due() {
        let today = day(2026, 2, 15);
        let schedules = [DAILY, StatementSchedule::EveryDays(9), MONDAYS, StatementSchedule::Monthly(30)];
        for schedule in schedules {
            for last in (-45..=1).map(|offset| today.add_days(offset)) {
                for outcome in [StatementOutcome::Done, StatementOutcome::Failed] {
                    let fetch = fetched(schedule, last, outcome);
                    let first = (0..).map(|offset| today.add_days(offset)).find(|day| fetch.is_due(*day));
                    assert_eq!(fetch.next_due(today), first, "{schedule:?}, {outcome:?} on {last}");
                }
            }
        }
    }
}
