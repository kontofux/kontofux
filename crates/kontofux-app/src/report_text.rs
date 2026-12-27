/* report_text.rs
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

// The words of the Reports tab, free of GTK so they can be tested: period
// titles, amounts, percentages, comparisons with earlier periods, the pay
// day in words, the salary hints, budgets, category trends, recurring
// payments, the forecast, and warnings (badges and "Needs Attention").
// The wording is neutral: spending is never judged, warnings say what to
// look at, and the forecast says how sure it is.

use crate::i18n::{gettext, ngettext};
use std::collections::HashMap;

use kontofux_core::reports::{
    AheadPayment, AlertLevel, AmountKind, Attention, Average, BudgetPace, BudgetStatus, Cadence, CategoryLine,
    CategoryTrendPoint, Direction, DuePayment, Forecast, LineKind, NextSalary, Pace, PayDay, Period, PeriodMode,
    PeriodReport, PeriodStart, PriceChange, RecurringReport, RecurringSeries, SalaryAnalysis, SeriesStatus, Shift,
    Shortfall, SuggestionReason, TransferCounterpart, TransferFound, TransferSuggestion, TrendPoint, Usual,
    UsualAmount, MAX_USUAL_PERIODS, MIN_USUAL_PERIODS,
};
use kontofux_core::{Database, Date, Money, NumberFormat, Settings};

use crate::dates;
use crate::development::Development;
use crate::i18n;
use crate::iban_text::{IbanText, Piece};

/// Changes within this many thousandths of what is usual read as "about as
/// usual".
const USUAL_PERMILLE: i128 = 50;

/// An amount with its currency, e.g. "1.234,56 €".
pub fn money_text(settings: Settings, amount: Money) -> String {
    format!("{} {}", settings.format_money(amount), i18n::currency_symbol(amount.currency().as_str()))
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// A percentage given in thousandths: whole percent from 10 % on, one
/// decimal below, e.g. "14 %" or "4,5 %".
pub fn percent_text(permille: i32, format: NumberFormat) -> String {
    let value = if permille == 0 || permille.unsigned_abs() >= 100 {
        // Half away from zero.
        let whole = (i64::from(permille) + if permille < 0 { -5 } else { 5 }) / 10;
        format.format_fixed(whole, 0)
    } else {
        format.format_fixed(i64::from(permille), 1)
    };
    // Translators: a percentage, e.g. "14%"; German "{percent} %".
    gettext("{percent}%").replace("{percent}", &value)
}

/// How an amount compares with what is usual or average.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    /// Within 5 % of it.
    Alike,
    /// Above it by this many thousandths.
    More(i32),
    /// Below it by this many thousandths.
    Less(i32),
}

impl Comparison {
    /// `None` without a `basis` above zero.
    fn of(amount: Money, basis: Money) -> Option<Comparison> {
        let basis_minor = i128::from(basis.minor());
        if basis_minor <= 0 || basis.currency() != amount.currency() {
            return None;
        }
        let difference = (i128::from(amount.minor()) - basis_minor) * 1000 / basis_minor;
        let permille = i32::try_from(difference.abs()).unwrap_or(i32::MAX);
        Some(if difference.abs() < USUAL_PERMILLE {
            Comparison::Alike
        } else if difference > 0 {
            Comparison::More(permille)
        } else {
            Comparison::Less(permille)
        })
    }

    /// Compared with what is usual, e.g. "18 % more than usual".
    pub fn usual_text(self, format: NumberFormat) -> String {
        match self {
            Comparison::Alike => gettext("about as usual"),
            Comparison::More(permille) => {
                // Translators: {percent} e.g. "18 %".
                gettext("{percent} more than usual").replace("{percent}", &percent_text(permille, format))
            }
            Comparison::Less(permille) => {
                gettext("{percent} less than usual").replace("{percent}", &percent_text(permille, format))
            }
        }
    }
}

/// How the income of `report`'s period compares with the usual; `None`
/// while the period runs (like is only compared with like) or too little
/// is known.
pub fn income_comparison(report: &PeriodReport) -> Option<Comparison> {
    let usual = report.usual.filter(|_| !report.is_current)?;
    Comparison::of(report.income, usual.income.amount)
}

/// How the spending of `report`'s period compares with the usual, like
/// [`income_comparison`].
pub fn spending_comparison(report: &PeriodReport) -> Option<Comparison> {
    let usual = report.usual.filter(|_| !report.is_current)?;
    Comparison::of(report.spending, usual.spending.amount)
}

/// How a category's `amount` compares with its average, e.g. "18 % above
/// the average of 12 periods".
fn average_comparison_text(amount: Money, average: Average, format: NumberFormat) -> Option<String> {
    let text =
        match Comparison::of(amount, average.amount)? {
            Comparison::Alike => gettext("about the average of {n} periods"),
            // Translators: {percent} e.g. "18 %", {n} a number from 3 on.
            Comparison::More(permille) => gettext("{percent} above the average of {n} periods")
                .replace("{percent}", &percent_text(permille, format)),
            Comparison::Less(permille) => gettext("{percent} below the average of {n} periods")
                .replace("{percent}", &percent_text(permille, format)),
        };
    Some(text.replace("{n}", &average.periods.to_string()))
}

/// A day with its abbreviated month and, if `with_year`, the year, e.g.
/// "28 Oct" or "28 Oct 2025".
fn short_date(date: Date, with_year: bool) -> String {
    if with_year {
        // Translators: a date with the abbreviated month, e.g. "28 Oct 2025"
        // (German: "{day}. {month} {year}").
        gettext("{day} {month} {year}")
            .replace("{day}", &date.day().to_string())
            .replace("{month}", &i18n::month_abbr(date.month()))
            .replace("{year}", &date.year().to_string())
    } else {
        dates::format_short_day(date)
    }
}

/// A day with its abbreviated month, the year only if it isn't `today`'s,
/// e.g. "3 Dec" or "3 Jan 2027".
pub fn day_text(date: Date, today: Date) -> String {
    short_date(date, date.year() != today.year())
}

/// A range of days, the year only where it isn't `today`'s, e.g. "28 Oct –
/// 27 Nov" or "28 Dec 2025 – 27 Jan 2026".
pub(crate) fn date_range(start: Date, end: Date, today: Date) -> String {
    let (start_text, end_text) = if start.year() != end.year() {
        (short_date(start, true), short_date(end, true))
    } else {
        (short_date(start, false), short_date(end, end.year() != today.year()))
    };
    // Translators: a range of days, e.g. "28 Oct – 27 Nov".
    gettext("{start} – {end}").replace("{start}", &start_text).replace("{end}", &end_text)
}

/// A period's title: a calendar month's name, else its days.
pub fn period_title(period: &Period, today: Date) -> String {
    let whole_month = period.start.day() == 1
        && period.start.month() == period.end.month()
        && period.start.year() == period.end.year()
        && period.end.day() == period.end.days_in_month();
    if period.start_kind == PeriodStart::Calendar && whole_month {
        dates::format_month(period.start.year(), period.start.month())
    } else {
        date_range(period.start, period.end, today)
    }
}

/// What kind of period it is, e.g. "Salary period".
fn period_kind(period: &Period) -> String {
    match period.start_kind {
        PeriodStart::SalaryArrived { .. } => gettext("Salary period"),
        PeriodStart::Estimated => gettext("Salary period, estimated start"),
        PeriodStart::Calendar => gettext("Calendar month"),
        PeriodStart::FixedDay => gettext("Monthly period"),
    }
}

/// A period's subtitle: its kind and how many days it has, or for the
/// current one, how many are left, e.g. "Salary period · 11 days left".
pub fn period_subtitle(period: &Period, is_current: bool, today: Date, next: Option<NextSalary>) -> String {
    let kind = period_kind(period);
    let detail = if !is_current {
        let days = period.days().max(0) as usize;
        ngettext("{n} day", "{n} days", count(days)).replace("{n}", &days.to_string())
    } else if next.is_some_and(|next| next.overdue) {
        gettext("until your next salary")
    } else {
        let left = today.days_until(period.end).max(0) as usize;
        if left == 0 {
            gettext("last day")
        } else {
            ngettext("{n} day left", "{n} days left", count(left)).replace("{n}", &left.to_string())
        }
    };
    // Translators: a period's kind and length, e.g. "Salary period · 11
    // days left".
    gettext("{kind} · {detail}").replace("{kind}", &kind).replace("{detail}", &detail)
}

/// When a salary arrives, in words, e.g. "on the last banking day of the
/// month".
pub fn pay_day_text(pay_day: PayDay) -> String {
    match pay_day {
        PayDay::DayOfMonth { day: 31, shift: Shift::Earlier } | PayDay::BusinessDayBeforeEnd(1) => {
            gettext("on the last banking day of the month")
        }
        PayDay::DayOfMonth { day, shift: Shift::Earlier } => {
            // Translators: {day} is a day of the month, e.g. "15".
            gettext("on day {day} of the month or the banking day before").replace("{day}", &day.to_string())
        }
        PayDay::DayOfMonth { day, shift: Shift::Later } => {
            // Translators: {day} is a day of the month, e.g. "15".
            gettext("on day {day} of the month or the next banking day").replace("{day}", &day.to_string())
        }
        PayDay::BusinessDayFromStart(n) => match n {
            0 | 1 => gettext("on the first banking day of the month"),
            2 => gettext("on the second banking day of the month"),
            3 => gettext("on the third banking day of the month"),
            4 => gettext("on the fourth banking day of the month"),
            _ => gettext("on the fifth banking day of the month"),
        },
        PayDay::BusinessDayBeforeEnd(n) => match n {
            0 | 1 => gettext("on the last banking day of the month"),
            2 => gettext("on the second-to-last banking day of the month"),
            3 => gettext("on the third-to-last banking day of the month"),
            4 => gettext("on the fourth-to-last banking day of the month"),
            _ => gettext("on the fifth-to-last banking day of the month"),
        },
        PayDay::Approximate { median_day } => {
            // Translators: {day} is a day of the month, e.g. "27".
            gettext("around day {day} of the month").replace("{day}", &median_day.to_string())
        }
    }
}

/// What the salary hint above a report says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SalaryHint {
    /// Periods follow a detected salary the user hasn't confirmed.
    Unconfirmed { payer: String, pay_day: PayDay },
    /// No salary was found: calendar months.
    NoneFound,
    /// The confirmed payer hasn't paid in the last 18 months.
    ConfirmedMissing,
    /// The current period's salary is late.
    Overdue { expected: Date },
}

/// The hint to show above the report of a period, if any: only in salary
/// mode; lateness only on the current period.
pub fn salary_hint(
    mode: PeriodMode,
    salary: &SalaryAnalysis,
    next: Option<NextSalary>,
    viewing_current: bool,
) -> Option<SalaryHint> {
    if mode != PeriodMode::Salary {
        return None;
    }
    if salary.confirmed_missing {
        return Some(SalaryHint::ConfirmedMissing);
    }
    let Some(anchor) = salary.anchor.as_ref() else {
        return Some(SalaryHint::NoneFound);
    };
    if let Some(next) = next.filter(|next| next.overdue && viewing_current) {
        return Some(SalaryHint::Overdue { expected: next.expected });
    }
    let candidate = salary.candidates.get(anchor.candidate)?;
    (!anchor.confirmed).then(|| SalaryHint::Unconfirmed { payer: candidate.name.clone(), pay_day: candidate.pay_day })
}

impl SalaryHint {
    pub fn text(&self) -> String {
        match self {
            SalaryHint::Unconfirmed { payer, pay_day } => {
                // Translators: {payer} e.g. "ACME GmbH", {pay_day} e.g. "on
                // the last banking day of the month".
                gettext("Periods start when your salary from “{payer}” arrives, usually {pay_day}.")
                    .replace("{payer}", payer)
                    .replace("{pay_day}", &pay_day_text(*pay_day))
            }
            SalaryHint::NoneFound => gettext("No regular salary found, so periods follow calendar months."),
            SalaryHint::ConfirmedMissing => {
                gettext("The salary you chose hasn’t arrived in the last 18 months, so periods follow calendar months.")
            }
            SalaryHint::Overdue { expected } => {
                gettext("Your salary is usually booked by {date} and hasn’t arrived yet.")
                    .replace("{date}", &dates::format_long_date(*expected))
            }
        }
    }
}

/// The current salary period in one sentence: since when, what was spent
/// and what is left. `None` for other periods.
pub fn salary_headline(report: &PeriodReport, settings: Settings) -> Option<String> {
    let period = &report.period;
    if !report.is_current || !matches!(period.start_kind, PeriodStart::SalaryArrived { .. }) {
        return None;
    }
    let date = dates::format_long_date(period.start);
    let spent = money_text(settings, report.spending);
    let left_over = report.left_over;
    Some(if let Some(over) = report.overspent() {
        let over = money_text(settings, over);
        // Translators: {date} e.g. "28 October 2026", {spent} and {over}
        // amounts.
        gettext("Since your salary on {date} you spent {spent}, {over} more than you received.")
            .replace("{date}", &date)
            .replace("{spent}", &spent)
            .replace("{over}", &over)
    } else if report.only_credit_cards {
        // What is left depends on the account that pays the bill.
        gettext("Since your salary on {date} you spent {spent}.").replace("{date}", &date).replace("{spent}", &spent)
    } else if left_over.is_negative() {
        // More moved to savings or other accounts than was left.
        let moved = report.moved_out.checked_sub(report.moved_in).unwrap_or(report.moved_out);
        // Translators: {date} e.g. "28 October 2026", {spent} and {moved}
        // amounts.
        gettext("Since your salary on {date} you spent {spent} and moved {moved} to savings or your other accounts.")
            .replace("{date}", &date)
            .replace("{spent}", &spent)
            .replace("{moved}", &magnitude_text(moved, settings))
    } else {
        let text = if report.invested.is_negative() {
            // Translators: {date} e.g. "28 October 2026", {spent}, {left}
            // and {sold} amounts; what is left includes {sold}.
            gettext("Since your salary on {date} you spent {spent}; {left} are left, with {sold} from securities sold.")
                .replace("{sold}", &magnitude_text(report.invested, settings))
        } else if report.invested.is_zero() {
            // Translators: {date} e.g. "28 October 2026", {spent} and {left}
            // amounts.
            gettext("Since your salary on {date} you spent {spent}; {left} are left.")
        } else {
            // Translators: {date} e.g. "28 October 2026", {spent}, {left}
            // and {invested} amounts; {invested} is part of {left}, now in
            // securities.
            gettext("Since your salary on {date} you spent {spent}; {left} are left, {invested} of it invested.")
                .replace("{invested}", &money_text(settings, report.invested))
        };
        text.replace("{date}", &date).replace("{spent}", &spent).replace("{left}", &money_text(settings, left_over))
    })
}

/// A usual amount and the periods it is from, e.g. "Usually 2.900,00 €
/// (last 12 periods)".
pub fn usual_text(usual: UsualAmount, settings: Settings) -> String {
    let text = if usual.since_change {
        // Translators: {amount} e.g. "2.900,00 €", {n} a number from 3 on;
        // it changed for good before these periods (a pay rise).
        gettext("Usually {amount} ({n} periods since it changed)")
    } else {
        // Translators: {amount} e.g. "2.900,00 €", {n} a number from 3 on.
        gettext("Usually {amount} (last {n} periods)")
    };
    text.replace("{amount}", &money_text(settings, usual.amount)).replace("{n}", &usual.periods.to_string())
}

/// What "usually" means, or why nothing is usual yet.
pub fn usual_explanation(report: &PeriodReport) -> String {
    if report.usual.is_some() {
        // Translators: {n} is 12.
        return gettext("“Usually” is the middle of up to {n} complete periods, or of those since a lasting change, so a one-off doesn’t change it. Payments that come every two months or less often count with their share of a month.")
            .replace("{n}", &MAX_USUAL_PERIODS.to_string());
    }
    let known = report.complete_before;
    ngettext(
        "What is usual shows after {least} complete periods; there is {n} before this one.",
        "What is usual shows after {least} complete periods; there are {n} before this one.",
        count(known),
    )
    .replace("{least}", &MIN_USUAL_PERIODS.to_string())
    .replace("{n}", &known.to_string())
}

/// The note under income or spending: the usual amount and how the period
/// compares with it, e.g. "Usually 2.900,00 € (last 12 periods) · 18 %
/// more than usual".
pub fn usual_note(usual: Option<UsualAmount>, comparison: Option<Comparison>, settings: Settings) -> String {
    let usual = usual.map(|usual| usual_text(usual, settings));
    let comparison = comparison.map(|comparison| comparison.usual_text(settings.number_format()));
    usual.into_iter().chain(comparison).collect::<Vec<_>>().join(" · ")
}

/// The note under what is left over: what it is, the savings rate (unless
/// more was spent than earned) and what is usual.
/// `everyday`: the selection has an everyday account (see
/// [`crate::reports::everyday_figures`]); without one there is no savings
/// rate.
pub fn left_over_note(report: &PeriodReport, everyday: bool, settings: Settings) -> String {
    let mut parts = vec![if report.with_depots {
        // Translators: what is left over of a selection with securities
        // accounts: what was put into them counts too.
        gettext("Change of the balance, with what was invested")
    } else {
        gettext("Change of the balance")
    }];
    if let Some(rate) = report.savings_rate_permille.filter(|_| everyday && !report.saved.is_negative()) {
        // Translators: {rate} e.g. "14 %".
        parts.push(gettext("Savings rate {rate}").replace("{rate}", &percent_text(rate, settings.number_format())));
    }
    parts.extend(report.usual.map(|usual| usual_text(usual.left_over, settings)));
    parts.join(" · ")
}

/// The line of the details saying why the money moved may be incomplete,
/// e.g. "Money moved for securities may be missing. Broker: a purchase or
/// sale isn’t linked to its payment."
pub fn moved_gap_note(gap: &kontofux_core::reports::Gap, names: &dyn Fn(u64) -> String) -> String {
    // Translators: {reason} e.g. "Broker: a purchase or sale isn’t linked to
    // its payment."
    gettext("Money moved for securities may be missing. {reason}")
        .replace("{reason}", &crate::overview::gap_text(gap, names))
}

/// What the Reports' charts say before they show: they need as many
/// complete periods as what is usual, so their line can be drawn.
pub fn trends_empty_text() -> String {
    // Translators: {least} a number, e.g. 3.
    gettext("Trends appear after {least} complete periods.").replace("{least}", &MIN_USUAL_PERIODS.to_string())
}

/// The pace line of the current period.
pub fn pace_text(pace: Pace, settings: Settings) -> String {
    // Translators: {spent} and {usual} are amounts.
    gettext("{spent} spent so far. Usually {usual} by this day.")
        .replace("{spent}", &money_text(settings, pace.spent_so_far))
        .replace("{usual}", &money_text(settings, pace.typical_by_this_day))
}

/// A category line's subtitle: its share and, once the period is over
/// (`is_current`: it isn't), how it compares with the category's average,
/// e.g. "27 % · 18 % above the average of 12 periods".
pub fn category_subtitle(line: &CategoryLine, is_current: bool, format: NumberFormat) -> String {
    let mut parts = Vec::new();
    if let Some(share) = line.share_permille {
        parts.push(percent_text(share, format));
    }
    let average = line.average.filter(|_| !is_current);
    parts.extend(average.and_then(|average| average_comparison_text(line.amount, average, format)));
    if parts.is_empty() || line.share_permille.is_none() {
        parts.push(
            ngettext("{n} transaction", "{n} transactions", count(line.count)).replace("{n}", &line.count.to_string()),
        );
    }
    parts.join(" · ")
}

/// Which list of the Reports tab a line is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportList {
    Income,
    Spending,
    MovedIn,
    MovedOut,
}

impl ReportList {
    /// Which way its money goes.
    pub fn direction(self) -> Direction {
        match self {
            ReportList::Income | ReportList::MovedIn => Direction::In,
            ReportList::Spending | ReportList::MovedOut => Direction::Out,
        }
    }
}

/// A line's `amount` as `list` shows it, and whether it is marked as
/// negative (red): spending without a sign, its refunds with a plus, money
/// moved away with a minus.
pub fn line_amount_text(amount: Money, list: ReportList, settings: Settings) -> (String, bool) {
    match list {
        ReportList::Spending if amount.is_negative() => {
            // Translators: money that came back, e.g. "+70,00 €".
            (gettext("+{amount}").replace("{amount}", &magnitude_text(amount, settings)), false)
        }
        ReportList::Spending => (money_text(settings, amount), !amount.is_zero()),
        ReportList::MovedOut => (
            amount.checked_neg().map_or_else(|_| "—".to_string(), |amount| money_text(settings, amount)),
            !amount.is_zero(),
        ),
        ReportList::Income | ReportList::MovedIn => (money_text(settings, amount), amount.is_negative()),
    }
}

/// The chart's period label: the month, with the year in January, e.g.
/// "Nov" or "Jan '27".
pub fn chart_label(period: &Period) -> String {
    let month = period.label_month;
    if month.month == 1 {
        // Translators: a month and a two-digit year on the chart's axis,
        // e.g. "Jan '27".
        gettext("{month} '{year}")
            .replace("{month}", &i18n::month_abbr(month.month))
            .replace("{year}", &format!("{:02}", month.year.rem_euclid(100)))
    } else {
        i18n::month_abbr(month.month)
    }
}

/// What the income and spending chart shows, for screen readers.
pub fn trend_summary(points: &[(TrendPoint, Period)], today: Date, settings: Settings) -> Option<String> {
    let (first, last) = (points.first()?, points.last()?);
    let highest = points.iter().max_by_key(|(point, _)| point.spending.minor())?;
    let lowest = points.iter().min_by_key(|(point, _)| point.spending.minor())?;
    Some(
        // Translators: the income and spending chart for screen readers.
        // {n} is a number of periods, {start} and {end} days, {highest} and
        // {lowest} amounts with their period.
        gettext(
            "Income and spending of {n} periods from {start} to {end}. Most spent: {highest}. Least spent: {lowest}.",
        )
        .replace("{n}", &points.len().to_string())
        .replace("{start}", &dates::format_date(first.1.start))
        .replace("{end}", &dates::format_date(last.1.end.min(today)))
        .replace("{highest}", &amount_in_period(highest, today, settings))
        .replace("{lowest}", &amount_in_period(lowest, today, settings)),
    )
}

fn amount_in_period((point, period): &(TrendPoint, Period), today: Date, settings: Settings) -> String {
    // Translators: an amount and a period, e.g. "1.200,00 € (28 Oct – 27
    // Nov)".
    gettext("{amount} ({period})")
        .replace("{amount}", &money_text(settings, point.spending))
        .replace("{period}", &period_title(period, today))
}

/// The line under the chart: what is usually left over and saved, by the
/// same figures as the summary of the current period.
///
/// `with_depots`: the selection holds a securities account, so what is left
/// over includes what was invested.
pub fn trend_footer(usual: Option<&Usual>, with_depots: bool, settings: Settings) -> String {
    let Some(usual) = usual else {
        return gettext("What is usual shows after {least} complete periods.")
            .replace("{least}", &MIN_USUAL_PERIODS.to_string());
    };
    let amount = money_text(settings, usual.left_over.amount);
    let text = match usual.savings_rate_permille() {
        // Translators: {amount} e.g. "410,00 €", {rate} e.g. "14 %", {n} a
        // number from 3 on.
        Some(rate) => gettext("Usually left over: {amount} per period (last {n} periods), savings rate {rate}")
            .replace("{rate}", &percent_text(rate, settings.number_format())),
        None => gettext("Usually left over: {amount} per period (last {n} periods)"),
    };
    let text = text.replace("{amount}", &amount).replace("{n}", &usual.left_over.periods.to_string());
    if with_depots {
        // Translators: {text} is the line under the chart; what is left
        // over includes what was invested in securities.
        gettext("{text}, with what was invested").replace("{text}", &text)
    } else {
        text
    }
}

/// A budget's figures in words, e.g. "312,00 € of 400,00 € · 88,00 € left
/// · On track" or "438,00 € of 400,00 € · 38,00 € over"; a warning is
/// its badge's ([`budget_badge`]).
pub fn budget_subtitle(status: &BudgetStatus, settings: Settings) -> String {
    // Translators: {spent} and {available} are amounts, e.g. "312,00 € of
    // 400,00 €".
    let mut parts = vec![gettext("{spent} of {available}")
        .replace("{spent}", &money_text(settings, status.spent))
        .replace("{available}", &money_text(settings, status.available))];
    if !status.credited.is_zero() {
        // Translators: {amount} came back (refunds) beyond this period's
        // spending and adds to the budget.
        parts.push(gettext("{amount} refunded").replace("{amount}", &money_text(settings, status.credited)));
    }
    if !status.carried.is_zero() {
        let carried = magnitude_text(status.carried, settings);
        parts.push(if status.carried.is_negative() {
            // Translators: {amount} was overspent in earlier periods and is
            // taken from this one.
            gettext("{amount} less after overspending").replace("{amount}", &carried)
        } else {
            gettext("{amount} carried over").replace("{amount}", &carried)
        });
    }
    let remaining = magnitude_text(status.remaining, settings);
    if status.remaining.is_negative() {
        // Translators: {amount} more than the budget was spent.
        parts.push(gettext("{amount} over").replace("{amount}", &remaining));
    } else {
        parts.push(gettext("{amount} left").replace("{amount}", &remaining));
    }
    if status.pace == BudgetPace::OnTrack {
        parts.push(gettext("On track"));
    }
    parts.join(" · ")
}

/// A warning badge: its level, its words, and what screen readers say
/// (a sentence, not a fragment).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Badge {
    pub level: AlertLevel,
    pub text: String,
    pub accessible: String,
}

/// How much of a budget is used, e.g. "92%".
fn used_text(status: &BudgetStatus, format: NumberFormat) -> String {
    let permille = status.used_permille().unwrap_or(0);
    percent_text(i32::try_from(permille).unwrap_or(i32::MAX), format)
}

/// The badge of a budget that needs a warning: over it, nearly used up,
/// or spent faster than the period allows.
pub fn budget_badge(status: &BudgetStatus, settings: Settings) -> Option<Badge> {
    let level = status.pace.level()?;
    let (text, accessible) = match status.pace {
        BudgetPace::OnTrack => return None,
        BudgetPace::Over => {
            let over = magnitude_text(status.remaining, settings);
            (
                // Translators: a badge, {amount} e.g. "120,00 €".
                gettext("{amount} over budget").replace("{amount}", &over),
                // Translators: what screen readers say for the badge.
                gettext("Over budget by {amount}").replace("{amount}", &over),
            )
        }
        BudgetPace::Near => {
            let used = used_text(status, settings.number_format());
            (
                // Translators: a badge, {percent} e.g. "92%".
                gettext("{percent} used").replace("{percent}", &used),
                // Translators: what screen readers say for the badge.
                gettext("Nearly used up: {percent} of the budget").replace("{percent}", &used),
            )
        }
        BudgetPace::AbovePace => (
            // Translators: a badge.
            gettext("Faster than planned"),
            // Translators: what screen readers say for the badge.
            gettext("Spending faster than planned for this point of the period"),
        ),
    };
    Some(Badge { level, text, accessible })
}

/// The badge of a period with more spent than received, by `amount`.
pub fn overspent_badge(amount: Money, settings: Settings) -> Badge {
    let amount = magnitude_text(amount, settings);
    Badge {
        level: AlertLevel::Over,
        // Translators: a badge, {amount} e.g. "120,00 €".
        text: gettext("{amount} more spent than received").replace("{amount}", &amount),
        // Translators: what screen readers say for the badge.
        accessible: gettext("Over: {amount} more spent than received").replace("{amount}", &amount),
    }
}

/// The badge of a forecast whose balance drops below zero before the
/// period ends (`salary_periods`: before the next salary).
pub fn shortfall_badge(shortfall: &Shortfall, salary_periods: bool, today: Date, settings: Settings) -> Badge {
    let amount = magnitude_text(shortfall.amount, settings);
    let date = day_text(shortfall.date, today);
    let (text, accessible) = if salary_periods {
        (
            // Translators: a badge, {amount} e.g. "8,00 €".
            gettext("Short by {amount} until your salary").replace("{amount}", &amount),
            // Translators: what screen readers say for the badge; {date}
            // e.g. "24 Nov".
            gettext("Expected to be short by {amount} until your salary, from {date}"),
        )
    } else {
        (
            gettext("Short by {amount} before the period ends").replace("{amount}", &amount),
            gettext("Expected to be short by {amount} before the period ends, from {date}"),
        )
    };
    let accessible = accessible.replace("{amount}", &amount).replace("{date}", &date);
    Badge { level: AlertLevel::Over, text, accessible }
}

/// What a "Needs Attention" row says: what is the matter, and where to
/// look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttentionText {
    pub title: String,
    pub subtitle: String,
}

/// `item` in words; `category`: its budget's category name, `period_end`:
/// the current period's last day.
pub fn attention_text(
    item: &Attention,
    category: &str,
    salary_periods: bool,
    period_end: Date,
    today: Date,
    settings: Settings,
) -> AttentionText {
    // Translators: a budget's warning, e.g. "Groceries: 120,00 € over
    // budget".
    let about_budget =
        |what: &str| gettext("{category}: {what}").replace("{category}", category).replace("{what}", what);
    match item {
        Attention::Shortfall(shortfall) => AttentionText {
            title: shortfall_badge(shortfall, salary_periods, today, settings).text,
            // Translators: {date} e.g. "24 Nov".
            subtitle: gettext("Expected from {date}. The forecast lists the payments still due.")
                .replace("{date}", &day_text(shortfall.date, today)),
        },
        Attention::Overspent { amount } => AttentionText {
            title: overspent_badge(*amount, settings).text,
            subtitle: gettext("Spending by Category shows where it went."),
        },
        Attention::Budget(status) => {
            let title = match status.pace {
                BudgetPace::Near => about_budget(
                    // Translators: {percent} e.g. "92%".
                    &gettext("{percent} of the budget used")
                        .replace("{percent}", &used_text(status, settings.number_format())),
                ),
                BudgetPace::AbovePace => about_budget(&gettext("spending faster than planned")),
                BudgetPace::Over | BudgetPace::OnTrack => {
                    about_budget(&budget_badge(status, settings).map(|badge| badge.text).unwrap_or_default())
                }
            };
            let subtitle = if status.pace == BudgetPace::Over {
                gettext("Its transactions show what added up; the budget can be changed too.")
            } else {
                // Translators: {amount} e.g. "32,00 €", {date} e.g. "27 Nov".
                gettext("{amount} left until {date}")
                    .replace("{amount}", &magnitude_text(status.remaining, settings))
                    .replace("{date}", &day_text(period_end, today))
            };
            AttentionText { title, subtitle }
        }
    }
}

/// What a budget's level bar shows, for screen readers, e.g. "312,00 € of
/// 400,00 € spent, 88,00 € left".
pub fn budget_value_text(status: &BudgetStatus, settings: Settings) -> String {
    let remaining = magnitude_text(status.remaining, settings);
    let left = if status.remaining.is_negative() {
        gettext("{amount} over").replace("{amount}", &remaining)
    } else {
        gettext("{amount} left").replace("{amount}", &remaining)
    };
    // Translators: a budget's level bar for screen readers; {spent} and
    // {available} are amounts, {left} e.g. "88,00 € left" or "38,00 € over".
    gettext("{spent} of {available} spent, {left}")
        .replace("{spent}", &money_text(settings, status.spent))
        .replace("{available}", &money_text(settings, status.available))
        .replace("{left}", &left)
}

/// Why a budget is paused.
pub fn paused_budget_text() -> String {
    gettext("Paused: this category no longer counts as spending. Remove the budget, or make the category count as spending again.")
}

/// How often a recurring payment comes, e.g. "Monthly" or "Every 3
/// months".
pub fn cadence_text(cadence: Cadence) -> String {
    match cadence {
        Cadence::Weekly => gettext("Weekly"),
        Cadence::BiWeekly => gettext("Every 2 weeks"),
        Cadence::Monthly => gettext("Monthly"),
        Cadence::BiMonthly => gettext("Every 2 months"),
        Cadence::Quarterly => gettext("Every 3 months"),
        Cadence::HalfYearly => gettext("Every 6 months"),
        Cadence::Yearly => gettext("Yearly"),
    }
}

/// A recurring payment's subtitle: its category, cadence, whether the
/// amount varies or the user marked it, and when it comes next (or came
/// last), e.g. "Groceries · Monthly · next 3 Dec".
pub fn series_subtitle(series: &RecurringSeries, category: Option<&str>, today: Date) -> String {
    let mut parts: Vec<String> = category.map(str::to_string).into_iter().collect();
    parts.push(cadence_text(series.cadence));
    if series.amount_kind == AmountKind::Variable {
        parts.push(gettext("amount varies"));
    }
    if series.manual.is_some() {
        parts.push(gettext("marked by you"));
    }
    parts.push(match series.status {
        SeriesStatus::Active if !series.is_missed(today) => {
            // Translators: {date} e.g. "3 Dec".
            gettext("next {date}").replace("{date}", &day_text(series.next_date, today))
        }
        SeriesStatus::Active | SeriesStatus::PossiblyEnded => {
            // Translators: {date} e.g. "3 Nov".
            gettext("expected {date}, not booked").replace("{date}", &day_text(series.next_date, today))
        }
        // Translators: {date} e.g. "3 Aug".
        SeriesStatus::Ended => gettext("last {date}").replace("{date}", &day_text(series.last_date, today)),
    });
    parts.join(" · ")
}

/// What a transaction's details say about the recurring payment it
/// belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeriesMembership {
    pub(crate) cadence: Cadence,
    /// The user marked it as recurring.
    pub(crate) manual: bool,
}

impl SeriesMembership {
    pub(crate) fn of(series: &RecurringSeries) -> Self {
        SeriesMembership { cadence: series.cadence, manual: series.manual.is_some() }
    }
}

/// Which recurring payment a transaction belongs to, for its details:
/// "Monthly · marked by you" or "Monthly · found automatically".
pub fn series_membership(membership: SeriesMembership) -> String {
    let how = if membership.manual { gettext("marked by you") } else { gettext("found automatically") };
    format!("{} · {how}", cadence_text(membership.cadence))
}

/// A recent price change with its sign, e.g. "+2,00 € · was 9,99 €" (the
/// amounts are magnitudes, so "+" is dearer for a cost and more for
/// income), and the same for assistive technology: "2,00 € more, was
/// 9,99 €".
pub fn price_change_text(change: PriceChange, settings: Settings) -> (String, String) {
    let difference = i128::from(change.to.minor()) - i128::from(change.from.minor());
    let magnitude = Money::from_minor_i128(difference.abs(), change.to.currency()).unwrap_or(change.to);
    // Translators: the amount before a price change, e.g. "was 9,99 €".
    let was = gettext("was {amount}").replace("{amount}", &money_text(settings, change.from));
    let sign = match difference.signum() {
        1 => "+",
        -1 => "-",
        _ => "",
    };
    let shown = format!("{sign}{} · {was}", money_text(settings, magnitude));
    let words = if difference < 0 {
        // Translators: a price change read out by a screen reader, e.g.
        // "2,00 € less, was 9,99 €".
        gettext("{amount} less, {was}")
    } else {
        // Translators: e.g. "2,00 € more, was 9,99 €".
        gettext("{amount} more, {was}")
    };
    (shown, words.replace("{amount}", &money_text(settings, magnitude)).replace("{was}", &was))
}

/// The colour of a recurring payment's price change: only for a fixed cost
/// (an active payment out that isn't saved), where dearer is worse; other
/// payments' changes stay neutral.
pub fn price_change_development(series: &RecurringSeries) -> Development {
    match series.price_change {
        Some(change)
            if series.status == SeriesStatus::Active && series.direction() == Direction::Out && !series.saving =>
        {
            Development::cost_change(change)
        }
        _ => Development::Same,
    }
}

/// The line under the fixed costs heading, e.g. "About 1.234,00 € per
/// month in fixed costs and subscriptions"; `None` without any.
pub fn recurring_summary(report: &RecurringReport, settings: Settings) -> Option<String> {
    let mut parts = Vec::new();
    if !report.monthly_out.is_zero() {
        // Translators: {amount} e.g. "1.234,00 €".
        parts.push(
            gettext("About {amount} per month in fixed costs and subscriptions.")
                .replace("{amount}", &money_text(settings, report.monthly_out)),
        );
    }
    if !report.monthly_saved.is_zero() {
        // Translators: {amount} e.g. "500,00 €" of savings plans.
        parts.push(
            gettext("Regular savings: about {amount} per month.")
                .replace("{amount}", &money_text(settings, report.monthly_saved)),
        );
    }
    if !report.monthly_in.is_zero() {
        // Translators: {amount} e.g. "3.400,00 €".
        parts.push(
            gettext("Regular income: about {amount} per month.")
                .replace("{amount}", &money_text(settings, report.monthly_in)),
        );
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// A per-day amount as the forecast says it: whole currency units from
/// ten on (rounded down, never promising more), else as it is.
pub(crate) fn per_day_amount(amount: Money) -> Money {
    let unit = 10i64.pow(amount.currency().exponent());
    let minor = amount.minor();
    if minor >= 10 * unit {
        Money::from_minor(minor / unit * unit, amount.currency())
    } else {
        amount
    }
}

/// What the forecast card says: a headline, lines under it and a note on
/// what it is based on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForecastText {
    pub headline: String,
    pub lines: Vec<String>,
    pub note: String,
}

/// The forecast in words; `salary_periods`: the period ends when the next
/// salary arrives.
pub fn forecast_text(forecast: &Forecast, salary_periods: bool, settings: Settings) -> ForecastText {
    if forecast.salary_overdue {
        return ForecastText {
            headline: gettext("Your salary is late, so the end of this period can’t be forecast yet."),
            lines: Vec::new(),
            note: gettext("The forecast continues once it arrives."),
        };
    }
    let Some(projection) = &forecast.projection else {
        return ForecastText {
            // Translators: {least} a number, e.g. 3.
            headline: gettext("A forecast needs at least {least} complete periods of history.")
                .replace("{least}", &MIN_USUAL_PERIODS.to_string()),
            lines: Vec::new(),
            note: gettext("Until then, only payments that are still due are shown."),
        };
    };
    let expected = money_text(settings, projection.expected_end);
    let headline = if salary_periods {
        // Translators: {amount} e.g. "412,00 €".
        gettext("Expected before your next salary: {amount}").replace("{amount}", &expected)
    } else {
        gettext("Expected at the end of the period: {amount}").replace("{amount}", &expected)
    };
    let mut lines = vec![
        // Translators: {low} and {high} are amounts.
        gettext("Likely between {low} and {high}")
            .replace("{low}", &money_text(settings, projection.low_end))
            .replace("{high}", &money_text(settings, projection.high_end)),
    ];
    if let Some(per_day) = projection.per_day {
        lines.push(if per_day.is_zero() {
            gettext("Nothing is left to spend per day after the payments still due.")
        } else if salary_periods {
            // Translators: {amount} e.g. "23 €".
            gettext("About {amount} per day until your salary")
                .replace("{amount}", &money_text(settings, per_day_amount(per_day)))
        } else {
            gettext("About {amount} per day until the end of the period")
                .replace("{amount}", &money_text(settings, per_day_amount(per_day)))
        });
    }
    let note = ngettext(
        "From your regular payments and everyday spending in the last {n} period.",
        "From your regular payments and everyday spending in the last {n} periods.",
        count(projection.periods),
    )
    .replace("{n}", &projection.periods.to_string());
    ForecastText { headline, lines, note }
}

/// The "Still due" row's subtitle, e.g. "820,00 € in 7 payments" or
/// "Nothing more is due in this period".
pub fn due_summary(forecast: &Forecast, settings: Settings) -> String {
    let mut parts = Vec::new();
    if forecast.due.is_empty() {
        parts.push(gettext("Nothing more is due in this period."));
    } else if forecast.due_out.is_zero() {
        let n = forecast.due.len();
        parts.push(ngettext("{n} payment", "{n} payments", count(n)).replace("{n}", &n.to_string()));
    } else {
        // The amount out is spread over the payments out only.
        let n = forecast.due.iter().filter(|p| p.amount.is_negative()).count();
        // Translators: {amount} e.g. "820,00 €", {n} the number of
        // payments.
        parts.push(
            ngettext("{amount} in {n} payment", "{amount} in {n} payments", count(n))
                .replace("{amount}", &money_text(settings, forecast.due_out))
                .replace("{n}", &n.to_string()),
        );
    }
    if !forecast.due_in.is_zero() {
        // Translators: {amount} e.g. "250,00 €" of regular income.
        parts.push(gettext("{amount} coming in").replace("{amount}", &money_text(settings, forecast.due_in)));
    }
    if !forecast.ahead.is_empty() {
        let n = forecast.ahead.len();
        // Translators: payments the bank already shows with a later date.
        parts.push(
            ngettext("{n} dated after this period", "{n} dated after this period", count(n))
                .replace("{n}", &n.to_string()),
        );
    }
    parts.join(" · ")
}

/// An entry the bank already dates after the period's end, e.g. "1 Jan ·
/// after this period, not counted yet".
pub fn ahead_subtitle(payment: &AheadPayment, today: Date) -> String {
    let state = if payment.booked {
        // Translators: an entry the bank booked with a date after this period.
        gettext("after this period, already in the balance")
    } else {
        gettext("after this period, not counted yet")
    };
    format!("{} · {state}", day_text(payment.date, today))
}

/// A payment still due: when and how often, e.g. "3 Dec · Monthly" or
/// "expected 3 Nov, late · Monthly".
pub fn due_subtitle(payment: &DuePayment, today: Date) -> String {
    let when = if payment.date < today {
        // Translators: {date} e.g. "3 Nov".
        gettext("expected {date}, late").replace("{date}", &day_text(payment.date, today))
    } else {
        day_text(payment.date, today)
    };
    format!("{when} · {}", cadence_text(payment.cadence))
}

/// What the forecast chart shows, for screen readers.
pub fn forecast_summary(forecast: &Forecast, today: Date, settings: Settings) -> Option<String> {
    let now = forecast.actual.last()?;
    // Translators: {amount} the balance today.
    let mut text = gettext("Balance today {amount}.").replace("{amount}", &money_text(settings, now.balance));
    if let Some(projection) = &forecast.projection {
        text.push(' ');
        // Translators: the forecast chart for screen readers; {date} the
        // period's last day, the others amounts.
        text.push_str(
            &gettext("Expected {expected} on {date}, likely between {low} and {high}.")
                .replace("{expected}", &money_text(settings, projection.expected_end))
                .replace("{date}", &day_text(forecast.period_end, today))
                .replace("{low}", &money_text(settings, projection.low_end))
                .replace("{high}", &money_text(settings, projection.high_end)),
        );
    }
    if !forecast.due.is_empty() {
        text.push(' ');
        text.push_str(
            &ngettext("{n} payment still due.", "{n} payments still due.", count(forecast.due.len()))
                .replace("{n}", &forecast.due.len().to_string()),
        );
    }
    Some(text)
}

/// An amount without its sign.
fn magnitude_text(amount: Money, settings: Settings) -> String {
    amount.checked_abs().map_or_else(|_| "—".to_string(), |amount| money_text(settings, amount))
}

/// The mean of the newest twelve complete periods of a category trend,
/// with at least three: what the category's line compares with.
pub fn category_trend_average(points: &[CategoryTrendPoint]) -> Option<Average> {
    let complete: Vec<Money> =
        points.iter().filter(|point| point.complete).rev().take(MAX_USUAL_PERIODS).map(|point| point.amount).collect();
    if complete.len() < MIN_USUAL_PERIODS {
        return None;
    }
    let currency = complete[0].currency();
    let total: i128 = complete.iter().map(|amount| i128::from(amount.minor())).sum();
    let count = complete.len() as i128;
    // Half away from zero.
    let rounded = (2 * total + total.signum() * count) / (2 * count);
    let amount = Money::from_minor(i64::try_from(rounded).ok()?, currency);
    Some(Average { amount, periods: complete.len() })
}

/// What the category trend chart shows, for screen readers: `points` are
/// the newest periods shown.
pub fn category_trend_summary(
    name: &str,
    points: &[(CategoryTrendPoint, Period)],
    average: Option<Average>,
    today: Date,
    settings: Settings,
) -> Option<String> {
    let (first, last) = (points.first()?, points.last()?);
    let highest = points.iter().max_by_key(|(point, _)| point.amount.minor())?;
    let lowest = points.iter().min_by_key(|(point, _)| point.amount.minor())?;
    let in_period = |(point, period): &(CategoryTrendPoint, Period)| {
        gettext("{amount} ({period})")
            .replace("{amount}", &money_text(settings, point.amount))
            .replace("{period}", &period_title(period, today))
    };
    // Translators: the category trend chart for screen readers. {name} is
    // a category, {n} a number of periods, {start} and {end} days,
    // {highest} and {lowest} amounts with their period.
    let mut text = gettext("{name} in {n} periods from {start} to {end}. Highest: {highest}. Lowest: {lowest}.")
        .replace("{name}", name)
        .replace("{n}", &points.len().to_string())
        .replace("{start}", &dates::format_date(first.1.start))
        .replace("{end}", &dates::format_date(last.1.end.min(today)))
        .replace("{highest}", &in_period(highest))
        .replace("{lowest}", &in_period(lowest));
    if let Some(average) = average {
        text.push(' ');
        text.push_str(&category_trend_footer(Some(average), None, settings));
    }
    Some(text)
}

/// The line under the category trend: the average per period and the
/// current budget, e.g. "Average 312,00 € per period (last 12 periods) ·
/// Budget 400,00 €".
pub fn category_trend_footer(average: Option<Average>, budget: Option<Money>, settings: Settings) -> String {
    let mut parts = vec![match average {
        // Translators: {amount} e.g. "312,00 €", {n} a number from 3 on.
        Some(average) => gettext("Average {amount} per period (last {n} periods)")
            .replace("{amount}", &money_text(settings, average.amount))
            .replace("{n}", &average.periods.to_string()),
        None => gettext("An average shows after {least} complete periods.")
            .replace("{least}", &MIN_USUAL_PERIODS.to_string()),
    }];
    if let Some(budget) = budget {
        // Translators: {amount} e.g. "400,00 €".
        parts.push(gettext("Budget {amount}").replace("{amount}", &money_text(settings, budget)));
    }
    parts.join(" · ")
}

/// The names of the user's accounts as transfers name them: those in
/// Kontofux and those outside it.
pub fn account_names(database: &Database) -> HashMap<TransferCounterpart, String> {
    let tracked = database
        .account_groups
        .iter()
        .flat_map(|group| &group.accounts)
        .map(|account| (TransferCounterpart::Account(account.id), account.name.clone()));
    let other =
        database.other_accounts().iter().map(|other| (TransferCounterpart::OtherAccount(other.id), other.name.clone()));
    tracked.chain(other).collect()
}

/// A transfer between the user's accounts on a transaction row, e.g. "To
/// “Emergency Fund”" or "From your other account".
pub fn transfer_text(account: Option<&str>, incoming: bool) -> String {
    match (account, incoming) {
        // Translators: a transfer between the user's accounts, {account}
        // its other account's name.
        (Some(account), false) => gettext("To “{account}”").replace("{account}", account),
        (Some(account), true) => gettext("From “{account}”").replace("{account}", account),
        (None, false) => gettext("To your other account"),
        (None, true) => gettext("From your other account"),
    }
}

/// How Kontofux knows a transaction is a transfer between the user's
/// accounts.
pub fn transfer_found_text(found: TransferFound) -> String {
    match found {
        TransferFound::Iban => gettext("A transfer between your accounts, found by its IBAN"),
        TransferFound::Pair => gettext("A transfer between your accounts, matched with its booking on the other one"),
        TransferFound::Marked => gettext("A transfer between your accounts, marked by you"),
        TransferFound::DepotEntry => {
            gettext("Money moved to or from a securities account, linked to a purchase or sale")
        }
    }
}

/// The name of a line of money in or out (`direction`) on the Reports tab
/// that isn't a category's; `None` for a category.
pub fn line_name(
    kind: LineKind,
    direction: Direction,
    accounts: &HashMap<TransferCounterpart, String>,
) -> Option<String> {
    let incoming = direction == Direction::In;
    Some(match kind {
        LineKind::Category(_) => return None,
        LineKind::Uncategorised => gettext("Without category"),
        // Translators: money back (refunds, returns) in spending categories.
        LineKind::Refunds => gettext("Refunded Spending"),
        LineKind::Savings if incoming => gettext("From Savings and Investments"),
        LineKind::Savings => gettext("To Savings and Investments"),
        LineKind::OtherAccounts if incoming => gettext("From Your Other Accounts"),
        LineKind::OtherAccounts => gettext("To Your Other Accounts"),
        LineKind::Account(account) => accounts.get(&account).cloned().unwrap_or_else(|| {
            // Translators: the other account of a transfer the user marked
            // when Kontofux doesn't know which account it is.
            gettext("Unknown Account")
        }),
    })
}

/// What the summary leaves out of income and spending: money moved, and
/// refunds; empty lines are left out.
pub fn composition_lines(report: &PeriodReport, settings: Settings) -> Vec<String> {
    let mut lines = Vec::new();
    if !report.moved_in.is_zero() || !report.moved_out.is_zero() {
        // Translators: money moved between the user's accounts and savings,
        // {in} and {out} are amounts.
        lines.push(
            gettext("Moved: {in} in, {out} out (savings, your other accounts and categories that count as neither income nor spending).")
                .replace("{in}", &money_text(settings, report.moved_in))
                .replace("{out}", &money_text(settings, report.moved_out)),
        );
    }
    if !report.refunds.is_zero() {
        // Translators: {refunds} is an amount.
        lines.push(
            gettext("{refunds} refunded is taken off the spending of its categories; what is more than was spent there is income.")
                .replace("{refunds}", &money_text(settings, report.refunds)),
        );
    }
    lines
}

/// Why Kontofux suggests a group of transactions as transfers, with how
/// many and how recent: "Named like you · 3 transactions · latest 3 Nov
/// 2026".
pub fn suggestion_subtitle(suggestion: &TransferSuggestion, settings: Settings) -> IbanText {
    let reason = match suggestion.reason {
        SuggestionReason::OwnName => gettext("Named like an account holder"),
        SuggestionReason::TransferText => gettext("Its text says it is a transfer"),
    };
    let n = suggestion.transactions.len();
    let mut parts = vec![
        Piece::Text(reason),
        Piece::Text(ngettext("{n} transaction", "{n} transactions", count(n)).replace("{n}", &n.to_string())),
        Piece::Text(money_text(settings, suggestion.total)),
        // Translators: {date} the newest transaction's date.
        Piece::Text(gettext("latest {date}").replace("{date}", &dates::format_date(suggestion.latest))),
    ];
    if let Some(iban) = &suggestion.iban {
        parts.insert(1, Piece::Iban(iban.clone()));
    }
    IbanText::join(parts, " · ")
}

#[cfg(test)]
mod tests {
    use kontofux_core::reports::{Month, SalaryAnchor, SalaryCandidate};
    use kontofux_core::{Currency, DecimalSeparator};

    use super::*;

    const COMMA: NumberFormat = NumberFormat::new(DecimalSeparator::Comma, true);
    const PERIOD: NumberFormat = NumberFormat::new(DecimalSeparator::Period, true);

    fn date(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    fn euros(major: i64) -> Money {
        eur(major * 100)
    }

    fn period(start: Date, end: Date, start_kind: PeriodStart) -> Period {
        Period { start, end, start_kind, label_month: Month { year: end.year(), month: end.month() } }
    }

    const SALARY: PeriodStart = PeriodStart::SalaryArrived { transaction: 1, pending: false };

    #[test]
    fn percentages_round_to_whole_percent_from_ten_and_keep_a_decimal_below() {
        assert_eq!(percent_text(140, COMMA), "14%");
        assert_eq!(percent_text(145, COMMA), "15%", "half up");
        assert_eq!(percent_text(45, COMMA), "4,5%");
        assert_eq!(percent_text(45, PERIOD), "4.5%");
        assert_eq!(percent_text(0, PERIOD), "0%");
        assert_eq!(percent_text(4, PERIOD), "0.4%");
        assert_eq!(percent_text(-125, COMMA), "-13%");
        assert_eq!(percent_text(12_345, PERIOD), "1,235%");
    }

    /// A complete period with these figures and nothing else.
    fn report(income: i64, spending: i64) -> PeriodReport {
        PeriodReport {
            period_index: 0,
            period: period(date(2026, 11, 1), date(2026, 11, 30), PeriodStart::Calendar),
            is_current: false,
            currency: Currency::EUR,
            income: euros(income),
            spending: euros(spending),
            moved_in: euros(0),
            moved_out: euros(0),
            moved_gap: None,
            left_over: euros(income - spending),
            refunds: euros(0),
            invested: euros(0),
            with_depots: false,
            saved: euros(income - spending),
            savings_rate_permille: None,
            usual: None,
            complete_before: 0,
            spending_by_category: Vec::new(),
            income_by_category: Vec::new(),
            moved_in_by_account: Vec::new(),
            moved_out_by_account: Vec::new(),
            uncategorised_count: 0,
            transaction_count: 0,
            pending_count: 0,
            pace: None,
            excluded_currencies: Vec::new(),
            only_credit_cards: false,
        }
    }

    fn usual(income: i64, spending: i64, left_over: i64) -> Usual {
        let amount = |major| UsualAmount { amount: euros(major), periods: 12, since_change: false };
        Usual {
            income: amount(income),
            spending: amount(spending),
            left_over: amount(left_over),
            moved: amount(left_over - income + spending),
        }
    }

    #[test]
    fn comparisons_name_the_change_or_call_it_usual() {
        let text = |amount, basis| Comparison::of(amount, basis).map(|comparison| comparison.usual_text(COMMA));
        assert_eq!(text(euros(118), euros(100)).unwrap(), "18% more than usual");
        assert_eq!(text(euros(88), euros(100)).unwrap(), "12% less than usual");
        assert_eq!(text(euros(104), euros(100)).unwrap(), "about as usual");
        assert_eq!(text(euros(10), eur(0)), None, "nothing to compare with");
        assert_eq!(text(euros(10), euros(-5)), None);
    }

    #[test]
    fn only_complete_periods_are_compared_with_the_usual() {
        let over = PeriodReport { usual: Some(usual(3_000, 2_000, 1_000)), ..report(3_000, 2_400) };
        assert_eq!(income_comparison(&over), Some(Comparison::Alike));
        assert_eq!(spending_comparison(&over), Some(Comparison::More(200)));
        // On day 3, everyone has spent less than in a whole period.
        let running = PeriodReport { is_current: true, spending: euros(100), ..over };
        assert_eq!((income_comparison(&running), spending_comparison(&running)), (None, None));
        assert_eq!(spending_comparison(&report(3_000, 2_400)), None, "nothing usual yet");
    }

    #[test]
    fn usual_amounts_say_how_many_periods_they_are_from_or_why_there_are_none() {
        let settings = Settings::default();
        let amount = UsualAmount { amount: euros(2_900), periods: 12, since_change: false };
        assert_eq!(usual_text(amount, settings), "Usually 2.900,00 € (last 12 periods)");
        assert_eq!(
            usual_text(UsualAmount { periods: 4, since_change: true, ..amount }, settings),
            "Usually 2.900,00 € (4 periods since it changed)"
        );
        assert_eq!(
            usual_note(Some(amount), Some(Comparison::More(180)), settings),
            "Usually 2.900,00 € (last 12 periods) · 18% more than usual"
        );
        assert_eq!(usual_note(None, None, settings), "");

        let known = PeriodReport { usual: Some(usual(3_000, 2_000, 1_000)), ..report(3_000, 2_400) };
        assert!(usual_explanation(&known).contains("up to 12 complete periods"));
        let known_before = |complete_before| usual_explanation(&PeriodReport { complete_before, ..report(1, 1) });
        assert_eq!(known_before(2), "What is usual shows after 3 complete periods; there are 2 before this one.");
        assert_eq!(known_before(1), "What is usual shows after 3 complete periods; there is 1 before this one.");
        assert_eq!(
            left_over_note(&PeriodReport { savings_rate_permille: Some(200), ..known.clone() }, true, settings),
            "Change of the balance · Savings rate 20% · Usually 1.000,00 € (last 12 periods)"
        );
        assert_eq!(
            left_over_note(&PeriodReport { savings_rate_permille: Some(1_000), ..known }, false, settings),
            "Change of the balance · Usually 1.000,00 € (last 12 periods)",
            "interest and no spending is no savings rate of 100 %"
        );
        assert!(left_over_note(&PeriodReport { with_depots: true, ..report(1, 1) }, true, settings)
            .starts_with("Change of the balance, with what was invested"));
    }

    #[test]
    fn spending_shows_refunds_with_a_plus_and_money_moved_away_with_a_minus() {
        let text = |major, list| line_amount_text(euros(major), list, Settings::default());
        assert_eq!(text(70, ReportList::Spending), ("70,00 €".to_string(), true));
        assert_eq!(text(-70, ReportList::Spending), ("+70,00 €".to_string(), false));
        assert_eq!(text(0, ReportList::Spending), ("0,00 €".to_string(), false));
        assert_eq!(text(70, ReportList::MovedOut), ("-70,00 €".to_string(), true));
        assert_eq!(text(70, ReportList::MovedIn), ("70,00 €".to_string(), false));
        assert_eq!(text(-70, ReportList::Income), ("-70,00 €".to_string(), true), "a salary taken back");
    }

    #[test]
    fn date_ranges_name_the_year_only_where_needed() {
        let today = date(2026, 11, 17);
        assert_eq!(date_range(date(2026, 10, 28), date(2026, 11, 27), today), "28 Oct – 27 Nov");
        assert_eq!(date_range(date(2025, 10, 28), date(2025, 11, 27), today), "28 Oct – 27 Nov 2025");
        assert_eq!(date_range(date(2025, 12, 30), date(2026, 1, 28), today), "30 Dec 2025 – 28 Jan 2026");
    }

    #[test]
    fn calendar_months_are_titled_by_name_and_other_periods_by_their_days() {
        let today = date(2026, 11, 17);
        let november = period(date(2026, 11, 1), date(2026, 11, 30), PeriodStart::Calendar);
        let salary = period(date(2026, 10, 28), date(2026, 11, 27), SALARY);
        assert_eq!(period_title(&november, today), "November 2026");
        assert_eq!(period_title(&salary, today), "28 Oct – 27 Nov");
    }

    #[test]
    fn subtitles_count_the_days_left_in_the_current_period_and_all_days_of_past_ones() {
        let today = date(2026, 11, 17);
        let current = period(date(2026, 10, 28), date(2026, 11, 27), SALARY);
        let past = period(date(2026, 9, 29), date(2026, 10, 27), SALARY);
        let next = NextSalary { expected: date(2026, 11, 28), overdue: false };

        assert_eq!(period_subtitle(&current, true, today, Some(next)), "Salary period · 10 days left");
        assert_eq!(period_subtitle(&past, false, today, Some(next)), "Salary period · 29 days");
        let last_day = period(date(2026, 10, 28), today, SALARY);
        assert_eq!(period_subtitle(&last_day, true, today, Some(next)), "Salary period · last day");
        let one_left = period(date(2026, 10, 28), date(2026, 11, 18), SALARY);
        assert_eq!(period_subtitle(&one_left, true, today, Some(next)), "Salary period · 1 day left");
        let late = NextSalary { expected: date(2026, 11, 14), overdue: true };
        assert_eq!(period_subtitle(&last_day, true, today, Some(late)), "Salary period · until your next salary");
        let month = period(date(2026, 11, 1), date(2026, 11, 30), PeriodStart::Calendar);
        assert_eq!(period_subtitle(&month, true, today, None), "Calendar month · 13 days left");
    }

    #[test]
    fn pay_days_read_as_words() {
        assert_eq!(
            pay_day_text(PayDay::DayOfMonth { day: 31, shift: Shift::Earlier }),
            "on the last banking day of the month"
        );
        assert_eq!(pay_day_text(PayDay::BusinessDayBeforeEnd(1)), "on the last banking day of the month");
        assert_eq!(
            pay_day_text(PayDay::DayOfMonth { day: 15, shift: Shift::Earlier }),
            "on day 15 of the month or the banking day before"
        );
        assert_eq!(pay_day_text(PayDay::BusinessDayFromStart(1)), "on the first banking day of the month");
        assert_eq!(pay_day_text(PayDay::BusinessDayFromStart(3)), "on the third banking day of the month");
        assert_eq!(pay_day_text(PayDay::BusinessDayBeforeEnd(2)), "on the second-to-last banking day of the month");
        assert_eq!(pay_day_text(PayDay::Approximate { median_day: 27 }), "around day 27 of the month");
    }

    fn candidate(name: &str) -> SalaryCandidate {
        SalaryCandidate {
            key: kontofux_core::reports::PayerKey::new(None, name).unwrap(),
            name: name.into(),
            typical_amount: euros(3_000),
            pay_day: PayDay::BusinessDayBeforeEnd(1),
            last_date: date(2026, 10, 30),
            payments: 12,
            regular: true,
            stable: true,
            active: true,
            eligible: true,
            rejected: false,
            score: 8,
        }
    }

    #[test]
    fn the_salary_hint_asks_to_confirm_a_detected_salary_and_names_a_late_one() {
        let anchored = |confirmed| SalaryAnalysis {
            candidates: vec![candidate("ACME GmbH")],
            anchor: Some(SalaryAnchor { candidate: 0, confirmed, payments: Vec::new() }),
            confirmed_missing: false,
        };
        let late = NextSalary { expected: date(2026, 10, 30), overdue: true };

        let hint = salary_hint(PeriodMode::Salary, &anchored(false), None, true).unwrap();
        assert_eq!(
            hint.text(),
            "Periods start when your salary from “ACME GmbH” arrives, usually on the last banking day of the month."
        );
        assert_eq!(salary_hint(PeriodMode::Salary, &anchored(true), None, true), None, "confirmed");
        assert_eq!(
            salary_hint(PeriodMode::Salary, &anchored(true), Some(late), true),
            Some(SalaryHint::Overdue { expected: late.expected })
        );
        assert_eq!(salary_hint(PeriodMode::Salary, &anchored(true), Some(late), false), None, "a past period");
        assert_eq!(salary_hint(PeriodMode::CalendarMonth, &anchored(false), None, true), None);
        assert_eq!(
            salary_hint(PeriodMode::Salary, &SalaryAnalysis::default(), None, true),
            Some(SalaryHint::NoneFound)
        );
        let missing = SalaryAnalysis { confirmed_missing: true, ..SalaryAnalysis::default() };
        assert_eq!(salary_hint(PeriodMode::Salary, &missing, None, true), Some(SalaryHint::ConfirmedMissing));
    }

    #[test]
    fn the_headline_says_what_was_spent_since_the_salary_and_what_is_left() {
        let settings = Settings::default();
        let current = period(date(2026, 10, 28), date(2026, 11, 27), SALARY);

        let since = |spending: i64, left_over: i64, moved_out: i64| PeriodReport {
            period: current,
            is_current: true,
            moved_out: euros(moved_out),
            left_over: euros(left_over),
            ..report(spending + left_over + moved_out, spending)
        };
        let headline = |report: &PeriodReport| salary_headline(report, settings).unwrap();
        assert_eq!(
            headline(&since(1_234, 1_766, 0)),
            "Since your salary on 28 October 2026 you spent 1.234,00 €; 1.766,00 € are left."
        );
        assert_eq!(
            headline(&since(3_100, -100, 0)),
            "Since your salary on 28 October 2026 you spent 3.100,00 €, 100,00 € more than you received."
        );
        assert_eq!(
            headline(&since(2_600, -100, 500)),
            "Since your salary on 28 October 2026 you spent 2.600,00 € and moved 500,00 € to savings or your other accounts.",
            "moving money isn't spending more than received"
        );
        let invested = PeriodReport { invested: euros(2_500), with_depots: true, ..since(0, 3_000, 0) };
        assert_eq!(
            headline(&invested),
            "Since your salary on 28 October 2026 you spent 0,00 €; 3.000,00 € are left, 2.500,00 € of it invested."
        );
        let sold = PeriodReport { invested: euros(-1_000), with_depots: true, ..since(0, 3_000, 0) };
        assert_eq!(
            headline(&sold),
            "Since your salary on 28 October 2026 you spent 0,00 €; 3.000,00 € are left, with 1.000,00 € from securities sold."
        );
        let card = PeriodReport { only_credit_cards: true, ..since(500, -500, 0) };
        assert_eq!(headline(&card), "Since your salary on 28 October 2026 you spent 500,00 €.");
        let past = PeriodReport { is_current: false, ..since(1, 1, 0) };
        assert_eq!(salary_headline(&past, settings), None, "past periods");
        let month = PeriodReport { is_current: true, ..report(2, 1) };
        assert_eq!(salary_headline(&month, settings), None);
    }

    #[test]
    fn category_subtitles_combine_share_and_comparison() {
        let line = CategoryLine {
            kind: LineKind::Category(1),
            amount: euros(118),
            share_permille: Some(270),
            average: Some(Average { amount: euros(100), periods: 12 }),
            count: 3,
            children: Vec::new(),
        };
        let without = CategoryLine { average: None, ..line.clone() };
        assert_eq!(category_subtitle(&line, false, COMMA), "27% · 18% above the average of 12 periods");
        assert_eq!(category_subtitle(&line, true, COMMA), "27%", "the period still runs");
        assert_eq!(category_subtitle(&without, false, COMMA), "27%");
        let alone = CategoryLine { share_permille: None, count: 1, ..without };
        assert_eq!(category_subtitle(&alone, false, COMMA), "1 transaction");
    }

    #[test]
    fn the_trend_footer_says_what_is_usually_left_over_and_saved() {
        let settings = Settings::default();
        assert_eq!(
            trend_footer(Some(&usual(3_000, 2_580, 420)), false, settings),
            "Usually left over: 420,00 € per period (last 12 periods), savings rate 14%"
        );
        assert_eq!(
            trend_footer(Some(&usual(0, 100, -100)), false, settings),
            "Usually left over: -100,00 € per period (last 12 periods)"
        );
        assert_eq!(trend_footer(None, false, settings), "What is usual shows after 3 complete periods.");
        // The charts appear with what is usual, never before it.
        assert_eq!(trends_empty_text(), "Trends appear after 3 complete periods.");
        assert!(trend_footer(Some(&usual(3_000, 2_580, 420)), true, settings).ends_with(", with what was invested"));
    }

    fn budget(spent: i64, available: i64, carried: i64, pace: BudgetPace) -> BudgetStatus {
        BudgetStatus {
            budget_id: 1,
            category: 2,
            limit: euros(available - carried),
            carried: euros(carried),
            credited: euros(0),
            available: euros(available),
            spent: euros(spent),
            remaining: euros(available - spent),
            pace,
            rollover: carried != 0,
            count: 3,
        }
    }

    #[test]
    fn budgets_read_as_spent_of_available_and_what_is_left_or_over() {
        let settings = Settings::default();
        assert_eq!(
            budget_subtitle(&budget(312, 400, 0, BudgetPace::OnTrack), settings),
            "312,00 € of 400,00 € · 88,00 € left · On track"
        );
        assert_eq!(
            budget_subtitle(&budget(300, 400, 0, BudgetPace::AbovePace), settings),
            "300,00 € of 400,00 € · 100,00 € left",
            "the badge warns"
        );
        assert_eq!(
            budget_subtitle(&budget(438, 400, 0, BudgetPace::Over), settings),
            "438,00 € of 400,00 € · 38,00 € over"
        );
        assert_eq!(
            budget_subtitle(&budget(10, 440, 40, BudgetPace::OnTrack), settings),
            "10,00 € of 440,00 € · 40,00 € carried over · 430,00 € left · On track"
        );
        assert_eq!(
            budget_subtitle(&budget(10, 380, -20, BudgetPace::OnTrack), settings),
            "10,00 € of 380,00 € · 20,00 € less after overspending · 370,00 € left · On track"
        );
    }

    #[test]
    fn budget_badges_warn_in_words_and_say_more_to_screen_readers() {
        let settings = Settings::default();
        assert_eq!(budget_badge(&budget(312, 400, 0, BudgetPace::OnTrack), settings), None);
        let over = budget_badge(&budget(520, 400, 0, BudgetPace::Over), settings).unwrap();
        assert_eq!(over.level, AlertLevel::Over);
        assert_eq!((over.text.as_str(), over.accessible.as_str()), ("120,00 € over budget", "Over budget by 120,00 €"));
        let near = budget_badge(&budget(368, 400, 0, BudgetPace::Near), settings).unwrap();
        assert_eq!((near.level, near.text.as_str()), (AlertLevel::Approaching, "92% used"));
        assert_eq!(near.accessible, "Nearly used up: 92% of the budget");
        let fast = budget_badge(&budget(200, 400, 0, BudgetPace::AbovePace), settings).unwrap();
        assert_eq!((fast.level, fast.text.as_str()), (AlertLevel::Approaching, "Faster than planned"));
        assert!(!fast.accessible.is_empty());
    }

    #[test]
    fn period_badges_name_the_amount_and_for_a_shortfall_when() {
        let settings = Settings::default();
        let overspent = overspent_badge(euros(120), settings);
        assert_eq!((overspent.level, overspent.text.as_str()), (AlertLevel::Over, "120,00 € more spent than received"));
        assert_eq!(overspent.accessible, "Over: 120,00 € more spent than received");

        let today = date(2026, 11, 17);
        let shortfall = Shortfall { amount: euros(8), date: date(2026, 11, 24) };
        let salary = shortfall_badge(&shortfall, true, today, settings);
        assert_eq!((salary.level, salary.text.as_str()), (AlertLevel::Over, "Short by 8,00 € until your salary"));
        assert_eq!(
            salary.accessible,
            format!("Expected to be short by 8,00 € until your salary, from {}", day_text(date(2026, 11, 24), today))
        );
        assert_eq!(shortfall_badge(&shortfall, false, today, settings).text, "Short by 8,00 € before the period ends");
    }

    #[test]
    fn attention_rows_say_what_is_the_matter_and_where_to_look() {
        let settings = Settings::default();
        let today = date(2026, 11, 17);
        let end = date(2026, 11, 27);
        let text = |item: &Attention| attention_text(item, "Groceries", true, end, today, settings);

        let over = text(&Attention::Budget(budget(520, 400, 0, BudgetPace::Over)));
        assert_eq!(over.title, "Groceries: 120,00 € over budget");
        assert!(!over.subtitle.is_empty());
        let near = text(&Attention::Budget(budget(368, 400, 0, BudgetPace::Near)));
        assert_eq!(near.title, "Groceries: 92% of the budget used");
        assert_eq!(near.subtitle, format!("32,00 € left until {}", day_text(end, today)));
        let fast = text(&Attention::Budget(budget(200, 400, 0, BudgetPace::AbovePace)));
        assert_eq!(fast.title, "Groceries: spending faster than planned");

        let short = text(&Attention::Shortfall(Shortfall { amount: euros(8), date: date(2026, 11, 24) }));
        assert_eq!(short.title, "Short by 8,00 € until your salary");
        assert!(short.subtitle.contains(&day_text(date(2026, 11, 24), today)));
        let overspent = text(&Attention::Overspent { amount: euros(120) });
        assert_eq!(overspent.title, "120,00 € more spent than received");
    }

    #[test]
    fn a_category_trend_averages_up_to_twelve_complete_periods() {
        let point = |period_index, major| CategoryTrendPoint {
            period_index,
            complete: true,
            amount: euros(major),
            budget: None,
        };
        let mut points: Vec<CategoryTrendPoint> = (0..15).map(|index| point(index, index as i64)).collect();
        points[14].complete = false;
        let average = |points: &[CategoryTrendPoint]| category_trend_average(points).map(|a| (a.amount, a.periods));

        assert_eq!(average(&points), Some((eur(750), 12)), "periods 2 to 13: 7.50");
        assert_eq!(average(&points[..2]), None, "two complete periods");
        assert_eq!(average(&points[..3]), Some((euros(1), 3)));
        points[1].complete = false;
        assert_eq!(average(&points[..4]), Some((eur(167), 3)), "0, 2 and 3: a gap is left out");
    }

    #[test]
    fn a_first_period_that_began_before_the_history_is_in_no_average() {
        use kontofux_core::reports::{Analysis, BuiltinCategory, ReportScope};
        use kontofux_core::{AccountType, Transaction};
        let mut database = Database::empty();
        let giro = database.add_account("Bank", "Giro".into(), AccountType::Checking, euros(0));
        database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
        // The bank's history begins on 29 August; 400 € a month since.
        for (month, day, major) in [(8, 29, -10), (9, 10, -400), (10, 10, -400), (11, 10, -400), (12, 10, -400)] {
            let booked = date(2026, month, day);
            let tx = Transaction {
                counterparty: "REWE Markt".into(),
                amount: euros(major),
                booking_date: booked,
                ..Transaction::default()
            };
            database.add_transaction(giro, tx).unwrap();
        }
        let analysis = Analysis::build(&database, date(2026, 12, 17));
        let groceries =
            database.categories().iter().find(|c| c.builtin == Some(BuiltinCategory::Groceries)).unwrap().id;
        let current = analysis.current_period(ReportScope::All);
        let report = analysis.period_report(ReportScope::All, current).unwrap().unwrap();
        let trend = analysis.category_trend(ReportScope::All, groceries, usize::MAX).unwrap();

        let average = Some(Average { amount: euros(400), periods: 3 });
        assert_eq!(report.spending_by_category[0].average, average);
        assert_eq!(category_trend_average(&trend), average);
    }

    #[test]
    fn the_category_trend_is_written_out() {
        let settings = Settings::default();
        let today = date(2026, 3, 20);
        let point = |index, major| CategoryTrendPoint {
            period_index: index,
            complete: true,
            amount: euros(major),
            budget: None,
        };
        let average = Some(Average { amount: euros(250), periods: 3 });
        let points = [
            (point(0, 300), period(date(2026, 1, 1), date(2026, 1, 31), PeriodStart::Calendar)),
            (point(1, 200), period(date(2026, 2, 1), date(2026, 2, 28), PeriodStart::Calendar)),
        ];
        let text = category_trend_summary("Groceries", &points, average, today, settings).unwrap();
        assert!(text.starts_with("Groceries in 2 periods from "), "{text}");
        assert!(text.contains("Highest: 300,00 €") && text.contains("Lowest: 200,00 €"), "{text}");
        assert!(text.ends_with("Average 250,00 € per period (last 3 periods)"), "{text}");
        assert_eq!(category_trend_summary("Groceries", &[], None, today, settings), None);
        assert_eq!(
            category_trend_footer(average, Some(euros(400)), settings),
            "Average 250,00 € per period (last 3 periods) · Budget 400,00 €"
        );
        assert_eq!(category_trend_footer(None, None, settings), "An average shows after 3 complete periods.");
    }

    #[test]
    fn the_chart_label_adds_the_year_in_january() {
        let mut p = period(date(2026, 12, 28), date(2027, 1, 27), SALARY);
        assert_eq!(chart_label(&p), "Jan '27");
        p.label_month = Month { year: 2026, month: 11 };
        assert_eq!(chart_label(&p), "Nov");
    }

    fn series(status: SeriesStatus, kind: AmountKind) -> RecurringSeries {
        use kontofux_core::reports::{Direction, PayeeKey, SeriesKey};
        RecurringSeries {
            key: SeriesKey { payee: PayeeKey::Name("telekom".into()), direction: Direction::Out, amount: eur(3_995) },
            name: "Telekom".into(),
            cadence: Cadence::Monthly,
            amount_kind: kind,
            expected_amount: eur(3_995),
            price_change: None,
            last_date: date(2026, 11, 3),
            next_date: date(2026, 12, 3),
            status,
            decision: None,
            manual: None,
            confidence: 90,
            category: None,
            account: 1,
            own_transfer: false,
            salary: false,
            saving: false,
            transactions: vec![1, 2, 3],
        }
    }

    #[test]
    fn only_a_fixed_costs_price_change_is_coloured_dearer_worse_cheaper_better() {
        use kontofux_core::reports::{Direction, PayeeKey, SeriesKey};
        let change = |from, to| Some(PriceChange { from: eur(from), to: eur(to), since: date(2026, 9, 4) });
        let cost = |price_change| RecurringSeries { price_change, ..series(SeriesStatus::Active, AmountKind::Fixed) };
        assert_eq!(price_change_development(&cost(change(3_995, 4_495))), Development::Worse);
        assert_eq!(price_change_development(&cost(change(4_495, 3_995))), Development::Better);
        assert_eq!(price_change_development(&cost(None)), Development::Same);
        let saving = RecurringSeries { saving: true, ..cost(change(3_995, 4_495)) };
        assert_eq!(price_change_development(&saving), Development::Same, "savings aren't a cost");
        let ended = RecurringSeries { status: SeriesStatus::PossiblyEnded, ..cost(change(3_995, 4_495)) };
        assert_eq!(price_change_development(&ended), Development::Same);
        let income = RecurringSeries {
            key: SeriesKey { payee: PayeeKey::Name("employer".into()), direction: Direction::In, amount: eur(300_000) },
            ..cost(change(290_000, 300_000))
        };
        assert_eq!(price_change_development(&income), Development::Same, "only fixed costs");
    }

    #[test]
    fn recurring_payments_say_how_often_and_when() {
        let today = date(2026, 11, 17);
        let active = series(SeriesStatus::Active, AmountKind::Fixed);
        assert_eq!(
            series_subtitle(&active, Some("Internet & Phone"), today),
            "Internet & Phone · Monthly · next 3 Dec"
        );
        let varying = series(SeriesStatus::Active, AmountKind::Variable);
        assert_eq!(series_subtitle(&varying, None, today), "Monthly · amount varies · next 3 Dec");
        let late = series(SeriesStatus::PossiblyEnded, AmountKind::Fixed);
        assert_eq!(series_subtitle(&late, None, date(2027, 1, 2)), "Monthly · expected 3 Dec 2026, not booked");
        // Active for half a year, but not "next" on a day long past.
        let yearly = RecurringSeries { cadence: Cadence::Yearly, ..active };
        assert_eq!(series_subtitle(&yearly, None, date(2026, 12, 18)), "Yearly · next 3 Dec", "15 days late");
        assert_eq!(series_subtitle(&yearly, None, date(2026, 12, 19)), "Yearly · expected 3 Dec, not booked");
        let ended = series(SeriesStatus::Ended, AmountKind::Fixed);
        assert_eq!(series_subtitle(&ended, None, today), "Monthly · last 3 Nov");
        assert_eq!(cadence_text(Cadence::Quarterly), "Every 3 months");
        let change = PriceChange { from: eur(999), to: eur(1_199), since: date(2026, 9, 4) };
        assert_eq!(
            price_change_text(change, Settings::default()),
            ("+2,00 € · was 9,99 €".to_string(), "2,00 € more, was 9,99 €".to_string())
        );
        let cheaper = PriceChange { from: eur(1_199), to: eur(999), since: date(2026, 9, 4) };
        assert_eq!(price_change_text(cheaper, Settings::default()).0, "-2,00 € · was 11,99 €");
    }

    #[test]
    fn a_payment_marked_by_the_user_says_so() {
        use kontofux_core::reports::ManualRecurring;
        let today = date(2026, 11, 17);
        let detected = series(SeriesStatus::Active, AmountKind::Fixed);
        assert_eq!(series_membership(SeriesMembership::of(&detected)), "Monthly · found automatically");
        let marked = RecurringSeries {
            manual: Some(ManualRecurring {
                key: detected.key.clone(),
                cadence: Cadence::Monthly,
                next: None,
                transaction: 3,
            }),
            ..detected
        };
        assert_eq!(series_membership(SeriesMembership::of(&marked)), "Monthly · marked by you");
        assert_eq!(series_subtitle(&marked, None, today), "Monthly · marked by you · next 3 Dec");
    }

    #[test]
    fn the_recurring_summary_names_fixed_costs_and_income_per_month() {
        let report = |out: i64, income: i64| RecurringReport {
            currency: Currency::EUR,
            series: Vec::new(),
            monthly_out: eur(out),
            monthly_in: eur(income),
            monthly_saved: eur(0),
        };
        assert_eq!(recurring_summary(&report(0, 0), Settings::default()), None);
        assert_eq!(
            recurring_summary(&report(123_400, 0), Settings::default()).as_deref(),
            Some("About 1.234,00 € per month in fixed costs and subscriptions.")
        );
        let both = recurring_summary(&report(100, 340_000), Settings::default()).unwrap();
        assert!(both.ends_with(" Regular income: about 3.400,00 € per month."), "{both}");
        let saving = RecurringReport { monthly_saved: euros(500), ..report(0, 0) };
        assert_eq!(
            recurring_summary(&saving, Settings::default()).as_deref(),
            Some("Regular savings: about 500,00 € per month.")
        );
    }

    #[test]
    fn per_day_amounts_drop_cents_from_ten_on() {
        assert_eq!(per_day_amount(eur(2_399)), eur(2_300), "rounded down");
        assert_eq!(per_day_amount(eur(1_000)), eur(1_000));
        assert_eq!(per_day_amount(eur(999)), eur(999), "small amounts keep their cents");
        assert_eq!(per_day_amount(eur(0)), eur(0));
    }

    fn forecast(projection: Option<kontofux_core::reports::Projection>, overdue: bool) -> Forecast {
        Forecast {
            currency: Currency::EUR,
            period_end: date(2026, 11, 27),
            days_left: 10,
            balance_now: euros(1_000),
            due: Vec::new(),
            due_in: eur(0),
            due_out: eur(0),
            ahead: Vec::new(),
            salary_overdue: overdue,
            projection,
            actual: vec![kontofux_core::reports::ForecastDay { date: date(2026, 11, 17), balance: euros(1_000) }],
        }
    }

    fn projection(expected: i64, per_day: Option<i64>) -> kontofux_core::reports::Projection {
        kontofux_core::reports::Projection {
            expected_end: euros(expected),
            low_end: euros(expected - 130),
            high_end: euros(expected + 120),
            everyday_out: euros(200),
            per_day: per_day.map(euros),
            periods: 6,
            days: Vec::new(),
        }
    }

    #[test]
    fn the_forecast_names_the_expected_end_its_range_and_what_is_left_per_day() {
        let settings = Settings::default();
        let text = forecast_text(&forecast(Some(projection(412, Some(23))), false), true, settings);
        assert_eq!(text.headline, "Expected before your next salary: 412,00 €");
        assert_eq!(text.lines, ["Likely between 282,00 € and 532,00 €", "About 23,00 € per day until your salary"]);
        assert_eq!(text.note, "From your regular payments and everyday spending in the last 6 periods.");

        let calendar = forecast_text(&forecast(Some(projection(-50, Some(0))), false), false, settings);
        assert_eq!(calendar.headline, "Expected at the end of the period: -50,00 €");
        assert_eq!(calendar.lines[1], "Nothing is left to spend per day after the payments still due.");

        let without_checking = forecast_text(&forecast(Some(projection(412, None)), false), true, settings);
        assert_eq!(without_checking.lines.len(), 1);
    }

    #[test]
    fn the_forecast_is_honest_about_a_late_salary_and_too_little_history() {
        let settings = Settings::default();
        let late = forecast_text(&forecast(Some(projection(412, Some(23))), true), true, settings);
        assert!(late.headline.starts_with("Your salary is late"), "{}", late.headline);
        assert!(late.lines.is_empty());
        let new = forecast_text(&forecast(None, false), true, settings);
        assert_eq!(new.headline, "A forecast needs at least 3 complete periods of history.");
        assert_eq!(
            forecast_summary(&forecast(None, false), date(2026, 11, 17), settings).as_deref(),
            Some("Balance today 1.000,00 €.")
        );
    }

    #[test]
    fn payments_still_due_are_summed_and_dated() {
        use kontofux_core::reports::{Direction, PayeeKey, SeriesKey};
        let today = date(2026, 11, 17);
        let payment = |day: u32, minor: i64| DuePayment {
            date: date(2026, 11, day),
            amount: eur(minor),
            name: "Telekom".into(),
            category: None,
            cadence: Cadence::Monthly,
            key: SeriesKey {
                payee: PayeeKey::Name("telekom".into()),
                direction: Direction::Out,
                amount: eur(minor.abs()),
            },
        };
        let mut due = forecast(None, false);
        assert_eq!(due_summary(&due, Settings::default()), "Nothing more is due in this period.");
        due.due = vec![payment(15, -3_995), payment(20, -78_005), payment(25, 25_000)];
        due.due_out = eur(82_000);
        due.due_in = eur(25_000);
        assert_eq!(due_summary(&due, Settings::default()), "820,00 € in 2 payments · 250,00 € coming in");
        let ahead = AheadPayment {
            transaction: 9,
            date: date(2026, 12, 1),
            amount: euros(-950),
            name: "Vermieter".into(),
            booked: false,
        };
        assert_eq!(ahead_subtitle(&ahead, today), "1 Dec · after this period, not counted yet");
        let booked = AheadPayment { booked: true, ..ahead.clone() };
        assert_eq!(ahead_subtitle(&booked, today), "1 Dec · after this period, already in the balance");
        due.ahead = vec![ahead];
        assert!(due_summary(&due, Settings::default()).ends_with(" · 1 dated after this period"));
        assert_eq!(due_subtitle(&due.due[0], today), "expected 15 Nov, late · Monthly");
        assert_eq!(due_subtitle(&due.due[1], today), "20 Nov · Monthly");
    }

    #[test]
    fn a_budget_bar_reads_as_spent_of_available() {
        let status = budget(312, 400, 0, BudgetPace::OnTrack);
        assert_eq!(budget_value_text(&status, Settings::default()), "312,00 € of 400,00 € spent, 88,00 € left");
        let over = budget(438, 400, 0, BudgetPace::Over);
        assert_eq!(budget_value_text(&over, Settings::default()), "438,00 € of 400,00 € spent, 38,00 € over");
    }

    #[test]
    fn transfers_and_their_lines_are_named() {
        use kontofux_core::reports::PayeeKey;

        assert_eq!(transfer_text(Some("Tagesgeld"), false), "To “Tagesgeld”");
        assert_eq!(transfer_text(Some("Tagesgeld"), true), "From “Tagesgeld”");
        assert_eq!(transfer_text(None, true), "From your other account");

        let accounts: HashMap<TransferCounterpart, String> =
            [(TransferCounterpart::Account(1), "Giro".to_string())].into();
        let name = |kind, direction| line_name(kind, direction, &accounts);
        assert_eq!(name(LineKind::Category(1), Direction::Out), None);
        assert_eq!(name(LineKind::Savings, Direction::Out).unwrap(), "To Savings and Investments");
        assert_eq!(name(LineKind::Savings, Direction::In).unwrap(), "From Savings and Investments");
        assert_eq!(name(LineKind::OtherAccounts, Direction::In).unwrap(), "From Your Other Accounts");
        assert_eq!(name(LineKind::Refunds, Direction::In).unwrap(), "Refunded Spending");
        assert_eq!(name(LineKind::Account(TransferCounterpart::Account(1)), Direction::Out).unwrap(), "Giro");
        assert_eq!(name(LineKind::Account(TransferCounterpart::Unknown), Direction::Out).unwrap(), "Unknown Account");

        let suggestion = TransferSuggestion {
            key: PayeeKey::Iban("DE02120300000000202051".into()),
            name: "Max Mustermann".into(),
            iban: Some("DE02120300000000202051".into()),
            reason: SuggestionReason::OwnName,
            transactions: vec![1, 2],
            latest: date(2026, 11, 3),
            total: euros(-200),
            moved: euros(200),
        };
        let subtitle = suggestion_subtitle(&suggestion, Settings::default());
        // The date follows the locale.
        assert!(
            subtitle.text.starts_with(
                "Named like an account holder · DE02120300000000202051 · 2 transactions · -200,00 € · latest "
            ),
            "{subtitle:?}"
        );
        assert_eq!(subtitle.iban.map(|iban| &subtitle.text[iban]), Some("DE02120300000000202051"));
    }

    #[test]
    fn the_summary_names_money_moved_and_refunds() {
        let settings = Settings::default();
        assert!(composition_lines(&report(1_000, 500), settings).is_empty());
        let refunded = PeriodReport { refunds: euros(120), ..report(1_000, 500) };
        assert_eq!(composition_lines(&refunded, settings), ["120,00 € refunded is taken off the spending of its categories; what is more than was spent there is income."]);
        let moved = PeriodReport { moved_in: euros(300), moved_out: euros(50), ..refunded };
        assert_eq!(
            composition_lines(&moved, settings),
            [
                "Moved: 300,00 € in, 50,00 € out (savings, your other accounts and categories that count as neither income nor spending).",
                "120,00 € refunded is taken off the spending of its categories; what is more than was spent there is income."
            ]
        );
    }
}
