/* periods.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Report periods (design: docs/architecture.md, "Reports engine"): consecutive date
// ranges from the earliest transaction to today, laid out once per report
// cycle in use (a sidebar scope picks its cycle, see `reports::scope`).
//
// - From salary to salary (the default): a period starts on the booking
//   date of each salary (a pending one counts as arrived), so it always
//   shows the last salary and what was spent since. A salary that is late
//   keeps the current period open; 20 days after its expected date an
//   estimated period starts there, and stays once it arrives (so past
//   periods look as they did then). Before the first salary the pay-day
//   rule's dates start periods, also marked as estimated.
// - Calendar months, or months starting on a fixed day (1 to 28).
//
// At most the newest `MAX_PERIODS` periods, like the balance history.

use super::model::PeriodMode;
use super::salary::{add_months, banking_day_on_or_after, month_day, PayDay, SalaryAnchor};
use crate::Date;

/// Most periods kept (the newest).
pub const MAX_PERIODS: usize = 600;
/// Days after its expected date until a late salary's period starts
/// anyway (estimated).
const OVERDUE_GRACE_DAYS: i64 = 20;
/// A salary fewer days after the one before is early, or an extra.
const EARLY_DAYS: i64 = 20;

/// A calendar month.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Month {
    pub year: i32,
    /// 1 to 12.
    pub month: u32,
}

/// What starts a [`Period`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodStart {
    /// The salary in this transaction arrived (`pending`: not booked yet).
    SalaryArrived { transaction: u64, pending: bool },
    /// A salary was due by the pay-day rule but none arrived (or the
    /// period lies before the first known salary).
    Estimated,
    /// The first of a month.
    Calendar,
    /// The fixed start day of a month.
    FixedDay,
}

/// One report period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    pub start: Date,
    /// Inclusive. For the current period, its expected end, at least
    /// today.
    pub end: Date,
    pub start_kind: PeriodStart,
    /// The month holding most of its days (on a tie the earlier one), to
    /// name it ("November" for 28 October to 27 November).
    pub label_month: Month,
}

impl Period {
    /// How many days it has.
    pub fn days(&self) -> i64 {
        self.start.days_until(self.end) + 1
    }

    pub fn contains(&self, date: Date) -> bool {
        (self.start..=self.end).contains(&date)
    }
}

/// When the next salary is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NextSalary {
    pub expected: Date,
    /// The expected date has passed without a salary.
    pub overdue: bool,
}

/// The periods, oldest first (the last one is current, holding today),
/// and in salary mode when the next salary is due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PeriodPlan {
    pub periods: Vec<Period>,
    pub next_salary: Option<NextSalary>,
    /// The period after the current one, as far as it can be told. While
    /// the salary is late, it starts on the day it is assumed for.
    pub next: Period,
}

/// The periods from `earliest` (at most `today`) to `today` in `mode`;
/// `salary` is the anchor and its pay-day rule, without which salary mode
/// falls back to calendar months.
pub(crate) fn build(
    mode: PeriodMode,
    salary: Option<(&SalaryAnchor, PayDay)>,
    earliest: Date,
    today: Date,
) -> PeriodPlan {
    let earliest = earliest.min(today);
    if mode == PeriodMode::Salary {
        if let Some(plan) = salary.and_then(|(anchor, pay_day)| salary_periods(anchor, pay_day, earliest, today)) {
            return plan;
        }
    }
    let (day, kind) = match mode {
        PeriodMode::FixedDay(day) => (u32::from(day.clamp(1, 28)), PeriodStart::FixedDay),
        PeriodMode::Salary | PeriodMode::CalendarMonth => (1, PeriodStart::Calendar),
    };
    monthly_periods(day, kind, earliest, today)
}

/// Periods starting on day `day` (1 to 28) of every month.
fn monthly_periods(day: u32, kind: PeriodStart, earliest: Date, today: Date) -> PeriodPlan {
    let on_or_before = |date: Date| {
        let candidate = month_day(i64::from(date.year()), date.month(), day);
        if candidate <= date {
            candidate
        } else {
            let (year, month) = add_months(i64::from(date.year()), date.month(), -1);
            month_day(year, month, day)
        }
    };
    let last = on_or_before(today);
    let mut first = on_or_before(earliest);
    let oldest_kept = {
        let (year, month) = add_months(i64::from(last.year()), last.month(), -(MAX_PERIODS as i64 - 1));
        month_day(year, month, day)
    };
    first = first.max(oldest_kept);

    let mut boundaries = Vec::new();
    let mut month = (i64::from(first.year()), first.month());
    loop {
        let start = month_day(month.0, month.1, day);
        if start > last || boundaries.len() >= MAX_PERIODS {
            break;
        }
        boundaries.push((start, kind));
        month = add_months(month.0, month.1, 1);
    }
    let (year, month) = add_months(i64::from(last.year()), last.month(), 1);
    let next = month_day(year, month, day);
    let (year, month) = add_months(year, month, 1);
    let next = period(next, month_day(year, month, day).add_days(-1), kind);
    PeriodPlan { periods: periods_from(boundaries, next.start.add_days(-1)), next_salary: None, next }
}

/// Periods from salary to salary; `None` if the anchor has no salary up
/// to `today`.
fn salary_periods(anchor: &SalaryAnchor, pay_day: PayDay, earliest: Date, today: Date) -> Option<PeriodPlan> {
    let mut salaries: Vec<_> = anchor.payments.iter().filter(|p| p.date <= today).collect();
    // A salary soon after the one before (a 13th one in November) starts no
    // period while the regular one is still due: it may be an extra, judged
    // once that arrives. One paid early in December starts its period.
    if let [.., before, last] = salaries.as_slice() {
        let early = before.date.days_until(last.date) < EARLY_DAYS && last.date.month() != 12;
        if early && today < pay_day.next_after(before.date) {
            salaries.pop();
        }
    }
    let first = salaries.first()?;
    let mut boundaries: Vec<(Date, PeriodStart)> = Vec::new();

    // Before the first salary, back to the earliest transaction.
    let mut cursor = first.date;
    while cursor > earliest && boundaries.len() < MAX_PERIODS {
        let previous = pay_day.previous_before(cursor);
        if previous >= cursor {
            break;
        }
        boundaries.push((previous, PeriodStart::Estimated));
        cursor = previous;
    }
    boundaries.reverse();

    // Between two salaries and after the latest: estimated starts where a
    // salary was overdue by the grace period, exactly as the periods
    // looked on the day the next salary arrived (or look today).
    let mut next_expected = None;
    for (index, salary) in salaries.iter().enumerate() {
        boundaries.push((
            salary.date,
            PeriodStart::SalaryArrived { transaction: salary.transaction, pending: salary.pending },
        ));
        let until = salaries.get(index + 1).map_or(today, |next| next.date);
        next_expected = Some(add_overdue(&mut boundaries, pay_day, salary.date, until));
    }
    let expected = next_expected?;
    let next_salary = NextSalary { expected, overdue: today > expected };
    let current_end = expected.add_days(-1).max(today);
    let start = assumed_salary_day(expected, today);
    let following = [expected, start].into_iter().map(|day| pay_day.next_after(day)).find(|day| *day > start);
    let next = period(start, following?.add_days(-1), PeriodStart::Estimated);
    Some(PeriodPlan { periods: periods_from(boundaries, current_end), next_salary: Some(next_salary), next })
}

fn period(start: Date, end: Date, start_kind: PeriodStart) -> Period {
    Period { start, end, start_kind, label_month: label_month(start, end) }
}

/// The day a salary due on `expected` is counted on, as of `today`: its own
/// if that is still to come, else the next banking day.
fn assumed_salary_day(expected: Date, today: Date) -> Date {
    if expected > today {
        expected
    } else {
        banking_day_on_or_after(today.add_days(1))
    }
}

/// Adds an estimated start at each pay day after the salary paid on
/// `paid` that is overdue by [`OVERDUE_GRACE_DAYS`] on `until`; returns
/// the first pay day not added (the next salary expected).
fn add_overdue(boundaries: &mut Vec<(Date, PeriodStart)>, pay_day: PayDay, paid: Date, until: Date) -> Date {
    let mut expected = pay_day.next_after(paid);
    for _ in 0..MAX_PERIODS {
        if expected.add_days(OVERDUE_GRACE_DAYS) > until {
            break;
        }
        boundaries.push((expected, PeriodStart::Estimated));
        expected = pay_day.next_after(expected);
    }
    expected
}

/// Consecutive periods starting at `boundaries` (by date; a later
/// duplicate date is dropped), the newest [`MAX_PERIODS`]; the last ends
/// on `current_end` (or its start, if earlier).
fn periods_from(mut boundaries: Vec<(Date, PeriodStart)>, current_end: Date) -> Vec<Period> {
    boundaries.dedup_by_key(|(date, _)| *date);
    let skip = boundaries.len().saturating_sub(MAX_PERIODS);
    let boundaries = &boundaries[skip..];
    boundaries
        .iter()
        .enumerate()
        .map(|(index, &(start, start_kind))| {
            let end = match boundaries.get(index + 1) {
                Some(&(next, _)) => next.add_days(-1),
                None => current_end.max(start),
            };
            period(start, end, start_kind)
        })
        .collect()
}

/// The month holding most days of `start..=end`; on a tie the earliest.
pub(crate) fn label_month(start: Date, end: Date) -> Month {
    let mut best = (Month { year: start.year(), month: start.month() }, 0);
    let mut month = (i64::from(start.year()), start.month());
    // A period spans a few months; the bound only guards odd input.
    for _ in 0..=MAX_PERIODS {
        let first = month_day(month.0, month.1, 1);
        if first > end {
            break;
        }
        let last = month_day(month.0, month.1, 31);
        let days = first.max(start).days_until(last.min(end)) + 1;
        if days > best.1 {
            best = (Month { year: first.year(), month: first.month() }, days);
        }
        month = add_months(month.0, month.1, 1);
    }
    best.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::salary::{SalaryPayment, Shift};

    fn date(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    fn month(year: i32, month: u32) -> Month {
        Month { year, month }
    }

    #[test]
    fn the_label_is_the_month_with_most_days() {
        assert_eq!(label_month(date(2026, 10, 28), date(2026, 11, 27)), month(2026, 11));
        assert_eq!(label_month(date(2026, 10, 15), date(2026, 11, 13)), month(2026, 10), "17 vs. 13 days");
        // 30 Nov to 30 Dec: 1 day vs. 30 days.
        assert_eq!(label_month(date(2026, 11, 30), date(2026, 12, 30)), month(2026, 12));
        // 16 days each: the earlier month.
        assert_eq!(label_month(date(2026, 1, 16), date(2026, 2, 16)), month(2026, 1));
        assert_eq!(label_month(date(2026, 12, 20), date(2027, 1, 18)), month(2027, 1), "over the new year");
        assert_eq!(label_month(date(2026, 5, 1), date(2026, 5, 1)), month(2026, 5));
    }

    #[test]
    fn calendar_months_run_from_the_earliest_transaction_to_today() {
        let plan = build(PeriodMode::CalendarMonth, None, date(2026, 1, 20), date(2026, 3, 5));
        let starts: Vec<Date> = plan.periods.iter().map(|p| p.start).collect();
        assert_eq!(starts, [date(2026, 1, 1), date(2026, 2, 1), date(2026, 3, 1)]);
        assert_eq!(plan.periods[1].end, date(2026, 2, 28));
        assert_eq!(plan.periods[2].end, date(2026, 3, 31), "the current month to its end");
        assert!(plan.periods.iter().all(|p| p.start_kind == PeriodStart::Calendar));
        assert_eq!(plan.next_salary, None);
    }

    #[test]
    fn fixed_day_periods_start_on_that_day() {
        let plan = build(PeriodMode::FixedDay(15), None, date(2024, 2, 10), date(2024, 4, 15));
        let ranges: Vec<(Date, Date)> = plan.periods.iter().map(|p| (p.start, p.end)).collect();
        assert_eq!(
            ranges,
            [
                (date(2024, 1, 15), date(2024, 2, 14)),
                (date(2024, 2, 15), date(2024, 3, 14)),
                (date(2024, 3, 15), date(2024, 4, 14)),
                (date(2024, 4, 15), date(2024, 5, 14)),
            ]
        );
        assert!(plan.periods.iter().all(|p| p.start_kind == PeriodStart::FixedDay));
        assert_eq!(plan.periods[0].label_month, month(2024, 1), "17 days of January, 14 of February");
    }

    #[test]
    fn salary_mode_without_a_salary_falls_back_to_calendar_months() {
        let plan = build(PeriodMode::Salary, None, date(2026, 3, 3), date(2026, 3, 9));
        assert_eq!(plan.periods.len(), 1);
        assert_eq!(plan.periods[0].start_kind, PeriodStart::Calendar);
    }

    #[test]
    fn at_most_600_periods_the_newest() {
        let plan = build(PeriodMode::CalendarMonth, None, Date::MIN, date(2026, 11, 17));
        assert_eq!(plan.periods.len(), MAX_PERIODS);
        assert_eq!(plan.periods.last().unwrap().start, date(2026, 11, 1));
        assert_eq!(plan.periods[0].start, date(1976, 12, 1));

        let anchor = SalaryAnchor {
            candidate: 0,
            confirmed: true,
            payments: vec![SalaryPayment { transaction: 1, date: date(2026, 10, 30), pending: false }],
        };
        let pay_day = PayDay::DayOfMonth { day: 31, shift: Shift::Earlier };
        let plan = build(PeriodMode::Salary, Some((&anchor, pay_day)), Date::MIN, date(2026, 11, 17));
        assert_eq!(plan.periods.len(), MAX_PERIODS);
        assert_eq!(plan.periods.last().unwrap().start, date(2026, 10, 30));
        for pair in plan.periods.windows(2) {
            assert_eq!(pair[0].end.add_days(1), pair[1].start, "consecutive");
        }
    }

    #[test]
    fn an_empty_history_has_one_period_holding_today() {
        let today = date(2026, 2, 28);
        for mode in [PeriodMode::Salary, PeriodMode::CalendarMonth, PeriodMode::FixedDay(28)] {
            let plan = build(mode, None, today, today);
            assert_eq!(plan.periods.len(), 1, "{mode:?}");
            assert!(plan.periods[0].contains(today), "{mode:?}");
        }
    }
}
