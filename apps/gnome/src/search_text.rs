/* search_text.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the Transactions tab's search looks in, free of GTK and of the
// GTK thread: the text of a transaction (`transaction_text`, built for a
// long list on a worker thread, see `crate::search_warmup`) and the names
// rows share (`SharedName`, folded once per name, not once per row).
//
// Everything is folded the way the search text the user types is
// (`fold`): whitespace runs become one space, letters lower case. A search
// never spans two fields: the transaction's fields are one per line, and a
// row's category and transfer account are looked at on their own.

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use kontofux_core::extras::keys;
use kontofux_core::{DecimalSeparator, NumberFormat, Transaction};

use crate::transaction_rows::row_title;
use kontofux_app::purpose_text::purpose_summary;

/// `text` as the search compares it: every run of whitespace one space
/// (none at either end), lower case.
pub(crate) fn fold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    push_folded(&mut folded, text);
    folded
}

/// Appends `text` folded (see [`fold`]) to `out`.
fn push_folded(out: &mut String, text: &str) {
    let start = out.len();
    for (index, word) in text.split_whitespace().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        if word.is_ascii() {
            out.push_str(word);
        } else {
            // Per word, as `str::to_lowercase` of the whole text would:
            // its context rules (a final sigma) stop at whitespace.
            out.push_str(&word.to_lowercase());
        }
    }
    // Most text is ASCII: lowered in place, in one go.
    out[start..].make_ascii_lowercase();
}

/// Appends `field` folded as a line of its own, unless it is empty.
fn push_field(out: &mut String, field: &str) {
    if field.split_whitespace().next().is_none() {
        return;
    }
    if !out.is_empty() {
        out.push('\n');
    }
    push_folded(out, field);
}

/// Whether `a` and `b` are the same text once folded, without folding
/// them.
fn same_words(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

/// The text the search looks in for `tx`, apart from the names of its
/// category and transfer account (see [`SharedName`]): the row's title, the
/// counterparty (also on
/// whose behalf it paid or was paid, and those of a batch's payments),
/// purpose as the details show it (`Transaction::whole_purpose`; also as the
/// row shows it, where a word cut between two of the bank's pieces is
/// whole), the counterparty's IBAN without spaces (also one learned later
/// and the payee's of the transfer it booked, as the details show them), the
/// comment and the amount as typed with either decimal separator and no
/// grouping ("1234,50", "1234.50"). Depends on nothing but `tx`, so a row
/// keeps it while only its labels change, and it can be built on any
/// thread.
pub(crate) fn transaction_text(tx: &Transaction) -> Arc<str> {
    let mut text = String::with_capacity(tx.counterparty.len() + tx.purpose.len() + 64);
    push_field(&mut text, row_title(tx));
    push_field(&mut text, tx.extras.text(keys::ULTIMATE_PARTY).unwrap_or_default());
    for payment in tx.extras.records(keys::PARTS) {
        push_field(&mut text, payment.text(keys::NAME).unwrap_or_default());
    }
    let purpose = tx.whole_purpose();
    push_field(&mut text, purpose);
    // The summary differs only where it glues a word cut between two
    // pieces; mostly it is the purpose again.
    if purpose.contains('\n') {
        let summary = purpose_summary(purpose);
        if !same_words(&summary, purpose) {
            push_field(&mut text, &summary);
        }
    }
    let learned = [keys::LEARNED_IBAN, keys::ORDER_PAYEE_IBAN].map(|key| tx.extras.text(key));
    let mut ibans: Vec<String> = Vec::new();
    for iban in std::iter::once(tx.counterparty_iban.as_deref()).chain(learned).flatten() {
        let compact: String = iban.split_whitespace().collect();
        if !ibans.contains(&compact) {
            push_field(&mut text, &compact);
            ibans.push(compact);
        }
    }
    if let Some(comment) = &tx.comment {
        push_field(&mut text, comment);
    }
    let minor = tx.amount.minor().checked_abs().unwrap_or(i64::MAX);
    let exponent = tx.amount.currency().exponent();
    // Without grouping, the decimal separator is the only one.
    let amount = NumberFormat::new(DecimalSeparator::Comma, false).format_fixed(minor, exponent);
    push_field(&mut text, &amount);
    if amount.contains(',') {
        push_field(&mut text, &amount.replace(',', "."));
    }
    Arc::from(text)
}

/// A name rows show (a category's full name, an account's), shared by
/// every row showing it, with its folded form: a search folds it once, not
/// once per row.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SharedName {
    shown: Box<str>,
    folded: Box<str>,
}

impl SharedName {
    pub(crate) fn new(name: &str) -> Self {
        SharedName { shown: name.into(), folded: fold(name).into() }
    }

    /// The name as shown.
    pub(crate) fn shown(&self) -> &str {
        &self.shown
    }

    /// Whether the search finds `needle` (folded) in the name.
    pub(crate) fn contains(&self, needle: &str) -> bool {
        self.folded.contains(needle)
    }
}

impl Deref for SharedName {
    type Target = str;

    fn deref(&self) -> &str {
        &self.shown
    }
}

impl fmt::Display for SharedName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.shown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::{Currency, Money};

    #[test]
    fn folding_collapses_whitespace_and_lowers_the_case_like_the_search_text() {
        for text in [
            "",
            "   ",
            "REWE Markt",
            "  Miete\t\tJanuar \n Wohnung  ",
            "Grüße AUS Köln",
            "ΟΔΟΣ ΑΘΗΝΑΣ",
            "İstanbul ẞtraße",
            "a\u{a0}b",
        ] {
            let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
            assert_eq!(fold(text), collapsed.to_lowercase(), "{text:?}");
        }
        assert_eq!(fold("  Miete      Januar\n2026\t "), "miete januar 2026");
        assert_eq!(fold(" \n "), "");
    }

    fn transaction(counterparty: &str, purpose: &str, minor: i64) -> Transaction {
        Transaction {
            counterparty: counterparty.into(),
            purpose: purpose.into(),
            amount: Money::from_minor(minor, Currency::EUR),
            ..Transaction::default()
        }
    }

    #[test]
    fn the_text_has_each_field_folded_on_its_own_line() {
        let mut tx = transaction("REWE  Markt", "Einkauf\n  Filiale 12", -123_450);
        tx.counterparty_iban = Some("DE89 3704 0044 0532 0130 00".into());
        tx.comment = Some("Wocheneinkauf".into());

        assert_eq!(
            &*transaction_text(&tx),
            "rewe markt\neinkauf filiale 12\nde89370400440532013000\nwocheneinkauf\n1234,50\n1234.50"
        );
    }

    #[test]
    fn who_is_behind_a_payment_and_in_a_batch_is_found() {
        let part = |name| {
            let mut part = kontofux_core::extras::Record::builder();
            part.text(keys::NAME, name).text(keys::PURPOSE, "Not searched");
            part.build()
        };
        let mut extras = kontofux_core::BankExtras::builder();
        extras
            .text(keys::ULTIMATE_PARTY, "Corner  Shop")
            .records(keys::PARTS, [part("Erika"), part("Max")].into_iter().flatten().collect());
        let tx = Transaction { extras: extras.build(), ..transaction("PayPal", "Order 1", 0) };
        assert_eq!(&*transaction_text(&tx), "paypal\ncorner shop\nerika\nmax\norder 1\n0,00\n0.00");
    }

    /// After the one-time reading of the last 90 days, the details show the
    /// purpose an earlier version lost a part of, and an IBAN another source
    /// gave; the transfer sent with Kontofux keeps its payee's.
    #[test]
    fn what_the_details_show_of_purpose_and_iban_is_found() {
        let mut extras = kontofux_core::BankExtras::builder();
        extras
            .text(keys::LEARNED_PURPOSE, "Rent\nFlat 7")
            .text(keys::LEARNED_IBAN, "DE89370400440532013000")
            .text(keys::ORDER_PAYEE_IBAN, "DE02 1203 0000 0000 2020 51");
        let mut tx = Transaction { extras: extras.build(), ..transaction("Landlord", "Rent", -100_000) };
        tx.provenance.fingerprint =
            Some(kontofux_core::TransactionFingerprint { key: tx.fingerprint_key(), occurrence: 0 });
        assert_eq!(
            &*transaction_text(&tx),
            "landlord\nrent flat 7\nde89370400440532013000\nde02120300000000202051\n1000,00\n1000.00"
        );
        // The same IBAN twice is there once.
        tx.counterparty_iban = Some("DE89370400440532013000".into());
        assert_eq!(transaction_text(&tx).matches("de8937").count(), 1);
    }

    #[test]
    fn a_booking_without_a_counterparty_is_found_by_its_title() {
        let tx = Transaction { booking_text: Some("Sammelüberweisung".into()), ..transaction(" ", "", 0) };
        assert_eq!(&*transaction_text(&tx), "sammelüberweisung\n0,00\n0.00");
        let tx = Transaction { counterparty: "Erika".into(), ..tx };
        assert_eq!(&*transaction_text(&tx), "erika\n0,00\n0.00", "not shown in the row");
    }

    #[test]
    fn the_text_has_the_purpose_as_shown_only_where_it_differs() {
        // A word cut where the bank's fixed-width piece ended.
        let cut = format!("{:<27}\nar", "Abschlagszahlung Strom Janu");
        let tx = transaction("Stadtwerke", &cut, -5_000);
        let text = transaction_text(&tx);
        assert!(text.contains("strom janu ar") && text.contains("strom januar"), "{text}");

        let tx = transaction("", "Miete     Januar", 0);
        assert_eq!(&*transaction_text(&tx), "miete januar\n0,00\n0.00");
    }

    #[test]
    fn an_amount_without_decimals_is_there_once() {
        let mut tx = transaction("a", "", 1_234);
        tx.amount = Money::from_minor(1_234, Currency::new("JPY").unwrap());
        assert_eq!(&*transaction_text(&tx), "a\n1234");
    }

    #[test]
    fn a_shared_name_is_shown_as_given_and_found_folded() {
        let name = SharedName::new("Groceries ›  Supermarket");
        assert_eq!(name.shown(), "Groceries ›  Supermarket");
        assert_eq!(&*name, "Groceries ›  Supermarket");
        assert_eq!(name.to_string(), "Groceries ›  Supermarket");
        assert!(name.contains("groceries › super"));
        assert!(!name.contains("Groceries"), "the needle is folded already");
    }
}
