/* forecast_text.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The forecast in words (`kontofux_core::reports::Outlook`): one row per
// period with its lowest balance first, what the start of the next period
// leaves, the payments still due and one row per checking account of a
// group. Everything is an expectation and says so; a warning is a badge,
// never only a colour.

use kontofux_core::reports::{
    AccountOutlook, AheadPayment, AlertLevel, Attention, Certainty, ExpectedPayment, ExpectedSource, LateSalary,
    LowPoint, Outlook, OutlookPeriod, SeriesKey, Shortfall, MIN_USUAL_PERIODS,
};
use kontofux_core::{Date, Money, Settings};

use crate::dates::format_timestamp;
use crate::i18n::{gettext, ngettext};
use crate::report_text::{cadence_text, count, day_text, magnitude_text, money_text, Badge};

/// A period of the forecast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeriodRow {
    pub title: String,
    /// When the balance is lowest, and what the period ends with.
    pub subtitle: String,
    /// The lowest balance.
    pub amount: String,
    pub negative: bool,
}

/// The rows of the current and the next period; `salary_periods`: the next
/// one starts with the salary.
pub fn period_rows(outlook: &Outlook, salary_periods: bool, today: Date, settings: Settings) -> [PeriodRow; 2] {
    let titles = [current_period_title(salary_periods), gettext("Next Period")];
    let mut titles = titles.into_iter();
    outlook.periods.map(|period| PeriodRow {
        title: titles.next().unwrap_or_default(),
        subtitle: format!(
            "{}\n{}",
            lowest_text(&period.lowest, today),
            end_text(&period, outlook.everyday_from.is_some(), today, settings)
        ),
        amount: money_text(settings, period.lowest.balance),
        negative: period.lowest.balance.is_negative(),
    })
}

fn current_period_title(salary_periods: bool) -> String {
    if salary_periods {
        // Translators: a row of the forecast: the days until the next salary.
        gettext("Until Your Salary")
    } else {
        gettext("This Period")
    }
}

/// When the balance is lowest, e.g. "Lowest on 29 Dec, below zero from 23
/// Dec".
fn lowest_text(lowest: &LowPoint, today: Date) -> String {
    let day = day_text(lowest.date, today);
    match lowest.below_zero_from {
        Some(from) if from != lowest.date => {
            // Translators: when a balance is lowest; dates like "29 Dec".
            gettext("Lowest on {date}, below zero from {from}")
                .replace("{date}", &day)
                .replace("{from}", &day_text(from, today))
        }
        _ if lowest.date == today => gettext("Lowest today"),
        // Translators: when a balance is lowest; {date} e.g. "29 Dec".
        _ => gettext("Lowest on {date}").replace("{date}", &day),
    }
}

fn end_text(period: &OutlookPeriod, with_range: bool, today: Date, settings: Settings) -> String {
    let text = if with_range {
        // Translators: how a period ends; {date} e.g. "29 Nov", the others
        // are amounts.
        gettext("{amount} on {date}, likely between {low} and {high}")
            .replace("{low}", &money_text(settings, period.low_end))
            .replace("{high}", &money_text(settings, period.high_end))
    } else {
        // Translators: how a period ends; {date} e.g. "29 Nov".
        gettext("{amount} on {date}")
    };
    text.replace("{amount}", &money_text(settings, period.expected_end)).replace("{date}", &day_text(period.end, today))
}

/// The forecast's most urgent warning.
pub fn forecast_badge(outlook: &Outlook, salary_periods: bool, today: Date, settings: Settings) -> Option<Badge> {
    match outlook.shortfall()? {
        Attention::Shortfall(shortfall) => Some(shortfall_badge(&shortfall, salary_periods, today, settings)),
        Attention::NextShortfall(shortfall) => Some(next_shortfall_badge(&shortfall, today, settings)),
        Attention::Overspent { .. } | Attention::Budget(_) => None,
    }
}

/// The badge of a forecast whose balance drops below zero before the
/// period ends (`salary_periods`: before the next salary).
pub(crate) fn shortfall_badge(shortfall: &Shortfall, salary_periods: bool, today: Date, settings: Settings) -> Badge {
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

/// The badge of a forecast whose balance drops below zero in the next period
/// only: an estimate that far ahead is less sure.
pub(crate) fn next_shortfall_badge(shortfall: &Shortfall, today: Date, settings: Settings) -> Badge {
    let fill = |text: String| {
        text.replace("{amount}", &magnitude_text(shortfall.amount, settings))
            .replace("{date}", &day_text(shortfall.date, today))
    };
    Badge {
        level: AlertLevel::Approaching,
        // Translators: a badge, {amount} e.g. "270,00 €", {date} e.g. "23 Dec".
        text: fill(gettext("Short by {amount} from {date}")),
        // Translators: what screen readers say for the badge.
        accessible: fill(gettext("Expected to be short by {amount} in the next period, from {date}")),
    }
}

/// A per-day amount as the forecast says it: whole currency units from
/// ten on (rounded down, never promising more), else as it is.
fn per_day_amount(amount: Money) -> Money {
    let unit = 10i64.pow(amount.currency().exponent());
    let minor = amount.minor();
    if minor >= 10 * unit {
        Money::from_minor(minor / unit * unit, amount.currency())
    } else {
        amount
    }
}

/// The lines below the periods: a late salary, whether the money lasts over
/// the start of the next period, and what is left per day until then.
pub fn details(outlook: &Outlook, salary_periods: bool, today: Date, settings: Settings) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    lines.extend(outlook.late_salary.as_ref().map(|late| late_salary_text(late, today, settings)));
    let start = outlook.start_of_next.balance;
    let text = match (salary_periods, start.is_negative()) {
        // Translators: {amount} e.g. "520,00 €".
        (true, false) => gettext("After your salary, the first week leaves at least {amount}."),
        // Translators: {amount} e.g. "120,00 €" the account is overdrawn by.
        (true, true) => gettext("After your salary, the first week is short by {amount}."),
        (false, false) => gettext("The first week of the next period leaves at least {amount}."),
        (false, true) => gettext("The first week of the next period is short by {amount}."),
    };
    lines.push(text.replace("{amount}", &magnitude_text(start, settings)));
    if let Some(per_day) = outlook.per_day {
        lines.push(if per_day.is_zero() {
            gettext("Nothing is left to spend per day after the payments still due.")
        } else {
            let text = if salary_periods {
                // Translators: {amount} e.g. "23 €".
                gettext("About {amount} per day until your salary")
            } else {
                gettext("About {amount} per day until the end of the period")
            };
            text.replace("{amount}", &money_text(settings, per_day_amount(per_day)))
        });
    }
    lines
}

fn late_salary_text(late: &LateSalary, today: Date, settings: Settings) -> String {
    let text = match late.without {
        // Translators: {date} e.g. "1 Dec", {amount} a balance.
        Some(_) => gettext("Your salary is late and assumed for {date}. Without it, the lowest balance is {amount}."),
        None => gettext("Your salary is late and assumed for {date}."),
    };
    let lowest = late.without.map(|lowest| money_text(settings, lowest.balance)).unwrap_or_default();
    text.replace("{date}", &day_text(late.assumed, today)).replace("{amount}", &lowest)
}

/// What the forecast is based on.
pub fn note(outlook: &Outlook) -> String {
    let mut parts = vec![match outlook.everyday_from {
        Some(periods) => ngettext(
            "From your regular payments and everyday spending in the last {n} period.",
            "From your regular payments and everyday spending in the last {n} periods.",
            count(periods),
        )
        .replace("{n}", &periods.to_string()),
        // Translators: {least} a number, e.g. 3.
        None => gettext("From your payments only: everyday spending can be estimated after {least} complete periods.")
            .replace("{least}", &MIN_USUAL_PERIODS.to_string()),
    }];
    // The oldest: what came since isn't known.
    if let Some(oldest) = outlook.lists.iter().map(|list| list.at).min() {
        parts.push(
            // Translators: {time} e.g. "14.11.2026 06:00".
            gettext("Standing orders and scheduled transfers as of {time}.")
                .replace("{time}", &format_timestamp(oldest)),
        );
        if outlook.lists.iter().any(|list| !list.complete || list.outdated) {
            parts.push(gettext("Some may be missing or have changed since."));
        }
    }
    parts.join(" ")
}

/// The payments of a period of the forecast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueGroup {
    pub title: String,
    /// E.g. "820,00 € in 7 payments".
    pub summary: String,
    pub rows: Vec<DueRow>,
}

/// A payment to come, or an entry the bank dates after the current period
/// that no figure counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueRow {
    pub name: String,
    /// When and from where it is known, e.g. "3 Dec · Monthly".
    pub subtitle: String,
    pub amount: Money,
    /// The balance expected after it; `None` where it changes none.
    pub balance_after: Option<Money>,
    pub leads_to: LeadsTo,
}

/// What there is to see behind a [`DueRow`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeadsTo {
    Nothing,
    Entry {
        transaction: u64,
    },
    /// The payments of a recurring one, with how often it comes.
    Recurring {
        key: SeriesKey,
        cadence: String,
    },
}

/// The payments still due in the current and in the next period.
pub fn due_groups(outlook: &Outlook, salary_periods: bool, today: Date, settings: Settings) -> [DueGroup; 2] {
    let titles = [
        if salary_periods { gettext("Still Due Until Your Salary") } else { gettext("Still Due in This Period") },
        gettext("Due in the Next Period"),
    ];
    let mut titles = titles.into_iter();
    [0, 1].map(|period| {
        let payments = outlook.payments_in(period);
        // Entries dated after the current period belong to the next one.
        let ahead = if period == 1 { outlook.ahead.as_slice() } else { &[] };
        let rows = payments.iter().map(|payment| due_row(payment, today));
        DueGroup {
            title: titles.next().unwrap_or_default(),
            summary: due_summary(payments, &outlook.periods[period], ahead.len(), settings),
            rows: rows.chain(ahead.iter().map(|entry| ahead_row(entry, today))).collect(),
        }
    })
}

/// E.g. "820,00 € in 7 payments · 250,00 € coming in".
fn due_summary(payments: &[ExpectedPayment], period: &OutlookPeriod, ahead: usize, settings: Settings) -> String {
    let mut parts = Vec::new();
    // The amount out is spread over the payments out only.
    let n = payments.iter().filter(|payment| payment.amount.is_negative()).count();
    if payments.is_empty() {
        parts.push(gettext("Nothing more is due in this period."));
    } else if n > 0 {
        // Translators: {amount} e.g. "820,00 €", {n} the number of
        // payments.
        parts.push(
            ngettext("{amount} in {n} payment", "{amount} in {n} payments", count(n))
                .replace("{amount}", &money_text(settings, period.going_out))
                .replace("{n}", &n.to_string()),
        );
    }
    if !period.coming_in.is_zero() {
        // Translators: {amount} e.g. "250,00 €" of regular income.
        parts.push(gettext("{amount} coming in").replace("{amount}", &money_text(settings, period.coming_in)));
    }
    if ahead > 0 {
        // Translators: payments the bank already shows with a later date.
        parts.push(ngettext("{n} not counted", "{n} not counted", count(ahead)).replace("{n}", &ahead.to_string()));
    }
    parts.join(" · ")
}

fn name_or_unknown(name: &str) -> String {
    if name.is_empty() {
        gettext("Unknown")
    } else {
        name.to_string()
    }
}

fn due_row(payment: &ExpectedPayment, today: Date) -> DueRow {
    let source = match &payment.source {
        // Translators: where an expected payment is known from: the bank
        // shows it, but hasn't booked it yet.
        ExpectedSource::Entry { .. } => gettext("Pending"),
        ExpectedSource::ScheduledTransfer => gettext("Scheduled transfer"),
        ExpectedSource::StandingOrder { .. } => gettext("Standing order"),
        // Translators: a transfer sent with Kontofux.
        ExpectedSource::Order(_) => gettext("Sent, not booked yet"),
        ExpectedSource::Recurring { cadence, .. } => cadence_text(*cadence),
        // Translators: a payment the forecast expects.
        ExpectedSource::Salary => gettext("Your salary, if it comes as usual"),
    };
    let mut parts = vec![when(payment, today), source];
    parts.extend(match payment.certainty {
        Certainty::Expected => None,
        // Translators: an order whose outcome the bank didn't tell.
        Certainty::OutcomeUnknown => Some(gettext("outcome unknown")),
        // Translators: a standing order the bank may leave out.
        Certainty::SuspensionUnclear => Some(gettext("may be suspended")),
    });
    DueRow {
        name: name_or_unknown(&payment.name),
        subtitle: parts.join(" · "),
        amount: payment.amount,
        balance_after: Some(payment.balance_after),
        leads_to: match &payment.source {
            ExpectedSource::Entry { transaction } => LeadsTo::Entry { transaction: *transaction },
            ExpectedSource::Recurring { key, cadence } => {
                LeadsTo::Recurring { key: key.clone(), cadence: cadence_text(*cadence) }
            }
            ExpectedSource::ScheduledTransfer
            | ExpectedSource::StandingOrder { .. }
            | ExpectedSource::Order(_)
            | ExpectedSource::Salary => LeadsTo::Nothing,
        },
    }
}

fn when(payment: &ExpectedPayment, today: Date) -> String {
    let day = day_text(payment.date, today);
    // A transfer sent before today isn't late: the bank takes its time.
    if payment.date < today && !matches!(payment.source, ExpectedSource::Order(_)) {
        // Translators: {date} e.g. "3 Nov".
        gettext("expected {date}, late").replace("{date}", &day)
    } else {
        day
    }
}

/// An entry the bank already dates after the current period's end, e.g. "1
/// Jan · already in the balance".
fn ahead_row(entry: &AheadPayment, today: Date) -> DueRow {
    let state = if entry.booked {
        // Translators: an entry the bank booked with a later date.
        gettext("already in the balance")
    } else {
        // Translators: an entry the bank dates after both periods.
        gettext("after this period, not counted yet")
    };
    DueRow {
        name: name_or_unknown(&entry.name),
        subtitle: format!("{} · {state}", day_text(entry.date, today)),
        amount: entry.amount,
        balance_after: None,
        leads_to: LeadsTo::Entry { transaction: entry.transaction },
    }
}

/// The balance a payment leaves, below its amount, e.g. "then 640,00 €".
pub fn balance_after_text(balance: Money, settings: Settings) -> String {
    // Translators: the balance expected after a payment, {amount} e.g.
    // "640,00 €".
    gettext("then {amount}").replace("{amount}", &money_text(settings, balance))
}

/// One checking account of a selection of several.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRow {
    pub account: u64,
    /// The lowest balance of each period, with its day.
    pub subtitle: String,
    /// The lower of both.
    pub amount: String,
    pub negative: bool,
}

/// The row of an account a sum could hide.
pub fn account_row(outlook: &AccountOutlook, salary_periods: bool, today: Date, settings: Settings) -> AccountRow {
    let [current, next] = outlook.periods.map(|period| period.lowest);
    let fill = |text: String, lowest: &LowPoint| {
        text.replace("{amount}", &money_text(settings, lowest.balance)).replace("{date}", &day_text(lowest.date, today))
    };
    let first = if salary_periods {
        // Translators: an account's lowest balance until the next salary and
        // its day, e.g. "Until your salary 350,00 € (29 Nov)".
        gettext("Until your salary {amount} ({date})")
    } else {
        gettext("This period {amount} ({date})")
    };
    // Translators: the same for the next period.
    let second = gettext("Next period {amount} ({date})");
    let lowest = if next.balance.minor() < current.balance.minor() { next } else { current };
    AccountRow {
        account: outlook.account,
        subtitle: format!("{} · {}", fill(first, &current), fill(second, &next)),
        amount: money_text(settings, lowest.balance),
        negative: lowest.balance.is_negative(),
    }
}

/// What the forecast chart shows, for screen readers.
pub fn chart_summary(outlook: &Outlook, salary_periods: bool, today: Date, settings: Settings) -> Option<String> {
    let now = outlook.actual.last()?;
    let [current, next] = &outlook.periods;
    let point = |text: String, lowest: &LowPoint| {
        text.replace("{amount}", &money_text(settings, lowest.balance)).replace("{date}", &day_text(lowest.date, today))
    };
    let until = if salary_periods {
        // Translators: the forecast chart for screen readers.
        gettext("Lowest until your salary: {amount} on {date}.")
    } else {
        gettext("Lowest in this period: {amount} on {date}.")
    };
    let mut parts = vec![
        // Translators: {amount} the balance today.
        gettext("Balance today {amount}.").replace("{amount}", &money_text(settings, now.balance)),
        point(until, &current.lowest),
        point(gettext("Lowest in the next period: {amount} on {date}."), &next.lowest),
        // Translators: the forecast chart for screen readers; {date} the
        // next period's last day.
        gettext("Expected {expected} on {date}.")
            .replace("{expected}", &money_text(settings, next.expected_end))
            .replace("{date}", &day_text(next.end, today)),
    ];
    let n = outlook.payments.len();
    if n > 0 {
        parts.push(
            ngettext("{n} payment still due.", "{n} payments still due.", count(n)).replace("{n}", &n.to_string()),
        );
    }
    Some(parts.join(" "))
}

#[cfg(test)]
pub(crate) mod tests;
