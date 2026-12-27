/* overview.rs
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

// The Overview tab's blocks and words (design: docs/architecture.md,
// "Reports in the GNOME app"): how much there is and which way it goes,
// whether something needs attention, what came in or went out, what is
// still due.
//
// - The balance, with how it changed since the period began
//   (`Analysis::period_change`), a development: up is better.
// - The period's parts: money moved in and out, income, spending, what the
//   securities gained and what is still being booked, adding up to the
//   change. Income, spending and the money moved are the Reports tab's. A
//   part that isn't known is "—" with its reason; then nothing is left over
//   to name either.
// - The newest transactions; below right what is still due (with an
//   everyday account: checking, credit card or cash) or the largest
//   positions (securities without one).
// - A group of only securities accounts: a row per depot instead of the
//   transactions; one securities account keeps its own cards.
//
// No averages, savings rate, categories or comparisons: they stay in
// Reports.

use kontofux_core::depot::change::Unknown;
use kontofux_core::reports::{DuePayment, Forecast, Gap, GapReason, Period, PeriodChange};
use kontofux_core::{AccountType, Database, Date, Money, Settings, Transaction, UnknownBalance};

use crate::dates;
use crate::depot_rows::{self, UNKNOWN};
use crate::development::Development;
use crate::i18n::{gettext, ngettext};
use crate::report_text::money_text;

/// A securities account's earlier statement at most this many days before
/// the period counts as of its start; an older one is named.
const SAME_START_DAYS: i64 = 3;

/// How many of the newest transactions the Overview lists.
pub const LATEST_TRANSACTIONS: usize = 5;
/// How many payments still due it lists.
pub const COMING_UP: usize = 3;
/// How many of the largest positions it lists.
pub const LARGEST_POSITIONS: usize = 3;

/// What the sidebar's selection holds, as the Overview sees it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Selection {
    /// One account is selected (not a group or all).
    pub single: bool,
    /// It has an account that isn't a securities account.
    pub cash: bool,
    /// It has a checking account, credit card or cash: an account money is
    /// spent from every day (the forecast's).
    pub everyday: bool,
    /// How many securities accounts it has.
    pub depots: usize,
}

impl Selection {
    /// Of the selected `accounts`; `single`: one account is selected.
    pub fn of(accounts: &[AccountType], single: bool) -> Selection {
        Selection {
            single,
            cash: accounts.iter().any(|kind| *kind != AccountType::Depot),
            everyday: accounts
                .iter()
                .any(|kind| matches!(kind, AccountType::Checking | AccountType::CreditCard | AccountType::Cash)),
            depots: accounts.iter().filter(|kind| **kind == AccountType::Depot).count(),
        }
    }
}

/// What the lower right block shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LowerRight {
    ComingUp,
    LargestPositions,
    Nothing,
}

/// The blocks of the Overview of a [`Selection`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Blocks {
    /// One securities account: its own cards (value, gains, distribution)
    /// instead of the balance and the period.
    pub depot_cards: bool,
    /// The balance with its change, and the period's parts.
    pub balance: bool,
    /// Under the balance: its accounts' and its securities' share.
    pub split_total: bool,
    /// A row per securities account (a group of only those).
    pub depot_rows: bool,
    /// The newest transactions.
    pub latest: bool,
    pub lower_right: LowerRight,
    /// What needs attention (budgets, the forecast).
    pub attention: bool,
}

/// The blocks `selection` shows (nothing of an empty group: it has a page
/// of its own).
pub fn blocks(selection: Selection) -> Blocks {
    let depot_cards = selection.single && selection.depots == 1;
    let lower_right = if selection.everyday {
        LowerRight::ComingUp
    } else if selection.depots > 0 {
        LowerRight::LargestPositions
    } else {
        LowerRight::Nothing
    };
    Blocks {
        depot_cards,
        balance: !depot_cards,
        split_total: selection.cash && selection.depots > 0,
        depot_rows: !selection.cash && selection.depots > 0 && !selection.single,
        latest: selection.cash,
        lower_right,
        attention: selection.everyday,
    }
}

/// Which answer of the report analysis the Overview shows. Every update asks
/// for one (`want`), also when it is served from a cache or none can be
/// had, so an answer still computed for an earlier request is dropped: only
/// the newest request's answer counts, and only for the selection and
/// analysis (`K`) it was asked for.
#[derive(Debug)]
pub struct AnswerGate<K> {
    request: u64,
    wanted: Option<K>,
    shown: Option<K>,
}

impl<K> Default for AnswerGate<K> {
    fn default() -> Self {
        AnswerGate { request: 0, wanted: None, shown: None }
    }
}

impl<K: PartialEq + Clone> AnswerGate<K> {
    /// The Overview now wants the answer for `key`; returns the ticket an
    /// answer for it must carry.
    pub fn want(&mut self, key: K) -> u64 {
        self.request += 1;
        self.wanted = Some(key);
        self.request
    }

    /// Whether an answer computed for `ticket` and `key` may be shown now.
    pub fn accepts(&self, ticket: u64, key: &K) -> bool {
        ticket == self.request && self.wanted.as_ref() == Some(key)
    }

    /// The answer for `key` is shown.
    pub fn shown(&mut self, key: K) {
        self.shown = Some(key);
    }

    /// The key of the answer shown, if any.
    pub fn showing(&self) -> Option<&K> {
        self.shown.as_ref()
    }

    /// Nothing is shown or wanted any more (the database locked); answers
    /// still being computed are dropped.
    pub fn clear(&mut self) {
        self.request += 1;
        self.wanted = None;
        self.shown = None;
    }
}

/// The balance card's title: "Total Balance" for all accounts, the group's
/// name, "Balance" for one account.
pub fn balance_title(all: bool, single: bool, name: &str) -> String {
    if all {
        gettext("Total Balance")
    } else if single {
        gettext("Balance")
    } else {
        name.to_string()
    }
}

/// The period's heading, e.g. "Since 28 November".
pub fn period_heading(period: &Period) -> String {
    // Translators: the heading of what changed in the current period, e.g.
    // "Since 28 November".
    gettext("Since {day}").replace("{day}", &day_and_month(period.start))
}

/// "28 November".
fn day_and_month(date: Date) -> String {
    // Translators: a day with its month's name, e.g. "28 November" (German:
    // "{day}. {month}").
    gettext("{day} {month}")
        .replace("{day}", &date.day().to_string())
        .replace("{month}", &crate::i18n::month_name(date.month()))
}

/// One line of the change under the balance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeLine {
    /// "+1.359,90 € since 28 Nov", or "—".
    pub text: String,
    pub development: Development,
    /// For assistive technology: "gain 1.359,90 € since 28 Nov".
    pub spoken: String,
}

/// How the balance changed since the period began, one line per currency;
/// with the reason if it isn't known.
pub fn change_lines(
    change: &PeriodChange,
    names: &dyn Fn(u64) -> String,
    settings: Settings,
) -> (Vec<ChangeLine>, Option<String>) {
    let since = dates::format_short_day(change.period.start);
    match &change.change {
        Ok(amounts) => {
            let lines = amounts
                .iter()
                .map(|&amount| {
                    // Translators: how the balance changed, e.g. "+1.359,90 €
                    // since 28 Nov".
                    let text = gettext("{amount} since {day}")
                        .replace("{amount}", &signed_money(amount, settings))
                        .replace("{day}", &since);
                    let spoken = gettext("{amount} since {day}")
                        .replace("{amount}", &gain_words(amount, settings))
                        .replace("{day}", &since);
                    ChangeLine { text, development: Development::gain(amount), spoken }
                })
                .collect();
            (lines, None)
        }
        Err(gap) => {
            let text = gettext("{amount} since {day}").replace("{amount}", UNKNOWN).replace("{day}", &since);
            let reason = gap_text(gap, names);
            let spoken = format!("{text}: {reason}");
            (vec![ChangeLine { text, development: Development::Same, spoken }], Some(reason))
        }
    }
}

/// What a line of the period card is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    MovedIn,
    MovedOut,
    /// Money moved, as one line, when it isn't known.
    Moved,
    Income,
    Spending,
    Securities,
    StillBooking,
    /// What doesn't add up where a trade without a linked payment was taken
    /// as paid inside (all accounts).
    NotLinked,
    /// The Reports' Securities block: the value at the start and at the
    /// end, what was bought and sold (the gain is `Securities`).
    ValueStart,
    Bought,
    Sold,
    ValueEnd,
}

/// One line of the period card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeriodLine {
    pub kind: LineKind,
    pub label: String,
    /// The amount, or "—".
    pub amount: String,
    /// Red (spending, money out, a loss), green (a gain) or neither.
    pub development: Development,
    /// Why it isn't known.
    pub reason: Option<String>,
}

/// The lines of the period card, each only where it applies: money moved
/// and spending not when 0, income only with a cash account, securities
/// only with a securities account, what is still being booked only when
/// every part is known and it isn't 0. They add up to the change.
pub fn period_lines(
    change: &PeriodChange,
    cash: bool,
    names: &dyn Fn(u64) -> String,
    settings: Settings,
) -> Vec<PeriodLine> {
    let line = |kind, label: String, amount: Money, development| PeriodLine {
        kind,
        label,
        amount: money_text(settings, amount),
        development,
        reason: None,
    };
    let unknown = |kind, label: String, gap: &Gap| PeriodLine {
        kind,
        label,
        amount: UNKNOWN.to_string(),
        development: Development::Same,
        reason: Some(gap_text(gap, names)),
    };
    let mut lines = Vec::new();
    match &change.moved {
        Ok(moved) => {
            if !moved.moved_in.is_zero() {
                lines.push(line(LineKind::MovedIn, gettext("Moved In"), moved.moved_in, Development::Same));
            }
            if !moved.moved_out.is_zero() {
                // Money out is red like spending; its name says it.
                lines.push(line(LineKind::MovedOut, gettext("Moved Out"), moved.moved_out, Development::Worse));
            }
        }
        Err(gap) => lines.push(unknown(LineKind::Moved, gettext("Moved"), gap)),
    }
    if cash {
        lines.push(line(LineKind::Income, gettext("Income"), change.income, Development::Same));
    }
    if !change.spending.is_zero() {
        lines.push(line(LineKind::Spending, gettext("Spending"), change.spending, Development::Worse));
    }
    // A statement some days before the period: the gain is since its day.
    let since = change
        .depots
        .iter()
        .filter_map(|(_, depot)| depot.values.ok()?.start_day)
        .min()
        .filter(|day| *day < change.period.start.add_days(-SAME_START_DAYS));
    let securities = match since {
        // Translators: what the securities gained since a statement's day,
        // e.g. "Securities since 20 November".
        Some(day) => gettext("Securities since {day}").replace("{day}", &day_and_month(day)),
        None => gettext("Securities"),
    };
    match &change.securities {
        Some(Ok(gain)) => lines.push(PeriodLine {
            kind: LineKind::Securities,
            label: securities,
            amount: signed_money(*gain, settings),
            development: Development::gain(*gain),
            reason: None,
        }),
        Some(Err(gap)) => lines.push(unknown(LineKind::Securities, securities, gap)),
        None => {}
    }
    if let Some((rest, gap)) = &change.unexplained {
        lines.push(PeriodLine {
            kind: LineKind::NotLinked,
            label: gettext("Trades Not Linked"),
            amount: signed_money(*rest, settings),
            development: if rest.is_negative() { Development::Worse } else { Development::Same },
            reason: Some(gap_text(gap, names)),
        });
    }
    if let Some(rest) = change.still_booking {
        lines.push(PeriodLine {
            kind: LineKind::StillBooking,
            label: gettext("Still Being Booked"),
            amount: signed_money(rest, settings),
            development: if rest.is_negative() { Development::Worse } else { Development::Same },
            reason: None,
        });
    }
    lines
}

/// A period line for assistive technology: "Securities, gain 612,30 €" or
/// "Moved, unknown: …".
pub fn line_spoken(line: &PeriodLine) -> String {
    let amount = match (line.kind, line.development) {
        _ if line.amount == UNKNOWN => gettext("unknown"),
        (LineKind::Securities, Development::Better) => {
            gettext("gain {amount}").replace("{amount}", line.amount.trim_start_matches('+'))
        }
        (LineKind::Securities, Development::Worse) => {
            gettext("loss {amount}").replace("{amount}", line.amount.trim_start_matches('-'))
        }
        _ => line.amount.clone(),
    };
    let mut parts = vec![line.label.clone(), amount];
    parts.extend(line.reason.clone());
    parts.join(", ")
}

/// The Reports tab's Securities block of a period: the securities
/// accounts' value at its start, what was bought and sold, what they
/// gained or lost and their value at its end, each with the day of its
/// prices; summed over the depots, "—" with the reason where one isn't
/// known (the same figures and gaps as the Overview's). Empty without a
/// securities account.
pub fn securities_lines(change: &PeriodChange, names: &dyn Fn(u64) -> String, settings: Settings) -> Vec<PeriodLine> {
    if change.depots.is_empty() {
        return Vec::new();
    }
    let unknown = |kind, label: String, gap: Gap| PeriodLine {
        kind,
        label,
        amount: UNKNOWN.to_string(),
        development: Development::Same,
        reason: Some(gap_text(&gap, names)),
    };
    let known = |kind, label: String, amount: String, development| PeriodLine {
        kind,
        label,
        amount,
        development,
        reason: None,
    };
    let gap = |account: u64, reason: kontofux_core::depot::change::Unknown| Gap {
        account: Some(account),
        reason: GapReason::Depot(reason),
    };
    let currencies = Gap { account: None, reason: GapReason::Currencies };
    // The values, summed: of depots that held something, in one currency.
    let values: Result<Vec<_>, Gap> = change
        .depots
        .iter()
        .map(|(id, depot)| depot.values.map_err(|reason| gap(*id, reason)))
        .collect::<Result<Vec<_>, Gap>>()
        .map(|values| values.into_iter().filter(|v| v.start_day.is_some() || v.end_day.is_some()).collect());
    let trades: Result<Vec<_>, Gap> =
        change.depots.iter().map(|(id, depot)| depot.trades.map_err(|reason| gap(*id, reason))).collect();
    let sum = |amounts: &mut dyn Iterator<Item = Money>| -> Result<Money, Gap> {
        let mut total = Money::zero(change.currency);
        for amount in amounts {
            total = total.checked_add(amount).map_err(|_| currencies)?;
        }
        Ok(total)
    };
    let mut lines = Vec::new();
    let day_label = |day: Option<Date>, without: String| {
        // Translators: a securities account's value on a day, e.g. "Value
        // on 27 November".
        day.map_or(without, |day| gettext("Value on {day}").replace("{day}", &day_and_month(day)))
    };
    match &values {
        Ok(values) => {
            let start_day = values.iter().filter_map(|v| v.start_day).min();
            let end_day = values.iter().filter_map(|v| v.end_day).min();
            let start_label = day_label(start_day, gettext("Value at the Start"));
            let end_label = day_label(end_day, gettext("Value at the End"));
            match sum(&mut values.iter().map(|v| v.start)) {
                Ok(amount) => lines.push(known(
                    LineKind::ValueStart,
                    start_label,
                    money_text(settings, amount),
                    Development::Same,
                )),
                Err(gap) => lines.push(unknown(LineKind::ValueStart, start_label, gap)),
            }
            push_trades(&mut lines, &trades, &sum, &unknown, &known, settings);
            match sum(&mut values.iter().map(|v| v.end)) {
                Ok(amount) => {
                    lines.push(known(LineKind::ValueEnd, end_label, money_text(settings, amount), Development::Same))
                }
                Err(gap) => lines.push(unknown(LineKind::ValueEnd, end_label, gap)),
            }
        }
        Err(gap) => {
            lines.push(unknown(LineKind::ValueStart, gettext("Value at the Start"), *gap));
            push_trades(&mut lines, &trades, &sum, &unknown, &known, settings);
            lines.push(unknown(LineKind::ValueEnd, gettext("Value at the End"), *gap));
        }
    }
    lines
}

/// One figure of a depot's trades.
type TradesPart = fn(&kontofux_core::depot::change::Trades) -> Money;

/// The lines bought, sold and gained of [`securities_lines`].
fn push_trades(
    lines: &mut Vec<PeriodLine>,
    trades: &Result<Vec<kontofux_core::depot::change::Trades>, Gap>,
    sum: &dyn Fn(&mut dyn Iterator<Item = Money>) -> Result<Money, Gap>,
    unknown: &dyn Fn(LineKind, String, Gap) -> PeriodLine,
    known: &dyn Fn(LineKind, String, String, Development) -> PeriodLine,
    settings: Settings,
) {
    let parts: [(LineKind, String, TradesPart); 3] = [
        (LineKind::Bought, gettext("Bought"), |t| t.bought),
        (LineKind::Sold, gettext("Sold"), |t| t.sold),
        (LineKind::Securities, gettext("Gain or Loss"), |t| t.gain),
    ];
    for (kind, label, part) in parts {
        let amount = match trades {
            Ok(trades) => sum(&mut trades.iter().map(part)),
            Err(gap) => Err(*gap),
        };
        lines.push(match amount {
            Ok(amount) if kind == LineKind::Securities => {
                known(kind, label, signed_money(amount, settings), Development::gain(amount))
            }
            Ok(amount) => known(kind, label, money_text(settings, amount), Development::Same),
            Err(gap) => unknown(kind, label, gap),
        });
    }
}

/// The line under the Reports' chart of a savings group: what usually comes
/// in, e.g. "Usually moved in: 500,00 € per period (last 6 periods)".
pub fn moved_trend_footer(usual: Option<&kontofux_core::reports::Usual>, settings: Settings) -> String {
    match usual {
        // Translators: {amount} e.g. "500,00 €", {n} a number from 3 on.
        Some(usual) => gettext("Usually moved in: {amount} per period (last {n} periods)")
            .replace("{amount}", &money_text(settings, usual.moved.amount))
            .replace("{n}", &usual.moved.periods.to_string()),
        None => gettext("What is usual shows after {least} complete periods.")
            .replace("{least}", &kontofux_core::reports::MIN_USUAL_PERIODS.to_string()),
    }
}

/// The note under the period's lines of a selection with securities: the
/// day of the oldest prices, e.g. "Prices of 16 December".
pub fn prices_note(change: &PeriodChange) -> Option<String> {
    let day = change.oldest_prices()?;
    // Translators: the day of the securities' prices the Overview uses, e.g.
    // "Prices of 16 December".
    Some(gettext("Prices of {day}").replace("{day}", &day_and_month(day)))
}

/// The note under the period's lines: the day of the securities' prices,
/// and the currencies left out of the parts, as Reports name them.
pub fn period_note(change: &PeriodChange) -> Option<String> {
    let mut parts: Vec<String> = prices_note(change).into_iter().collect();
    if !change.excluded_currencies.is_empty() {
        let codes: Vec<&str> = change.excluded_currencies.iter().map(|c| c.as_str()).collect();
        // Translators: {currencies} e.g. "USD, CHF"; {currency} e.g. "EUR".
        parts.push(
            gettext("Transactions in {currencies} are left out: the parts show {currency} only.")
                .replace("{currencies}", &codes.join(", "))
                .replace("{currency}", change.currency.as_str()),
        );
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Why a part isn't known, e.g. "Broker: securities were transferred in."
pub fn gap_text(gap: &Gap, names: &dyn Fn(u64) -> String) -> String {
    let reason = match gap.reason {
        GapReason::Balance(reason) => unknown_balance_text(reason),
        GapReason::Depot(Unknown::NoEarlierValue) => gettext("no value from before this period."),
        GapReason::Depot(Unknown::NoNewPrices(Some(day))) => {
            // Translators: {day} e.g. "20 November".
            gettext("no new prices since {day}.").replace("{day}", &day_and_month(day))
        }
        GapReason::Depot(Unknown::NoNewPrices(None)) => gettext("no prices yet."),
        GapReason::Depot(Unknown::Incomplete) => gettext("a statement of holdings arrived incomplete."),
        GapReason::Depot(Unknown::Unexplained) => {
            gettext("the purchases and sales don’t explain how the holdings changed.")
        }
        GapReason::Depot(Unknown::Transferred) => gettext("securities were transferred in or out."),
        GapReason::Depot(Unknown::AmountMissing) | GapReason::AmountMissing => {
            gettext("a purchase or sale has no amount and no linked payment.")
        }
        GapReason::Depot(Unknown::Currencies) | GapReason::Currencies => {
            gettext("the amounts are in several currencies.")
        }
        GapReason::Depot(Unknown::Overflow) | GapReason::Overflow => gettext("the amounts are too large."),
        GapReason::Unlinked => gettext("a purchase or sale isn’t linked to its payment."),
        GapReason::TradeByText => gettext("a payment of securities isn’t linked to its purchase or sale."),
    };
    match gap.account {
        // Translators: why a figure isn't known, e.g. "Broker: securities
        // were transferred in or out."
        Some(account) => {
            gettext("{account}: {reason}").replace("{account}", &names(account)).replace("{reason}", &reason)
        }
        None => capitalised(&reason),
    }
}

/// Why an account's balance isn't known before some day, after its name.
pub fn unknown_balance_text(reason: UnknownBalance) -> String {
    match reason {
        UnknownBalance::Undated => gettext("enter its balance and the balance date in Edit Account."),
        UnknownBalance::NoHistory => gettext("no earlier transactions."),
        UnknownBalance::NoStatement => gettext("no earlier statement of its holdings."),
        UnknownBalance::Duplicates => gettext("transactions may be there twice."),
        UnknownBalance::Disagrees => gettext("transactions don’t add up to your bank’s balance."),
        UnknownBalance::OtherCurrency => gettext("a transaction is in another currency."),
        UnknownBalance::Undecided => gettext("the next synchronization or import will tell."),
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// An amount with its sign, also a plus.
fn signed_money(amount: Money, settings: Settings) -> String {
    let text = money_text(settings, amount);
    if amount.is_negative() || amount.is_zero() {
        text
    } else {
        format!("+{text}")
    }
}

/// "gain 1.359,90 €" or "loss 20,00 €" (nothing for 0).
fn gain_words(amount: Money, settings: Settings) -> String {
    let magnitude = money_text(settings, amount.checked_abs().unwrap_or(amount));
    if amount.is_negative() {
        gettext("loss {amount}").replace("{amount}", &magnitude)
    } else if amount.is_zero() {
        magnitude
    } else {
        gettext("gain {amount}").replace("{amount}", &magnitude)
    }
}

/// One of the newest transactions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatestRow {
    pub id: u64,
    /// "Today", "Yesterday" or "15 Dec".
    pub day: String,
    pub name: String,
    pub amount: String,
    pub negative: bool,
    pub pending: bool,
    /// For assistive technology.
    pub spoken: String,
}

/// The `count` newest transactions of `account_ids` (`None`: all), newest
/// first; on the same day the one added last first. One pass, without
/// sorting the whole history.
pub fn latest_transactions(
    database: &Database,
    account_ids: Option<&[u64]>,
    count: usize,
    today: Date,
    settings: Settings,
) -> Vec<LatestRow> {
    let mut newest: Vec<&Transaction> = Vec::with_capacity(count + 1);
    let key = |tx: &Transaction| (tx.booking_date, tx.id);
    for tx in database.transactions.iter() {
        if account_ids.is_some_and(|ids| !ids.contains(&tx.account_id)) {
            continue;
        }
        if newest.len() == count && newest.last().is_some_and(|last| key(last) >= key(tx)) {
            continue;
        }
        let at = newest.partition_point(|other| key(other) > key(tx));
        newest.insert(at, tx);
        newest.truncate(count);
    }
    newest.into_iter().map(|tx| latest_row(tx, today, settings)).collect()
}

fn latest_row(tx: &Transaction, today: Date, settings: Settings) -> LatestRow {
    let day = relative_day(tx.booking_date, today);
    let name = [tx.counterparty.trim(), tx.purpose.trim()]
        .into_iter()
        .find(|text| !text.is_empty())
        .map(|text| text.lines().next().unwrap_or_default().to_string())
        .unwrap_or_else(|| gettext("Transaction"));
    let amount = money_text(settings, tx.amount);
    let pending = !tx.status.is_booked();
    let mut spoken = vec![day.clone(), name.clone(), amount.clone()];
    if pending {
        spoken.push(gettext("pending"));
    }
    LatestRow { id: tx.id, day, name, amount, negative: tx.amount.is_negative(), pending, spoken: spoken.join(", ") }
}

/// "Today", "Yesterday" or the day, e.g. "15 Dec".
pub fn relative_day(date: Date, today: Date) -> String {
    if date == today {
        gettext("Today")
    } else if date == today.add_days(-1) {
        gettext("Yesterday")
    } else {
        crate::report_text::day_text(date, today)
    }
}

/// One payment still due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueRow {
    pub day: String,
    pub name: String,
    pub amount: String,
    pub negative: bool,
}

/// What is still due: the next payments and how much goes out until the
/// period ends, e.g. "Still due before your salary: 1.020,00 €".
pub fn coming_up(forecast: &Forecast, salary_periods: bool, today: Date, settings: Settings) -> (Vec<DueRow>, String) {
    let rows = forecast
        .due
        .iter()
        .take(COMING_UP)
        .map(|payment: &DuePayment| DueRow {
            day: if payment.date < today {
                // Translators: a payment expected earlier, e.g. "late, 3 Dec".
                gettext("late, {day}").replace("{day}", &relative_day(payment.date, today))
            } else {
                relative_day(payment.date, today)
            },
            name: payment.name.clone(),
            amount: money_text(settings, payment.amount),
            negative: payment.amount.is_negative(),
        })
        .collect();
    let summary = if forecast.due.is_empty() {
        gettext("Nothing more is due in this period.")
    } else if salary_periods {
        // Translators: {amount} e.g. "1.020,00 €" still to pay.
        gettext("Still due before your salary: {amount}").replace("{amount}", &money_text(settings, forecast.due_out))
    } else {
        gettext("Still due in this period: {amount}").replace("{amount}", &money_text(settings, forecast.due_out))
    };
    (rows, summary)
}

/// The total of a selection's accounts and of its securities, e.g.
/// "Accounts 2.170,55 €" and "Securities 22.140,00 €", one amount per
/// currency.
pub fn split_total(database: &Database, account_ids: &[u64], settings: Settings) -> Vec<(String, String)> {
    let of = |depots: bool| -> Vec<u64> {
        account_ids
            .iter()
            .copied()
            .filter(|&id| {
                database.account(id).is_some_and(|account| (account.account_type == AccountType::Depot) == depots)
            })
            .collect()
    };
    let total = |ids: Vec<u64>| match database.total_balances(Some(&ids)) {
        Ok(totals) if !totals.is_empty() => {
            totals.iter().map(|amount| money_text(settings, *amount)).collect::<Vec<_>>().join(" / ")
        }
        Ok(_) => money_text(settings, Money::zero(kontofux_core::Currency::EUR)),
        Err(_) => UNKNOWN.to_string(),
    };
    vec![(gettext("Accounts"), total(of(false))), (gettext("Securities"), total(of(true)))]
}

/// A position or a securities account in a list of the Overview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldingLine {
    pub name: String,
    pub value: String,
    /// "+1.540,00 € · +14,2 %", empty if unknown.
    pub gain: String,
    pub development: Development,
    /// For assistive technology.
    pub spoken: String,
}

/// The `count` open positions of the securities accounts `depots` worth the
/// most (each depot's own, the same security in two depots twice).
pub fn largest_positions(
    database: &Database,
    depots: &[u64],
    count: usize,
    today: Date,
    settings: Settings,
) -> Vec<HoldingLine> {
    let mut rows: Vec<depot_rows::PositionRow> = depots
        .iter()
        .flat_map(|&depot| depot_rows::position_rows(database, depot, today.year()))
        .filter(|row| !row.closed && row.value.is_some())
        .collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.value.map_or(i64::MIN, |value| value.minor())));
    rows.iter()
        .take(count)
        .map(|row| {
            let texts = depot_rows::position_texts(row, None, None, settings);
            HoldingLine {
                name: texts.title,
                value: texts.value,
                gain: texts.gain,
                development: texts.development,
                spoken: texts.accessible,
            }
        })
        .collect()
}

/// A line per securities account of `depots`: its value and unrealised
/// gain, as its own page shows them.
pub fn depot_lines(database: &Database, depots: &[u64], today: Date, settings: Settings) -> Vec<HoldingLine> {
    depots
        .iter()
        .filter_map(|&depot| {
            let account = database.account(depot)?;
            let rows = depot_rows::position_rows(database, depot, today.year());
            let summary = depot_rows::depot_summary(database, depot, &rows, today.year());
            let value =
                summary.value.map_or_else(|| UNKNOWN.to_string(), |value| depot_rows::money_text(value, settings));
            let gain = depot_rows::unrealised_text(&summary, settings);
            let spoken =
                [account.name.clone(), gettext("value {amount}").replace("{amount}", &value), gain.spoken.clone()];
            Some(HoldingLine {
                name: account.name.clone(),
                value,
                gain: if summary.unrealised.is_some() { gain.text } else { String::new() },
                development: gain.development,
                spoken: spoken.join(", "),
            })
        })
        .collect()
}

/// What the list of the newest transactions says without any.
pub fn no_transactions_text() -> String {
    gettext("No transactions yet.")
}

/// The heading of the payments still due, with how many there are beyond
/// those listed, e.g. "Coming Up" or "Coming Up (7)".
pub fn coming_up_heading(forecast: &Forecast) -> String {
    let n = forecast.due.len();
    if n > COMING_UP {
        ngettext("Coming Up ({n})", "Coming Up ({n})", u32::try_from(n).unwrap_or(u32::MAX))
            .replace("{n}", &n.to_string())
    } else {
        gettext("Coming Up")
    }
}

#[cfg(test)]
mod tests;
