/* mapping/extras/details.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What is said about one payment beyond the fields of a transaction: plain
//! values ([`About::values`]) and lists ([`About::lists`]: exchange rates,
//! fees, invoices and so on).
//!
//! What repeats a field or another value, or says nothing, is left out: see
//! the functions.

use kontofux_fints_banking::statement::{
    Address, AmountDetails, AmountKind, Charge, ChargeBearer, DateTime, DocumentAmountKind, Entry, ExchangeRate,
    Interest, InterestRate, OtherField, OtherReference, Party, ReferredDocument, Remittance, StructuredRemittance, Tax,
    TransactionCode, TransactionDetails,
};
use kontofux_fints_banking::{Amount, Date as BankDate};
use kontofux_model::extras::{keys, ExactAmount, Key, Moment, Record, RecordBuilder, TimeOfDay};

use super::super::transactions::{short, Fields};
use super::super::{date, decimal, exact};
use super::{iso_code, some_of};

/// How banks say that an id was not given.
const NOT_PROVIDED: &str = "NOTPROVIDED";
/// The kind of a structured creditor reference: what one is anyway.
const CREDITOR_REFERENCE_TYPE: &str = "SCOR";

/// The records of a key, not yet bounded.
pub(super) type List = (Key<[Record]>, Vec<RecordBuilder>);

/// A payment, and what is known of it already.
pub(super) struct About<'a> {
    pub details: Option<&'a TransactionDetails>,
    /// The booking.
    pub entry: &'a Entry,
    /// What the booking says as a whole is about this payment: it is the
    /// only one.
    pub whole: bool,
    /// What it booked, if known.
    pub booked: Option<Amount>,
    pub fields: &'a Fields,
    pub batch_reference: Option<&'a str>,
    pub bank_ref: Option<&'a str>,
    /// The name of the account's holder, where the statement gives it.
    pub holder: Option<&'a str>,
}

impl About<'_> {
    /// The plain values.
    pub fn values(&self, values: &mut RecordBuilder) {
        self.amounts(values);
        self.card(values);
        let Some(details) = self.details else { return };
        self.counterparty(values, details);
        self.own_side(values, details);
        self.references(values, details);
        self.dates(values, details);
        let remittance = details.remittance();
        values
            .text(keys::CREDITOR_REFERENCE, remittance.creditor_reference())
            .text(keys::PURPOSE_TEXT, remittance.purpose_text())
            .text(keys::LOCAL_INSTRUMENT, details.local_instrument());
        let known = [self.fields.booking_text.as_deref(), Some(&*self.fields.purpose)];
        let notes = details.additional_information().filter(|text| !known.iter().any(|known| same_text(*known, text)));
        values.text(keys::NOTES, notes);
        if let Some(returned) = details.return_details() {
            let code = returned.original_code();
            values
                .text(keys::RETURN_TEXT, &*returned.information().join("\n"))
                .text(keys::RETURN_ORIGINATOR, returned.originator())
                .text(keys::ORIGINAL_CODE, code.and_then(code_text).as_deref());
        }
    }

    /// The lists, those that say something.
    pub fn lists(&self) -> Vec<List> {
        let mut lists = Vec::new();
        let mut add = |key, records: Vec<RecordBuilder>| {
            if !records.is_empty() {
                lists.push((key, records));
            }
        };
        let amounts = self.entry_amounts();
        let rates = self.details.map_or(&[][..], TransactionDetails::exchange_rates);
        let rates = if rates.is_empty() { amounts.map_or(rates, AmountDetails::exchange_rates) } else { rates };
        add(keys::EXCHANGE_RATES, exchange_rates(rates));
        let named = self.details.map_or(&[][..], TransactionDetails::proprietary_amounts);
        let named = if named.is_empty() { amounts.map_or(named, AmountDetails::proprietary) } else { named };
        add(
            keys::NAMED_AMOUNTS,
            named
                .iter()
                .map(|named| with(|r| _ = r.text(keys::LABEL, named.name()).put(keys::AMOUNT, exact(named.amount()))))
                .collect(),
        );
        let (total, records) = self.charges();
        add(keys::CHARGE_RECORDS, charge_records(total, records));
        let (interest, interest_rates) = interest(self.interest().1);
        add(keys::INTEREST, interest);
        add(keys::INTEREST_RATES, interest_rates);
        let Some(details) = self.details else { return lists };
        add(keys::OTHER_REFERENCES, details.references().others().iter().map(other_reference).collect());
        let (blocks, documents, amounts) = structured(details.remittance());
        add(keys::REMITTANCES, blocks);
        add(keys::REFERRED_DOCUMENTS, documents);
        add(keys::REFERRED_AMOUNTS, amounts);
        add(keys::OTHER_FIELDS, details.other_fields().iter().map(other_field).collect());
        lists
    }

    /// The amounts the bank gives for the booking, if they are this
    /// payment's.
    fn entry_amounts(&self) -> Option<&AmountDetails> {
        self.entry.amount_details().filter(|_| self.whole)
    }

    /// Each amount where no other one, the booked one included, says it.
    fn amounts(&self, values: &mut RecordBuilder) {
        let (details, entry) = (self.details, self.entry_amounts());
        let mut known = vec![self.booked.and_then(exact).map(ExactAmount::abs)];
        let mut new = |amount: Option<Amount>| {
            let amount = amount.and_then(exact).filter(|amount| !known.contains(&Some(*amount)));
            known.push(amount);
            amount
        };
        let original =
            details.and_then(TransactionDetails::original_amount).or(entry.and_then(AmountDetails::instructed));
        values.put(keys::ORIGINAL_AMOUNT, new(original));
        let settlement =
            details.and_then(TransactionDetails::settlement_amount).or(entry.and_then(AmountDetails::settlement));
        values.put(keys::SETTLEMENT_AMOUNT, new(settlement));
        let counter_value =
            details.and_then(TransactionDetails::counter_value).or(entry.and_then(AmountDetails::counter_value));
        values.put(keys::COUNTER_VALUE, new(counter_value));
        let announced =
            details.and_then(TransactionDetails::announced_amount).or(entry.and_then(AmountDetails::announced));
        values.put(keys::ANNOUNCED_AMOUNT, new(announced));
        values.put(keys::CHARGES, not_zero(self.charges().0)).put(keys::INTEREST_TOTAL, not_zero(self.interest().0));
    }

    /// The fees of the payment; the booking's where it is this one payment
    /// and that has none.
    fn charges(&self) -> (Option<Amount>, &[Charge]) {
        let own = self.details.map_or((None, &[][..]), |details| (details.charges(), details.charge_records()));
        if self.whole && !has_charges(own) {
            (self.entry.charges(), self.entry.charge_records())
        } else {
            own
        }
    }

    /// The fees of the booking, where they aren't the payment's
    /// ([`Self::charges`]).
    pub fn booking_charges(&self) -> Option<(Option<Amount>, &[Charge])> {
        let own = self.charges();
        let booking = (self.entry.charges(), self.entry.charge_records());
        (has_charges(booking) && booking != own).then_some(booking)
    }

    /// The interest in the amount, as [`Self::charges`].
    fn interest(&self) -> (Option<Amount>, &[Interest]) {
        let own = self.details.map_or((None, &[][..]), |details| (details.interest_total(), details.interest()));
        if self.whole && own.0.is_none() && own.1.is_empty() {
            (self.entry.interest_total(), self.entry.interest())
        } else {
            own
        }
    }

    fn card(&self, values: &mut RecordBuilder) {
        let card = self.details.and_then(TransactionDetails::card).or(self.entry.card().filter(|_| self.whole));
        let Some(card) = card else { return };
        values
            .text(keys::CARD_NUMBER, card.masked_number())
            .text(keys::CARD_SEQUENCE_NUMBER, card.sequence_number())
            .text(keys::CARD_BRAND, card.brand())
            .text(keys::CARD_REFERENCE, card.reference())
            .text(keys::TERMINAL_ID, card.terminal_id())
            .text(keys::TERMINAL_NAME, card.terminal_name());
        self.paid_at(values, card.paid_at());
    }

    /// `at` as the time of the payment, unless it is just the day of the
    /// booking.
    fn paid_at(&self, values: &mut RecordBuilder, at: Option<DateTime>) {
        let booked = self.entry.booking_date_or_statement();
        values.put(keys::PAID_AT, at.filter(|at| has_time(at) || Some(at.date()) != booked).and_then(moment));
    }

    /// An account number and bank code stand beside an IBAN, unless that is
    /// a German one made up of them.
    fn counterparty(&self, values: &mut RecordBuilder, details: &TransactionDetails) {
        let Some(party) = details.counterparty() else { return };
        let iban = party.iban().map_or("", |iban| iban.as_str());
        let (number, code) = (party.account_number(), party.bank_code());
        let code = code.filter(|code| !iban.starts_with("DE") || iban.get(4..12) != Some(*code));
        let number = number.filter(|number| code.is_some() || !is_number_of(iban, number));
        values
            .text(keys::ULTIMATE_PARTY, party.ultimate_name().filter(|ultimate| Some(*ultimate) != party.name()))
            .text(keys::ACCOUNT_NUMBER, number)
            .text(keys::BANK_CODE, code)
            .text(keys::ADDRESS, party.address().map(address).as_deref())
            .text(keys::BANK_NAME, party.bank_name())
            .text(keys::BANK_ADDRESS, party.bank_address().map(address).as_deref());
    }

    /// The names on the account's own side, unless they are the holder's,
    /// and that of who had the payment made, unless it is one of the sides.
    fn own_side(&self, values: &mut RecordBuilder, details: &TransactionDetails) {
        let (own, other) = (details.own_party(), details.counterparty());
        let name = own.and_then(Party::name);
        let ultimate = own.and_then(Party::ultimate_name);
        let only_name = other.is_none();
        values
            .text(keys::OWN_NAME, name.filter(|name| only_name || self.holder != Some(*name)))
            .text(keys::OWN_ULTIMATE_PARTY, ultimate.filter(|own| name != Some(*own) && self.holder != Some(*own)));
        let sides = [self.holder, name, ultimate, other.and_then(Party::name), other.and_then(Party::ultimate_name)];
        let initiating = details.initiating_party();
        let address_known = other.and_then(Party::address);
        let initiating_address = initiating.and_then(Party::address).filter(|own| Some(*own) != address_known);
        let initiating = initiating.and_then(Party::name).filter(|name| !sides.contains(&Some(*name)));
        values
            .text(keys::INITIATING_PARTY, initiating)
            .text(keys::INITIATING_ADDRESS, initiating_address.map(address).as_deref());
    }

    /// The references, each unless another one says it.
    fn references(&self, values: &mut RecordBuilder, details: &TransactionDetails) {
        let references = details.references();
        let other_text = |known: Option<&str>, text: &str| known != Some(short(text).as_str());
        let given = |id: &&str| *id != NOT_PROVIDED;
        let batch = references.payment_information_id().filter(|id| other_text(self.batch_reference, id));
        let instruction = references.instruction_id().filter(given);
        let known = [references.end_to_end_id(), instruction, references.bank(), self.bank_ref];
        let transaction = references.transaction_id().filter(given).filter(|id| !known.contains(&Some(*id)));
        let batch_message = self.entry.batch().and_then(|batch| batch.message_id());
        let message = references.message_id().filter(given).filter(|id| batch_message != Some(*id));
        values
            .text(keys::INSTRUCTION_ID, instruction)
            .text(keys::PAYMENT_INFORMATION_ID, batch)
            .text(keys::BANK_REFERENCE, references.bank().filter(|id| other_text(self.bank_ref, id)))
            .text(keys::MESSAGE_ID, message)
            .text(keys::TRANSACTION_ID, transaction)
            .text(keys::UETR, references.uetr())
            .text(keys::CHEQUE_NUMBER, references.cheque_number())
            .text(keys::CLEARING_REFERENCE, references.clearing_system())
            .text(keys::ORIGINATOR_ID, references.originator_id());
    }

    fn dates(&self, values: &mut RecordBuilder, details: &TransactionDetails) {
        let Some(dates) = details.dates() else { return };
        // Said about the payment itself, so it comes before the card's.
        self.paid_at(values, dates.transaction());
        let day = |day: Option<BankDate>| Some(Moment { date: date(day?)?, time: None });
        let known = [self.entry.booking_date_or_statement(), self.entry.value_date()];
        let settled = dates.interbank_settlement().filter(|day| !known.contains(&Some(*day)));
        values
            .put(keys::ACCEPTED_AT, dates.accepted().and_then(moment))
            .put(keys::INTERBANK_DATE, settled.and_then(date))
            .put(keys::TRADED_AT, day(dates.trade()))
            .put(keys::SETTLED_AT, day(dates.contractual_settlement()))
            .put(keys::PERIOD_START, day(dates.start()))
            .put(keys::PERIOD_END, day(dates.end()));
    }
}

/// `set` as a record.
pub(super) fn with(set: impl FnOnce(&mut RecordBuilder)) -> RecordBuilder {
    let mut record = Record::builder();
    set(&mut record);
    record
}

/// Whether a bank that says `text` says `known` again, however it wraps it.
fn same_text(known: Option<&str>, text: &str) -> bool {
    known.is_some_and(|known| known.split_whitespace().eq(text.split_whitespace()))
}

/// Whether the German `iban` ends with the account `number`, filled up with
/// zeros.
fn is_number_of(iban: &str, number: &str) -> bool {
    let digits = number.trim_start_matches('0');
    iban.starts_with("DE")
        && number.bytes().all(|byte| byte.is_ascii_digit())
        && iban.get(12..).is_some_and(|own| own.trim_start_matches('0') == digits)
}

fn not_zero(amount: Option<Amount>) -> Option<ExactAmount> {
    amount.and_then(exact).filter(|amount| !amount.value.is_zero())
}

pub(super) fn has_time(at: &DateTime) -> bool {
    (at.time().hour(), at.time().minute(), at.time().second()) != (0, 0, 0)
}

/// `at` with its time of day; without the offset from UTC where that is
/// none a country has.
pub(super) fn moment(at: DateTime) -> Option<Moment> {
    let time = at.time();
    let seconds = (u32::from(time.hour()) * 60 + u32::from(time.minute())) * 60 + u32::from(time.second());
    let time = TimeOfDay::new(seconds, at.utc_offset_minutes()).or_else(|_| TimeOfDay::new(seconds, None));
    Some(Moment { date: date(at.date())?, time: time.ok() })
}

/// When the bank booked `entry`, where it gives the time.
pub(super) fn booked_at(entry: &Entry) -> Option<Moment> {
    entry.booked_at().filter(has_time).and_then(moment)
}

/// The bank's own code, else the ISO code.
fn code_text(code: &TransactionCode) -> Option<String> {
    code.proprietary().map(str::to_owned).or_else(|| iso_code(code))
}

/// `address` as lines: street, what else there is, post box, town, country.
pub(super) fn address(address: &Address) -> String {
    let joined = |parts: [Option<&str>; 2]| parts.into_iter().flatten().collect::<Vec<_>>().join(" ");
    let mut lines = vec![joined([address.street(), address.building_number()])];
    lines.extend(address.lines().iter().cloned());
    lines.extend(address.post_box().map(|number| format!("PO Box {number}")));
    lines.push(joined([address.post_code(), address.town()]));
    lines.push(joined([address.subdivision(), address.country()]));
    lines.retain(|line| !line.trim().is_empty());
    lines.join("\n")
}

fn exchange_rates(rates: &[ExchangeRate]) -> Vec<RecordBuilder> {
    let same = |a: &ExchangeRate, b: &ExchangeRate| {
        a.rate() == b.rate()
            && (a.source_currency(), a.target_currency(), a.unit_currency())
                == (b.source_currency(), b.target_currency(), b.unit_currency())
            && (a.contract_id(), a.quoted_at()) == (b.contract_id(), b.quoted_at())
    };
    let currency = |currency: kontofux_fints_banking::Currency| kontofux_model::Currency::new(currency.as_str()).ok();
    rates
        .iter()
        .enumerate()
        // Banks repeat the rate with each amount.
        .filter(|(index, rate)| !rates[..*index].iter().any(|earlier| same(earlier, rate)))
        .map(|(_, rate)| {
            let amount = match rate.amount_kind() {
                AmountKind::Instructed => 1,
                AmountKind::Settlement => 2,
                AmountKind::CounterValue => 3,
                AmountKind::Announced => 4,
                AmountKind::Proprietary => 5,
                _ => 6,
            };
            with(|record| {
                record
                    .put(keys::EXCHANGE_RATE, decimal(rate.rate()))
                    .put(keys::EXCHANGE_FROM, currency(rate.source_currency()))
                    .put(keys::EXCHANGE_TO, rate.target_currency().and_then(currency))
                    .put(keys::UNIT_CURRENCY, rate.unit_currency().and_then(currency))
                    .put(keys::RATED_AMOUNT, amount)
                    .text(keys::CONTRACT_ID, rate.contract_id())
                    .put(keys::QUOTED_AT, rate.quoted_at().and_then(moment));
            })
        })
        .collect()
}

fn has_charges((total, records): (Option<Amount>, &[Charge])) -> bool {
    total.is_some() || !records.is_empty()
}

/// The fees one by one, if they say more than their total; none of zero.
pub(super) fn charge_records(total: Option<Amount>, records: &[Charge]) -> Vec<RecordBuilder> {
    let records: Vec<&Charge> = records.iter().filter(|charge| !charge.amount().value.is_zero()).collect();
    if let [only] = records[..] {
        let plain = only.is_credit() != Some(true)
            && only.is_included() != Some(false)
            && [only.code(), only.name(), only.agent()] == [None; 3]
            && only.rate().is_none()
            && only.bearer().is_none()
            && only.tax().is_none();
        if plain && Some(only.amount()) == total {
            return Vec::new();
        }
    }
    records
        .into_iter()
        .map(|charge| {
            let bearer = charge.bearer().map(|bearer| match bearer {
                ChargeBearer::Creditor => 1,
                ChargeBearer::Debtor => 2,
                ChargeBearer::Shared => 3,
                ChargeBearer::ServiceLevel => 4,
                _ => 5,
            });
            with(|record| {
                record
                    .put(keys::AMOUNT, exact(charge.amount()))
                    .put(keys::SIDE, charge.is_credit().map(side))
                    .put(keys::INCLUDED, charge.is_included().map(|included| if included { 1 } else { 2 }))
                    .text(keys::KIND_CODE, charge.code())
                    .text(keys::LABEL, charge.name())
                    .put(keys::CHARGE_RATE, charge.rate().and_then(decimal))
                    .put(keys::BEARER, bearer)
                    .text(keys::AGENT, charge.agent());
                tax(record, charge.tax());
            })
        })
        .collect()
}

/// The number of a credit or debit in [`keys::SIDE`].
fn side(credit: bool) -> i64 {
    if credit {
        1
    } else {
        2
    }
}

fn tax(record: &mut RecordBuilder, tax: Option<&Tax>) {
    let Some(tax) = tax else { return };
    record
        .text(keys::TAX_KIND, tax.kind())
        .put(keys::TAX_RATE, tax.rate().and_then(decimal))
        .put(keys::TAX_AMOUNT, tax.amount().and_then(exact));
}

/// The interest one by one, and its rates with the number of what they
/// belong to. What says nothing is left out.
pub(super) fn interest(records: &[Interest]) -> (Vec<RecordBuilder>, Vec<RecordBuilder>) {
    let (mut list, mut rates) = (Vec::new(), Vec::new());
    for interest in records {
        let record = with(|record| {
            record
                .put(keys::AMOUNT, interest.amount().and_then(exact))
                .text(keys::KIND_CODE, interest.kind())
                .put(keys::PERIOD_START, interest.period().and_then(|period| moment(period.from())))
                .put(keys::PERIOD_END, interest.period().and_then(|period| moment(period.to())))
                .text(keys::REASON, interest.reason());
            tax(record, interest.tax());
        });
        let own: Vec<RecordBuilder> = interest.rates().iter().map(interest_rate).filter(|r| !r.is_empty()).collect();
        if record.is_empty() && own.is_empty() {
            continue;
        }
        let number = some_of(list.len() + 1);
        let mut record = record;
        record.put(keys::INTEREST_NUMBER, number);
        list.push(record);
        rates.extend(own.into_iter().map(|mut rate| {
            rate.put(keys::INTEREST_NUMBER, number);
            rate
        }));
    }
    (list, rates)
}

fn interest_rate(rate: &InterestRate) -> RecordBuilder {
    with(|record| {
        record
            .put(keys::INTEREST_RATE, rate.percent().and_then(decimal))
            .text(keys::LABEL, rate.text())
            .put(keys::FROM_BALANCE, rate.from().and_then(exact))
            .put(keys::TO_BALANCE, rate.to().and_then(exact))
            .put(keys::SIDE, rate.is_credit().map(side));
    })
}

fn other_reference(reference: &OtherReference) -> RecordBuilder {
    with(|record| _ = record.text(keys::LABEL, reference.name()).text(keys::REFERENCE, reference.value()))
}

fn other_field(field: &OtherField) -> RecordBuilder {
    with(|record| _ = record.text(keys::LABEL, field.name()).text(keys::CONTENT, field.value()))
}

/// The blocks of structured remittance information, their documents and
/// their amounts; nothing if all of it is one creditor reference.
fn structured(remittance: &Remittance) -> (Vec<RecordBuilder>, Vec<RecordBuilder>, Vec<RecordBuilder>) {
    let (mut blocks, mut documents, mut amounts) = (Vec::new(), Vec::new(), Vec::new());
    if let [only] = remittance.structured() {
        if is_reference_only(only) {
            return (blocks, documents, amounts);
        }
    }
    for (index, block) in remittance.structured().iter().enumerate() {
        let number = some_of(index + 1);
        blocks.push(with(|record| {
            record
                .put(keys::REMITTANCE_NUMBER, number)
                .text(keys::CREDITOR_REFERENCE, block.reference())
                .text(keys::REFERENCE_TYPE, block.reference_type())
                .text(keys::INVOICER, block.invoicer())
                .text(keys::INVOICEE, block.invoicee())
                .text(keys::NOTES, &*block.additional_information().join("\n"));
        }));
        documents.extend(block.documents().iter().map(|document| document_record(number, document)));
        amounts.extend(block.amounts().iter().map(|amount| {
            let kind = match amount.kind() {
                DocumentAmountKind::Due => 1,
                DocumentAmountKind::Discount => 2,
                DocumentAmountKind::CreditNote => 3,
                DocumentAmountKind::Tax => 4,
                DocumentAmountKind::Adjustment => 5,
                DocumentAmountKind::Remitted => 6,
                _ => 7,
            };
            with(|record| {
                record
                    .put(keys::REMITTANCE_NUMBER, number)
                    .put(keys::REFERRED_AMOUNT_KIND, kind)
                    .put(keys::AMOUNT, exact(amount.amount()))
                    .put(keys::SIDE, amount.is_credit().map(side))
                    .text(keys::REASON, amount.reason());
            })
        }));
    }
    (blocks, documents, amounts)
}

fn is_reference_only(block: &StructuredRemittance) -> bool {
    block.reference_type().is_none_or(|kind| kind == CREDITOR_REFERENCE_TYPE)
        && block.documents().is_empty()
        && block.amounts().is_empty()
        && block.invoicer().is_none()
        && block.invoicee().is_none()
        && block.additional_information().is_empty()
}

fn document_record(remittance: Option<i64>, document: &ReferredDocument) -> RecordBuilder {
    with(|record| {
        record
            .put(keys::REMITTANCE_NUMBER, remittance)
            .text(keys::KIND_CODE, document.kind())
            .text(keys::DOCUMENT_NUMBER, document.number())
            .put(keys::DAY, document.date().and_then(date));
    })
}
