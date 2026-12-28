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
use kontofux_core::{Date, HeldKind, Money, Settings};

use crate::dates::format_timestamp;
use crate::i18n::{gettext, ngettext};
use crate::report_text::{cadence_text, count, day_text, magnitude_text, money_text, Badge};

/// A balance the forecast expects. It has a row of its own, so that it can
/// have the colour of a negative amount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalanceRow {
    pub title: String,
    pub subtitle: String,
    /// The subtitle names a negative amount.
    pub subtitle_negative: bool,
    pub balance: Money,
}

/// The rows of the current and then of the next period: the lowest balance,
/// and the one the period ends with; `salary_periods`: the next one starts
/// with the salary.
pub fn period_rows(outlook: &Outlook, salary_periods: bool, today: Date, settings: Settings) -> Vec<BalanceRow> {
    let titles = [current_period_title(salary_periods), gettext("Next Period")];
    let rows = titles.into_iter().zip(&outlook.periods).map(|(title, period)| {
        let lowest = BalanceRow {
            title,
            subtitle: lowest_text(&period.lowest, today),
            subtitle_negative: false,
            balance: period.lowest.balance,
        };
        [lowest, end_row(period, outlook.everyday_from.is_some(), today, settings)]
    });
    rows.flatten().collect()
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

fn end_row(period: &OutlookPeriod, with_range: bool, today: Date, settings: Settings) -> BalanceRow {
    let range = with_range.then(|| {
        // Translators: the balance expected at a period's end; two amounts.
        gettext("Likely between {low} and {high}")
            .replace("{low}", &money_text(settings, period.low_end))
            .replace("{high}", &money_text(settings, period.high_end))
    });
    BalanceRow {
        // Translators: a row with the balance expected on a period's last
        // day, e.g. "29 Nov".
        title: gettext("Expected on {date}").replace("{date}", &day_text(period.end, today)),
        subtitle: range.unwrap_or_default(),
        subtitle_negative: with_range && period.low_end.is_negative(),
        balance: period.expected_end,
    }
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

/// A line of text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    /// It names a negative amount.
    pub negative: bool,
}

/// The lines below the periods: a late salary, whether the money lasts over
/// the start of the next period, and what is left per day until then.
pub fn details(outlook: &Outlook, salary_periods: bool, today: Date, settings: Settings) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    if let Some(late) = &outlook.late_salary {
        lines.extend(late_salary_lines(late, today, settings));
    }
    let mut add = |text: String| lines.push(Line { text, negative: false });
    let start = outlook.start_of_next.balance;
    let text = match (salary_periods, start.is_negative()) {
        // Translators: {amount} e.g. "520,00 €".
        (true, false) => gettext("After your salary, the first week leaves at least {amount}."),
        // Translators: {amount} e.g. "120,00 €" the account is overdrawn by.
        (true, true) => gettext("After your salary, the first week is short by {amount}."),
        (false, false) => gettext("The first week of the next period leaves at least {amount}."),
        (false, true) => gettext("The first week of the next period is short by {amount}."),
    };
    add(text.replace("{amount}", &magnitude_text(start, settings)));
    if let Some(per_day) = outlook.per_day {
        add(if per_day.is_zero() {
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
    for bill in &outlook.later_bills {
        // Translators: which purchases with a credit card the forecast leaves
        // out; {card} the card's name, {date} and {debit} e.g. "21 Nov".
        let text = gettext("What you buy with {card} after {date} is debited on {debit}, after this forecast.");
        let text = text
            .replace("{date}", &day_text(bill.bought_after, today))
            .replace("{debit}", &day_text(bill.debit, today));
        add(text.replace("{card}", &bill.card));
    }
    lines
}

fn late_salary_lines(late: &LateSalary, today: Date, settings: Settings) -> Vec<Line> {
    // Translators: {date} e.g. "1 Dec".
    let assumed = gettext("Your salary is late and assumed for {date}.");
    let mut lines = vec![Line { text: assumed.replace("{date}", &day_text(late.assumed, today)), negative: false }];
    lines.extend(late.without.map(|lowest| {
        Line {
            // Translators: the lowest balance if a late salary doesn't come.
            text: gettext("Without your salary, the lowest balance is {amount}.")
                .replace("{amount}", &money_text(settings, lowest.balance)),
            negative: lowest.balance.is_negative(),
        }
    }));
    lines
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
        let read = |kind| outlook.lists.iter().any(|list| list.kind == kind);
        let as_of = match (read(HeldKind::StandingOrders), read(HeldKind::ScheduledTransfers)) {
            // Translators: {time} e.g. "14.11.2026 06:00", when the bank's
            // list was read.
            (true, false) => gettext("Standing orders as of {time}."),
            (false, true) => gettext("Scheduled transfers as of {time}."),
            _ => gettext("Standing orders and scheduled transfers as of {time}."),
        };
        parts.push(as_of.replace("{time}", &format_timestamp(oldest)));
        if outlook.lists.iter().any(|list| !list.complete || list.outdated) {
            parts.push(gettext("Some may be missing or have changed since."));
        }
    }
    if outlook.list_missing {
        // Translators: the lists of standing orders and scheduled transfers.
        parts.push(gettext("A list of orders couldn’t be fetched from your bank yet."));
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
        let rows = payments.iter().map(|payment| due_row(payment, today, settings));
        DueGroup {
            title: titles.next().unwrap_or_default(),
            summary: if payments.is_empty() && ahead.is_empty() && period == 1 {
                gettext("Nothing is due in the next period yet.")
            } else {
                due_summary(payments, &outlook.periods[period], ahead.len(), settings)
            },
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

/// The payee as shown.
pub(crate) fn name_or_unknown(name: &str) -> String {
    if name.is_empty() {
        gettext("Unknown")
    } else {
        name.to_string()
    }
}

fn due_row(payment: &ExpectedPayment, today: Date, settings: Settings) -> DueRow {
    let source = match &payment.source {
        // Translators: where an expected payment is known from: the bank
        // shows it, but hasn't booked it yet.
        ExpectedSource::Entry { .. } => gettext("Pending"),
        ExpectedSource::ScheduledTransfer => gettext("Scheduled transfer"),
        ExpectedSource::StandingOrder { .. } => gettext("Standing order"),
        // Translators: a transfer sent with Kontofux.
        ExpectedSource::Order(_) => gettext("Sent, not booked yet"),
        ExpectedSource::Recurring { cadence, .. } => cadence_text(*cadence),
        ExpectedSource::CardBill { statement, until_then, .. } if until_then.is_zero() => {
            // Translators: a credit card's bill; {date} the day it was made
            // up on, e.g. "21 Nov".
            gettext("Card bill of {date}").replace("{date}", &day_text(*statement, today))
        }
        ExpectedSource::CardBill { statement, so_far, until_then, .. } => {
            // Translators: a credit card's next bill: what is on it so far,
            // e.g. "520,00 €", and what the card usually spends until the
            // day it is made up on, e.g. "21 Nov".
            gettext("Card bill: {amount} so far, about {more} until {date}")
                .replace("{amount}", &money_text(settings, *so_far))
                .replace("{more}", &money_text(settings, *until_then))
                .replace("{date}", &day_text(*statement, today))
        }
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
            | ExpectedSource::CardBill { .. }
            | ExpectedSource::Salary => LeadsTo::Nothing,
        },
    }
}

/// Whether a payment should have been booked by now. A transfer sent before
/// today isn't late: the bank takes its time.
pub(crate) fn is_late(payment: &ExpectedPayment, today: Date) -> bool {
    payment.date < today && !matches!(payment.source, ExpectedSource::Order(_))
}

fn when(payment: &ExpectedPayment, today: Date) -> String {
    let day = day_text(payment.date, today);
    if is_late(payment, today) {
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

/// A balance below an amount that comes before it: what a payment leaves, or
/// an account's lowest one in the next period; e.g. "then 640,00 €".
pub fn balance_after_text(balance: Money, settings: Settings) -> String {
    // Translators: a balance expected later, below a payment's amount or an
    // earlier balance; {amount} e.g. "640,00 €".
    gettext("then {amount}").replace("{amount}", &money_text(settings, balance))
}

/// One checking account of a selection of several.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRow {
    pub account: u64,
    /// The days of the lowest balances.
    pub subtitle: String,
    /// The lowest balance of the current and of the next period.
    pub lowest: [Money; 2],
}

/// The row of an account a sum could hide.
pub fn account_row(outlook: &AccountOutlook, today: Date) -> AccountRow {
    let [current, next] = outlook.periods.map(|period| period.lowest);
    AccountRow {
        account: outlook.account,
        // Translators: when an account's balance is lowest; dates like
        // "29 Dec".
        subtitle: gettext("Lowest on {date}, in the next period on {next}")
            .replace("{date}", &day_text(current.date, today))
            .replace("{next}", &day_text(next.date, today)),
        lowest: [current.balance, next.balance],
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
