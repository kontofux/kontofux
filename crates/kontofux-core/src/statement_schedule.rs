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

use crate::{Database, Date};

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
    /// The bank asked for a TAN (or an approval) for a sync's fetch, and the
    /// user skipped it: tried again on the next day, and no failure. (Before
    /// 0.0.7 was released, a sync declined such a TAN without asking;
    /// attempts kept from then count the same.)
    NeedsTan,
    /// The user declined to enter the PIN for a sync that only came for
    /// the statements: asked again on the next day, and no failure.
    Declined,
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
    /// On how many days fetching failed since it last succeeded (by a sync
    /// or by hand); from [`StatementFetch::FAILED_DAYS_TO_PAUSE`] on, syncs
    /// stop trying. A skipped TAN or declined PIN is no failure.
    pub failed_days: u8,
}

/// Why a sync doesn't fetch an account's statements although it has a
/// schedule, until a fetch by hand succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pause {
    /// Fetching failed on [`StatementFetch::FAILED_DAYS_TO_PAUSE`] days in a
    /// row (e.g. the bank refuses them every time).
    KeepsFailing,
}

impl StatementFetch {
    /// After this many days on which fetching failed, a sync no longer
    /// tries: a bank that keeps refusing would otherwise be asked, and
    /// reported, every day.
    pub const FAILED_DAYS_TO_PAUSE: u8 = 3;

    /// Why the schedule is paused, if it is.
    pub fn pause(&self) -> Option<Pause> {
        (self.last.is_some() && self.failed_days >= Self::FAILED_DAYS_TO_PAUSE).then_some(Pause::KeepsFailing)
    }

    /// Whether a sync on the local day `today` fetches the statements.
    pub fn is_due(&self, today: Date) -> bool {
        self.next_due(today).is_some_and(|day| day <= today)
    }

    /// The first day from `today` on at which a sync fetches the
    /// statements; `None` without a schedule, or while it is paused (see
    /// [`Self::pause`]; until a fetch by hand succeeds).
    pub fn next_due(&self, today: Date) -> Option<Date> {
        let schedule = self.schedule?;
        let Some(last) = self.last else {
            return Some(today);
        };
        if self.pause().is_some() {
            return None;
        }
        let next = match last.outcome {
            // The clock was wrong: without this, nothing would be fetched
            // until that day. One day is a journey to another time zone.
            _ if last.day > today.add_days(1) => today,
            StatementOutcome::Failed | StatementOutcome::Declined | StatementOutcome::NeedsTan => last.day.add_days(1),
            StatementOutcome::Done => schedule.next_after(last.day),
        };
        Some(next.max(today))
    }

    /// Takes note of `attempt`. A paused fetch stays so until one succeeds
    /// (by hand): that another one failed, or a TAN was skipped or a PIN
    /// declined, doesn't resume it. A failure counts once per day.
    fn record(&mut self, attempt: StatementAttempt) {
        let paused = self.pause().is_some();
        match attempt.outcome {
            StatementOutcome::Failed | StatementOutcome::Declined | StatementOutcome::NeedsTan if paused => return,
            StatementOutcome::Failed => {
                let failed_today =
                    self.last.is_some_and(|last| last.outcome == StatementOutcome::Failed && last.day == attempt.day);
                if !failed_today {
                    self.failed_days = self.failed_days.saturating_add(1);
                }
            }
            StatementOutcome::Done => self.failed_days = 0,
            StatementOutcome::NeedsTan | StatementOutcome::Declined => {}
        }
        self.last = Some(attempt);
    }
}

impl Database {
    /// Sets when the statements of `account_id` are fetched with a sync
    /// (`None`: only by hand). Whether that changed anything: not for an
    /// account without a link to a bank.
    pub fn set_statement_schedule(&mut self, account_id: u64, schedule: Option<StatementSchedule>) -> bool {
        let Some(link) = self.account_links.iter_mut().find(|link| link.account_id == account_id) else {
            return false;
        };
        std::mem::replace(&mut link.statement_fetch.schedule, schedule) != schedule
    }

    /// Keeps that the statements of `account_id` were fetched, or were to
    /// be; nothing if it isn't linked to a bank any more.
    pub fn record_statement_attempt(&mut self, account_id: u64, attempt: StatementAttempt) {
        if let Some(link) = self.account_links.iter_mut().find(|link| link.account_id == account_id) {
            link.statement_fetch.record(attempt);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    fn fetched(schedule: StatementSchedule, last: Date, outcome: StatementOutcome) -> StatementFetch {
        StatementFetch { schedule: Some(schedule), last: Some(StatementAttempt { day: last, outcome }), failed_days: 0 }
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
            failed_days: 0,
        };
        for fetch in [StatementFetch::default(), by_hand] {
            assert!(!fetch.is_due(today));
            assert_eq!(fetch.next_due(today), None);
        }
    }

    #[test]
    fn the_first_sync_after_switching_it_on_fetches() {
        for schedule in [DAILY, MONDAYS, StatementSchedule::Monthly(1)] {
            let fetch = StatementFetch { schedule: Some(schedule), last: None, failed_days: 0 };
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

    /// The user skipped the TAN the bank asked for: tried again on the next
    /// day with a sync, whatever the schedule, and no failure. So is an
    /// attempt kept from before, when a sync declined the TAN itself and
    /// paused the schedule until a fetch by hand.
    #[test]
    fn a_skipped_tan_is_asked_again_on_the_next_day() {
        let last = day(2026, 12, 17);
        let mut fetch = fetched(StatementSchedule::Monthly(1), last, StatementOutcome::NeedsTan);
        assert_eq!((fetch.pause(), fetch.is_due(last)), (None, false));
        assert_eq!(fetch.next_due(last), Some(last.add_days(1)));
        assert!(fetch.is_due(day(2027, 12, 17)), "never paused for good");

        fetch.failed_days = 2;
        fetch.record(StatementAttempt { day: last.add_days(1), outcome: StatementOutcome::NeedsTan });
        assert_eq!((fetch.failed_days, fetch.pause()), (2, None), "neither a failure nor a success");
    }

    /// What a file written by a development build of 0.0.7 holds: its
    /// skipped (formerly declined) TAN no longer pauses the schedule.
    #[test]
    fn a_kept_tan_demand_of_the_stored_format_is_due_the_next_day() {
        let sample = crate::schema::tests::sample_database();
        let fetch = sample
            .account_links
            .iter()
            .map(|link| link.statement_fetch)
            .find(|fetch| fetch.last.is_some_and(|last| last.outcome == StatementOutcome::NeedsTan))
            .expect("the sample keeps one");
        let last = fetch.last.unwrap().day;
        assert_eq!(fetch.pause(), None);
        assert_eq!(fetch.next_due(last), Some(last.add_days(1)));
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

    /// A bank that keeps refusing isn't asked (and reported) every day.
    #[test]
    fn failures_on_three_days_pause_the_schedule_until_one_succeeds() {
        let first = day(2026, 12, 15);
        let mut fetch = StatementFetch { schedule: Some(DAILY), ..StatementFetch::default() };
        let attempt = |day, outcome| StatementAttempt { day, outcome };

        fetch.record(attempt(first, StatementOutcome::Failed));
        fetch.record(attempt(first, StatementOutcome::Failed));
        fetch.record(attempt(first.add_days(1), StatementOutcome::Failed));
        assert_eq!((fetch.failed_days, fetch.pause()), (2, None), "a day counts once");
        assert!(fetch.is_due(first.add_days(2)));

        fetch.record(attempt(first.add_days(2), StatementOutcome::Failed));
        assert_eq!(fetch.pause(), Some(Pause::KeepsFailing));
        assert_eq!(fetch.next_due(first.add_days(30)), None);
        fetch.record(attempt(first.add_days(3), StatementOutcome::Declined));
        assert_eq!(fetch.pause(), Some(Pause::KeepsFailing), "a declined PIN resumes nothing");
        fetch.record(attempt(first.add_days(3), StatementOutcome::NeedsTan));
        assert_eq!(fetch.pause(), Some(Pause::KeepsFailing), "nor does a skipped TAN");
        assert_eq!(
            fetch.last,
            Some(attempt(first.add_days(2), StatementOutcome::Failed)),
            "the failure stays the last"
        );

        fetch.record(attempt(first.add_days(4), StatementOutcome::Done));
        assert_eq!((fetch.failed_days, fetch.pause()), (0, None));
        assert_eq!(fetch.next_due(first.add_days(4)), Some(first.add_days(5)));
    }

    /// A success in between starts the count anew.
    #[test]
    fn only_failed_days_without_a_success_between_them_count() {
        let first = day(2026, 12, 15);
        let mut fetch = StatementFetch { schedule: Some(DAILY), ..StatementFetch::default() };
        for (offset, outcome) in [
            (0, StatementOutcome::Failed),
            (1, StatementOutcome::Failed),
            (2, StatementOutcome::Done),
            (3, StatementOutcome::Failed),
        ] {
            fetch.record(StatementAttempt { day: first.add_days(offset), outcome });
        }
        assert_eq!((fetch.failed_days, fetch.pause()), (1, None));
    }

    /// The user declined the PIN of a sync that came only for the
    /// statements: not again that day, but on the next.
    #[test]
    fn a_declined_pin_is_asked_again_on_the_next_day_only() {
        let today = day(2026, 12, 17);
        let fetch = fetched(StatementSchedule::Monthly(1), today, StatementOutcome::Declined);
        assert!(!fetch.is_due(today));
        assert_eq!(fetch.next_due(today), Some(today.add_days(1)));
        assert_eq!((fetch.failed_days, fetch.pause()), (0, None));
    }

    #[test]
    fn a_failed_fetch_by_hand_does_not_resume_a_paused_schedule() {
        let today = day(2026, 12, 17);
        let mut fetch = fetched(DAILY, day(2026, 12, 1), StatementOutcome::Failed);
        fetch.failed_days = StatementFetch::FAILED_DAYS_TO_PAUSE;

        fetch.record(StatementAttempt { day: today, outcome: StatementOutcome::Failed });
        assert_eq!(fetch.next_due(today.add_days(1)), None, "still paused");

        fetch.record(StatementAttempt { day: today, outcome: StatementOutcome::Done });
        assert_eq!(fetch.next_due(today), Some(today.add_days(1)), "resumed, and fetched today already");
    }

    #[test]
    fn a_schedule_and_its_attempts_belong_to_a_link() {
        let mut db = Database::default();
        let zero = crate::Money::zero(crate::Currency::EUR);
        let account = db.add_account("Bank", "Giro".into(), crate::AccountType::Checking, zero);
        assert!(!db.set_statement_schedule(account, Some(DAILY)), "not linked to a bank");
        let kind = crate::ConnectionKind::FinTsPinTan(crate::FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.example.com/".into(),
            user_id: "login".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let connection = db.add_bank_connection("Bank".into(), kind, crate::BackendId::new("fake").unwrap(), None);
        db.link_bank_accounts(connection, &[(Default::default(), crate::LinkDecision::Link(account))]).unwrap();

        assert!(db.set_statement_schedule(account, Some(DAILY)));
        assert!(!db.set_statement_schedule(account, Some(DAILY)), "nothing changed");
        let attempt = StatementAttempt { day: day(2026, 12, 17), outcome: StatementOutcome::Done };
        db.record_statement_attempt(account, attempt);
        assert!(db.set_statement_schedule(account, Some(MONDAYS)));

        let fetch = db.account_link(account).unwrap().statement_fetch;
        assert_eq!(
            fetch,
            StatementFetch { schedule: Some(MONDAYS), last: Some(attempt), failed_days: 0 },
            "the last attempt stays"
        );
        db.record_statement_attempt(account + 1, attempt);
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
            let mut fetch = StatementFetch { schedule: Some(schedule), last: None, failed_days: 0 };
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
                for outcome in [StatementOutcome::Done, StatementOutcome::Failed, StatementOutcome::NeedsTan] {
                    let fetch = fetched(schedule, last, outcome);
                    let first = (0..).map(|offset| today.add_days(offset)).find(|day| fetch.is_due(*day));
                    assert_eq!(fetch.next_due(today), first, "{schedule:?}, {outcome:?} on {last}");
                }
            }
        }
    }
}
