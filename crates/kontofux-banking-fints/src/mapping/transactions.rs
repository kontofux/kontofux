/* mapping/transactions.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Statements as the app's transactions (docs/architecture.md, "File import").
//!
//! The library reads camt and MT940/MT942 into one model of entries
//! (bookings) and their transactions; the rules here turn it into
//! [`RemoteTransaction`]s:
//!
//! - booked, pending and future entries (camt `FUTR`: on the bank's books
//!   for a later date) become transactions with that status, entries for
//!   information only don't;
//! - the booking date is the entry's, else its statement's (an MT940 entry
//!   without an entry date), else the value date; without any the entry is
//!   left out;
//! - a batch booking the bank itemises becomes one transaction per part
//!   where every part has its own amount and the parts add up to the entry;
//!   otherwise the entry stays one transaction;
//! - the counterparty is the library's (the other side, of a return the
//!   other side of the original payment; never the account itself);
//! - the bank's reference identifies a booking for duplicate detection: the
//!   entry's `AcctSvcrRef` (MT940 `//` reference), else its `NtryRef`
//!   unless that is just its number within the statement; a part of a batch
//!   gets the batch's reference with its index (`ref#index`) unless it has
//!   its own;
//! - the German transaction codes (GVC, text key extension) are written
//!   with three digits, as banks print them; they and the prima nota come
//!   from a part's own code, else from its entry's.
//!
//! An entry that can't be represented (an amount the app can't hold
//! exactly, no date) is counted as skipped, as are the entries the library
//! couldn't read.

use kontofux_banking::types::RemoteTransaction;
use kontofux_banking::validate::{MAX_LONG_TEXT, MAX_SHORT_TEXT};
use kontofux_fints_banking::statement::{
    Entry, EntryStatus, References, Remittance, Statement, TransactionCode, TransactionDetails,
};
use kontofux_fints_banking::{Amount, Transactions};
use kontofux_model::BookingStatus;
use kontofux_model::{Date, Money};

use super::{date, money};

/// The longest `NtryRef` taken as an entry's number within its statement
/// rather than as a reference: such numbers recur in every statement.
const MAX_SEQUENCE_NUMBER_DIGITS: usize = 6;

/// What a read of transactions gives the app.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Mapped {
    /// Booked and provisional entries, in the bank's order.
    pub entries: Vec<RemoteTransaction>,
    /// Entries left out: unreadable, or not representable.
    pub skipped: u32,
}

impl Mapped {
    fn skip(&mut self, count: usize) {
        self.skipped = self.skipped.saturating_add(u32::try_from(count).unwrap_or(u32::MAX));
    }
}

/// The transactions of `read`: its booked statements, then its pending
/// ones.
pub fn transactions(read: &Transactions) -> Mapped {
    statements(read.statements().iter().chain(read.pending_statements()))
}

/// The transactions of `statements`.
pub fn statements<'a>(statements: impl IntoIterator<Item = &'a Statement>) -> Mapped {
    let mut mapped = Mapped::default();
    for statement in statements {
        mapped.skip(statement.unreadable().len());
        for entry in statement.entries() {
            map_entry(entry, &mut mapped);
        }
    }
    mapped
}

fn map_entry(entry: &Entry, mapped: &mut Mapped) {
    let status = match entry.status() {
        EntryStatus::Booked => BookingStatus::Booked,
        EntryStatus::Pending => BookingStatus::Pending,
        EntryStatus::Future => BookingStatus::Future,
        // For information only: no transaction.
        _ => return,
    };
    let value_date = entry.value_date().and_then(date);
    let Some(booking_date) = entry.booking_date_or_statement().and_then(date).or(value_date) else {
        mapped.skip(1);
        return;
    };
    let dated = Dated { booking_date, value_date, status };
    let reference = entry_reference(entry);
    for part in parts(entry) {
        let Some(amount) = money(part.amount) else {
            mapped.skip(1);
            continue;
        };
        let bank_ref = match part.index {
            None => reference.clone(),
            Some(index) => part
                .details
                .and_then(|details| details.references().bank())
                .map(str::to_owned)
                .or_else(|| reference.as_ref().map(|reference| format!("{reference}#{index}"))),
        };
        mapped.entries.push(remote(entry, part.details, &dated, amount, bank_ref));
    }
}

/// What every transaction of one entry shares.
struct Dated {
    booking_date: Date,
    value_date: Option<Date>,
    status: BookingStatus,
}

/// One transaction an entry books.
struct Part<'a> {
    details: Option<&'a TransactionDetails>,
    amount: Amount,
    /// Its index among the parts of a batch; `None` for the entry as a
    /// whole.
    index: Option<usize>,
}

/// The transactions `entry` books: the parts of an itemised batch, or the
/// entry as one.
fn parts(entry: &Entry) -> Vec<Part<'_>> {
    let whole = |details| vec![Part { details, amount: entry.amount(), index: None }];
    match entry.transactions() {
        [] => whole(None),
        [only] => whole(Some(only)),
        several => match part_amounts(entry, several) {
            Some(amounts) => several
                .iter()
                .zip(amounts)
                .enumerate()
                .map(|(index, (details, amount))| Part { details: Some(details), amount, index: Some(index) })
                .collect(),
            // The parts can't be told apart by amount: the entry as one,
            // with what all of it shares.
            None => whole(None),
        },
    }
}

/// The amounts of the parts of a batch, if each has one and they add up to
/// the entry.
fn part_amounts(entry: &Entry, parts: &[TransactionDetails]) -> Option<Vec<Amount>> {
    let amounts: Vec<Amount> = parts.iter().map(TransactionDetails::amount).collect::<Option<_>>()?;
    let (first, rest) = amounts.split_first()?;
    let total = rest.iter().try_fold(*first, |sum, amount| sum.checked_add(amount))?;
    (total == entry.amount()).then_some(amounts)
}

/// The bank's reference of `entry`, if it is one.
fn entry_reference(entry: &Entry) -> Option<String> {
    entry.bank_reference().or_else(|| entry.reference().filter(|reference| !is_sequence_number(reference))).map(short)
}

/// Whether an `NtryRef` is just the entry's number within its statement.
fn is_sequence_number(reference: &str) -> bool {
    let reference = reference.trim();
    reference.len() <= MAX_SEQUENCE_NUMBER_DIGITS && reference.bytes().all(|byte| byte.is_ascii_digit())
}

/// The transaction for `details` of `entry` (or the entry alone).
fn remote(
    entry: &Entry,
    details: Option<&TransactionDetails>,
    dated: &Dated,
    amount: Money,
    bank_ref: Option<String>,
) -> RemoteTransaction {
    let codes = [details.map(TransactionDetails::code), Some(entry.code())];
    let code = |pick: fn(&TransactionCode) -> Option<String>| codes.into_iter().flatten().find_map(pick);
    let references = details.map(TransactionDetails::references);
    let reference = |pick: fn(&References) -> Option<&str>| references.and_then(pick).map(short);
    let remittance = details.map(TransactionDetails::remittance);
    let counterparty = details.and_then(TransactionDetails::counterparty);
    RemoteTransaction {
        booking_date: dated.booking_date,
        value_date: dated.value_date,
        amount,
        status: dated.status,
        counterparty_name: counterparty.and_then(|party| party.name()).map(short),
        counterparty_iban: counterparty.and_then(|party| party.iban()).map(|iban| iban.as_str().to_owned()),
        counterparty_bic: counterparty.and_then(|party| party.bic()).map(|bic| bic.as_str().to_owned()),
        purpose: remittance.map(purpose).unwrap_or_default(),
        end_to_end_reference: reference(|references| references.end_to_end_id()),
        customer_reference: reference(|references| references.customer()),
        mandate_reference: reference(|references| references.mandate_id()),
        creditor_id: reference(|references| references.creditor_id()),
        purpose_code: remittance.and_then(|remittance| remittance.purpose_code()).map(short),
        transaction_code: code(|code| {
            code.gvc().map(|gvc| format!("{gvc:03}")).or_else(|| code.proprietary().map(short))
        }),
        booking_key: code(|code| code.swift().map(short)),
        booking_text: code(|code| code.booking_text().map(short)),
        text_key_extension: code(|code| code.text_key_extension().map(|extension| format!("{extension:03}"))),
        primanota_number: code(|code| code.prima_nota().map(short)),
        batch_reference: entry
            .batch()
            .and_then(|batch| batch.payment_information_id())
            .or_else(|| references.and_then(|references| references.payment_information_id()))
            .map(short),
        return_reason: details.and_then(TransactionDetails::return_reason).map(short),
        bank_ref,
        external_id: None,
    }
}

/// The purpose ("Verwendungszweck"): the unstructured remittance text, one
/// piece per line, else the structured creditor reference.
fn purpose(remittance: &Remittance) -> String {
    let text = remittance.unstructured().join("\n");
    let text = if text.trim().is_empty() { remittance.creditor_reference().unwrap_or_default() } else { &text };
    bounded(text, MAX_LONG_TEXT)
}

fn short(text: &str) -> String {
    bounded(text, MAX_SHORT_TEXT)
}

/// `text` without NUL characters, cut to at most `max` bytes at a
/// character boundary: what the protocol carries. Banks send far less.
pub(crate) fn bounded(text: &str, max: usize) -> String {
    let mut bounded = String::with_capacity(text.len().min(max));
    for character in text.chars().filter(|character| *character != '\0') {
        if bounded.len() + character.len_utf8() > max {
            break;
        }
        bounded.push(character);
    }
    bounded
}
