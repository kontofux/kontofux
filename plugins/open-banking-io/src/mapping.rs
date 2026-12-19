/* mapping.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The service's accounts, balances and transactions (decrypted, as
//! open-banking-io's models hold them) as Kontofux's.
//!
//! - Amounts are exact ([`Money::parse`]); a transaction's sign is its
//!   credit/debit indicator, never guessed: one without a known indicator,
//!   amount, date or currency is left out and the read marked incomplete.
//! - Pending entries (the service's "upcoming" list) change their ids every
//!   sync: they never carry a bank reference, and Kontofux replaces them
//!   each sync. Scheduled, cancelled and rejected ones are no bookings and
//!   are left out.
//! - A booking's bank reference is only the bank's own entry reference
//!   (`entry_reference` in its record), never a placeholder; the service's
//!   row id and the payment's reference number are not used, so without
//!   one Kontofux recognises the booking by its content.
//! - Texts are cut to what Kontofux takes, without control characters.

use kontofux_plugin_sdk::prelude::*;
use kontofux_plugin_sdk::Separators;
use serde_json::{Map, Value};

use crate::models::{Account as Opened, Balance as OpenedBalance, Transaction as OpenedEntry};
use crate::wire::OpenedTransaction;

/// The longest name, IBAN or other short text taken, in bytes (Kontofux
/// takes 1 KiB).
const MAX_SHORT: usize = 1000;
/// The longest purpose taken, in bytes.
const MAX_PURPOSE: usize = 16 << 10;
/// The longest bank reference taken, in bytes.
const MAX_REFERENCE: usize = 256;
/// Entry references that name no booking.
const PLACEHOLDERS: [&str; 8] = ["NONREF", "NOTPROVIDED", "NONE", "NULL", "N/A", "NA", "UNKNOWN", "UNDEFINED"];

/// `text` as one line: control characters as spaces, trimmed, cut to at
/// most `max` bytes; `None` if nothing is left.
fn line(text: Option<&str>, max: usize) -> Option<String> {
    let text: String = text?.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let text = cut(text.trim(), max).trim_end();
    (!text.is_empty()).then(|| text.to_owned())
}

/// `text` cut to at most `max` bytes, at a character's boundary.
fn cut(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A purpose: line breaks kept, other control characters as spaces.
fn purpose(text: &str) -> String {
    let text: String = text.chars().map(|c| if c.is_control() && c != '\n' { ' ' } else { c }).collect();
    cut(text.trim(), MAX_PURPOSE).trim_end().to_owned()
}

/// An ISO 4217 code.
pub fn currency(code: &str) -> Option<&str> {
    let code = code.trim();
    (code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase())).then_some(code)
}

/// The amount `text` of `currency`, exactly.
fn money(text: &str, currency_code: &str) -> Option<Money> {
    Money::parse(text, currency(currency_code)?, Separators { decimal: '.', grouping: None })
}

/// The ISO 20022 cash account type, as Kontofux's.
fn account_type(code: Option<&str>) -> Option<AccountType> {
    match code?.trim().to_ascii_uppercase().as_str() {
        "CACC" => Some(AccountType::Checking),
        "SVGS" => Some(AccountType::Savings),
        "CARD" => Some(AccountType::CreditCard),
        "LOAN" => Some(AccountType::Loan),
        _ => None,
    }
}

/// The account `opened` with the plugin's `reference`.
pub fn account(opened: &Opened, reference: String) -> Account {
    let name = [&opened.display_name, &opened.account_name, &opened.product]
        .into_iter()
        .find_map(|name| line(name.as_deref(), MAX_SHORT));
    let iban = opened.iban.as_deref().and_then(crate::identity::iban);
    Account {
        reference,
        account_number: if iban.is_none() { line(opened.bban.as_deref(), MAX_SHORT) } else { None },
        iban,
        bic: line(opened.bic.as_deref(), MAX_SHORT),
        name,
        owner: line(opened.owner_name.as_deref(), MAX_SHORT),
        currency: currency(&opened.currency).map(str::to_owned),
        account_type: account_type(opened.account_type.as_deref()),
        extras: Vec::new(),
    }
}

fn balance(balance: &OpenedBalance) -> Option<Balance> {
    Some(Balance {
        amount: money(&balance.amount, &balance.currency)?,
        date: balance.reference_date.as_deref().and_then(Date::parse_iso),
    })
}

/// The first of `balances` of a type of `types`, in their order, that can
/// be read.
fn first_of(balances: &[OpenedBalance], types: &[&str]) -> Option<Balance> {
    types.iter().find_map(|kind| balances.iter().filter(|b| b.type_.eq_ignore_ascii_case(kind)).find_map(balance))
}

/// The account's booked and available balance (ISO 20022 balance types:
/// interim before closing).
pub fn balances(opened: &Opened) -> (Option<Balance>, Option<Balance>) {
    (first_of(&opened.balances, &["ITBD", "CLBD"]), first_of(&opened.balances, &["ITAV", "CLAV", "XPCD"]))
}

/// What became of one of the service's transactions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mapped {
    Entry(Box<Transaction>),
    /// Not a booking (scheduled, cancelled, rejected).
    NoBooking,
    /// It can't be read faithfully: the read is incomplete.
    Unreadable,
}

/// Which list of the service's an entry came in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listed {
    /// `items`: booked.
    Booked,
    /// `upcoming`: not booked yet; dated `as_of` where it has no date.
    Upcoming { as_of: Date },
}

/// The bank's entry reference in `record`, if it names a booking: not
/// empty, not a placeholder (or only zeros and dashes), one plain line of
/// at most 256 bytes.
pub fn entry_reference(record: &Map<String, Value>) -> Option<String> {
    let text = record.get("entry_reference").or_else(|| record.get("entryReference"))?.as_str()?.trim();
    let placeholder = PLACEHOLDERS.iter().any(|p| text.eq_ignore_ascii_case(p))
        || text.chars().all(|c| matches!(c, '0' | '-' | '.' | ' '));
    let plain = !text.chars().any(char::is_control) && text.len() <= MAX_REFERENCE;
    (plain && !placeholder).then(|| text.to_owned())
}

/// The text of the bank's code for the kind of booking (e.g. "SEPA
/// Credit Transfer"), from its record.
fn booking_text(record: &Map<String, Value>) -> Option<String> {
    let code = record.get("bank_transaction_code")?;
    line(code.get("description")?.as_str(), MAX_SHORT)
}

/// What was paid in another currency, from the record's exchange rate's
/// instructed amount (positive).
fn original_amount(record: &Map<String, Value>, paid_in: &str) -> Option<Money> {
    let instructed = record.get("exchange_rate")?.get("instructed_amount")?;
    let currency_code = currency(instructed.get("currency")?.as_str()?)?;
    if currency_code == paid_in {
        return None;
    }
    let amount = match instructed.get("amount")? {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    let money = money(&amount, currency_code)?;
    Some(Money::new(money.minor_units.checked_abs()?, currency_code))
}

/// Whether an entry of `listed` with the bank's `status` is booked,
/// pending or no booking.
fn status(listed: Listed, status: Option<&str>) -> Option<BookingStatus> {
    let status = status.map(|s| s.trim().to_ascii_uppercase());
    match status.as_deref() {
        Some("SCHD" | "CNCL" | "RJCT") => None,
        Some("PDNG" | "PENDING" | "HOLD") => Some(BookingStatus::Pending),
        _ if matches!(listed, Listed::Upcoming { .. }) => Some(BookingStatus::Pending),
        _ => Some(BookingStatus::Booked),
    }
}

fn day(entry: &OpenedEntry) -> Option<Date> {
    [&entry.booking_date, &entry.value_date, &entry.transaction_date]
        .into_iter()
        .find_map(|day| day.as_deref().and_then(Date::parse_iso))
}

/// The transaction `opened` of the list `listed`, of an account in
/// `account_currency` (if known): one in another currency can't be the
/// account's booking as it is (an amount is never converted).
pub fn transaction(opened: &OpenedTransaction, listed: Listed, account_currency: Option<&str>) -> Mapped {
    let entry = &opened.transaction;
    let Some(status) = status(listed, entry.status.as_deref()) else {
        return Mapped::NoBooking;
    };
    let pending = status == BookingStatus::Pending;
    let debit = match entry.credit_debit_indicator.trim() {
        "DBIT" => true,
        "CRDT" => false,
        _ => return Mapped::Unreadable,
    };
    let Some(amount) = money(&entry.amount, &entry.currency) else {
        return Mapped::Unreadable;
    };
    if account_currency.is_some_and(|account| account != amount.currency) {
        return Mapped::Unreadable;
    }
    let Some(magnitude) = amount.minor_units.checked_abs() else {
        return Mapped::Unreadable;
    };
    let booking_date = match (day(entry), listed) {
        (Some(day), _) => day,
        (None, Listed::Upcoming { as_of }) => as_of,
        (None, Listed::Booked) => return Mapped::Unreadable,
    };
    let (name, iban, bic) = if debit {
        (&entry.creditor_name, &entry.creditor_iban, &entry.creditor_agent_bic)
    } else {
        (&entry.debtor_name, &entry.debtor_iban, &entry.debtor_agent_bic)
    };
    let text = [&entry.remittance_information, &entry.note]
        .into_iter()
        .find_map(|text| text.as_deref().map(purpose).filter(|text| !text.is_empty()))
        .unwrap_or_default();
    let record = opened.record.as_ref();
    Mapped::Entry(Box::new(Transaction {
        booking_date,
        value_date: entry.value_date.as_deref().and_then(Date::parse_iso),
        amount: Money::new(if debit { -magnitude } else { magnitude }, &amount.currency),
        status,
        counterparty_name: line(name.as_deref(), MAX_SHORT),
        counterparty_iban: iban.as_deref().and_then(crate::identity::iban),
        counterparty_bic: line(bic.as_deref(), MAX_SHORT),
        purpose: text,
        end_to_end_reference: None,
        mandate_reference: None,
        creditor_id: None,
        booking_text: record.and_then(booking_text),
        original_amount: record.and_then(|record| original_amount(record, &amount.currency)),
        // The service names no card holder.
        card_holder: None,
        // A pending entry's id changes every sync: never a reference.
        bank_reference: if pending { None } else { record.and_then(entry_reference) },
        extras: Vec::new(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(json: &str) -> Map<String, Value> {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn only_a_real_entry_reference_is_one() {
        let reference = |value: &str| entry_reference(&record(&format!(r#"{{"entry_reference": {value}}}"#)));
        assert_eq!(reference(r#""2026121912345""#).as_deref(), Some("2026121912345"));
        assert_eq!(reference(r#"" REF-1 ""#).as_deref(), Some("REF-1"));
        for placeholder in [
            r#""""#,
            r#""  ""#,
            r#""NONREF""#,
            r#""notprovided""#,
            r#""None""#,
            r#""null""#,
            r#""N/A""#,
            r#""0""#,
            r#""000000""#,
            r#""-""#,
            r#""0-0""#,
            "null",
            "12345",
            "{}",
        ] {
            assert_eq!(reference(placeholder), None, "{placeholder}");
        }
        assert_eq!(reference(r#""A\nB""#), None, "one line");
        assert_eq!(reference(&format!("\"{}\"", "R".repeat(257))), None, "short");
        assert_eq!(reference(&format!("\"{}\"", "R".repeat(256))).map(|r| r.len()), Some(256));
        let camel = record(r#"{"entryReference": "E-7"}"#);
        assert_eq!(entry_reference(&camel).as_deref(), Some("E-7"));
    }

    #[test]
    fn texts_are_single_lines_cut_at_a_character() {
        assert_eq!(line(Some(" A\tB\u{0}C "), 10).as_deref(), Some("A B C"));
        assert_eq!(line(Some("ääää"), 5).as_deref(), Some("ää"));
        assert_eq!(line(Some(" \n "), 10), None);
        assert_eq!(purpose("Line 1\nLine 2\r"), "Line 1\nLine 2");
    }

    #[test]
    fn amounts_need_a_currency_and_keep_every_cent() {
        assert_eq!(money("1234.56", "EUR"), Some(Money::new(123_456, "EUR")));
        assert_eq!(money("1234.567", "EUR"), None);
        assert_eq!(money("1234", "JPY"), Some(Money::new(1234, "JPY")));
        assert_eq!(money("1", "eur"), None);
        assert_eq!(money("1", "EURO"), None);
        assert_eq!(money("", "EUR"), None);
        assert_eq!(money("1e3", "EUR"), None);
    }
}
