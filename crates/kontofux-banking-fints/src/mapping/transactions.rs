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
//! What a transaction has no field for goes into its extras (`super::extras`).
//! An entry that can't be represented (an amount the app can't hold
//! exactly, no date) is counted as skipped, as are the entries the library
//! couldn't read; those the library read, and entries for information, are
//! kept as records of their statement.

use kontofux_banking::types::{RemoteStatement, RemoteTransaction};
use kontofux_banking::validate::{MAX_LONG_TEXT, MAX_SHORT_TEXT};
use kontofux_fints_banking::statement::{
    BalanceKind, Batch, Entry, EntryStatus, References, Remittance, Statement, TransactionCode, TransactionDetails,
};
use kontofux_fints_banking::{Amount, Transactions};
use kontofux_model::{BankExtras, BookingStatus, Date, Money};

use super::extras::{self, EntryRecords, Payment};
use super::{date, money, Budget};

pub(crate) use kontofux_model::extras::bounded;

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
    /// What the statements say beyond the entries.
    pub statements: Vec<RemoteStatement>,
}

impl Mapped {
    fn skip(&mut self, count: usize) {
        self.skipped = self.skipped.saturating_add(u32::try_from(count).unwrap_or(u32::MAX));
    }
}

/// The transactions of `read`: its booked statements, then its pending
/// ones.
pub fn transactions(read: &Transactions, budget: &mut Budget) -> Mapped {
    statements(read.statements().iter().chain(read.pending_statements()), budget)
}

/// The transactions of `statements`, and what else they say as far as
/// `budget` allows.
pub fn statements<'a>(statements: impl IntoIterator<Item = &'a Statement>, budget: &mut Budget) -> Mapped {
    let mut mapped = Mapped::default();
    for statement in statements {
        mapped.skip(statement.unreadable().len());
        let holder = statement.account().name();
        let mut records = EntryRecords::new(holder);
        for (index, entry) in statement.entries().iter().enumerate() {
            map_entry(index, entry, holder, &mut mapped, &mut records, budget);
        }
        let record = RemoteStatement { day: statement_day(statement), extras: records.into_extras(statement) };
        if !record.extras.is_empty() && budget.statement(&record, mapped.statements.len()) {
            mapped.statements.push(record);
        }
    }
    mapped
}

/// The day of the closing balance of `statement`, else of its last
/// booking.
fn statement_day(statement: &Statement) -> Option<Date> {
    let closing = statement.balance(BalanceKind::Closing).and_then(|balance| balance.date());
    let last = || statement.entries().iter().filter_map(Entry::booking_date_or_statement).max();
    closing.or_else(last).and_then(date)
}

/// The transactions of `entry`, the `index`th of its statement of an
/// account held by `holder`; what is none goes into `records`.
fn map_entry(
    index: usize,
    entry: &Entry,
    holder: Option<&str>,
    mapped: &mut Mapped,
    records: &mut EntryRecords,
    budget: &mut Budget,
) {
    let status = match entry.status() {
        EntryStatus::Booked => BookingStatus::Booked,
        EntryStatus::Pending => BookingStatus::Pending,
        EntryStatus::Future => BookingStatus::Future,
        // For information only: no transaction.
        _ => return records.information(index, entry),
    };
    let value_date = entry.value_date().and_then(date);
    let Some(booking_date) = entry.booking_date_or_statement().and_then(date).or(value_date) else {
        mapped.skip(1);
        return records.unusable(index, entry);
    };
    let dated = Dated { booking_date, value_date, status };
    let reference = entry_reference(entry);
    for part in parts(entry) {
        let payment =
            Payment { entry, details: part.details, amount: part.amount, whole: part.index.is_none(), holder };
        let Some(amount) = money(part.amount) else {
            mapped.skip(1);
            match part.index {
                None => records.unusable(index, entry),
                Some(_) => records.unusable_part(&payment),
            }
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
        let fields = Fields::of(Some(entry), part.details);
        let said = extras::of_transaction(&payment, &fields, bank_ref.as_deref());
        let extras = if budget.ahead(&said) { said } else { BankExtras::default() };
        let transaction = remote(fields, &dated, amount, bank_ref, extras);
        mapped.entries.push(transaction);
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
pub(super) fn entry_reference(entry: &Entry) -> Option<String> {
    entry.bank_reference().or_else(|| entry.reference().filter(|reference| !is_sequence_number(reference))).map(short)
}

/// Whether an `NtryRef` is just the entry's number within its statement.
pub(super) fn is_sequence_number(reference: &str) -> bool {
    let reference = reference.trim();
    reference.len() <= MAX_SEQUENCE_NUMBER_DIGITS && reference.bytes().all(|byte| byte.is_ascii_digit())
}

/// The texts of a payment that a transaction has fields for.
pub(super) struct Fields {
    pub counterparty_name: Option<String>,
    pub counterparty_iban: Option<String>,
    pub counterparty_bic: Option<String>,
    pub purpose: String,
    pub end_to_end_reference: Option<String>,
    pub customer_reference: Option<String>,
    pub mandate_reference: Option<String>,
    pub creditor_id: Option<String>,
    pub purpose_code: Option<String>,
    pub transaction_code: Option<String>,
    pub booking_key: Option<String>,
    pub booking_text: Option<String>,
    pub text_key_extension: Option<String>,
    pub primanota_number: Option<String>,
    pub batch_reference: Option<String>,
    pub return_reason: Option<String>,
}

impl Fields {
    /// Those of the payment `details`, with what its booking `entry` says
    /// where it says nothing itself; either may be missing.
    pub fn of(entry: Option<&Entry>, details: Option<&TransactionDetails>) -> Self {
        let codes = [details.map(TransactionDetails::code), entry.map(Entry::code)];
        let code = |pick: fn(&TransactionCode) -> Option<String>| codes.into_iter().flatten().find_map(pick);
        let references = details.map(TransactionDetails::references);
        let reference = |pick: fn(&References) -> Option<&str>| references.and_then(pick).map(short);
        let remittance = details.map(TransactionDetails::remittance);
        let counterparty = details.and_then(TransactionDetails::counterparty);
        Fields {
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
                .and_then(Entry::batch)
                .and_then(Batch::payment_information_id)
                .or_else(|| references.and_then(|references| references.payment_information_id()))
                .map(short),
            return_reason: details.and_then(TransactionDetails::return_reason).map(short),
        }
    }
}

fn remote(
    fields: Fields,
    dated: &Dated,
    amount: Money,
    bank_ref: Option<String>,
    extras: BankExtras,
) -> RemoteTransaction {
    RemoteTransaction {
        booking_date: dated.booking_date,
        value_date: dated.value_date,
        amount,
        status: dated.status,
        counterparty_name: fields.counterparty_name,
        counterparty_iban: fields.counterparty_iban,
        counterparty_bic: fields.counterparty_bic,
        purpose: fields.purpose,
        end_to_end_reference: fields.end_to_end_reference,
        customer_reference: fields.customer_reference,
        mandate_reference: fields.mandate_reference,
        creditor_id: fields.creditor_id,
        purpose_code: fields.purpose_code,
        transaction_code: fields.transaction_code,
        booking_key: fields.booking_key,
        booking_text: fields.booking_text,
        text_key_extension: fields.text_key_extension,
        primanota_number: fields.primanota_number,
        batch_reference: fields.batch_reference,
        return_reason: fields.return_reason,
        bank_ref,
        external_id: None,
        extras,
    }
}

/// The purpose ("Verwendungszweck"): the unstructured remittance text, one
/// piece per line, else the structured creditor reference.
fn purpose(remittance: &Remittance) -> String {
    let text = remittance.unstructured().join("\n");
    let text = if text.trim().is_empty() { remittance.creditor_reference().unwrap_or_default() } else { &text };
    bounded(text, MAX_LONG_TEXT)
}

pub(super) fn short(text: &str) -> String {
    bounded(text, MAX_SHORT_TEXT)
}
