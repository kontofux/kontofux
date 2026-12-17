/* depot_payments.rs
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

// What linking cash payments to securities entries decides, free of GTK so
// that it can be tested (see `kontofux_core::depot` for the matching
// itself):
//
// - the entry dialog's Payment row and its picker (the GNOME app's
//   `depot_dialogs`);
// - "Record as Securities Purchase/Sale…" on a transaction: whether a row
//   offers it, which securities account it asks for and what the entry
//   dialog starts with;
// - the possible payments in "Transfers Between Your Accounts"
//   (the GNOME app's `transfers_dialog`) and the Reports tab's hint about
//   them.

use std::collections::BTreeMap;

use crate::i18n::{gettext, ngettext};
use kontofux_core::depot::{DepotPaymentSuggestion, EntryKind, PaymentDirection, PaymentLink};
use kontofux_core::reports::{TransferFound, TransferSuggestion};
use kontofux_core::{Currency, Database, Date, Money, Settings, Transaction};

use crate::dates;
use crate::depot_edit::{EntryChoice, EntryForm, EntryPrefill};
use crate::depot_rows::money_text;
use crate::purpose_text;
use crate::transaction_rows::TransferLabel;

// ---------------------------------------------------------------------------
// The entry dialog's Payment row
// ---------------------------------------------------------------------------

/// What the entry dialog's Payment row shows (only for an entry that has
/// a [`payment_direction`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentRow {
    pub subtitle: String,
    /// The picker offers "Remove Link".
    pub can_remove: bool,
}

/// The Payment row of an entry linked by `payment`; `text` describes the
/// linked transaction (see [`transaction_text`]).
pub fn payment_row(payment: PaymentLink, text: Option<String>) -> PaymentRow {
    let subtitle = match (payment, text) {
        (PaymentLink::Matched(_), Some(text)) => {
            // Translators: an entry's payment Kontofux found itself,
            // {payment} e.g. "Main Account · 04.12.2026 · −151,50 €".
            gettext("{payment} · found by Kontofux").replace("{payment}", &text)
        }
        (PaymentLink::Chosen(_), Some(text)) => text,
        (PaymentLink::Open, _) => gettext("None yet: Kontofux links it once the payment arrives"),
        (PaymentLink::Removed | PaymentLink::Matched(_) | PaymentLink::Chosen(_), _) => gettext("None"),
    };
    PaymentRow { subtitle, can_remove: payment.transaction().is_some() }
}

/// The link after "Remove Link", for an entry whose link was `original`
/// when the dialog opened: one the entry had stays removed (automatic
/// matching won't link it again); one chosen only now goes back to what
/// the entry had.
pub fn removed_payment(original: PaymentLink) -> PaymentLink {
    match original {
        PaymentLink::Open => PaymentLink::Open,
        PaymentLink::Matched(_) | PaymentLink::Chosen(_) | PaymentLink::Removed => PaymentLink::Removed,
    }
}

/// The link the entry dialog shows and saves for an entry of kind
/// `choice` whose payment the user left at `wanted`: a linked transaction
/// whose money goes the other way (`amount`, in minor units) gives way to
/// automatic matching, and so does any link of a split, which has none.
/// Choosing the type back brings it back. A transaction gone meanwhile
/// (`amount` `None`) is left for saving to report.
pub fn effective_payment(wanted: PaymentLink, amount: Option<i64>, choice: EntryChoice) -> PaymentLink {
    if wanted.transaction().is_none() {
        return wanted;
    }
    match (payment_direction(choice), amount) {
        (Some(direction), Some(minor)) if !direction.fits(minor) => PaymentLink::Open,
        (Some(_), _) => wanted,
        (None, _) => PaymentLink::Open,
    }
}

/// Which way the payment of an entry of kind `choice` goes; `None` for a
/// split, which has none.
pub fn payment_direction(choice: EntryChoice) -> Option<PaymentDirection> {
    match choice {
        EntryChoice::Buy => Some(PaymentDirection::Out),
        EntryChoice::Sell => Some(PaymentDirection::In),
        EntryChoice::TransferIn | EntryChoice::TransferOut => Some(PaymentDirection::Either),
        EntryChoice::Split => None,
    }
}

/// The day the picker looks for payments around: the form's settlement
/// date, else its trade date, else today.
pub fn payment_day(form: &EntryForm, today: Date) -> Date {
    let latest = dates::latest_booking_date(today);
    [&form.settlement_date, &form.date]
        .into_iter()
        .find_map(|text| dates::parse_entry(text, latest).ok())
        .unwrap_or(today)
}

/// A transaction as the picker and the suggestions name it: its
/// counterparty, else its purpose (as one paragraph).
pub fn transaction_title(transaction: &Transaction) -> String {
    let counterparty = transaction.counterparty.trim();
    if !counterparty.is_empty() {
        return counterparty.to_owned();
    }
    let purpose = purpose_text::purpose_summary(&transaction.purpose);
    if purpose.is_empty() {
        gettext("Transaction")
    } else {
        purpose
    }
}

/// The transaction with `id` in a line (see [`transaction_line`]); `None`
/// if it is gone.
pub fn transaction_text(database: &Database, id: u64, settings: Settings) -> Option<String> {
    Some(transaction_line(database, database.transaction(id)?, settings))
}

/// `transaction` in a line: "Main Account · 04.12.2026 · −151,50 €".
pub fn transaction_line(database: &Database, transaction: &Transaction, settings: Settings) -> String {
    let account = database.account(transaction.account_id).map(|account| account.name.clone()).unwrap_or_default();
    [account, dates::format_date(transaction.booking_date), money_text(transaction.amount, settings)].join(" · ")
}

/// The picker's empty list.
pub fn no_candidates_text(day: Date) -> String {
    // Translators: {days} is a number of days, {date} a date.
    gettext("No transaction without a link within {days} days of {date}.")
        .replace("{days}", &kontofux_core::depot::PICKER_WINDOW_DAYS.to_string())
        .replace("{date}", &dates::format_date(day))
}

// ---------------------------------------------------------------------------
// "Record as Securities Purchase/Sale…"
// ---------------------------------------------------------------------------

/// What a transaction can be recorded as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordKind {
    Purchase,
    Sale,
}

/// What a transaction's menu offers to record it as: nothing without a
/// securities account, for a zero amount or a transaction already linked
/// to a securities entry (as `transfer` shows); money out is a purchase,
/// money in a sale.
pub fn record_kind(has_depots: bool, amount: Money, transfer: Option<&TransferLabel>) -> Option<RecordKind> {
    if !has_depots || amount.minor() == 0 || transfer.is_some_and(|label| label.found == TransferFound::DepotEntry) {
        return None;
    }
    Some(if amount.is_negative() { RecordKind::Purchase } else { RecordKind::Sale })
}

/// The menu item that records a transaction as `kind`.
pub fn record_label(kind: RecordKind) -> String {
    match kind {
        RecordKind::Purchase => gettext("Record as Securities _Purchase…"),
        RecordKind::Sale => gettext("Record as Securities _Sale…"),
    }
}

/// The securities accounts "Record as…" may record a transaction on
/// `account` in, from `depots` (id and reference account, in sidebar
/// order): the only one, or the only one paid from `account`; else all,
/// those paid from `account` first, for the user to choose.
pub fn record_depots(depots: &[(u64, Option<u64>)], account: u64) -> Vec<u64> {
    let paid_from: Vec<u64> =
        depots.iter().filter(|(_, reference)| *reference == Some(account)).map(|(id, _)| *id).collect();
    if let [only] = paid_from[..] {
        return vec![only];
    }
    let others = depots.iter().filter(|(_, reference)| *reference != Some(account)).map(|(id, _)| *id);
    paid_from.into_iter().chain(others).collect()
}

/// What the entry dialog starts with for `transaction` recorded in a
/// securities account of `currency`: a purchase for money out, a sale for
/// money in, on its day, for its amount (in the account's currency only),
/// paid by it.
pub fn record_start(transaction: &Transaction, currency: Currency) -> (EntryChoice, EntryPrefill) {
    let choice = if transaction.amount.is_negative() { EntryChoice::Buy } else { EntryChoice::Sell };
    let settlement = Some(transaction.amount)
        .filter(|amount| amount.currency() == currency)
        .and_then(|amount| amount.checked_abs().ok());
    let prefill = EntryPrefill {
        date: Some(transaction.booking_date),
        settlement,
        payment: PaymentLink::Chosen(transaction.id),
        ..EntryPrefill::default()
    };
    (choice, prefill)
}

// ---------------------------------------------------------------------------
// Suggestions
// ---------------------------------------------------------------------------

/// What "Transfers Between Your Accounts" shows of a possible payment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestionTexts {
    pub title: String,
    pub subtitle: String,
    /// The accessible names of "Yes" and "No".
    pub yes: String,
    pub no: String,
}

/// The texts of `suggestion`, whose transaction is `transaction` (the
/// caller finds the transactions of many suggestions in one pass, see
/// `Database::transactions_with_ids`); `None` if its securities account is
/// gone.
pub fn suggestion_texts(
    database: &Database,
    transaction: &Transaction,
    suggestion: &DepotPaymentSuggestion,
    settings: Settings,
) -> Option<SuggestionTexts> {
    let depot = database.account(suggestion.depot)?.name.clone();
    let entry = suggestion.entry.and_then(|id| database.security_entry(id));
    let security = entry.and_then(|entry| database.security(entry.security_id)).map(|s| s.name.clone());
    let question = match (entry.map(|entry| &entry.kind), security) {
        // Translators: a possible payment, {security} a security's name,
        // {account} a securities account's.
        (Some(EntryKind::Buy(_)), Some(security)) => gettext("Paid for “{security}” in “{account}”?")
            .replace("{security}", &security)
            .replace("{account}", &depot),
        (Some(EntryKind::Sell(_)), Some(security)) => gettext("Received for “{security}” from “{account}”?")
            .replace("{security}", &security)
            .replace("{account}", &depot),
        _ if transaction.amount.is_negative() => {
            gettext("A securities purchase in “{account}”?").replace("{account}", &depot)
        }
        _ => gettext("A securities sale from “{account}”?").replace("{account}", &depot),
    };
    let line = transaction_line(database, transaction, settings);
    let title = transaction_title(transaction);
    Some(SuggestionTexts {
        subtitle: format!("{line}\n{question}"),
        // Translators: the accessible names of the buttons answering
        // whether a transaction paid for a securities trade, {name} the
        // transaction's counterparty.
        yes: gettext("“{name}” Is a Securities Payment").replace("{name}", &title),
        no: gettext("“{name}” Isn’t a Securities Payment").replace("{name}", &title),
        title,
    })
}

/// The Reports tab's hint about what "Transfers Between Your Accounts"
/// asks: possible `transfers`, with how much may have been moved, and
/// `payments` possible payments of securities trades; `None` without either.
pub fn suggestions_hint(transfers: &[TransferSuggestion], payments: usize, settings: Settings) -> Option<String> {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    if transfers.is_empty() {
        return (payments > 0).then(|| {
            ngettext(
                "{n} transaction may be the payment of a securities purchase or sale.",
                "{n} transactions may be payments of securities purchases or sales.",
                count(payments),
            )
            .replace("{n}", &payments.to_string())
        });
    }
    let n = transfers.iter().map(|suggestion| suggestion.transactions.len()).sum();
    let mut sums: BTreeMap<Currency, i128> = BTreeMap::new();
    for suggestion in transfers {
        *sums.entry(suggestion.moved.currency()).or_default() += i128::from(suggestion.moved.minor());
    }
    let amounts: Vec<String> = sums
        .into_iter()
        .filter_map(|(currency, sum)| Money::from_minor_i128(sum, currency).ok())
        .map(|sum| money_text(sum, settings))
        .collect();
    Some(
        // Translators: {amount} is how much money it is in all, e.g.
        // "43.000,00 €".
        ngettext(
            "{n} transaction ({amount}) may have moved money between your own accounts. Until you say so, it counts as income or spending.",
            "{n} transactions ({amount} in all) may have moved money between your own accounts. Until you say so, they count as income or spending.",
            count(n),
        )
        .replace("{n}", &n.to_string())
        .replace("{amount}", &amounts.join(" + ")),
    )
}

#[cfg(test)]
mod tests;
