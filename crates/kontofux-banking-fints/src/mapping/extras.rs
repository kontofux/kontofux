/* mapping/extras.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a bank says about its bookings that a transaction has no field for
//! (`kontofux_model::extras`): an original amount, fees, the ultimate party,
//! references, the payments of a batch that stays one transaction. Entries
//! that are no transactions become records of their statement.
//!
//! Only what says something is kept, so that an ordinary booking has
//! nothing but its ISO code: no amount equal to the one booked, no fee of
//! zero, no code or reference a field already holds, no entry number.
//!
//! The protocol refuses a response with more than its limits, and a sync
//! must not fail for what a bank says besides the bookings: everything here
//! stays below them ([`Budget`]), and what doesn't fit is left out and
//! counted. Only that count is logged: names and amounts are the user's data.

use kontofux_banking::types::RemoteStatement;
use kontofux_banking::validate::{
    MAX_EXTRAS_IN_RESPONSE, MAX_EXTRAS_TOTAL, MAX_STATEMENT_RECORDS, MAX_STATEMENT_RECORDS_TOTAL,
};
use kontofux_fints_banking::statement::{Batch, Entry, EntryStatus, Statement, TransactionCode, TransactionDetails};
use kontofux_fints_banking::Amount;
use kontofux_model::extras::{keys, ExactAmount, Record, RecordBuilder, MAX_EXTRAS_RECORDS, MAX_EXTRAS_SIZE};
use kontofux_model::BankExtras;

use super::transactions::{entry_reference, is_sequence_number, short, Fields};
use super::{date, exact};

/// The most the payments of one batch take of a transaction's extras, and
/// each of the two lists of entries of a statement's: the rest of the limit
/// is ample for the single values.
const MAX_PARTS_SIZE: usize = MAX_EXTRAS_SIZE * 3 / 4;
const MAX_ENTRIES_SIZE: usize = MAX_PARTS_SIZE / 2;

/// How banks say that an id was not given.
const NOT_PROVIDED: &str = "NOTPROVIDED";

/// How much of what a bank says besides the bookings one response may
/// still carry, over all its accounts (the protocol's limits).
#[derive(Debug)]
pub struct Budget {
    statements: usize,
    in_response: usize,
    ahead: usize,
    left_out: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Budget {
            statements: MAX_STATEMENT_RECORDS_TOTAL,
            in_response: MAX_EXTRAS_IN_RESPONSE,
            ahead: MAX_EXTRAS_TOTAL,
            left_out: 0,
        }
    }
}

impl Budget {
    /// Whether `statement` still fits into the response, after `before` ones
    /// of the same account.
    pub(super) fn statement(&mut self, statement: &RemoteStatement, before: usize) -> bool {
        let size = statement.extras.size();
        let fits = before < MAX_STATEMENT_RECORDS && self.statements > 0 && size <= self.in_response;
        if fits {
            self.statements -= 1;
            self.in_response -= size;
        }
        self.count(fits)
    }

    /// Whether the extras of one more transaction, which travel ahead of
    /// the response, still fit.
    pub(super) fn ahead(&mut self, extras: &BankExtras) -> bool {
        let size = extras.size();
        let fits = size <= self.ahead;
        if fits {
            self.ahead -= size;
        }
        self.count(fits)
    }

    fn count(&mut self, fits: bool) -> bool {
        self.left_out += usize::from(!fits);
        fits
    }

    /// Logs if anything didn't fit: how many transactions and statements it
    /// was said about, never what.
    pub fn log_left_out(&self) {
        if self.left_out > 0 {
            log::warn!("left out what the bank says about {} bookings and statements: too much", self.left_out);
        }
    }
}

/// A payment of a booking, as one transaction (or record).
pub(super) struct Payment<'a> {
    pub entry: &'a Entry,
    /// `None`: the whole booking, of which the bank itemises no payment or
    /// several.
    pub details: Option<&'a TransactionDetails>,
    /// What it booked.
    pub amount: Amount,
}

/// What the bank said about `payment` beyond the `fields` and the
/// `bank_ref` of its transaction.
pub(super) fn of_transaction(payment: &Payment<'_>, fields: &Fields, bank_ref: Option<&str>) -> BankExtras {
    let Payment { entry, details, amount } = *payment;
    let batch_reference = fields.batch_reference.as_deref();
    let mut values = Record::builder();
    codes(&mut values, Some(entry), details, fields);
    if let Some(details) = details {
        beyond_fields(&mut values, details, Some(amount), batch_reference, bank_ref);
    }
    let booking_reference = entry_reference(entry);
    // `reference#2`: the part of a batch that got the booking's reference.
    let repeated = |booking: &str| bank_ref.is_some_and(|own| own.strip_prefix(booking).is_some_and(is_index));
    values.text(keys::BOOKING_REFERENCE, booking_reference.as_deref().filter(|booking| !repeated(booking)));
    of_booking(&mut values, payment);

    let mut extras = BankExtras::builder();
    extras.values(values);
    if details.is_none() {
        let mut parts = RecordList::new(MAX_PARTS_SIZE);
        for part in entry.transactions() {
            parts.add(|| part_record(part, batch_reference).build());
        }
        extras.records(keys::PARTS, parts.records).put(keys::PARTS_LEFT_OUT, some_of(parts.left_out));
    }
    extras.build()
}

/// Whether `suffix` is nothing, or what distinguishes the parts of a batch
/// with one reference (`#2`).
fn is_index(suffix: &str) -> bool {
    suffix.is_empty() || suffix.strip_prefix('#').is_some_and(|index| index.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The codes of the payment `details`, else of its booking `entry`, that
/// `fields` don't give back.
fn codes(values: &mut RecordBuilder, entry: Option<&Entry>, details: Option<&TransactionDetails>, fields: &Fields) {
    let codes = || [details.map(TransactionDetails::code), entry.map(Entry::code)].into_iter().flatten();
    let in_fields = |code: &&str| {
        let code = short(code);
        composite_code(fields).as_ref() == Some(&code) || fields.transaction_code.as_ref() == Some(&code)
    };
    values
        .text(keys::ISO_CODE, codes().find_map(iso_code).as_deref())
        .text(keys::PROPRIETARY_CODE, codes().find_map(TransactionCode::proprietary).filter(|code| !in_fields(code)));
}

/// What `details` say that a transaction has no field for: of a payment
/// that booked `booked` (if known), whose transaction has `batch_reference`
/// and `bank_ref`.
fn beyond_fields(
    values: &mut RecordBuilder,
    details: &TransactionDetails,
    booked: Option<Amount>,
    batch_reference: Option<&str>,
    bank_ref: Option<&str>,
) {
    let booked = booked.and_then(exact).map(ExactAmount::abs);
    let other_than = |known: [Option<ExactAmount>; 2]| move |amount: &ExactAmount| !known.contains(&Some(*amount));
    let original = details.original_amount().and_then(exact).filter(other_than([booked, None]));
    let settlement = details.settlement_amount().and_then(exact).filter(other_than([booked, original]));
    let charges = details.charges().and_then(exact).filter(|charges| !charges.value.is_zero());
    values.put(keys::ORIGINAL_AMOUNT, original).put(keys::SETTLEMENT_AMOUNT, settlement).put(keys::CHARGES, charges);

    if let Some(party) = details.counterparty() {
        values
            .text(keys::ULTIMATE_PARTY, party.ultimate_name().filter(|ultimate| Some(*ultimate) != party.name()))
            .text(keys::ACCOUNT_NUMBER, party.account_number())
            .text(keys::BANK_CODE, party.bank_code());
    }

    let references = details.references();
    let other_text = |known: Option<&str>, text: &str| known != Some(short(text).as_str());
    let batch = references.payment_information_id().filter(|id| other_text(batch_reference, id));
    values
        .text(keys::CREDITOR_REFERENCE, details.remittance().creditor_reference())
        .text(keys::INSTRUCTION_ID, references.instruction_id().filter(|id| *id != NOT_PROVIDED))
        .text(keys::PAYMENT_INFORMATION_ID, batch)
        .text(keys::BANK_REFERENCE, references.bank().filter(|id| other_text(bank_ref, id)));
}

/// What the booking of `payment` says as a whole, where that isn't what is
/// said about the payment.
fn of_booking(values: &mut RecordBuilder, payment: &Payment<'_>) {
    let Payment { entry, details, amount } = *payment;
    values.mark(keys::REVERSAL, entry.is_reversal());
    let beside = entry.bank_reference().and(entry.reference()).filter(|own| !is_sequence_number(own));
    values.text(keys::ENTRY_REFERENCE, beside.filter(|own| Some(*own) != entry.bank_reference()));

    if let Some(own) = details.map(TransactionDetails::code) {
        let iso = iso_code(entry.code()).filter(|booking| iso_code(own).is_some_and(|own| own != *booking));
        let code = entry.code().proprietary();
        values.text(keys::BOOKING_ISO_CODE, iso.as_deref()).text(
            keys::BOOKING_PROPRIETARY_CODE,
            code.filter(|code| own.proprietary().is_some_and(|own| own != *code)),
        );
    }

    let booked = exact(amount);
    let batch = entry.batch();
    let stated = batch.and_then(Batch::number_of_transactions).map(i64::from);
    let total = batch.and_then(Batch::total).unwrap_or(entry.amount());
    values
        .text(keys::BATCH_MESSAGE_ID, batch.and_then(Batch::message_id))
        .put(keys::BATCH_COUNT, stated.or(some_of(entry.transactions().len())).filter(|count| *count > 1))
        .put(keys::BATCH_TOTAL, exact(total).filter(|total| Some(*total) != booked));
    if let [only] = entry.transactions() {
        values.put(keys::ITEM_AMOUNT, only.amount().and_then(exact).filter(|item| Some(*item) != booked));
    }
}

/// What a transaction has fields for, as values of a record.
fn fields_as_values(record: &mut RecordBuilder, fields: &Fields) {
    record
        .text(keys::NAME, fields.counterparty_name.as_deref())
        .text(keys::IBAN, fields.counterparty_iban.as_deref())
        .text(keys::BIC, fields.counterparty_bic.as_deref())
        .text(keys::PURPOSE, &*fields.purpose)
        .text(keys::END_TO_END_REFERENCE, fields.end_to_end_reference.as_deref())
        .text(keys::MANDATE_REFERENCE, fields.mandate_reference.as_deref())
        .text(keys::CREDITOR_ID, fields.creditor_id.as_deref())
        .text(keys::CUSTOMER_REFERENCE, fields.customer_reference.as_deref())
        .text(keys::PURPOSE_CODE, fields.purpose_code.as_deref())
        .text(keys::RETURN_REASON, fields.return_reason.as_deref())
        .text(keys::TRANSACTION_CODE, fields.transaction_code.as_deref())
        .text(keys::BOOKING_KEY, fields.booking_key.as_deref())
        .text(keys::TEXT_KEY_EXTENSION, fields.text_key_extension.as_deref())
        .text(keys::PRIMANOTA_NUMBER, fields.primanota_number.as_deref())
        .text(keys::BOOKING_TEXT, fields.booking_text.as_deref());
}

/// The payment `details` of a batch whose record or transaction has
/// `batch_reference`.
fn part_record(details: &TransactionDetails, batch_reference: Option<&str>) -> RecordBuilder {
    let fields = Fields::of(None, Some(details));
    let mut record = Record::builder();
    fields_as_values(&mut record, &fields);
    codes(&mut record, None, Some(details), &fields);
    record.put(keys::AMOUNT, details.amount().and_then(exact));
    beyond_fields(&mut record, details, details.amount(), batch_reference, None);
    record
}

/// `payment` with the state and dates of its booking.
fn entry_record(payment: &Payment<'_>) -> RecordBuilder {
    let Payment { entry, details, amount } = *payment;
    let fields = Fields::of(Some(entry), details);
    let mut record = Record::builder();
    fields_as_values(&mut record, &fields);
    codes(&mut record, Some(entry), details, &fields);
    record.put(keys::AMOUNT, exact(amount));
    let batch_reference = entry.batch().and_then(Batch::payment_information_id);
    if let Some(details) = details {
        beyond_fields(&mut record, details, Some(amount), batch_reference, None);
    } else {
        record.text(keys::PAYMENT_INFORMATION_ID, batch_reference);
    }
    of_booking(&mut record, payment);
    record
        .text(keys::BOOKING_REFERENCE, entry_reference(entry).as_deref())
        .put(keys::ENTRY_STATUS, status_number(entry.status()))
        .put(keys::BOOKING_DATE, entry.booking_date_or_statement().and_then(date))
        .put(keys::VALUE_DATE, entry.value_date().and_then(date));
    record
}

/// The number of `status` in [`keys::ENTRY_STATUS`].
fn status_number(status: EntryStatus) -> i64 {
    match status {
        EntryStatus::Booked => 1,
        EntryStatus::Pending => 2,
        EntryStatus::Future => 3,
        // `Information`, and what the library learns later: not known to be
        // on the account.
        _ => 4,
    }
}

/// The entries of a statement that are no transactions.
pub(super) struct EntryRecords {
    information: RecordList,
    unusable: RecordList,
}

impl Default for EntryRecords {
    fn default() -> Self {
        EntryRecords { information: RecordList::new(MAX_ENTRIES_SIZE), unusable: RecordList::new(MAX_ENTRIES_SIZE) }
    }
}

impl EntryRecords {
    /// Keeps `entry`, the `index`th of its statement, which is for
    /// information only.
    pub fn information(&mut self, index: usize, entry: &Entry) {
        self.information.add_entry(index, entry);
    }

    /// Keeps `entry`, the `index`th of its statement: a booking no
    /// transaction can represent.
    pub fn unusable(&mut self, index: usize, entry: &Entry) {
        self.unusable.add_entry(index, entry);
    }

    /// Keeps a payment of a batch whose other ones are transactions.
    pub fn unusable_part(&mut self, payment: &Payment<'_>) {
        self.unusable.add(|| entry_record(payment).build());
    }

    /// What `statement` says beyond its transactions.
    pub fn into_extras(self, statement: &Statement) -> BankExtras {
        let left_out = self.information.left_out + self.unusable.left_out;
        let mut extras = BankExtras::builder();
        extras
            .records(keys::INFORMATION_ENTRIES, self.information.records)
            .records(keys::UNUSABLE_ENTRIES, self.unusable.records)
            .put(keys::RECORDS_LEFT_OUT, some_of(left_out))
            .put(keys::UNREADABLE, some_of(statement.unreadable().len()));
        extras.build()
    }
}

/// The first records of a list, as many as the limits allow.
struct RecordList {
    records: Vec<Record>,
    room: usize,
    left_out: usize,
}

impl RecordList {
    fn new(max_size: usize) -> Self {
        RecordList { records: Vec::new(), room: max_size, left_out: 0 }
    }

    /// Adds `record` if there is room. After one was left out all others
    /// are (and aren't made): what is kept is the beginning of the list.
    fn add(&mut self, record: impl FnOnce() -> Option<Record>) {
        if self.left_out == 0 && self.records.len() < MAX_EXTRAS_RECORDS {
            let Some(record) = record() else { return };
            if record.size() <= self.room {
                self.room -= record.size();
                self.records.push(record);
                return;
            }
        }
        self.left_out += 1;
    }

    /// Adds `entry`, the `index`th of its statement, and the payments of a
    /// batch after it, all with the same number.
    fn add_entry(&mut self, index: usize, entry: &Entry) {
        let whole = |details| Payment { entry, details, amount: entry.amount() };
        match entry.transactions() {
            [] => self.add(|| entry_record(&whole(None)).build()),
            [only] if entry.batch().is_none() => self.add(|| entry_record(&whole(Some(only))).build()),
            payments => {
                let numbered = |mut record: RecordBuilder| {
                    record.put(keys::ENTRY_NUMBER, some_of(index + 1));
                    record.build()
                };
                self.add(|| numbered(entry_record(&whole(None))));
                let batch_reference = entry.batch().and_then(Batch::payment_information_id);
                for payment in payments {
                    self.add(|| numbered(part_record(payment, batch_reference)));
                }
            }
        }
    }
}

/// `count` as the value of a key; `None` for zero.
fn some_of(count: usize) -> Option<i64> {
    i64::try_from(count).ok().filter(|count| *count > 0)
}

/// The ISO code of `code` as one text.
fn iso_code(code: &TransactionCode) -> Option<String> {
    code.iso().map(|(domain, family, sub_family)| format!("{domain}/{family}/{sub_family}"))
}

/// The bank's own transaction code as German banks write it (DFÜ
/// agreement, appendix 3, 7.1.8.5.2), made up of `fields`.
fn composite_code(fields: &Fields) -> Option<String> {
    let mut code = format!("{}+{}", fields.booking_key.as_deref()?, fields.transaction_code.as_deref()?);
    let (nota, extension) = (&fields.primanota_number, &fields.text_key_extension);
    if nota.is_some() || extension.is_some() {
        code.push('+');
        code.push_str(nota.as_deref().unwrap_or_default());
    }
    if let Some(extension) = extension {
        code.push('+');
        code.push_str(extension);
    }
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> BankExtras {
        let mut extras = BankExtras::builder();
        extras.text(keys::NOTES, text);
        extras.build()
    }

    /// What is too large is left out, what still fits after it isn't.
    #[test]
    fn what_fits_into_the_response_is_taken() {
        let size = said("0123456789").size();
        let mut budget = Budget { ahead: 2 * size, ..Budget::default() };
        assert!(budget.ahead(&said("0123456789")));
        assert!(!budget.ahead(&said(&"x".repeat(2 * size))));
        assert!(budget.ahead(&said("0123456789")));
        assert!(budget.ahead(&BankExtras::default()), "nothing always fits");
        assert!(!budget.ahead(&said("x")));
        assert_eq!(budget.left_out, 2);
    }

    #[test]
    fn statements_are_bounded_by_size_per_account_and_in_total() {
        let statement = RemoteStatement { day: None, extras: said("x") };
        let mut budget = Budget { statements: 2, ..Budget::default() };
        assert!(budget.statement(&statement, 0));
        assert!(!budget.statement(&statement, MAX_STATEMENT_RECORDS), "the most of one account");
        assert!(budget.statement(&statement, MAX_STATEMENT_RECORDS - 1));
        assert!(!budget.statement(&statement, 0), "the most of a response");
        let mut full = Budget { in_response: 0, ..Budget::default() };
        assert!(!full.statement(&statement, 0));
    }

    #[test]
    fn the_index_of_a_part_is_no_reference_of_its_own() {
        assert!(is_index("") && is_index("#0") && is_index("#12"));
        assert!(!is_index("1") && !is_index("#a") && !is_index("-0"));
    }
}
