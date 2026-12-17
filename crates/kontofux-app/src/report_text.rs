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
    AlertLevel, AmountKind, Attention, BudgetPace, BudgetStatus, Cadence, CategoryTrendPoint, Direction, DuePayment,
    Forecast, LineKind, NextSalary, Pace, PayDay, Period, PeriodMode, PeriodReport, PeriodStart, PriceChange,
    RecurringReport, RecurringSeries, SalaryAnalysis, SeriesStatus, Shift, Shortfall, SuggestionReason,
    TransferCounterpart, TransferFound, TransferSuggestion, TrendPoint,
};
use kontofux_core::{Database, Date, Money, NumberFormat, Settings};

use crate::dates;
use crate::i18n;
use crate::iban_text::{IbanText, Piece};

/// Changes within this many thousandths of the average read as "about as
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

/// How `amount` compares with `average`, e.g. "18 % more than usual";
/// `None` without a positive average.
pub fn comparison_text(amount: Money, average: Money, format: NumberFormat) -> Option<String> {
    let average_minor = i128::from(average.minor());
    if average_minor <= 0 || average.currency() != amount.currency() {
        return None;
    }
    let difference = (i128::from(amount.minor()) - average_minor) * 1000 / average_minor;
    if difference.abs() < USUAL_PERMILLE {
        return Some(gettext("about as usual"));
    }
    let percent = percent_text(i32::try_from(difference.abs()).unwrap_or(i32::MAX), format);
    Some(if difference > 0 {
        // Translators: {percent} e.g. "18 %".
        gettext("{percent} more than usual").replace("{percent}", &percent)
    } else {
        gettext("{percent} less than usual").replace("{percent}", &percent)
    })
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
    // Purchases: money moved to own accounts isn't spent.
    let purchases = report.spending.checked_sub(report.moved_out).unwrap_or(report.spending);
    let spent = money_text(settings, purchases);
    let left_over = report.left_over;
    Some(if report.saved.is_negative() {
        let over = magnitude_text(report.saved, settings);
        // Translators: {date} e.g. "28 October 2026", {spent} and {over}
        // amounts.
        gettext("Since your salary on {date} you spent {spent}, {over} more than you received.")
            .replace("{date}", &date)
            .replace("{spent}", &spent)
            .replace("{over}", &over)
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
        // Translators: {date} e.g. "28 October 2026", {spent} and {left}
        // amounts.
        gettext("Since your salary on {date} you spent {spent}; {left} are left.")
            .replace("{date}", &date)
            .replace("{spent}", &spent)
            .replace("{left}", &money_text(settings, left_over))
    })
}

/// "Average 2.900,00 €", or with a comparison, "Average 2.900,00 € · 18 %
/// more than usual" is left to the caller.
pub fn average_text(average: Money, settings: Settings) -> String {
    // Translators: the average of earlier periods, e.g. "Average 2.900,00 €".
    gettext("Average {amount}").replace("{amount}", &money_text(settings, average))
}

/// The pace line of the current period.
pub fn pace_text(pace: Pace, settings: Settings) -> String {
    // Translators: {spent} and {usual} are amounts.
    gettext("{spent} spent so far. Usually {usual} by this day.")
        .replace("{spent}", &money_text(settings, pace.spent_so_far))
        .replace("{usual}", &money_text(settings, pace.typical_by_this_day))
}

/// A category line's subtitle: its share and how it compares with earlier
/// periods, e.g. "27 % · 18 % more than usual".
pub fn category_subtitle(
    amount: Money,
    share_permille: Option<i32>,
    average: Option<Money>,
    count: usize,
    format: NumberFormat,
) -> String {
    let mut parts = Vec::new();
    if let Some(share) = share_permille {
        parts.push(percent_text(share, format));
    }
    if let Some(comparison) = average.and_then(|average| comparison_text(amount, average, format)) {
        parts.push(comparison);
    }
    if parts.is_empty() || share_permille.is_none() {
        parts.push(
            ngettext("{n} transaction", "{n} transactions", self::count(count)).replace("{n}", &count.to_string()),
        );
    }
    parts.join(" · ")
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
    let total: i128 = points.iter().map(|(point, _)| i128::from(point.left_over.minor())).sum();
    let average = i64::try_from(total / points.len() as i128).unwrap_or(0);
    let average = Money::from_minor(average, last.0.left_over.currency());
    Some(
        // Translators: the income and spending chart for screen readers.
        // {n} is a number of periods, {start} and {end} days, {highest} and
        // {lowest} amounts with their period, {average} an amount.
        gettext("Income and spending of {n} periods from {start} to {end}. Most spent: {highest}. Least spent: {lowest}. Average left over: {average}.")
            .replace("{n}", &points.len().to_string())
            .replace("{start}", &dates::format_date(first.1.start))
            .replace("{end}", &dates::format_date(last.1.end.min(today)))
            .replace("{highest}", &amount_in_period(highest, today, settings))
            .replace("{lowest}", &amount_in_period(lowest, today, settings))
            .replace("{average}", &money_text(settings, average)),
    )
}

fn amount_in_period((point, period): &(TrendPoint, Period), today: Date, settings: Settings) -> String {
    // Translators: an amount and a period, e.g. "1.200,00 € (28 Oct – 27
    // Nov)".
    gettext("{amount} ({period})")
        .replace("{amount}", &money_text(settings, point.spending))
        .replace("{period}", &period_title(period, today))
}

/// The line under the chart: the average left over and savings rate of
/// the complete periods shown.
pub fn trend_footer(points: &[TrendPoint], settings: Settings) -> Option<String> {
    let (first, _) = points.split_first()?;
    let currency = first.left_over.currency();
    let income: i128 = points.iter().map(|point| i128::from(point.real_income.minor())).sum();
    let saved: i128 = points.iter().map(|point| i128::from(point.saved.minor())).sum();
    let left: i128 = points.iter().map(|point| i128::from(point.left_over.minor())).sum();
    let average = Money::from_minor(i64::try_from(left / points.len() as i128).ok()?, currency);
    let amount = money_text(settings, average);
    if income > 0 {
        let rate = i32::try_from(saved * 1000 / income).ok()?;
        // Translators: {amount} e.g. "410,00 €", {rate} e.g. "14 %".
        Some(
            gettext("Left over on average {amount} per period, savings rate {rate}")
                .replace("{amount}", &amount)
                .replace("{rate}", &percent_text(rate, settings.number_format())),
        )
    } else {
        Some(gettext("Left over on average {amount} per period").replace("{amount}", &amount))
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
        // Translators: {date} e.g. "3 Dec".
        SeriesStatus::Active => gettext("next {date}").replace("{date}", &day_text(series.next_date, today)),
        // Translators: {date} e.g. "3 Nov".
        SeriesStatus::PossiblyEnded => {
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

/// A recent price change, e.g. "was 9,99 €".
pub fn price_change_text(change: PriceChange, settings: Settings) -> String {
    // Translators: the amount before a price change, e.g. "was 9,99 €".
    gettext("was {amount}").replace("{amount}", &money_text(settings, change.from))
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
            headline: gettext("A forecast needs at least two complete periods of history."),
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
    if forecast.due.is_empty() {
        return gettext("Nothing more is due in this period.");
    }
    let mut text = if forecast.due_out.is_zero() {
        let n = forecast.due.len();
        ngettext("{n} payment", "{n} payments", count(n)).replace("{n}", &n.to_string())
    } else {
        // The amount out is spread over the payments out only.
        let n = forecast.due.iter().filter(|p| p.amount.is_negative()).count();
        // Translators: {amount} e.g. "820,00 €", {n} the number of
        // payments.
        ngettext("{amount} in {n} payment", "{amount} in {n} payments", count(n))
            .replace("{amount}", &money_text(settings, forecast.due_out))
            .replace("{n}", &n.to_string())
    };
    if !forecast.due_in.is_zero() {
        text.push_str(" · ");
        // Translators: {amount} e.g. "250,00 €" of regular income.
        text.push_str(&gettext("{amount} coming in").replace("{amount}", &money_text(settings, forecast.due_in)));
    }
    text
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

/// The mean of the newest twelve complete periods of a category trend
/// (the current period `current` left out), with at least two.
pub fn category_trend_average(points: &[CategoryTrendPoint], current: usize) -> Option<Money> {
    let complete: Vec<&CategoryTrendPoint> =
        points.iter().filter(|point| point.period_index != current).rev().take(12).collect();
    if complete.len() < 2 {
        return None;
    }
    let currency = complete[0].amount.currency();
    let total: i128 = complete.iter().map(|point| i128::from(point.amount.minor())).sum();
    let count = complete.len() as i128;
    // Half away from zero.
    let rounded = (2 * total + total.signum() * count) / (2 * count);
    Some(Money::from_minor(i64::try_from(rounded).ok()?, currency))
}

/// What the category trend chart shows, for screen readers: `points` are
/// the newest periods shown.
pub fn category_trend_summary(
    name: &str,
    points: &[(CategoryTrendPoint, Period)],
    average: Option<Money>,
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
/// current budget, e.g. "Average 312,00 € per period · Budget 400,00 €".
pub fn category_trend_footer(average: Option<Money>, budget: Option<Money>, settings: Settings) -> String {
    let mut parts = Vec::new();
    if let Some(average) = average {
        // Translators: {amount} e.g. "312,00 €".
        parts.push(gettext("Average {amount} per period").replace("{amount}", &money_text(settings, average)));
    }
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

/// What the summary's income and spending hold besides income and
/// purchases, e.g. "Income includes 120,00 € refunded and 500,00 € from
/// your other accounts."; empty lines are left out.
pub fn composition_lines(report: &PeriodReport, settings: Settings) -> Vec<String> {
    let mut lines = Vec::new();
    let amount = |money: Money| money_text(settings, money);
    match (report.refunds.is_zero(), report.moved_in.is_zero()) {
        (true, true) => {}
        // Translators: {refunds} and {moved} are amounts.
        (false, false) => lines.push(
            gettext("Income includes {refunds} refunded and {moved} from savings or your other accounts.")
                .replace("{refunds}", &amount(report.refunds))
                .replace("{moved}", &amount(report.moved_in)),
        ),
        (false, true) => {
            lines.push(gettext("Income includes {refunds} refunded.").replace("{refunds}", &amount(report.refunds)))
        }
        (true, false) => lines.push(
            gettext("Income includes {moved} from savings or your other accounts.")
                .replace("{moved}", &amount(report.moved_in)),
        ),
    }
    if !report.moved_out.is_zero() {
        // Translators: {moved} is an amount.
        lines.push(
            gettext("Spending includes {moved} moved to savings or your other accounts.")
                .replace("{moved}", &amount(report.moved_out)),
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

    #[test]
    fn comparisons_name_the_change_or_call_it_usual() {
        assert_eq!(comparison_text(euros(118), euros(100), COMMA).unwrap(), "18% more than usual");
        assert_eq!(comparison_text(euros(88), euros(100), COMMA).unwrap(), "12% less than usual");
        assert_eq!(comparison_text(euros(104), euros(100), COMMA).unwrap(), "about as usual");
        assert_eq!(comparison_text(euros(10), eur(0), COMMA), None, "no average to compare with");
        assert_eq!(comparison_text(euros(10), euros(-5), COMMA), None);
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

        let report = |period: Period, is_current, spending: i64, left_over: i64, moved_out: i64| PeriodReport {
            period_index: 0,
            period,
            is_current,
            currency: kontofux_core::Currency::EUR,
            income: euros(spending + left_over),
            spending: euros(spending),
            left_over: euros(left_over),
            refunds: euros(0),
            moved_in: euros(0),
            moved_out: euros(moved_out),
            saved: euros(left_over + moved_out),
            savings_rate_permille: None,
            average: None,
            spending_by_category: Vec::new(),
            income_by_category: Vec::new(),
            uncategorised_count: 0,
            transaction_count: 0,
            pending_count: 0,
            pace: None,
            excluded_currencies: Vec::new(),
        };
        assert_eq!(
            salary_headline(&report(current, true, 1_234, 1_766, 0), settings).unwrap(),
            "Since your salary on 28 October 2026 you spent 1.234,00 €; 1.766,00 € are left."
        );
        assert_eq!(
            salary_headline(&report(current, true, 3_100, -100, 0), settings).unwrap(),
            "Since your salary on 28 October 2026 you spent 3.100,00 €, 100,00 € more than you received."
        );
        assert_eq!(
            salary_headline(&report(current, true, 3_100, -100, 500), settings).unwrap(),
            "Since your salary on 28 October 2026 you spent 2.600,00 € and moved 500,00 € to savings or your other accounts.",
            "moving money isn't spending more than received"
        );
        assert_eq!(salary_headline(&report(current, false, 1, 1, 0), settings), None, "past periods");
        let month = period(date(2026, 11, 1), date(2026, 11, 30), PeriodStart::Calendar);
        assert_eq!(salary_headline(&report(month, true, 1, 1, 0), settings), None);
    }

    #[test]
    fn category_subtitles_combine_share_and_comparison() {
        assert_eq!(category_subtitle(euros(118), Some(270), Some(euros(100)), 3, COMMA), "27% · 18% more than usual");
        assert_eq!(category_subtitle(euros(118), Some(270), None, 3, COMMA), "27%");
        assert_eq!(category_subtitle(euros(-5), None, None, 1, COMMA), "1 transaction");
    }

    #[test]
    fn the_trend_footer_averages_left_over_and_savings_rate() {
        let point = |income, spending| TrendPoint {
            period_index: 0,
            income: euros(income),
            spending: euros(spending),
            left_over: euros(income - spending),
            real_income: euros(income),
            saved: euros(income - spending),
            savings_rate_permille: None,
        };
        let settings = Settings::default();

        assert_eq!(
            trend_footer(&[point(3_000, 2_600), point(3_000, 2_560)], settings).unwrap(),
            "Left over on average 420,00 € per period, savings rate 14%"
        );
        assert_eq!(trend_footer(&[point(0, 100)], settings).unwrap(), "Left over on average -100,00 € per period");
        assert_eq!(trend_footer(&[], settings), None);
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
        let point = |period_index, major| CategoryTrendPoint { period_index, amount: euros(major), budget: None };
        let points: Vec<CategoryTrendPoint> = (0..15).map(|index| point(index, index as i64)).collect();

        assert_eq!(category_trend_average(&points, 14), Some(eur(750)), "periods 2 to 13: 7.50");
        assert_eq!(category_trend_average(&points[..2], 1), None, "one complete period");
        assert_eq!(category_trend_average(&[point(0, 1), point(1, 2)], 5), Some(eur(150)));
        assert_eq!(category_trend_average(&[point(0, 0), point(1, 0), point(2, 0)], 9), Some(eur(0)));
        let negative = [CategoryTrendPoint { amount: eur(-1), ..point(0, 0) }, point(1, 0)];
        assert_eq!(category_trend_average(&negative, 9), Some(eur(-1)), "-0.5 rounds away from zero");
    }

    #[test]
    #[ignore = "R5: the trend averages count the incomplete first period"]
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

        assert_eq!(report.spending_by_category[0].average, Some(euros(400)));
        assert_eq!(category_trend_average(&trend, current), Some(euros(400)));
    }

    #[test]
    fn the_category_trend_is_written_out() {
        let settings = Settings::default();
        let today = date(2026, 3, 20);
        let point = |index, major| CategoryTrendPoint { period_index: index, amount: euros(major), budget: None };
        let points = [
            (point(0, 300), period(date(2026, 1, 1), date(2026, 1, 31), PeriodStart::Calendar)),
            (point(1, 200), period(date(2026, 2, 1), date(2026, 2, 28), PeriodStart::Calendar)),
        ];
        let text = category_trend_summary("Groceries", &points, Some(euros(250)), today, settings).unwrap();
        assert!(text.starts_with("Groceries in 2 periods from "), "{text}");
        assert!(text.contains("Highest: 300,00 €") && text.contains("Lowest: 200,00 €"), "{text}");
        assert!(text.ends_with("Average 250,00 € per period"), "{text}");
        assert_eq!(category_trend_summary("Groceries", &[], None, today, settings), None);
        assert_eq!(
            category_trend_footer(Some(euros(312)), Some(euros(400)), settings),
            "Average 312,00 € per period · Budget 400,00 €"
        );
        assert_eq!(category_trend_footer(None, None, settings), "");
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
            transactions: vec![1, 2, 3],
        }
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
        let ended = series(SeriesStatus::Ended, AmountKind::Fixed);
        assert_eq!(series_subtitle(&ended, None, today), "Monthly · last 3 Nov");
        assert_eq!(cadence_text(Cadence::Quarterly), "Every 3 months");
        let change = PriceChange { from: eur(999), to: eur(1_199), since: date(2026, 9, 4) };
        assert_eq!(price_change_text(change, Settings::default()), "was 9,99 €");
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
        };
        assert_eq!(recurring_summary(&report(0, 0), Settings::default()), None);
        assert_eq!(
            recurring_summary(&report(123_400, 0), Settings::default()).as_deref(),
            Some("About 1.234,00 € per month in fixed costs and subscriptions.")
        );
        let both = recurring_summary(&report(100, 340_000), Settings::default()).unwrap();
        assert!(both.ends_with(" Regular income: about 3.400,00 € per month."), "{both}");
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
        assert_eq!(new.headline, "A forecast needs at least two complete periods of history.");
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
    fn the_summary_says_what_income_and_spending_include() {
        let report = |refunds: i64, moved_in: i64, moved_out: i64| PeriodReport {
            period_index: 0,
            period: period(date(2026, 11, 1), date(2026, 11, 30), PeriodStart::Calendar),
            is_current: true,
            currency: kontofux_core::Currency::EUR,
            income: euros(1_000),
            spending: euros(500),
            left_over: euros(500),
            refunds: euros(refunds),
            moved_in: euros(moved_in),
            moved_out: euros(moved_out),
            saved: euros(500),
            savings_rate_permille: None,
            average: None,
            spending_by_category: Vec::new(),
            income_by_category: Vec::new(),
            uncategorised_count: 0,
            transaction_count: 0,
            pending_count: 0,
            pace: None,
            excluded_currencies: Vec::new(),
        };
        let settings = Settings::default();
        assert!(composition_lines(&report(0, 0, 0), settings).is_empty());
        assert_eq!(composition_lines(&report(120, 0, 0), settings), ["Income includes 120,00 € refunded."]);
        assert_eq!(
            composition_lines(&report(120, 300, 50), settings),
            [
                "Income includes 120,00 € refunded and 300,00 € from savings or your other accounts.",
                "Spending includes 50,00 € moved to savings or your other accounts."
            ]
        );
    }
}
