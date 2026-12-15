/* mapping/extras.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a bank says about its bookings that a transaction has no field for
//! (`kontofux_model::extras`): what it says about the payment ([`details`]),
//! about the booking as a whole, and the payments of a batch that stays one
//! transaction. Entries that are no transactions become records of their
//! statement.
//!
//! Only what says something is kept, so that an ordinary booking has
//! nothing but its ISO code: no amount equal to the one booked, no fee of
//! zero, no code, reference or text that a field already holds, no entry
//! number, no time of midnight, no name of the account's holder beside a
//! counterparty.
//!
//! A record can't hold a list, so those of the payments of a batch and of
//! the entries of a statement stand beside them (`keys::NESTED`).
//!
//! The protocol refuses a response with more than its limits, and a sync
//! must not fail for what a bank says besides the bookings: everything here
//! stays below them ([`Budget`]), and what doesn't fit is left out and
//! counted. Only that count is logged: names and amounts are the user's data.

use kontofux_banking::types::RemoteStatement;
use kontofux_banking::validate::{
    MAX_EXTRAS_IN_RESPONSE, MAX_EXTRAS_TOTAL, MAX_STATEMENT_RECORDS, MAX_STATEMENT_RECORDS_TOTAL,
};
use kontofux_fints_banking::statement::{
    Batch, Entry, EntryStatus, Statement, TransactionCode, TransactionDetails, Unreadable,
};
use kontofux_fints_banking::Amount;
use kontofux_model::extras::{keys, ExtrasBuilder, Record, RecordBuilder, MAX_EXTRAS_RECORDS, MAX_EXTRAS_SIZE};
use kontofux_model::BankExtras;

use super::transactions::{entry_reference, is_sequence_number, short, Fields};
use super::{date, exact};
use details::{About, List};

pub(super) mod depot;
mod details;
mod statement;

/// The most the payments of one batch take of a transaction's extras, and
/// each of the lists of entries of a statement's (for information and
/// unusable; the texts of unreadable ones take less).
const MAX_PARTS_SIZE: usize = MAX_EXTRAS_SIZE / 2;
const MAX_ENTRIES_SIZE: usize = MAX_EXTRAS_SIZE / 4;
const MAX_UNREADABLE_SIZE: usize = MAX_EXTRAS_SIZE / 8;
/// The most the other lists of a set take together, and those that belong
/// to its records. The rest of the limit is for the plain values; where
/// they need more, the lists of entries go ([`EntryRecords::into_extras`]),
/// and a set still too large is left out ([`Budget`]).
const MAX_LISTS_SIZE: usize = MAX_EXTRAS_SIZE / 8;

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
        let fits = before < MAX_STATEMENT_RECORDS
            && self.statements > 0
            && size <= MAX_EXTRAS_SIZE
            && size <= self.in_response;
        if fits {
            self.statements -= 1;
            self.in_response -= size;
        }
        self.count(fits)
    }

    /// Empties `extras`, which are said about an account, a position or a
    /// security and travel in the response, if they don't fit into it.
    pub fn bound(&mut self, extras: &mut BankExtras) {
        let size = extras.size();
        let fits = size <= MAX_EXTRAS_SIZE && size <= self.in_response;
        if fits {
            self.in_response -= size;
        } else {
            *extras = BankExtras::default();
        }
        self.count(fits);
    }

    /// Whether the extras of one more transaction or movement, which travel
    /// ahead of the response, still fit.
    pub(super) fn ahead(&mut self, extras: &BankExtras) -> bool {
        let size = extras.size();
        let fits = size <= MAX_EXTRAS_SIZE && size <= self.ahead;
        if fits {
            self.ahead -= size;
        }
        self.count(fits)
    }

    fn count(&mut self, fits: bool) -> bool {
        self.left_out += usize::from(!fits);
        fits
    }

    /// Logs if anything didn't fit: how many of them it
    /// was said about, never what.
    pub fn log_left_out(&self) {
        if self.left_out > 0 {
            log::warn!(
                "left out what the bank says about {} bookings, statements, accounts and positions: too much",
                self.left_out
            );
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
    /// It is the whole booking, not one of several payments.
    pub whole: bool,
    /// The name of the account's holder, where the statement gives it.
    pub holder: Option<&'a str>,
}

impl<'a> Payment<'a> {
    /// The booking `entry` as a whole, as a payment with `details`.
    pub fn whole(entry: &'a Entry, details: Option<&'a TransactionDetails>, holder: Option<&'a str>) -> Self {
        Payment { entry, details, amount: entry.amount(), whole: true, holder }
    }

    fn about<'b>(
        &'b self,
        fields: &'b Fields,
        batch_reference: Option<&'b str>,
        bank_ref: Option<&'b str>,
    ) -> About<'b> {
        About {
            details: self.details,
            entry: self.entry,
            whole: self.whole,
            booked: Some(self.amount),
            fields,
            batch_reference,
            bank_ref,
            holder: self.holder,
        }
    }
}

/// What the bank said about `payment` beyond the `fields` and the
/// `bank_ref` of its transaction.
pub(super) fn of_transaction(payment: &Payment<'_>, fields: &Fields, bank_ref: Option<&str>) -> BankExtras {
    let Payment { entry, details, .. } = *payment;
    let batch_reference = fields.batch_reference.as_deref();
    let about = payment.about(fields, batch_reference, bank_ref);
    let mut values = Record::builder();
    codes(&mut values, Some(entry), details, fields);
    about.values(&mut values);
    let booking_reference = entry_reference(entry);
    // `reference#2`: the part of a batch that got the booking's reference.
    let repeated = |booking: &str| bank_ref.is_some_and(|own| own.strip_prefix(booking).is_some_and(is_index));
    values.text(keys::BOOKING_REFERENCE, booking_reference.as_deref().filter(|booking| !repeated(booking)));
    of_booking(&mut values, payment, &about);

    let mut extras = BankExtras::builder();
    extras.values(values);
    let mut lists = about.lists();
    if let Some((total, records)) = about.booking_charges() {
        lists.push((keys::BOOKING_CHARGE_RECORDS, details::charge_records(total, records)));
    }
    let mut left_out = put_lists(&mut extras, lists);
    if details.is_none() && !entry.transactions().is_empty() {
        let mut parts = RecordList::new(MAX_PARTS_SIZE);
        for part in entry.transactions() {
            parts.add(|| part_record(payment, part, batch_reference, None));
        }
        let mut nested = Nested::default();
        nested.add(0, parts.lists);
        left_out += nested.left_out;
        extras
            .records(keys::PARTS, parts.records)
            .put(keys::PARTS_LEFT_OUT, some_of(parts.left_out))
            .records(keys::NESTED, nested.records);
    }
    extras.put(keys::RECORDS_LEFT_OUT, some_of(left_out));
    extras.build()
}

/// Adds `lists` to `extras` as far as there is room for lists; how many
/// records there wasn't room for.
fn put_lists(extras: &mut ExtrasBuilder, lists: Vec<List>) -> usize {
    let (mut room, mut left_out) = (MAX_LISTS_SIZE, 0);
    for (key, records) in lists {
        let mut list = RecordList::new(room);
        for record in records {
            list.add(|| (record.build(), Vec::new()));
        }
        (room, left_out) = (list.room, left_out + list.left_out);
        extras.records(key, list.records);
    }
    left_out
}

/// The lists that belong to records, as far as there is room for them.
struct Nested {
    records: Vec<Record>,
    room: usize,
    left_out: usize,
}

impl Default for Nested {
    fn default() -> Self {
        Nested { records: Vec::new(), room: MAX_LISTS_SIZE, left_out: 0 }
    }
}

impl Nested {
    /// Adds the `lists` of the records of a list, each with the index of
    /// its record, which is listed after `before` others.
    fn add(&mut self, before: usize, lists: Vec<(usize, List)>) {
        for (index, (key, records)) in lists {
            for mut record in records {
                record.put(keys::OWNER_NUMBER, some_of(before + index + 1)).put(keys::LIST, i64::from(key.number()));
                let record = record.build().filter(|record| record.size() <= self.room);
                match record.filter(|_| self.left_out == 0 && self.records.len() < MAX_EXTRAS_RECORDS) {
                    Some(record) => {
                        self.room -= record.size();
                        self.records.push(record);
                    }
                    None => self.left_out += 1,
                }
            }
        }
    }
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

/// What the booking of `payment` says as a whole, where that isn't what is
/// said about the payment.
fn of_booking(values: &mut RecordBuilder, payment: &Payment<'_>, about: &About<'_>) {
    let Payment { entry, details, amount, .. } = *payment;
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

    let charges = about.booking_charges().and_then(|(total, _)| total).and_then(exact);
    values
        .put(keys::BOOKED_AT, details::booked_at(entry))
        .put(keys::BOOKING_CHARGES, charges.filter(|charges| !charges.value.is_zero()))
        .text(keys::DETAILS_MESSAGE_ID, entry.details_message_id());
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

/// A record of a list, and the lists that belong to it.
type WithLists = (Option<Record>, Vec<List>);

/// The payment `details` of the batch `booking`, whose record or
/// transaction has `batch_reference`; `number` as in [`entry_record`].
fn part_record(
    booking: &Payment<'_>,
    details: &TransactionDetails,
    batch_reference: Option<&str>,
    number: Option<i64>,
) -> WithLists {
    let fields = Fields::of(None, Some(details));
    let mut record = Record::builder();
    fields_as_values(&mut record, &fields);
    codes(&mut record, None, Some(details), &fields);
    record.put(keys::AMOUNT, details.amount().and_then(exact));
    let payment = Payment { details: Some(details), whole: false, ..*booking };
    let about = About { booked: details.amount(), ..payment.about(&fields, batch_reference, None) };
    about.values(&mut record);
    record.put(keys::ENTRY_NUMBER, number);
    (record.build(), about.lists())
}

/// `payment` with the state and dates of its booking; `number` says which
/// entry it is, where its payments are listed too.
fn entry_record(payment: &Payment<'_>, number: Option<i64>) -> WithLists {
    let Payment { entry, details, amount, .. } = *payment;
    let fields = Fields::of(Some(entry), details);
    let mut record = Record::builder();
    fields_as_values(&mut record, &fields);
    codes(&mut record, Some(entry), details, &fields);
    record.put(keys::AMOUNT, exact(amount));
    let batch_reference = entry.batch().and_then(Batch::payment_information_id);
    let about = payment.about(&fields, batch_reference, None);
    about.values(&mut record);
    if details.is_none() {
        record.text(keys::PAYMENT_INFORMATION_ID, batch_reference);
    }
    of_booking(&mut record, payment, &about);
    record
        .text(keys::BOOKING_REFERENCE, entry_reference(entry).as_deref())
        .put(keys::ENTRY_STATUS, status_number(entry.status()))
        .put(keys::BOOKING_DATE, entry.booking_date_or_statement().and_then(date))
        .put(keys::VALUE_DATE, entry.value_date().and_then(date))
        .put(keys::ENTRY_NUMBER, number);
    (record.build(), about.lists())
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
pub(super) struct EntryRecords<'a> {
    holder: Option<&'a str>,
    information: RecordList,
    unusable: RecordList,
}

impl<'a> EntryRecords<'a> {
    /// None yet, of an account held by `holder`.
    pub fn new(holder: Option<&'a str>) -> Self {
        EntryRecords {
            holder,
            information: RecordList::new(MAX_ENTRIES_SIZE),
            unusable: RecordList::new(MAX_ENTRIES_SIZE),
        }
    }

    /// Keeps `entry`, the `index`th of its statement, which is for
    /// information only.
    pub fn information(&mut self, index: usize, entry: &Entry) {
        self.information.add_entry(index, entry, self.holder);
    }

    /// Keeps `entry`, the `index`th of its statement: a booking no
    /// transaction can represent.
    pub fn unusable(&mut self, index: usize, entry: &Entry) {
        self.unusable.add_entry(index, entry, self.holder);
    }

    /// Keeps a payment of a batch whose other ones are transactions.
    pub fn unusable_part(&mut self, payment: &Payment<'_>) {
        self.unusable.add(|| entry_record(payment, None));
    }

    /// What `statement` says beyond its transactions, these entries
    /// included as far as there is room beside the rest: where it says too
    /// much, they are left out and counted.
    pub fn into_extras(self, statement: &Statement) -> BankExtras {
        let mut unreadable = RecordList::new(MAX_UNREADABLE_SIZE);
        for content in statement.unreadable().iter().filter_map(Unreadable::content) {
            unreadable.add(|| {
                let mut record = Record::builder();
                record.text(keys::CONTENT, content);
                (record.build(), Vec::new())
            });
        }
        let mut nested = Nested::default();
        let information = self.information.records.len();
        nested.add(0, self.information.lists);
        nested.add(information, self.unusable.lists);
        let mut extras = BankExtras::builder();
        let lists_left_out = statement::about(&mut extras, statement);
        let left_out =
            lists_left_out + self.information.left_out + self.unusable.left_out + unreadable.left_out + nested.left_out;
        extras.put(keys::UNREADABLE, some_of(statement.unreadable().len()));
        let entries = self.information.records.len() + self.unusable.records.len() + unreadable.records.len();
        let mut with_entries = extras.clone();
        with_entries
            .records(keys::INFORMATION_ENTRIES, self.information.records)
            .records(keys::UNUSABLE_ENTRIES, self.unusable.records)
            .records(keys::UNREADABLE_ENTRIES, unreadable.records)
            .records(keys::NESTED, nested.records)
            .put(keys::RECORDS_LEFT_OUT, some_of(left_out));
        let with_entries = with_entries.build();
        if with_entries.size() <= MAX_EXTRAS_SIZE {
            return with_entries;
        }
        extras.put(keys::RECORDS_LEFT_OUT, some_of(left_out + entries));
        extras.build()
    }
}

/// The first records of a list, as many as the limits allow.
struct RecordList {
    records: Vec<Record>,
    /// The lists that belong to the records, with the index of theirs.
    lists: Vec<(usize, List)>,
    room: usize,
    left_out: usize,
}

impl RecordList {
    fn new(max_size: usize) -> Self {
        RecordList { records: Vec::new(), lists: Vec::new(), room: max_size, left_out: 0 }
    }

    /// Adds `record` and the lists that belong to it if there is room.
    /// After one was left out all others are (and aren't made): what is kept
    /// is the beginning of the list.
    fn add(&mut self, record: impl FnOnce() -> WithLists) {
        if self.left_out == 0 && self.records.len() < MAX_EXTRAS_RECORDS {
            let (Some(record), lists) = record() else { return };
            if record.size() <= self.room {
                self.room -= record.size();
                let index = self.records.len();
                self.lists.extend(lists.into_iter().map(|list| (index, list)));
                self.records.push(record);
                return;
            }
        }
        self.left_out += 1;
    }

    /// Adds `entry`, the `index`th of its statement, and the payments of a
    /// batch after it, all with the same number.
    fn add_entry(&mut self, index: usize, entry: &Entry, holder: Option<&str>) {
        let whole = |details| Payment::whole(entry, details, holder);
        match entry.transactions() {
            [] => self.add(|| entry_record(&whole(None), None)),
            [only] if entry.batch().is_none() => self.add(|| entry_record(&whole(Some(only)), None)),
            payments => {
                let number = some_of(index + 1);
                let booking = whole(None);
                self.add(|| entry_record(&booking, number));
                let batch_reference = entry.batch().and_then(Batch::payment_information_id);
                for payment in payments {
                    self.add(|| part_record(&booking, payment, batch_reference, number));
                }
            }
        }
    }
}

/// `count` as the value of a key; `None` for zero.
fn some_of(count: usize) -> Option<i64> {
    i64::try_from(count).ok().filter(|count| *count > 0)
}

/// The ISO code of `code` as one text, `-` for a part that is missing.
fn iso_code(code: &TransactionCode) -> Option<String> {
    let parts = [code.domain(), code.family(), code.sub_family()];
    parts.iter().any(Option::is_some).then(|| parts.map(|part| part.unwrap_or("-")).join("/"))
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

    /// A set beyond the protocol's limit would fail the whole response: it
    /// is left out and counted instead.
    #[test]
    fn a_set_too_large_for_the_protocol_is_left_out() {
        let note = |n: usize| {
            let mut record = Record::builder();
            record.text(keys::PURPOSE, &*format!("{n}{}", "x".repeat(16_000)));
            record.build().unwrap()
        };
        let mut huge = BankExtras::builder();
        huge.records(keys::INFORMATION_ENTRIES, (0..40).map(note).collect());
        let huge = huge.build();
        assert!(huge.size() > MAX_EXTRAS_SIZE);

        let mut budget = Budget::default();
        assert!(!budget.statement(&RemoteStatement { day: None, extras: huge.clone() }, 0));
        assert!(!budget.ahead(&huge));
        let mut bounded = huge;
        budget.bound(&mut bounded);
        assert!(bounded.is_empty());
        assert_eq!(budget.left_out, 3);
    }

    #[test]
    fn the_index_of_a_part_is_no_reference_of_its_own() {
        assert!(is_index("") && is_index("#0") && is_index("#12"));
        assert!(!is_index("1") && !is_index("#a") && !is_index("-0"));
    }
}
