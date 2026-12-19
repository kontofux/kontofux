/* bank_details.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What an expanded transaction shows of everything the bank says beyond the
// transaction's fields (`kontofux_core::extras`), free of GTK so that it can
// be tested. `crate::transaction_details` puts the rows in their place.
//
// What people ask about a payment is among its other details: what it cost
// in the other currency, which card, why it came back. The payments of a
// batch and what only helps with a question to the bank are in sections of
// their own, closed until opened. Not shown at all is what repeats something
// else in other words or only means something to the bank (docs/architecture.md,
// "Transaction details").
//
// All of it is what the bank sent: untrusted text, shown as plain text. An
// account number or a bank code is only shown, never used for a transfer.

use crate::i18n::{gettext, ngettext};
use kontofux_core::extras::{keys, ExactAmount, Key, Moment, Record};
use kontofux_core::{BankExtras, Currency, Decimal, Settings, Transaction};

use crate::dates::{format_date, format_moment};
use crate::depot_rows::decimal_text;
use crate::detail_row::{AmountText, DetailTexts};
use crate::i18n;
use crate::iban_text::{IbanText, Piece};

/// How many invoices are listed among the details; all of them are in the
/// section at the end.
const MAX_INVOICES: usize = 5;

/// The decimals an exchange rate has at least.
pub(crate) const RATE_PLACES: u8 = 4;

/// The row `title` for `value`, unless there is none.
pub(crate) fn row(title: String, value: Option<&str>) -> Option<DetailTexts> {
    let value = value.map(str::trim).filter(|value| !value.is_empty())?;
    Some(DetailTexts::new(title, value))
}

/// The row `title` for a text that is no IBAN even if it looks like one.
pub fn plain_row(title: String, value: Option<&str>) -> Option<DetailTexts> {
    let texts = row(title, value)?;
    Some(DetailTexts { value: IbanText::plain(texts.value.text), ..texts })
}

/// `amount` as the bank wrote it in the user's number format, with the
/// decimals its currency has or more.
pub(crate) fn exact_text(amount: ExactAmount, settings: Settings) -> String {
    let places = u8::try_from(amount.currency.exponent()).unwrap_or(2);
    format!("{} {}", decimal_text(amount.value, places, settings), i18n::currency_symbol(amount.currency.as_str()))
}

pub(crate) fn percent(value: Decimal, settings: Settings) -> String {
    format!("{} %", decimal_text(value, 2, settings))
}

/// `texts` beside each other, unless there are none.
pub(crate) fn joined(texts: impl IntoIterator<Item = String>) -> Option<String> {
    let texts: Vec<String> = texts.into_iter().filter(|text| !text.trim().is_empty()).collect();
    (!texts.is_empty()).then(|| texts.join(" · "))
}

/// `lines` below each other, unless there are none.
pub(crate) fn lines(lines: impl IntoIterator<Item = String>) -> Option<String> {
    let lines: Vec<String> = lines.into_iter().filter(|line| !line.trim().is_empty()).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

// ---------------------------------------------------------------------------
// Amounts
// ---------------------------------------------------------------------------

/// What the amount is made of: in the other currency and at which rate, the
/// fees, the interest. The bank gives these amounts without a sign: they are
/// no movements of the account.
pub(crate) fn amount_rows(tx: &Transaction, settings: Settings) -> Vec<DetailTexts> {
    let extras = &tx.extras;
    if extras.is_empty() {
        return Vec::new();
    }
    let text = |amount: ExactAmount| exact_text(amount, settings);
    let rates = lines(extras.records(keys::EXCHANGE_RATES).iter().filter_map(|rate| rate_text(rate, settings)));
    // The amount before the fees is the one in the account's currency; the
    // bank may give the other as the settled one.
    let own = |amount: &ExactAmount| amount.currency == tx.amount.currency();
    let (before_fees, foreign) = match (extras.get(keys::SETTLEMENT_AMOUNT), extras.get(keys::COUNTER_VALUE)) {
        (Some(settled), Some(counter)) if !own(&settled) && own(&counter) => (Some(counter), Some(settled)),
        (settled, counter) => (settled.or(counter), None),
    };
    let original = extras.get(keys::ORIGINAL_AMOUNT).or(foreign);
    let (original, rate) = match original {
        Some(original) => {
            let title = if original.currency == tx.amount.currency() {
                // Translators: the amount of the order where the bank booked
                // another one.
                gettext("Original Amount")
            } else {
                gettext("Amount in Foreign Currency")
            };
            // Translators: {rate} is e.g. "1 EUR = 1.0850 USD".
            let rate = rates.map(|rate| gettext("Exchange rate: {rate}").replace("{rate}", &rate));
            (row(title, Some(&text(original))).map(|texts| texts.with_note(rate)), None)
        }
        None => (None, row(gettext("Exchange Rate"), rates.as_deref())),
    };
    [
        original,
        rate,
        // Translators: what a payment would have booked without the bank's
        // fees.
        row(gettext("Amount Before Fees"), before_fees.map(text).as_deref()),
        charges_row(extras, settings),
        interest_row(extras, settings),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The exchange rate `rate`, e.g. "1 EUR = 1,0850 USD".
fn rate_text(rate: &Record, settings: Settings) -> Option<String> {
    let value = decimal_text(rate.get(keys::EXCHANGE_RATE)?, RATE_PLACES, settings);
    let (from, to) = (rate.get(keys::EXCHANGE_FROM), rate.get(keys::EXCHANGE_TO));
    let code = |currency: Currency| currency.as_str().to_owned();
    Some(match (from, to, rate.get(keys::UNIT_CURRENCY)) {
        (Some(one), Some(other), Some(unit)) | (Some(other), Some(one), Some(unit)) if unit == one => {
            format!("1 {} = {value} {}", code(one), code(other))
        }
        // The bank doesn't say which way the rate is meant.
        (Some(from), Some(to), _) => format!("{value} ({} → {})", code(from), code(to)),
        _ => value,
    })
}

/// [`keys::SIDE`] of a credit; a debit is 2.
const CREDIT: i64 = 1;

/// [`keys::INCLUDED`] of a fee that is only announced.
const ANNOUNCED: i64 = 2;

/// `amount` with which way it went, where a list has amounts that went to
/// the account: "1,50 € charged", "0,50 € credited".
fn with_side(amount: String, credited: bool) -> String {
    let text = if credited {
        // Translators: a fee given back or interest received, e.g. "0,50 €
        // credited" ("gutgeschrieben").
        gettext("{amount} credited")
    } else {
        // Translators: a fee or interest taken from the account, e.g.
        // "1,50 € charged" ("belastet").
        gettext("{amount} charged")
    };
    text.replace("{amount}", &amount)
}

/// The fees, and what they are for if the bank says. Where some are given
/// back, each says which way it went.
fn charges_row(extras: &BankExtras, settings: Settings) -> Option<DetailTexts> {
    let records = extras.records(keys::CHARGE_RECORDS);
    let sides = records.iter().any(|charge| charge.get(keys::SIDE) == Some(CREDIT));
    let one = |charge: &Record| {
        let amount = exact_text(charge.get(keys::AMOUNT)?, settings);
        Some(if sides { with_side(amount, charge.get(keys::SIDE) == Some(CREDIT)) } else { amount })
    };
    // Fees in several currencies, or some given back, have no total.
    let total = extras.get(keys::CHARGES).filter(|_| !sides).map(|total| exact_text(total, settings));
    let value = total.or_else(|| lines(records.iter().filter_map(one)))?;
    let kinds = joined(records.iter().filter_map(|charge| {
        let name = charge.text(keys::LABEL)?;
        let rate = charge.get(keys::CHARGE_RATE).map(|rate| format!(" ({})", percent(rate, settings)));
        let amount = one(charge).filter(|_| records.len() > 1).map(|amount| format!(" {amount}"));
        Some(format!("{name}{}{}", rate.unwrap_or_default(), amount.unwrap_or_default()))
    }));
    let announced = records.iter().filter(|charge| charge.get(keys::INCLUDED) == Some(ANNOUNCED)).count();
    let announced = match announced {
        0 => None,
        // Translators: below fees the bank only announced.
        all if all == records.len() => Some(gettext("Not in the amount booked")),
        _ => Some(gettext("Not all of it is in the amount booked")),
    };
    Some(DetailTexts::new(gettext("Fees"), &value).with_note(lines([kinds, announced].into_iter().flatten())))
}

/// The interest in the amount, for what time and at which rate. Where some
/// was received, each says which way it went.
fn interest_row(extras: &BankExtras, settings: Settings) -> Option<DetailTexts> {
    let records = extras.records(keys::INTEREST);
    let received = |interest: &Record| {
        interest.get(keys::AMOUNT).is_some_and(|amount| !amount.value.is_negative() && !amount.value.is_zero())
    };
    let sides = records.iter().any(received);
    let one = |interest: &Record| {
        let amount = exact_text(interest.get(keys::AMOUNT)?.abs(), settings);
        Some(if sides { with_side(amount, received(interest)) } else { amount })
    };
    let total = extras.get(keys::INTEREST_TOTAL).filter(|_| !sides).map(|total| exact_text(total, settings));
    let value = total.or_else(|| lines(records.iter().filter_map(one)))?;
    let note = lines(records.iter().filter_map(|interest| {
        let number = interest.get(keys::INTEREST_NUMBER);
        let rates = extras.records(keys::INTEREST_RATES).iter();
        let rates = rates.filter(|rate| number.is_some() && rate.get(keys::INTEREST_NUMBER) == number);
        joined(period_text(interest).into_iter().chain(rates.filter_map(|rate| interest_rate_text(rate, settings))))
    }));
    Some(DetailTexts::new(gettext("Interest"), &value).with_note(note))
}

/// An interest rate, e.g. "9,75 %", or in the bank's words.
pub(crate) fn interest_rate_text(rate: &Record, settings: Settings) -> Option<String> {
    let value = rate.get(keys::INTEREST_RATE).map(|value| percent(value, settings));
    value.or_else(|| rate.text(keys::LABEL).map(str::to_owned))
}

/// The time `record` is about, e.g. "15.12.2026 – 02.01.2027".
fn period_text(record: &Record) -> Option<String> {
    let day = |key: Key<Moment>| record.get(key).map(|at| format_date(at.date));
    period(day(keys::PERIOD_START), day(keys::PERIOD_END))
}

fn period(start: Option<String>, end: Option<String>) -> Option<String> {
    match (start, end) {
        (Some(start), Some(end)) if start == end => Some(start),
        (Some(start), Some(end)) => Some(format!("{start} – {end}")),
        (start, end) => start.or(end),
    }
}

// ---------------------------------------------------------------------------
// The payment
// ---------------------------------------------------------------------------

/// Why the booking takes back another one, or the payment came back: in the
/// bank's words, with the code for a question to it.
pub(crate) fn return_rows(tx: &Transaction) -> Vec<DetailTexts> {
    let reversal = tx.extras.has(keys::REVERSAL).then(|| gettext("Takes back an earlier booking"));
    let code = tx.return_reason.as_deref().map(str::trim).filter(|code| !code.is_empty());
    let reason = match tx.extras.text(keys::RETURN_TEXT) {
        // Translators: {code} is a bank's code for why a payment was
        // returned, e.g. "AC04".
        Some(words) => row(gettext("Return Reason"), Some(words))
            .map(|texts| texts.with_note(code.map(|code| gettext("Code {code}").replace("{code}", code)))),
        None => row(gettext("Return Reason"), code),
    };
    // Translators: a booking that undoes an earlier one ("Storno").
    [row(gettext("Reversal"), reversal.as_deref()), reason].into_iter().flatten().collect()
}

/// What the payment is for, besides its purpose: invoices, and the bank's
/// own words about it.
pub(crate) fn purpose_rows(extras: &BankExtras, settings: Settings) -> Vec<DetailTexts> {
    let invoices = extras.records(keys::REFERRED_DOCUMENTS);
    let mut shown = invoices_row(extras, &invoices[..invoices.len().min(MAX_INVOICES)], settings);
    if let Some(shown) = shown.as_mut().filter(|_| invoices.len() > MAX_INVOICES) {
        let more = u32::try_from(invoices.len() - MAX_INVOICES).unwrap_or(u32::MAX);
        let more = ngettext("and {n} more", "and {n} more", more).replace("{n}", &more.to_string());
        shown.note = Some(more);
    }
    let mut payers_notes: Vec<&str> = Vec::new();
    for note in extras.records(keys::REMITTANCES).iter().filter_map(|remittance| remittance.text(keys::NOTES)) {
        if !payers_notes.contains(&note) {
            payers_notes.push(note);
        }
    }
    let payers_notes = lines(payers_notes.into_iter().map(str::to_owned));
    [
        shown,
        // Translators: what the payer wrote with the invoices a payment is
        // for, in their words.
        row(gettext("Note From the Payer"), payers_notes.as_deref()),
        // Translators: what the bank adds to a payment in its own words.
        row(gettext("Note From the Bank"), extras.text(keys::NOTES)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The ISO code of a document that is a credit note.
const CREDIT_NOTE: &str = "CREN";

/// `invoices` by number and date, and what was paid for them where they
/// are the only ones. Credit notes are called so.
fn invoices_row(extras: &BankExtras, invoices: &[Record], settings: Settings) -> Option<DetailTexts> {
    let credit_note = |invoice: &Record| invoice.text(keys::KIND_CODE).map(str::trim) == Some(CREDIT_NOTE);
    let all_credit_notes = invoices.iter().all(credit_note);
    let value = lines(invoices.iter().filter_map(|invoice| {
        let number = invoice.text(keys::DOCUMENT_NUMBER).map(str::to_owned);
        let kind = (credit_note(invoice) && !all_credit_notes).then(|| gettext("Credit note"));
        joined(number.into_iter().chain(invoice.get(keys::DAY).map(format_date)).chain(kind))
    }))?;
    let single = extras.records(keys::REMITTANCES).len() <= 1;
    let amounts = extras.records(keys::REFERRED_AMOUNTS).iter().filter(|_| single).filter_map(|amount| {
        let name = match amount.get(keys::REFERRED_AMOUNT_KIND)? {
            // Translators: an amount of an invoice, followed by the amount.
            1 => gettext("Due"),
            // Translators: an amount of an invoice, followed by the amount:
            // a discount for paying early ("Skonto").
            2 => gettext("Discount"),
            3 => gettext("Credit note"),
            5 => gettext("Adjustment"),
            6 => gettext("Paid"),
            _ => return None,
        };
        Some(format!("{name} {}", exact_text(amount.get(keys::AMOUNT)?, settings)))
    });
    let count = u32::try_from(invoices.len()).unwrap_or(u32::MAX);
    let title = if all_credit_notes {
        // Translators: documents a payment is for that give money back
        // ("Gutschrift").
        ngettext("Credit Note", "Credit Notes", count)
    } else {
        ngettext("Invoice", "Invoices", count)
    };
    Some(DetailTexts::new(title, &value).with_note(joined(amounts)))
}

/// When and with which card it was paid.
pub(crate) fn card_rows(extras: &BankExtras) -> Vec<DetailTexts> {
    let paid = extras.get(keys::PAID_AT).map(format_moment);
    let number = extras.text(keys::CARD_NUMBER).map(card_number);
    let card = joined(extras.text(keys::CARD_BRAND).map(str::to_owned).into_iter().chain(number));
    [
        // Translators: the day (and time) a payment was made, e.g. with a card.
        row(gettext("Paid On"), paid.as_deref()),
        row(gettext("Card"), card.as_deref()),
        // Translators: the person whose card paid, where an account has
        // cards in several names.
        plain_row(gettext("Card Holder"), extras.text(keys::CARD_HOLDER)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// A card number the bank masked, as its last digits: "•••• 4321".
fn card_number(masked: &str) -> String {
    let digits = masked.len().checked_sub(4).and_then(|start| masked.get(start..));
    match digits.filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit())) {
        Some(digits) if masked.contains(['*', 'X', 'x', '•']) => format!("•••• {digits}"),
        _ => masked.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Batches
// ---------------------------------------------------------------------------

/// Rows behind a heading, shown when it is opened.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    pub subtitle: String,
    /// Nothing is shown of a section without rows.
    pub rows: Vec<DetailTexts>,
}

/// Whether `reference` is one Kontofux gave a payment of a batch the bank
/// booked as one: the booking's own, "#" and the payment's number.
pub(crate) fn is_numbered_part(reference: &str) -> bool {
    reference
        .rsplit_once('#')
        .is_some_and(|(_, number)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `tx` is one payment of a batch the bank booked as one: it has a
/// reference of its own beside the booking's, or one Kontofux numbered.
fn is_part_of_batch(tx: &Transaction) -> bool {
    tx.extras.text(keys::BOOKING_REFERENCE).is_some() || tx.provenance.bank_ref.as_deref().is_some_and(is_numbered_part)
}

/// That the booking is several payments, or the transaction one of them;
/// nothing where [`batch_section`] lists them. The bank's total of a batch
/// may be another amount than the one booked, e.g. without its fee: then the
/// transaction is only said to be one of them where it is known to be.
pub(crate) fn batch_row(tx: &Transaction, settings: Settings) -> Option<DetailTexts> {
    let count = tx.extras.get(keys::BATCH_COUNT)?;
    if !tx.extras.records(keys::PARTS).is_empty() {
        return None;
    }
    let value = match tx.extras.get(keys::BATCH_TOTAL) {
        Some(total) => {
            let text = if is_part_of_batch(tx) {
                // Translators: the transaction is one of the {n} payments of
                // a batch, {amount} together.
                ngettext("One of {n} payment, {amount} in total", "One of {n} payments, {amount} in total", n(count))
            } else {
                // Translators: a batch of {n} payments, {amount} together.
                ngettext("{n} payment, {amount} in total", "{n} payments, {amount} in total", n(count))
            };
            text.replace("{amount}", &exact_text(total.abs(), settings))
        }
        None => payments_text(count),
    };
    // Translators: several payments the bank booked as one
    // ("Sammelbuchung").
    row(gettext("Batch Booking"), Some(&value.replace("{n}", &count.to_string())))
}

/// `count` for a plural form.
fn n(count: i64) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn payments_text(count: i64) -> String {
    ngettext("{n} payment", "{n} payments", n(count)).replace("{n}", &count.to_string())
}

/// The payments of a batch that is one transaction.
pub(crate) fn batch_section(tx: &Transaction, settings: Settings) -> Section {
    let extras = &tx.extras;
    let parts = extras.records(keys::PARTS);
    if parts.is_empty() {
        return Section::default();
    }
    let booked = (tx.amount.is_negative(), tx.amount.currency());
    let mut rows: Vec<DetailTexts> =
        parts.iter().zip(1..).map(|(part, number)| part_row(part, number, booked, settings)).collect();
    if let Some(left_out) = extras.get(keys::PARTS_LEFT_OUT) {
        let text = ngettext("{n} more payment isn't stored.", "{n} more payments aren't stored.", n(left_out));
        rows.push(DetailTexts::new("", &text.replace("{n}", &left_out.to_string())));
    }
    let listed = i64::try_from(parts.len()).unwrap_or(i64::MAX);
    Section {
        // Translators: the single payments of a batch booking
        // ("Einzelposten").
        title: gettext("Payments in This Batch"),
        subtitle: payments_text(extras.get(keys::BATCH_COUNT).unwrap_or(listed).max(listed)),
        rows,
    }
}

/// The payment `part`, the `number`th of its batch booked as `(out,
/// currency)`: who, how much, what for. Its amount has a sign only where it
/// goes against the booking's, and is red if that is "-". Without the amount
/// booked, the one the bank gives in the account's currency, else any other
/// (without a sign, as the bank gives them).
fn part_row(part: &Record, number: usize, (booked_out, currency): (bool, Currency), settings: Settings) -> DetailTexts {
    let name = part.text(keys::NAME).or(part.text(keys::ULTIMATE_PARTY));
    // Translators: a payment of a batch whose other side has no name.
    let title = name.map_or_else(|| gettext("Payment {n}").replace("{n}", &number.to_string()), str::to_owned);
    let amount = part.get(keys::AMOUNT).map(|amount| {
        let sign = match amount.value.is_negative() {
            same_way if same_way == booked_out => "",
            true => "-",
            false => "+",
        };
        AmountText { text: format!("{sign}{}", exact_text(amount.abs(), settings)), negative: sign == "-" }
    });
    let amount = amount.or_else(|| {
        let given = [keys::ORIGINAL_AMOUNT, keys::SETTLEMENT_AMOUNT, keys::COUNTER_VALUE].map(|key| part.get(key));
        let given = || given.iter().flatten();
        let unsigned = given().find(|amount| amount.currency == currency).or_else(|| given().next())?;
        Some(AmountText { text: exact_text(*unsigned, settings), negative: false })
    });
    let iban = part.text(keys::IBAN).map(|iban| Piece::Iban(iban.to_owned()));
    let purpose = part.text(keys::PURPOSE).map(|purpose| crate::purpose_text::purpose_lines(purpose).join("\n"));
    DetailTexts {
        amount,
        ..DetailTexts::of(title, IbanText::join(iban.into_iter().chain(purpose.map(Piece::Text)), "\n"))
    }
}

// ---------------------------------------------------------------------------
// What only helps with a question to the bank
// ---------------------------------------------------------------------------

/// Who else took part, and the bank's data about the payment, on an account
/// of `owner`.
pub(crate) fn bank_rows(extras: &BankExtras, owner: Option<&str>, settings: Settings) -> Vec<DetailTexts> {
    if extras.is_empty() {
        return Vec::new();
    }
    let text = |key: Key<str>| extras.text(key);
    let amount = |key: Key<ExactAmount>| extras.get(key).map(|amount| exact_text(amount.abs(), settings));
    let terminal =
        joined([text(keys::TERMINAL_NAME), text(keys::TERMINAL_ID)].into_iter().flatten().map(str::to_owned));
    let start_end = [keys::PERIOD_START, keys::PERIOD_END].map(|key| extras.get(key).map(format_moment));
    let [start, end] = start_end;
    let invoices = extras.records(keys::REFERRED_DOCUMENTS);
    let all_invoices = (invoices.len() > MAX_INVOICES).then(|| invoices_row(extras, invoices, settings)).flatten();
    let mut rows: Vec<DetailTexts> = [
        plain_row(gettext("Address"), text(keys::ADDRESS)),
        // Translators: the name of the bank the other side of a payment has
        // its account at.
        row(gettext("Other Side's Bank"), text(keys::BANK_NAME)),
        // Translators: who had a payment made, e.g. a payment service.
        row(gettext("Initiated By"), text(keys::INITIATING_PARTY))
            .map(|texts| texts.with_note(text(keys::INITIATING_ADDRESS).map(str::to_owned))),
        // Translators: the name a payment gives for the user's own side.
        row(gettext("Your Side According to the Bank"), text(keys::OWN_NAME).filter(|name| Some(*name) != owner)),
        // Translators: the person or company on whose behalf the user's side
        // paid or was paid.
        row(gettext("On Behalf Of"), text(keys::OWN_ULTIMATE_PARTY)),
        row(gettext("Returned By"), text(keys::RETURN_ORIGINATOR)),
        row(gettext("Card Terminal"), terminal.as_deref()),
        row(gettext("Accepted On"), extras.get(keys::ACCEPTED_AT).map(format_moment).as_deref()),
        row(gettext("Period"), period(start, end).as_deref()),
        row(gettext("Announced Amount"), amount(keys::ANNOUNCED_AMOUNT).as_deref()),
        // Translators: the amount of the only payment a bank lists for a
        // booking of another amount.
        row(gettext("Amount of the Payment"), amount(keys::ITEM_AMOUNT).as_deref()),
        row(gettext("Fees for the Whole Booking"), amount(keys::BOOKING_CHARGES).as_deref()),
    ]
    .into_iter()
    .flatten()
    .collect();
    rows.extend(extras.records(keys::NAMED_AMOUNTS).iter().filter_map(|named| {
        let amount = exact_text(named.get(keys::AMOUNT)?, settings);
        // Translators: an amount the bank gives without a name.
        row(named.text(keys::LABEL).map_or_else(|| gettext("Further Amount"), str::to_owned), Some(&amount))
    }));
    rows.extend(all_invoices);
    rows
}

/// What identifies the payment, besides the references a transaction has
/// fields for.
pub(crate) fn reference_rows(extras: &BankExtras) -> Vec<DetailTexts> {
    if extras.is_empty() {
        return Vec::new();
    }
    let of_remittances = extras.records(keys::REMITTANCES).iter().filter_map(|r| r.text(keys::CREDITOR_REFERENCE));
    let creditor_references = match extras.text(keys::CREDITOR_REFERENCE) {
        Some(first) => {
            let others = of_remittances.filter(|reference| *reference != first);
            lines(std::iter::once(first).chain(others).map(str::to_owned))
        }
        None => lines(of_remittances.map(str::to_owned)),
    };
    let mut rows: Vec<DetailTexts> = [
        // Translators: a reference with check digits that the payee gave the
        // payer, e.g. on an invoice ("RF18…").
        plain_row(gettext("Creditor Reference"), creditor_references.as_deref()),
        plain_row(gettext("Batch Message ID"), extras.text(keys::BATCH_MESSAGE_ID)),
        plain_row(gettext("Message ID"), extras.text(keys::MESSAGE_ID)),
        plain_row(gettext("Instruction ID"), extras.text(keys::INSTRUCTION_ID)),
        plain_row(gettext("Transaction ID"), extras.text(keys::TRANSACTION_ID)),
        // Translators: the unique reference of a transfer between banks,
        // also called UETR in other languages.
        plain_row(gettext("UETR"), extras.text(keys::UETR)),
        plain_row(gettext("Card Payment Reference"), extras.text(keys::CARD_REFERENCE)),
        plain_row(gettext("Cheque Number"), extras.text(keys::CHEQUE_NUMBER)),
    ]
    .into_iter()
    .flatten()
    .collect();
    rows.extend(labelled(extras.records(keys::OTHER_REFERENCES), keys::REFERENCE, &gettext("Further Reference")));
    rows
}

/// What kind of payment it is, in codes, and what the bank wrote that could
/// not be read.
pub(crate) fn code_rows(extras: &BankExtras) -> Vec<DetailTexts> {
    if extras.is_empty() {
        return Vec::new();
    }
    let scheme = extras.text(keys::LOCAL_INSTRUMENT).map(|code| match code {
        "INST" => gettext("Instant transfer"),
        // Translators: the kind of direct debit that can be given back for
        // eight weeks ("SEPA-Basislastschrift").
        "CORE" => gettext("SEPA Core Direct Debit"),
        // Translators: the kind of direct debit between companies that can't
        // be given back ("SEPA-Firmenlastschrift").
        "B2B" => gettext("SEPA Business-to-Business Direct Debit"),
        other => other.to_owned(),
    });
    let mut rows: Vec<DetailTexts> = [
        // Translators: the rules a payment was made under, e.g. "Instant
        // transfer".
        row(gettext("Payment Scheme"), scheme.as_deref()),
        // Translators: the international code for the kind of a payment
        // ("ISO-Geschäftsvorfallcode").
        row(gettext("ISO Transaction Code"), extras.text(keys::ISO_CODE)),
    ]
    .into_iter()
    .flatten()
    .collect();
    // Translators: a part of a booking's text Kontofux doesn't know the
    // meaning of.
    rows.extend(labelled(extras.records(keys::OTHER_FIELDS), keys::CONTENT, &gettext("Further Text")));
    rows
}

/// The texts `key` of `records` under the bank's names for them, one without
/// a name under `unnamed`.
fn labelled<'a>(records: &'a [Record], key: Key<str>, unnamed: &'a str) -> impl Iterator<Item = DetailTexts> + use<'a> {
    records
        .iter()
        .filter_map(move |record| plain_row(record.text(keys::LABEL).unwrap_or(unnamed).to_owned(), record.text(key)))
}

// Samples for the tests here and the GNOME app's (feature `test-support`),
// which lay out these rows and show them in its views.
#[cfg(any(test, feature = "test-support"))]
pub mod samples {
    use kontofux_core::extras::{RecordBuilder, TimeOfDay};
    use kontofux_core::{Date, Money};

    use super::*;

    pub(super) fn amount(value: &str, currency: &str) -> Option<ExactAmount> {
        Some(ExactAmount { value: value.parse().unwrap(), currency: Currency::new(currency).unwrap() })
    }

    pub(super) fn eur(value: &str) -> Option<ExactAmount> {
        amount(value, "EUR")
    }

    pub(super) fn decimal(value: &str) -> Option<Decimal> {
        Some(value.parse().unwrap())
    }

    pub(super) fn currency(code: &str) -> Option<Currency> {
        Currency::new(code).ok()
    }

    pub(super) fn on(day: u32) -> Moment {
        Moment { date: Date::new(2026, 11, day).unwrap(), time: None }
    }

    pub(super) fn record(set: impl FnOnce(&mut RecordBuilder)) -> Record {
        let mut record = Record::builder();
        set(&mut record);
        record.build().unwrap()
    }

    /// A booking of -100.00 € with these extras.
    pub(super) fn tx(set: impl FnOnce(&mut kontofux_core::extras::ExtrasBuilder)) -> Transaction {
        let mut extras = BankExtras::builder();
        set(&mut extras);
        Transaction {
            amount: Money::from_minor(-10_000, Currency::EUR),
            extras: extras.build(),
            ..Transaction::default()
        }
    }

    /// With everything a bank may say, as long as it usually is.
    pub fn everything() -> BankExtras {
        let text = |label: &str, reference: &str| {
            record(|r| _ = r.text(keys::LABEL, label).text(keys::REFERENCE, reference).text(keys::CONTENT, reference))
        };
        let mut extras = BankExtras::builder();
        extras
            .text(keys::ULTIMATE_PARTY, "Fahrradladen Musterstadt")
            .text(keys::ACCOUNT_NUMBER, "0000471100")
            .text(keys::BANK_CODE, "12345678")
            .put(keys::ORIGINAL_AMOUNT, amount("1290.00", "USD"))
            .put(keys::SETTLEMENT_AMOUNT, eur("1188.94"))
            .put(keys::CHARGES, eur("20.81"))
            .put(keys::INTEREST_TOTAL, eur("0.60"))
            .mark(keys::REVERSAL, true)
            .text(keys::RETURN_TEXT, "Konto aufgelöst")
            .text(keys::NOTES, "Kartenzahlung Ausland")
            .put(keys::PAID_AT, Moment { time: TimeOfDay::new(66_720, None).ok(), ..on(10) })
            .text(keys::CARD_BRAND, "MASTERCARD")
            .text(keys::CARD_NUMBER, "************4321")
            .put(keys::BATCH_COUNT, 12)
            .put(keys::BATCH_TOTAL, eur("-1234.00"))
            .text(keys::ADDRESS, "Musterweg 1\n12345 Musterstadt\nDE")
            .text(keys::BANK_NAME, "Sparkasse Musterstadt")
            .text(keys::INITIATING_PARTY, "Muster Zahlungsdienst")
            .text(keys::INITIATING_ADDRESS, "12345 Musterstadt\nDE")
            .text(keys::OWN_NAME, "Erika Mustermann")
            .text(keys::OWN_ULTIMATE_PARTY, "Moritz Muster")
            .text(keys::RETURN_ORIGINATOR, "Sparkasse Musterstadt")
            .text(keys::TERMINAL_NAME, "Hudson Inn Front Desk")
            .text(keys::TERMINAL_ID, "T-0815-01")
            .put(keys::ACCEPTED_AT, on(10))
            .put(keys::PERIOD_START, on(1))
            .put(keys::PERIOD_END, on(30))
            .put(keys::ANNOUNCED_AMOUNT, eur("92.50"))
            .put(keys::ITEM_AMOUNT, eur("-92.50"))
            .put(keys::BOOKING_CHARGES, eur("1.50"))
            .text(keys::CREDITOR_REFERENCE, "RF18539007547034")
            .text(keys::BATCH_MESSAGE_ID, "MSG-2026-11-10-0001")
            .text(keys::MESSAGE_ID, "MSG-CARD-1")
            .text(keys::INSTRUCTION_ID, "INSTR-0001")
            .text(keys::TRANSACTION_ID, "TXID-0001")
            .text(keys::UETR, "eb6305c9-1f7f-49de-aed0-16487c27b42d")
            .text(keys::CARD_REFERENCE, "POS-0001")
            .text(keys::CHEQUE_NUMBER, "0000123456")
            .text(keys::LOCAL_INSTRUMENT, "B2B")
            .text(keys::ISO_CODE, "PMNT/CCRD/POSD")
            .text(keys::PURPOSE_TEXT, "Rechnungen")
            .records(
                keys::EXCHANGE_RATES,
                vec![record(|rate| {
                    rate.put(keys::EXCHANGE_RATE, decimal("1.085"))
                        .put(keys::EXCHANGE_FROM, currency("USD"))
                        .put(keys::EXCHANGE_TO, currency("EUR"))
                        .put(keys::UNIT_CURRENCY, currency("EUR"));
                })],
            )
            .records(
                keys::NAMED_AMOUNTS,
                vec![record(|r| _ = r.text(keys::LABEL, "Trinkgeld").put(keys::AMOUNT, eur("10")))],
            )
            .records(
                keys::REFERRED_DOCUMENTS,
                vec![record(|r| _ = r.text(keys::DOCUMENT_NUMBER, "RE-2026-0042").put(keys::DAY, on(3).date))],
            )
            .records(keys::OTHER_REFERENCES, vec![text("Belegnummer", "4711")])
            .records(keys::OTHER_FIELDS, vec![text("?99", "Weiterer Text")])
            .put(keys::COUNTER_VALUE, eur("1188.94"))
            .records(
                keys::CHARGE_RECORDS,
                vec![
                    record(|r| {
                        r.text(keys::LABEL, "Auslandseinsatzentgelt")
                            .put(keys::AMOUNT, eur("20.81"))
                            .put(keys::CHARGE_RATE, decimal("1.75"))
                            .put(keys::SIDE, 2);
                    }),
                    record(|r| _ = r.text(keys::LABEL, "Erstattung").put(keys::AMOUNT, eur("0.50")).put(keys::SIDE, 1)),
                    record(|r| _ = r.text(keys::LABEL, "Porto").put(keys::AMOUNT, eur("0.25")).put(keys::INCLUDED, 2)),
                ],
            )
            .records(
                keys::INTEREST,
                vec![
                    record(|r| {
                        r.put(keys::INTEREST_NUMBER, 1)
                            .put(keys::AMOUNT, eur("1.20"))
                            .put(keys::PERIOD_START, on(1))
                            .put(keys::PERIOD_END, on(30));
                    }),
                    record(|r| _ = r.put(keys::INTEREST_NUMBER, 2).put(keys::AMOUNT, eur("-25"))),
                ],
            )
            .records(
                keys::INTEREST_RATES,
                vec![record(|r| _ = r.put(keys::INTEREST_NUMBER, 2).put(keys::INTEREST_RATE, decimal("9.75")))],
            )
            .records(
                keys::REFERRED_AMOUNTS,
                vec![
                    record(|r| _ = r.put(keys::REFERRED_AMOUNT_KIND, 2).put(keys::AMOUNT, eur("2.40"))),
                    record(|r| _ = r.put(keys::REFERRED_AMOUNT_KIND, 6).put(keys::AMOUNT, eur("117.60"))),
                ],
            )
            .records(
                keys::REMITTANCES,
                vec![record(|r| {
                    r.put(keys::REMITTANCE_NUMBER, 1).text(keys::NOTES, "Danke für die schnelle Lieferung");
                })],
            )
            .records(
                keys::PARTS,
                vec![
                    record(|part| {
                        part.text(keys::NAME, "Sportverein Musterstadt e.V.")
                            .text(keys::IBAN, "DE26123456780000004301")
                            .put(keys::AMOUNT, eur("34.50"))
                            .text(keys::PURPOSE, "Mitgliedsbeitrag 2027\nMitgliedsnummer 4711");
                    }),
                    record(|part| {
                        _ = part.text(keys::NAME, "Erika Mustermann").put(keys::SETTLEMENT_AMOUNT, eur("25"))
                    }),
                    record(|part| _ = part.put(keys::AMOUNT, eur("-12.50")).text(keys::PURPOSE, "Rückzahlung")),
                ],
            )
            .put(keys::PARTS_LEFT_OUT, 9);
        extras.build()
    }

    /// A booking of +123,456.78 € with these extras.
    pub(super) fn money_in(set: impl FnOnce(&mut kontofux_core::extras::ExtrasBuilder)) -> Transaction {
        Transaction { amount: Money::from_minor(12_345_678, Currency::EUR), ..tx(set) }
    }

    /// The rows of `tx` and those of the sections.
    pub(super) fn all_rows(tx: &Transaction) -> Vec<DetailTexts> {
        let settings = Settings::default();
        let extras = &tx.extras;
        [
            amount_rows(tx, settings),
            return_rows(tx),
            purpose_rows(extras, settings),
            card_rows(extras),
            batch_row(tx, settings).into_iter().collect(),
            batch_section(tx, settings).rows,
            bank_rows(extras, None, settings),
            reference_rows(extras),
            code_rows(extras),
        ]
        .concat()
    }

    /// Every row, as long as banks usually make them, with their notes; and
    /// the other forms of the batch, fees, interest and invoices: for the
    /// GNOME app's test that they fit the least window (`detail_row`).
    pub fn every_row() -> Vec<DetailTexts> {
        let rows = all_rows(&Transaction { extras: everything(), ..money_in(|_| {}) });
        let mut others: Vec<DetailTexts> = [
            money_in(|e| _ = e.put(keys::BATCH_COUNT, 1_234).put(keys::BATCH_TOTAL, eur("-9876543.21"))),
            money_in(|e| {
                e.put(keys::BATCH_COUNT, 1_234)
                    .put(keys::BATCH_TOTAL, eur("-9876543.21"))
                    .text(keys::BOOKING_REFERENCE, "R");
            }),
            money_in(|e| {
                let interest = |value| record(|r| _ = r.put(keys::AMOUNT, eur(value)));
                e.records(keys::INTEREST, vec![interest("-1234.56")]);
            }),
            money_in(|e| {
                let fee = |value| record(|r| _ = r.put(keys::AMOUNT, eur(value)).put(keys::INCLUDED, 2));
                e.records(keys::CHARGE_RECORDS, vec![fee("12.34")]);
            }),
            money_in(|e| {
                let document =
                    |kind| record(|r| _ = r.text(keys::DOCUMENT_NUMBER, "GS-2026-0042").text(keys::KIND_CODE, kind));
                e.records(keys::REFERRED_DOCUMENTS, vec![document("CREN"), document("CINV")]);
            }),
            money_in(|e| {
                let document =
                    |kind| record(|r| _ = r.text(keys::DOCUMENT_NUMBER, "GS-2026-0042").text(keys::KIND_CODE, kind));
                e.records(keys::REFERRED_DOCUMENTS, vec![document("CREN"), document("CREN")]);
            }),
        ]
        .iter()
        .flat_map(all_rows)
        .collect();
        others.extend(rows);
        others
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::extras::RecordBuilder;
    use kontofux_core::Money;

    use super::samples::*;
    use super::*;

    /// The rows as "title: value (note)", a red amount marked "(red)".
    fn shown(rows: impl IntoIterator<Item = DetailTexts>) -> Vec<String> {
        let line = |texts: DetailTexts| {
            let note = texts.note.map(|note| format!(" ({note})")).unwrap_or_default();
            let amount =
                texts.amount.map(|amount| format!("{}{}", amount.text, if amount.negative { " (red)" } else { "" }));
            let value: Vec<String> =
                amount.into_iter().chain([texts.value.text]).filter(|text| !text.is_empty()).collect();
            format!("{}: {}{note}", texts.title, value.join("\n"))
        };
        rows.into_iter().map(line).collect()
    }

    fn amounts(tx: &Transaction) -> Vec<String> {
        shown(amount_rows(tx, Settings::default()))
    }

    #[test]
    fn every_row_is_made() {
        let everything = Transaction { extras: everything(), ..money_in(|_| {}) };
        let batch = everything.extras.records(keys::PARTS);
        let rows = all_rows(&everything);
        let listed = batch_section(&everything, Settings::default()).rows.len();
        assert_eq!((listed, rows.len() > 30), (batch.len() + 1, true), "{}", rows.len());
        assert!(rows.iter().any(|row| row.amount.as_ref().is_some_and(|amount| amount.negative)), "a red one");
        assert!(every_row().len() > 40);
    }

    #[test]
    fn a_transaction_the_bank_says_nothing_more_about_has_no_rows() {
        let tx = tx(|_| {});
        let settings = Settings::default();
        assert!(amount_rows(&tx, settings).is_empty() && return_rows(&tx).is_empty());
        assert!(purpose_rows(&tx.extras, settings).is_empty() && card_rows(&tx.extras).is_empty());
        assert!(batch_row(&tx, settings).is_none() && batch_section(&tx, settings).rows.is_empty());
        assert!(bank_rows(&tx.extras, None, settings).is_empty() && code_rows(&tx.extras).is_empty());
        assert!(reference_rows(&tx.extras).is_empty());
    }

    /// Never a sign nor a colour: they are no movements of the account.
    #[test]
    fn another_amount_of_the_order_is_named_by_its_currency() {
        let same = tx(|extras| _ = extras.put(keys::ORIGINAL_AMOUNT, eur("99.505")));
        assert_eq!(amounts(&same), ["Original Amount: 99,505 €"], "also a part of a cent");
        let yen = tx(|extras| _ = extras.put(keys::ORIGINAL_AMOUNT, amount("16000", "JPY")));
        assert_eq!(amounts(&yen), ["Amount in Foreign Currency: 16.000 ¥"]);
        let point = Settings { decimal_separator: kontofux_core::DecimalSeparator::Period, ..Settings::default() };
        assert_eq!(shown(amount_rows(&same, point)), ["Original Amount: 99.505 €"]);
    }

    #[test]
    fn a_rate_says_which_currency_it_is_of() {
        let rate = |from, to, unit| {
            record(|rate| {
                rate.put(keys::EXCHANGE_RATE, decimal("1.085"))
                    .put(keys::EXCHANGE_FROM, from)
                    .put(keys::EXCHANGE_TO, to)
                    .put(keys::UNIT_CURRENCY, unit);
            })
        };
        let (usd, euro) = (currency("USD"), currency("EUR"));
        for (from, to, unit, expected) in [
            (usd, euro, euro, "1 EUR = 1,0850 USD"),
            (euro, usd, euro, "1 EUR = 1,0850 USD"),
            (usd, euro, usd, "1 USD = 1,0850 EUR"),
            (usd, euro, None, "1,0850 (USD → EUR)"),
            (usd, euro, currency("GBP"), "1,0850 (USD → EUR)"),
            (usd, None, usd, "1,0850"),
        ] {
            assert_eq!(rate_text(&rate(from, to, unit), Settings::default()).as_deref(), Some(expected));
        }
        let alone = tx(|extras| _ = extras.records(keys::EXCHANGE_RATES, vec![rate(usd, euro, euro)]));
        assert_eq!(amounts(&alone), ["Exchange Rate: 1 EUR = 1,0850 USD"]);
    }

    #[test]
    fn fees_say_what_they_are_for() {
        let fee = |name: &str, value: &str, currency: &str, included: i64| {
            record(|fee| {
                fee.text(keys::LABEL, name).put(keys::AMOUNT, amount(value, currency)).put(keys::INCLUDED, included);
            })
        };
        let plain = tx(|extras| _ = extras.put(keys::CHARGES, eur("1.75")));
        assert_eq!(amounts(&plain), ["Fees: 1,75 €"]);
        let two = tx(|extras| {
            extras.put(keys::CHARGES, eur("1.75")).records(
                keys::CHARGE_RECORDS,
                vec![fee("Provision", "1.50", "EUR", 1), fee("Porto", "0.25", "EUR", 2)],
            );
        });
        let expected = "Fees: 1,75 € (Provision 1,50 € · Porto 0,25 €\nNot all of it is in the amount booked)";
        assert_eq!(amounts(&two), [expected]);
        let without_total = tx(|extras| {
            extras.records(keys::CHARGE_RECORDS, vec![fee("", "1.50", "EUR", 1), fee("", "2", "USD", 1)]);
        });
        assert_eq!(amounts(&without_total), ["Fees: 1,50 €\n2,00 $"]);
        let only_announced =
            tx(|extras| _ = extras.records(keys::CHARGE_RECORDS, vec![fee("Porto", "0.25", "EUR", 2)]));
        assert_eq!(amounts(&only_announced), ["Fees: 0,25 € (Porto\nNot in the amount booked)"]);
    }

    #[test]
    fn fees_given_back_say_so() {
        let fee = |value: &str, side: i64| record(|fee| _ = fee.put(keys::AMOUNT, eur(value)).put(keys::SIDE, side));
        let both = tx(|extras| {
            extras.put(keys::CHARGES, eur("1.50")).records(keys::CHARGE_RECORDS, vec![fee("1.50", 2), fee("0.50", 1)]);
        });
        assert_eq!(amounts(&both), ["Fees: 1,50 € charged\n0,50 € credited"], "no total of both");
        let back = tx(|extras| _ = extras.records(keys::CHARGE_RECORDS, vec![fee("0.50", 1)]));
        assert_eq!(amounts(&back), ["Fees: 0,50 € credited"]);
        let charged = tx(|extras| _ = extras.records(keys::CHARGE_RECORDS, vec![fee("1.50", 2)]));
        assert_eq!(amounts(&charged), ["Fees: 1,50 €"], "as fees are");
    }

    #[test]
    fn interest_says_for_what_time_and_at_which_rate() {
        let tx = tx(|extras| {
            extras
                .records(
                    keys::INTEREST,
                    vec![record(|interest| {
                        interest
                            .put(keys::INTEREST_NUMBER, 1)
                            .put(keys::AMOUNT, eur("-0.60"))
                            .put(keys::PERIOD_START, on(1))
                            .put(keys::PERIOD_END, on(30));
                    })],
                )
                .records(
                    keys::INTEREST_RATES,
                    vec![
                        record(|r| _ = r.put(keys::INTEREST_NUMBER, 1).put(keys::INTEREST_RATE, decimal("9.75"))),
                        record(|r| _ = r.put(keys::INTEREST_NUMBER, 2).put(keys::INTEREST_RATE, decimal("1"))),
                    ],
                );
        });
        assert_eq!(amounts(&tx), ["Interest: 0,60 € (2026-11-01 – 2026-11-30 · 9,75 %)"]);
    }

    #[test]
    fn interest_received_and_paid_say_which_is_which() {
        let interest = |value| record(|interest| _ = interest.put(keys::AMOUNT, eur(value)));
        let closing = tx(|extras| {
            extras
                .put(keys::INTEREST_TOTAL, eur("23.80"))
                .records(keys::INTEREST, vec![interest("1.20"), interest("-25")]);
        });
        assert_eq!(amounts(&closing), ["Interest: 1,20 € credited\n25,00 € charged"]);
        let received = tx(|extras| _ = extras.records(keys::INTEREST, vec![interest("1.20")]));
        assert_eq!(amounts(&received), ["Interest: 1,20 € credited"]);
        let paid = tx(|extras| _ = extras.records(keys::INTEREST, vec![interest("-25")]));
        assert_eq!(amounts(&paid), ["Interest: 25,00 €"]);
    }

    /// The bank names the amount in the other currency as the settled one.
    #[test]
    fn the_amount_before_fees_is_the_one_in_the_accounts_currency() {
        let abroad = tx(|extras| {
            extras.put(keys::SETTLEMENT_AMOUNT, amount("129", "USD")).put(keys::COUNTER_VALUE, eur("118.89"));
        });
        assert_eq!(amounts(&abroad), ["Amount in Foreign Currency: 129,00 $", "Amount Before Fees: 118,89 €"]);
        let at_home = tx(|extras| _ = extras.put(keys::SETTLEMENT_AMOUNT, eur("118.89")));
        assert_eq!(amounts(&at_home), ["Amount Before Fees: 118,89 €"]);
    }

    #[test]
    fn a_return_has_the_banks_words_or_at_least_its_code() {
        let mut returned = tx(|extras| _ = extras.text(keys::RETURN_TEXT, "Konto aufgelöst"));
        assert_eq!(shown(return_rows(&returned)), ["Return Reason: Konto aufgelöst"]);
        returned.return_reason = Some("AC04".into());
        assert_eq!(shown(return_rows(&returned)), ["Return Reason: Konto aufgelöst (Code AC04)"]);
        returned.extras = BankExtras::default();
        assert_eq!(shown(return_rows(&returned)), ["Return Reason: AC04"]);
    }

    #[test]
    fn invoices_have_number_date_and_what_was_paid_for_them() {
        let invoice = |number: usize| {
            record(|r| _ = r.text(keys::DOCUMENT_NUMBER, &*format!("RE-{number}")).put(keys::DAY, on(3).date))
        };
        let of_invoice =
            |kind: i64, value| record(|r| _ = r.put(keys::REFERRED_AMOUNT_KIND, kind).put(keys::AMOUNT, eur(value)));
        let rows = |tx: &Transaction| shown(purpose_rows(&tx.extras, Settings::default()));
        let one = tx(|extras| {
            extras
                .records(keys::REFERRED_DOCUMENTS, vec![invoice(1)])
                .records(keys::REFERRED_AMOUNTS, vec![of_invoice(2, "2.40"), of_invoice(6, "117.60")])
                .text(keys::NOTES, "Danke");
        });
        let expected = ["Invoice: RE-1 · 2026-11-03 (Discount 2,40 € · Paid 117,60 €)", "Note From the Bank: Danke"];
        assert_eq!(rows(&one), expected);

        let many = tx(|extras| _ = extras.records(keys::REFERRED_DOCUMENTS, (1..=8).map(invoice).collect()));
        let shown_first = purpose_rows(&many.extras, Settings::default());
        assert_eq!(shown_first[0].value.text.lines().count(), MAX_INVOICES);
        assert_eq!(shown_first[0].note.as_deref(), Some("and 3 more"));
        let all = bank_rows(&many.extras, None, Settings::default());
        assert_eq!(all[0].value.text.lines().count(), 8, "nothing is out of reach");
    }

    #[test]
    fn credit_notes_are_called_so() {
        let document = |number: &str, kind: &str| {
            record(|r| _ = r.text(keys::DOCUMENT_NUMBER, number).text(keys::KIND_CODE, kind))
        };
        let rows = |documents| {
            shown(purpose_rows(
                &tx(|extras| _ = extras.records(keys::REFERRED_DOCUMENTS, documents)).extras,
                Settings::default(),
            ))
        };
        assert_eq!(rows(vec![document("GS-1", "CREN")]), ["Credit Note: GS-1"]);
        assert_eq!(
            rows(vec![document("RE-1", "CINV"), document("GS-1", "CREN")]),
            ["Invoices: RE-1\nGS-1 · Credit note"]
        );
    }

    /// Where the payer said what they pay in fields only, the payment has no
    /// purpose: what they wrote with it is all there is.
    #[test]
    fn what_the_payer_wrote_with_the_invoices_is_shown() {
        let remittance =
            |number: i64, note: &str| record(|r| _ = r.put(keys::REMITTANCE_NUMBER, number).text(keys::NOTES, note));
        let tx = tx(|extras| {
            extras.records(
                keys::REMITTANCES,
                vec![
                    remittance(1, "Danke für die Lieferung"),
                    remittance(2, "Danke für die Lieferung"),
                    remittance(3, "Rest folgt"),
                ],
            );
        });
        let rows = shown(purpose_rows(&tx.extras, Settings::default()));
        assert_eq!(rows, ["Note From the Payer: Danke für die Lieferung\nRest folgt"]);
    }

    #[test]
    fn a_card_number_is_shown_by_its_last_digits() {
        for (masked, expected) in [
            ("************4321", "•••• 4321"),
            ("411111XXXXXX1111", "•••• 1111"),
            // Not masked, or in no way known.
            ("4321", "4321"),
            ("Karte 7*", "Karte 7*"),
            ("é1*", "é1*"),
        ] {
            assert_eq!(card_number(masked), expected);
        }
    }

    #[test]
    fn a_batch_lists_its_payments_or_says_how_many_there_are() {
        let settings = Settings::default();
        let whole = tx(|extras| _ = extras.put(keys::BATCH_COUNT, 12));
        assert_eq!(shown(batch_row(&whole, settings)), ["Batch Booking: 12 payments"]);
        // The bank's total without the fee booked with it.
        let with_fee = tx(|extras| _ = extras.put(keys::BATCH_COUNT, 12).put(keys::BATCH_TOTAL, eur("-98.10")));
        assert_eq!(shown(batch_row(&with_fee, settings)), ["Batch Booking: 12 payments, 98,10 € in total"]);
        // One payment of a batch the bank booked as one: with a reference of
        // its own, or one Kontofux numbered.
        let mut part_of = tx(|extras| {
            extras.put(keys::BATCH_COUNT, 12).put(keys::BATCH_TOTAL, eur("-1234")).text(keys::BOOKING_REFERENCE, "REF");
        });
        let one_of = ["Batch Booking: One of 12 payments, 1.234,00 € in total"];
        assert_eq!(shown(batch_row(&part_of, settings)), one_of);
        part_of.extras = with_fee.extras.clone();
        part_of.provenance.bank_ref = Some("REF-5#11".into());
        assert_eq!(shown(batch_row(&part_of, settings)), ["Batch Booking: One of 12 payments, 98,10 € in total"]);
        part_of.provenance.bank_ref = Some("REF#5A".into());
        assert_eq!(shown(batch_row(&part_of, settings)), ["Batch Booking: 12 payments, 98,10 € in total"]);

        let part = |name: &str, value| record(|part| _ = part.text(keys::NAME, name).put(keys::AMOUNT, eur(value)));
        let listed = tx(|extras| {
            extras
                .records(keys::PARTS, vec![part("Erika", "-70"), part("", "20")])
                .put(keys::BATCH_COUNT, 12)
                .put(keys::PARTS_LEFT_OUT, 10);
        });
        assert!(batch_row(&listed, settings).is_none(), "said once");
        let section = batch_section(&listed, settings);
        assert_eq!(section.subtitle, "12 payments");
        let rows = shown(section.rows);
        // Money back in a batch of payments has its sign.
        assert_eq!(rows, ["Erika: 70,00 €", "Payment 2: +20,00 €", ": 10 more payments aren't stored."]);
    }

    /// The owner's rule: a negative amount is always red.
    #[test]
    fn a_payment_out_in_a_batch_of_money_in_is_red() {
        let part = |value| record(|part| _ = part.text(keys::NAME, "Erika").put(keys::AMOUNT, eur(value)));
        let mut money_in = tx(|extras| _ = extras.records(keys::PARTS, vec![part("70"), part("-20")]));
        money_in.amount = Money::from_minor(5_000, Currency::EUR);
        let rows = shown(batch_section(&money_in, Settings::default()).rows);
        assert_eq!(rows, ["Erika: 70,00 €", "Erika: -20,00 € (red)"]);
    }

    /// A camt version 02 batch has no amount of the payment itself where its
    /// amounts don't add up to the booking: the others the bank gives are
    /// shown, the one in the account's currency first.
    #[test]
    fn a_payment_of_a_batch_without_its_amount_has_the_others_the_bank_gives() {
        let part = |set: fn(&mut RecordBuilder)| {
            record(|part| {
                part.text(keys::NAME, "Erika");
                set(part);
            })
        };
        let parts = vec![
            part(|part| _ = part.put(keys::SETTLEMENT_AMOUNT, eur("25"))),
            part(|part| _ = part.put(keys::COUNTER_VALUE, eur("34.50"))),
            part(|part| {
                _ = part.put(keys::ORIGINAL_AMOUNT, amount("50", "USD")).put(keys::COUNTER_VALUE, eur("46.08"))
            }),
            part(|part| _ = part.put(keys::ORIGINAL_AMOUNT, amount("50", "USD"))),
            part(|part| _ = part.text(keys::IBAN, "DE53123456780000004300")),
        ];
        let batch = tx(|extras| _ = extras.records(keys::PARTS, parts));
        let rows = shown(batch_section(&batch, Settings::default()).rows);
        let expected =
            ["Erika: 25,00 €", "Erika: 34,50 €", "Erika: 46,08 €", "Erika: 50,00 $", "Erika: DE53123456780000004300"];
        assert_eq!(rows, expected);
    }

    /// What a bank names itself is under its name.
    #[test]
    fn references_and_texts_have_the_names_the_bank_gives_them() {
        let extras = everything();
        assert!(shown(reference_rows(&extras)).contains(&"Belegnummer: 4711".to_owned()));
        assert!(shown(code_rows(&extras)).contains(&"?99: Weiterer Text".to_owned()));
        assert!(shown(bank_rows(&extras, None, Settings::default())).contains(&"Trinkgeld: 10,00 €".to_owned()));
    }

    #[test]
    fn the_name_on_the_users_side_is_shown_if_it_isnt_theirs() {
        let rows = |owner| shown(bank_rows(&everything(), owner, Settings::default()));
        let own = "Your Side According to the Bank: Erika Mustermann".to_owned();
        assert!(rows(None).contains(&own) && rows(Some("E. Mustermann")).contains(&own));
        assert!(!rows(Some("Erika Mustermann")).contains(&own));
    }
}
