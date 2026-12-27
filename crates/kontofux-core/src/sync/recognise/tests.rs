/* sync/recognise/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What is recognised by a batch's own keys and across sources is what
//! Kontofux 0.0.2 recognised: users' databases depend on it.

use std::collections::HashSet;

use super::super::prepare;
use super::*;
use crate::{BookingStatus, Currency, ImportFormat, TransactionProvenance};

/// A stored or deleted booking as 0.0.2's rules see it.
struct Old {
    deleted: bool,
    booked: bool,
    date: Date,
    amount: Money,
    bank_ref: Option<String>,
    fingerprint: Option<TransactionFingerprint>,
    source: TransactionSource,
    texts: Vec<String>,
}

impl Old {
    fn stored(tx: &Transaction) -> Self {
        Old {
            deleted: false,
            booked: tx.status.is_booked(),
            date: tx.booking_date,
            amount: tx.amount,
            bank_ref: tx.provenance.bank_ref.clone(),
            fingerprint: tx.provenance.fingerprint,
            source: tx.provenance.source,
            texts: cross_key_texts(tx),
        }
    }

    fn deleted(booking: &DismissedBooking) -> Self {
        Old {
            deleted: true,
            booked: booking.booked,
            date: booking.booking_date,
            amount: booking.amount,
            bank_ref: booking.bank_ref.clone(),
            fingerprint: booking.fingerprint,
            source: booking.source,
            texts: booking.cross_keys.clone(),
        }
    }

    /// "The same booking date and amount, or the same original content."
    fn is(&self, tx: &Transaction) -> bool {
        (self.date, self.amount) == (tx.booking_date, tx.amount)
            || self.fingerprint.is_some_and(|f| tx.provenance.fingerprint.is_some_and(|g| f.key == g.key))
    }

    fn has_the_key_of(&self, tx: &Transaction, unreferenced_only: bool) -> bool {
        self.fingerprint.is_some()
            && self.fingerprint == tx.provenance.fingerprint
            && !(unreferenced_only && self.bank_ref.is_some())
    }
}

/// The rules of 0.0.2 as its documentation has them, written without the
/// indices of the real ones: which of `incoming` are `old` bookings.
fn recognised_by_0_0_2(old: &[Old], incoming: &[Transaction]) -> Vec<bool> {
    let booked_incoming = || incoming.iter().filter(|tx| tx.status.is_booked());
    let mut claimed: HashSet<usize> = HashSet::new();
    let of_day = |date, amount| {
        let stored = old.iter().filter(|old| old.booked && (old.date, old.amount) == (date, amount)).count();
        let listed = booked_incoming().filter(|tx| (tx.booking_date, tx.amount) == (date, amount)).count();
        (stored, listed)
    };
    incoming
        .iter()
        .map(|tx| {
            let candidates = old.iter().filter(|old| !old.deleted || old.booked == tx.status.is_booked());
            let reference = tx.provenance.bank_ref.as_deref();
            let known = candidates.clone().any(|old| {
                (reference.is_some() && old.bank_ref.as_deref() == reference && old.is(tx))
                    || old.has_the_key_of(tx, reference.is_some())
            });
            if known || !tx.status.is_booked() {
                return known;
            }
            let only_one = of_day(tx.booking_date, tx.amount) == (1, 1);
            cross_key_texts(tx).iter().any(|text| {
                let supporting = text.starts_with("iban:") || text.starts_with("mandate:");
                let same = |date, amount| (date, amount) == (tx.booking_date, tx.amount);
                let listed = booked_incoming()
                    .filter(|tx| same(tx.booking_date, tx.amount) && cross_key_texts(tx).contains(text));
                let stored: Vec<usize> = (0..old.len())
                    .filter(|&index| {
                        let old = &old[index];
                        old.booked
                            && old.fingerprint.is_some()
                            && old.source != TransactionSource::Manual
                            && same(old.date, old.amount)
                            && old.texts.contains(text)
                    })
                    .collect();
                let [only] = stored[..] else { return false };
                let taken = incoming.iter().any(|other| match &old[only].bank_ref {
                    Some(own) => {
                        (other.provenance.bank_ref.as_ref() == Some(own) && old[only].is(other))
                            || (other.provenance.bank_ref.is_none() && old[only].has_the_key_of(other, false))
                    }
                    None => old[only].has_the_key_of(other, false),
                });
                let claims = (!supporting || only_one)
                    && listed.count() == 1
                    && !taken
                    && old[only].source != tx.provenance.source
                    && !claimed.contains(&only);
                if claims {
                    claimed.insert(only);
                }
                claims
            })
        })
        .collect()
}

/// Deterministic pseudo-random choices.
struct Choices(u64);

impl Choices {
    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        from[usize::try_from((self.0 >> 33) % from.len() as u64).unwrap()]
    }

    /// A booking of few possible ones, so that many have something in
    /// common.
    fn booking(&mut self, source: TransactionSource) -> Transaction {
        let text = |text: Option<&str>| text.map(str::to_owned);
        Transaction {
            counterparty: self.pick(&["", "Shop", "SHOP GmbH"]).into(),
            purpose: self.pick(&["", "Rent", "Invoice 4711 of May", "Invoice 4711\nof May"]).into(),
            amount: Money::from_minor(self.pick(&[-100, -100, 250]), Currency::EUR),
            booking_date: Date::new(2026, 5, self.pick(&[4, 4, 5])).unwrap(),
            status: self.pick(&[BookingStatus::Booked, BookingStatus::Booked, BookingStatus::Pending]),
            end_to_end_reference: text(self.pick(&[None, None, Some("E-1"), Some("NOTPROVIDED")])),
            counterparty_iban: text(self.pick(&[None, None, Some("DE1"), Some("de 2")])),
            creditor_id: text(self.pick(&[None, Some("C-1")])),
            mandate_reference: text(self.pick(&[None, Some("M-1")])),
            provenance: TransactionProvenance {
                source,
                bank_ref: text(self.pick(&[None, None, Some("R-1"), Some("R-2"), Some("R-3"), Some("NONREF")])),
                ..TransactionProvenance::default()
            },
            ..Transaction::default()
        }
    }

    fn batch(&mut self) -> Vec<Transaction> {
        let source = self.pick(&[
            TransactionSource::BankSync { connection_id: 1 },
            TransactionSource::FileImport(ImportFormat::Camt),
            TransactionSource::FileImport(ImportFormat::Mt940),
        ]);
        let count = self.pick(&[1, 2, 3, 5, 8]);
        let mut batch: Vec<Transaction> = (0..count).map(|_| self.booking(source)).collect();
        prepare(&mut batch, 1);
        batch
    }
}

#[test]
fn the_same_bookings_are_recognised_as_by_0_0_2() {
    let mut choices = Choices(4711);
    let (mut recognised, mut new) = (0, 0);
    for _ in 0..4_000 {
        let mut database = crate::Database::default();
        for _ in 0..choices.pick(&[1, 2]) {
            database.transactions.extend(choices.batch());
        }
        let ids = 1u64..;
        for (tx, id) in database.transactions.filter_mut(|_| true).zip(ids) {
            tx.id = id;
            // The user edited some, and some are manual ones.
            match choices.pick(&[0, 0, 0, 0, 1, 2]) {
                1 => (tx.purpose, tx.amount) = ("Edited".into(), Money::from_minor(250, Currency::EUR)),
                2 => tx.provenance = TransactionProvenance::default(),
                _ => {}
            }
        }
        let delete: HashSet<u64> = database.transactions.iter().map(|tx| tx.id).filter(|id| id % 4 == 3).collect();
        database.remove_transactions(&delete).unwrap();
        let incoming = choices.batch();

        let bookings = Bookings {
            stored: database.transactions.iter().enumerate().collect(),
            dismissed: database.dismissed_bookings.iter().collect(),
        };
        let entries = recognise(&bookings, &incoming, None).entries;

        let stored = database.transactions.iter().map(Old::stored);
        let old: Vec<Old> = stored.chain(database.dismissed_bookings.iter().map(Old::deleted)).collect();
        let known: Vec<bool> = entries.iter().map(|entry| *entry != Entry::New).collect();
        assert_eq!(known, recognised_by_0_0_2(&old, &incoming), "{:#?} {incoming:#?}", database.transactions);
        recognised += known.iter().filter(|known| **known).count();
        new += known.iter().filter(|known| !**known).count();
    }
    assert!(recognised > 2_000 && new > 2_000, "{recognised} recognised, {new} new");
}

fn bookings(stored: &[Transaction]) -> Bookings<'_> {
    Bookings { stored: stored.iter().enumerate().collect(), dismissed: Vec::new() }
}

/// Only a transaction that one entry alone is learns from it.
#[test]
fn what_an_entry_is_is_only_said_where_it_is_clear() {
    let mut choices = Choices(1);
    let source = TransactionSource::BankSync { connection_id: 1 };
    let mut stored = vec![choices.booking(source)];
    stored[0].status = BookingStatus::Booked;
    stored[0].provenance.bank_ref = Some("R-1".into());
    prepare(&mut stored, 1);
    let once = stored.clone();
    let is = Entry::Is { index: 0, text_lost: false };
    assert_eq!(recognise(&bookings(&once), &once, None).entries, [is]);

    // The same booking twice in the batch, once by its reference, once by
    // its content.
    let mut twice = vec![once[0].clone(), once[0].clone()];
    twice[1].provenance.bank_ref = None;
    assert_eq!(recognise(&bookings(&once), &twice, None).entries, [Entry::Known; 2]);

    // Stored twice.
    let two = [once[0].clone(), once[0].clone()];
    assert_eq!(recognise(&bookings(&two), &once, None).entries, [Entry::Known]);
}
