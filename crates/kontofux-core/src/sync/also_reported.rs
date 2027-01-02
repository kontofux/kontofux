/* sync/also_reported.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a bank connection calls a booking the account has from another
//! source: noted on the stored booking ([`keys::ALSO_REPORTED_AS`]) when
//! an entry of a sync was taken for it and left out.
//!
//! Such an entry was matched by what surrounds it (`super::overlap`: the
//! only one of its amount near the only such booking) or by a key that
//! counts only while it is unique (`super::recognise`). Every later sync
//! reads the last days again, in other surroundings: at the edge of its
//! range, beside a new payment of the same amount, or when the comparison
//! with the earlier source is over. The note makes the entry the same
//! booking then too, by the rules a sync recognises its own bookings by
//! (its reference, or its content), and nothing else: another entry of
//! that amount is new.
//!
//! A booking has one note, of the connection that last reported it. A
//! deleted booking keeps it, so that the other source's copy stays away
//! as well ([`crate::DismissedBooking::cross_keys`]). It is no more than
//! that: without it (an older version of Kontofux wrote the file) an entry
//! is judged anew, and at worst stored a second time, never lost.

use std::collections::HashMap;

use super::recognise::{Bookings, Found, Slot};
use crate::extras::keys;
use crate::fingerprint::normalize_text;
use crate::{Date, DismissedBooking, Money, Transaction, TransactionFingerprint, TransactionSource};

/// The start of the note among a deleted booking's cross-source keys; no
/// key of an entry has it.
const PREFIX: &str = "also:";

/// A booking as a bank connection reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AlsoReported {
    connection_id: u64,
    /// The booking date there.
    pub(super) day: Date,
    fingerprint: TransactionFingerprint,
    bank_ref: Option<String>,
    /// Who the counterparty is there; only to show.
    counterparty: Option<String>,
}

/// How a bank connection reports a booking the account has from another
/// source, for showing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlsoReportedAs {
    /// The booking date there.
    pub day: Date,
    /// In the bank's words (untrusted text), if it names one.
    pub counterparty: Option<String>,
}

/// How a bank connection reports `tx`, if an entry of a sync was left out as
/// this booking.
pub fn also_reported(tx: &Transaction) -> Option<AlsoReportedAs> {
    AlsoReported::noted_on(tx).map(|noted| AlsoReportedAs { day: noted.day, counterparty: noted.counterparty })
}

impl AlsoReported {
    /// How `entry`, of a batch ready for merging, is reported; `None` for
    /// one that isn't a bank sync's booking.
    fn of(entry: &Transaction) -> Option<Self> {
        let TransactionSource::BankSync { connection_id } = entry.provenance.source else { return None };
        Some(Self {
            connection_id,
            day: entry.booking_date,
            fingerprint: entry.provenance.fingerprint.filter(|_| entry.status.is_booked())?,
            // One line each, as they are written.
            bank_ref: entry.provenance.bank_ref.as_deref().map(|reference| reference.replace('\n', " ")),
            counterparty: Some(normalize_text(&entry.counterparty)).filter(|name| !name.is_empty()),
        })
    }

    /// The note on `stored`, if it has one.
    pub(super) fn noted_on(stored: &Transaction) -> Option<Self> {
        Self::read(stored.extras.text(keys::ALSO_REPORTED_AS)?)
    }

    /// The note on the deleted `booking`, if it has one.
    pub(super) fn noted_on_deleted(booking: &DismissedBooking) -> Option<Self> {
        booking.cross_keys.iter().find_map(|text| text.strip_prefix(PREFIX)).and_then(Self::read)
    }

    /// The source that reports it so.
    pub(super) fn source(&self) -> TransactionSource {
        TransactionSource::BankSync { connection_id: self.connection_id }
    }

    /// `<connection> <day> <fingerprint>[ <bank reference>]`, and the
    /// counterparty on a line of its own.
    fn written(&self) -> String {
        let reference = self.bank_ref.as_deref().map(|reference| format!(" {reference}")).unwrap_or_default();
        let name = self.counterparty.as_deref().map(|name| format!("\n{name}")).unwrap_or_default();
        format!("{} {} {}{reference}{name}", self.connection_id, self.day, self.fingerprint)
    }

    /// Reads [`Self::written`]; `None` for anything else.
    fn read(text: &str) -> Option<Self> {
        let (note, counterparty) = match text.split_once('\n') {
            Some((note, counterparty)) => (note, Some(counterparty.to_owned())),
            None => (text, None),
        };
        let mut parts = note.splitn(4, ' ');
        Some(Self {
            connection_id: parts.next()?.parse().ok()?,
            day: Date::parse_iso(parts.next()?)?,
            fingerprint: TransactionFingerprint::parse(parts.next()?)?,
            bank_ref: parts.next().map(str::to_owned),
            counterparty,
        })
    }

    /// Whether `entry` is the booking so reported, whose amount is `amount`
    /// (the user may have changed it): like a sync recognises a booking of
    /// its own (`super::recognise`), so also through another connection. A
    /// connection removed and set up again is a new one.
    fn is(&self, amount: Money, entry: &Self, entry_amount: Money) -> bool {
        match (&self.bank_ref, &entry.bank_ref) {
            (Some(noted), Some(reference)) => {
                let same = (self.day, amount) == (entry.day, entry_amount);
                noted == reference && (same || self.fingerprint.key == entry.fingerprint.key)
            }
            _ => self.fingerprint == entry.fingerprint,
        }
    }
}

/// `stored`, a booking of another source, with the note that `entry` is
/// how a bank connection reports it; `None` if it has that note, or they
/// are no such bookings.
pub(super) fn noted(stored: &Transaction, entry: &Transaction) -> Option<Transaction> {
    let reported = AlsoReported::of(entry)?;
    let same_source = stored.provenance.source == entry.provenance.source;
    if !stored.status.is_booked() || same_source || AlsoReported::noted_on(stored).as_ref() == Some(&reported) {
        return None;
    }
    let mut extras = stored.extras.edit();
    extras.text(keys::ALSO_REPORTED_AS, reported.written().as_str());
    Some(Transaction { extras: extras.build(), ..stored.clone() })
}

/// The note on `tx` for its deletion ([`crate::DismissedBooking::cross_keys`]).
pub(super) fn deleted_note(tx: &Transaction) -> Option<String> {
    Some(format!("{PREFIX}{}", AlsoReported::noted_on(tx)?.written()))
}

/// The noted bookings of an account, by what their entries look like.
#[derive(Default)]
pub(super) struct NotedBookings {
    bookings: Vec<(Slot, Money, AlsoReported)>,
    /// Indices into `bookings`.
    by_reference: HashMap<String, Vec<usize>>,
    by_fingerprint: HashMap<TransactionFingerprint, Vec<usize>>,
}

impl NotedBookings {
    pub(super) fn of(bookings: &Bookings<'_>) -> Self {
        let stored = bookings.stored.iter().filter_map(|(index, tx)| {
            Some((Slot::Stored(*index), tx.amount, AlsoReported::noted_on(tx).filter(|_| tx.status.is_booked())?))
        });
        let deleted = bookings.dismissed.iter().enumerate().filter_map(|(index, booking)| {
            Some((Slot::Dismissed(index), booking.amount, AlsoReported::noted_on_deleted(booking)?))
        });
        let mut noted = Self::default();
        for (slot, amount, reported) in stored.chain(deleted) {
            let index = noted.bookings.len();
            if let Some(reference) = &reported.bank_ref {
                noted.by_reference.entry(reference.clone()).or_default().push(index);
            }
            noted.by_fingerprint.entry(reported.fingerprint).or_default().push(index);
            noted.bookings.push((slot, amount, reported));
        }
        noted
    }

    /// The booking of another source that `entry` was taken for before.
    pub(super) fn find(&self, entry: &Transaction) -> Option<Found> {
        if self.bookings.is_empty() {
            return None;
        }
        let reported = AlsoReported::of(entry)?;
        let by_reference = reported.bank_ref.as_ref().and_then(|reference| self.by_reference.get(reference));
        let by_fingerprint = self.by_fingerprint.get(&reported.fingerprint);
        // By its reference first, as for a connection's own bookings.
        [by_reference, by_fingerprint].into_iter().flatten().find_map(|indices| {
            let bookings = indices.iter().map(|&index| &self.bookings[index]);
            Found::of(bookings.filter(|(_, amount, noted)| noted.is(*amount, &reported, entry.amount)).map(|b| b.0))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BookingStatus, Currency, TransactionProvenance};

    fn entry(day: u32, minor: i64, bank_ref: Option<&str>, connection_id: u64) -> Transaction {
        let mut tx = Transaction {
            counterparty: "Shop".into(),
            amount: Money::from_minor(minor, Currency::EUR),
            booking_date: Date::new(2026, 5, day).unwrap(),
            provenance: TransactionProvenance {
                source: TransactionSource::BankSync { connection_id },
                bank_ref: bank_ref.map(Into::into),
                ..TransactionProvenance::default()
            },
            ..Transaction::default()
        };
        tx.provenance.fingerprint = Some(TransactionFingerprint { key: tx.fingerprint_key(), occurrence: 0 });
        tx
    }

    /// Whether `again` is the booking noted as `first`.
    fn is_found(first: &Transaction, again: &Transaction) -> bool {
        let stored = noted(&entry(7, -500, Some("OTHER"), 1), first).unwrap();
        let bookings = Bookings { stored: vec![(4, &stored)], dismissed: Vec::new() };
        let found = NotedBookings::of(&bookings).find(again);
        assert!(found.iter().all(|found| found.slots() == [Slot::Stored(4)]));
        found.is_some()
    }

    #[test]
    fn a_note_is_read_back_and_anything_else_is_none() {
        for reference in [None, Some("B1"), Some("with two  spaces "), Some("two\nlines")] {
            for name in ["", " Shop\n12 ", "1 2 3 4 5"] {
                let named = Transaction { counterparty: name.into(), ..entry(8, -500, reference, 2) };
                let reported = AlsoReported::of(&named).unwrap();
                assert_eq!(AlsoReported::read(&reported.written()), Some(reported));
            }
        }
        let key = "fp1:00112233445566778899aabbccddeeff";
        assert!(AlsoReported::read(&format!("2 2026-05-08 {key}#0")).is_some());
        for text in
            ["", "2", "2 2026-05-08", "x 2026-05-08 K#0", "2 2026-02-30 K#0", "2 2026-05-08 K", "2 2026-05-08 K#x"]
        {
            assert_eq!(AlsoReported::read(&text.replace('K', key)), None, "{text:?}");
        }
    }

    #[test]
    fn an_entry_is_the_noted_booking_by_its_reference_or_its_content() {
        let first = entry(8, -500, Some("B1"), 2);
        let corrected = |tx: Transaction| {
            let mut tx = Transaction { purpose: "corrected by the bank".into(), ..tx };
            tx.provenance.fingerprint = Some(TransactionFingerprint { key: tx.fingerprint_key(), occurrence: 0 });
            tx
        };
        assert!(is_found(&first, &first));
        assert!(is_found(&first, &corrected(first.clone())), "the same reference, day and amount");
        assert!(!is_found(&first, &entry(9, -500, Some("B1"), 2)), "a reference used again");
        assert!(!is_found(&first, &entry(8, -500, Some("B2"), 2)), "another booking of the day");
        assert!(is_found(&first, &entry(8, -500, None, 2)), "a reference given twice in a batch counts as none");
        assert!(is_found(&first, &entry(8, -500, Some("B1"), 3)), "the connection was set up again");
        assert!(!is_found(&first, &entry(8, -501, Some("B1"), 3)), "another booking there");
        let unreferenced = entry(8, -500, None, 2);
        assert!(is_found(&unreferenced, &unreferenced));
        assert!(!is_found(&unreferenced, &corrected(unreferenced.clone())));
        let mut second = unreferenced.clone();
        second.provenance.fingerprint.as_mut().unwrap().occurrence = 1;
        assert!(!is_found(&unreferenced, &second), "a second one like it");
    }

    #[test]
    fn only_a_bank_sync_s_booking_is_noted_on_another_source_s() {
        let stored = entry(7, -500, None, 1);
        let pending = Transaction { status: BookingStatus::Pending, ..entry(8, -500, None, 2) };
        let mut from_file = entry(8, -500, None, 2);
        from_file.provenance.source = TransactionSource::FileImport(crate::ImportFormat::Camt);
        for other in [pending, from_file, entry(8, -500, None, 1)] {
            assert_eq!(noted(&stored, &other), None);
        }
        let announced = Transaction { status: BookingStatus::Pending, ..stored.clone() };
        assert_eq!(noted(&announced, &entry(8, -500, None, 2)), None);
        let first = noted(&stored, &entry(8, -500, None, 2)).unwrap();
        assert_eq!(noted(&first, &entry(8, -500, None, 2)), None, "nothing to change");
        let shown = also_reported(&first).unwrap();
        assert_eq!((shown.day.day(), shown.counterparty.as_deref()), (8, Some("Shop")));
        assert_eq!(also_reported(&stored), None);
        let latest = noted(&first, &entry(6, -500, None, 3)).unwrap();
        assert_eq!(AlsoReported::noted_on(&latest).map(|noted| noted.connection_id), Some(3), "the latest counts");
        assert_eq!(Transaction { extras: stored.extras.clone(), ..latest }, stored, "nothing else changes");
    }
}
