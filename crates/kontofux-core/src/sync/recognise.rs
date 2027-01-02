/* sync/recognise.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Which entries of a batch are bookings the account has already, or had
//! until the user deleted them (the rules are in the documentation of
//! [`super`]). Four passes, each only over what the ones before left:
//! the batch's own keys ([`KnownKeys`]), a booking of another source the
//! same entry was taken for before ([`super::also_reported`]), the same
//! booking from another source ([`CrossSource`]), and bookings an earlier
//! version of Kontofux read differently ([`super::earlier`]).
//!
//! Recognising never reads what a bank says beyond the fields
//! (`Transaction::extras`), but for the last pass; the second reads the
//! app's own note there.

use std::collections::{HashMap, HashSet};

use super::also_reported::{AlsoReported, NotedBookings};
use super::earlier::{EarlierReading, TextLost};
use super::PLACEHOLDER_REFERENCES;
use crate::fingerprint::{FingerprintKey, TransactionFingerprint};
use crate::{Date, DismissedBooking, Money, Transaction, TransactionSource};

/// A booking an entry of a batch may turn out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Slot {
    /// The stored transaction at this index.
    Stored(usize),
    /// The deleted booking at this index.
    Dismissed(usize),
}

/// The bookings that match an entry equally well: never none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Found {
    One(Slot),
    Several(Vec<Slot>),
}

impl Found {
    fn add(&mut self, slot: Slot) {
        match self {
            Found::One(first) => *self = Found::Several(vec![*first, slot]),
            Found::Several(slots) => slots.push(slot),
        }
    }

    pub(super) fn of(slots: impl Iterator<Item = Slot>) -> Option<Found> {
        let mut found: Option<Found> = None;
        for slot in slots {
            match &mut found {
                Some(found) => found.add(slot),
                None => found = Some(Found::One(slot)),
            }
        }
        found
    }

    pub(super) fn slots(&self) -> &[Slot] {
        match self {
            Found::One(slot) => std::slice::from_ref(slot),
            Found::Several(slots) => slots,
        }
    }
}

/// What an entry of a batch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Entry {
    New,
    /// The account has the booking, or had it until the user deleted it; or
    /// it has the booking of another source the entry was taken for before
    /// ([`super::also_reported`]), which learns nothing from it: that may
    /// have been by its amount and day alone.
    Known,
    /// It is the stored transaction at `index`, and no other entry is, so
    /// that may learn from it; `text_lost`: an earlier version lost a part
    /// of its purpose.
    Is {
        index: usize,
        text_lost: bool,
    },
}

/// The bookings of one account: those stored, with their index, which
/// ascends, and those the user deleted.
pub(super) struct Bookings<'a> {
    pub stored: Vec<(usize, &'a Transaction)>,
    pub dismissed: Vec<&'a DismissedBooking>,
}

impl<'a> Bookings<'a> {
    /// The stored transaction with `index`.
    pub fn transaction(&self, index: usize) -> Option<&'a Transaction> {
        let at = self.stored.binary_search_by_key(&index, |(index, _)| *index).ok()?;
        self.stored.get(at).map(|(_, tx)| *tx)
    }
}

/// What [`recognise`] found.
#[derive(Debug)]
pub(super) struct Recognised {
    /// What each entry is.
    pub entries: Vec<Entry>,
    /// The stored transactions (by index) that an entry is or may be.
    pub stored: HashSet<usize>,
}

/// What each entry of `incoming` is among `bookings`; `earlier` if an
/// earlier version read some of them.
pub(super) fn recognise(
    bookings: &Bookings<'_>,
    incoming: &[Transaction],
    earlier: Option<&EarlierReading<'_>>,
) -> Recognised {
    let known = KnownKeys::of(bookings);
    let noted = NotedBookings::of(bookings);
    let noted: Vec<Option<Found>> = incoming.iter().map(|tx| noted.find(tx)).collect();
    let mut cross_source = CrossSource::new(bookings, incoming, &noted);
    let mut by_reference = vec![false; incoming.len()];
    let mut by_note = vec![false; incoming.len()];
    let mut found: Vec<Option<Found>> = incoming
        .iter()
        .zip(&mut by_reference)
        .zip(noted.into_iter().zip(&mut by_note))
        .map(|((tx, by_reference), (noted, by_note))| {
            let known = known.find(tx).and_then(|(found, by)| match (by, earlier) {
                (By::Fingerprint, Some(earlier)) => earlier.confirmed(bookings, found, tx),
                (by, _) => {
                    *by_reference = by == By::Reference;
                    Some(found)
                }
            });
            *by_note = known.is_none() && noted.is_some();
            known.or(noted).or_else(|| cross_source.claim(tx).map(Found::One))
        })
        .collect();
    let mut text_lost = vec![false; incoming.len()];
    // Bookings that an entry has by its texts, which another entry may be
    // as an earlier version read it: whose they are isn't clear.
    let mut unclear: HashSet<Slot> = HashSet::new();
    if let Some(earlier) = earlier {
        // A booking with a reference is recognised whatever its text.
        for ((found, entry), text_lost) in found.iter().zip(incoming).zip(&mut text_lost) {
            let Some(Found::One(Slot::Stored(index))) = found else { continue };
            let Some(tx) = bookings.transaction(*index) else { continue };
            let key = |tx: &Transaction| tx.provenance.fingerprint.map(|fingerprint| fingerprint.key);
            *text_lost = key(tx) != key(entry) && earlier.read_as(tx, entry) == Some(TextLost(true));
        }
        if found.iter().any(Option::is_none) {
            let taken: HashSet<Slot> = found.iter().flatten().flat_map(Found::slots).copied().collect();
            unclear = earlier.recognise(bookings, incoming, &taken, &mut found, &mut text_lost);
        }
    }
    let mut entries: HashMap<Slot, usize> = HashMap::new();
    for slot in found.iter().flatten().flat_map(Found::slots) {
        *entries.entry(*slot).or_default() += 1;
    }
    let stored = entries
        .keys()
        .filter_map(|slot| match slot {
            Slot::Stored(index) => Some(*index),
            Slot::Dismissed(_) => None,
        })
        .collect();
    let entries = found
        .into_iter()
        .zip(text_lost)
        .zip(by_reference.into_iter().zip(by_note))
        .map(|((found, text_lost), (by_reference, by_note))| match found {
            None => Entry::New,
            Some(_) if by_note => Entry::Known,
            Some(Found::One(slot @ Slot::Stored(index)))
                if entries.get(&slot) == Some(&1) && (by_reference || !unclear.contains(&slot)) =>
            {
                Entry::Is { index, text_lost }
            }
            Some(_) => Entry::Known,
        })
        .collect();
    Recognised { entries, stored }
}

/// Duplicate-detection keys of the stored transactions of one account, and
/// of the bookings the user deleted from it.
struct KnownKeys<'a> {
    stored: Keys<'a>,
    dismissed_booked: Keys<'a>,
    dismissed_pending: Keys<'a>,
}

impl<'a> KnownKeys<'a> {
    fn of(bookings: &Bookings<'a>) -> Self {
        let mut keys =
            Self { stored: Keys::default(), dismissed_booked: Keys::default(), dismissed_pending: Keys::default() };
        for (index, tx) in &bookings.stored {
            let provenance = &tx.provenance;
            let referenced = ReferencedBooking::of(tx);
            keys.stored.add(Slot::Stored(*index), provenance.bank_ref.as_deref(), referenced, provenance.fingerprint);
        }
        for (index, booking) in bookings.dismissed.iter().enumerate() {
            let referenced = ReferencedBooking::of_dismissed(booking);
            let keys = if booking.booked { &mut keys.dismissed_booked } else { &mut keys.dismissed_pending };
            keys.add(Slot::Dismissed(index), booking.bank_ref.as_deref(), referenced, booking.fingerprint);
        }
        keys
    }

    /// What `tx` is: stored already, or a deleted entry of its status.
    fn find(&self, tx: &Transaction) -> Option<(Found, By)> {
        let dismissed = if tx.status.is_booked() { &self.dismissed_booked } else { &self.dismissed_pending };
        self.stored.find(tx).or_else(|| dismissed.find(tx))
    }
}

/// What an entry was recognised by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    Reference,
    Fingerprint,
}

/// The keys of a set of bookings.
#[derive(Default)]
struct Keys<'a> {
    /// What each bank reference referred to.
    bank_refs: HashMap<&'a str, Vec<(Slot, ReferencedBooking)>>,
    /// Every booking with a fingerprint.
    fingerprints: HashMap<TransactionFingerprint, Found>,
    /// The bookings without a bank reference.
    unreferenced: HashMap<TransactionFingerprint, Found>,
}

impl<'a> Keys<'a> {
    fn add(
        &mut self,
        slot: Slot,
        bank_ref: Option<&'a str>,
        referenced: ReferencedBooking,
        fingerprint: Option<TransactionFingerprint>,
    ) {
        let add = |slots: &mut HashMap<TransactionFingerprint, Found>| {
            if let Some(fingerprint) = fingerprint {
                slots.entry(fingerprint).and_modify(|found| found.add(slot)).or_insert(Found::One(slot));
            }
        };
        match bank_ref {
            Some(bank_ref) => self.bank_refs.entry(bank_ref).or_default().push((slot, referenced)),
            None => add(&mut self.unreferenced),
        }
        add(&mut self.fingerprints);
    }

    /// Which of these bookings `tx` is: by its bank reference if a
    /// booking with it is the same booking, or else by its fingerprint —
    /// among all bookings if it has no reference, among those without one
    /// if its reference is unknown or refers to another booking (the same
    /// booking from a source that had no reference for it).
    fn find(&self, tx: &Transaction) -> Option<(Found, By)> {
        let fingerprint = tx.provenance.fingerprint;
        let by_fingerprint = |found: Option<&Found>| found.cloned().map(|found| (found, By::Fingerprint));
        match &tx.provenance.bank_ref {
            Some(bank_ref) => {
                let referred = self.bank_refs.get(bank_ref.as_str()).into_iter().flatten();
                let same = referred.filter(|(_, booking)| booking.is(tx)).map(|(slot, _)| *slot);
                let by_reference = Found::of(same).map(|found| (found, By::Reference));
                by_reference.or_else(|| by_fingerprint(self.unreferenced.get(&fingerprint?)))
            }
            None => by_fingerprint(self.fingerprints.get(&fingerprint?)),
        }
    }
}

/// What a stored transaction's bank reference referred to.
struct ReferencedBooking {
    booking_date: Date,
    amount: Money,
    /// The content the transaction arrived with (see `fingerprint`), even
    /// if the user has edited it since.
    original: Option<FingerprintKey>,
}

impl ReferencedBooking {
    fn of(tx: &Transaction) -> Self {
        Self { booking_date: tx.booking_date, amount: tx.amount, original: tx.provenance.fingerprint.map(|f| f.key) }
    }

    fn of_dismissed(booking: &DismissedBooking) -> Self {
        Self {
            booking_date: booking.booking_date,
            amount: booking.amount,
            original: booking.fingerprint.map(|f| f.key),
        }
    }

    /// Whether `incoming`, which has the same reference, is this booking:
    /// it has the same date and amount (the bank may correct the text), or
    /// the content this booking originally had (the user may have edited
    /// its date or amount).
    fn is(&self, incoming: &Transaction) -> bool {
        (self.booking_date == incoming.booking_date && self.amount == incoming.amount)
            || self.original.is_some_and(|key| incoming.provenance.fingerprint.is_some_and(|f| f.key == key))
    }
}

/// Where a transaction's bank reference comes from: references are only
/// comparable within one source.
fn reference_space(source: TransactionSource) -> Option<TransactionSource> {
    match source {
        TransactionSource::Manual => None,
        other => Some(other),
    }
}

/// A key under which a booking from one source may be recognised in
/// another: its date, its amount and something that identifies it further.
type CrossKey = (Date, Money, String);

/// How much a [`CrossKey`] says on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyStrength {
    /// Identifies the booking (end-to-end reference, long purpose) when no
    /// other booking on either side has the same key.
    Identifying,
    /// Names the counterparty only (IBAN, direct debit mandate): the same
    /// counterparty may be paid the same amount twice a day, so the key
    /// counts only where the booking is the only one of its date and
    /// amount on both sides.
    Supporting,
}

/// The keys under which a booking from one source may be recognised in
/// another (see the module documentation).
fn cross_source_keys(tx: &Transaction) -> Vec<(CrossKey, KeyStrength)> {
    keyed(tx.booking_date, tx.amount, cross_key_texts(tx))
}

/// The parts of a booking's [`CrossKey`]s after its date and amount, each
/// starting with its kind (`e2e:`, `txt:`, `iban:`, `mandate:`; see
/// [`key_strength`]). Kept with a [`DismissedBooking`].
pub(super) fn cross_key_texts(tx: &Transaction) -> Vec<String> {
    let mut texts = Vec::with_capacity(4);
    let reference = tx
        .end_to_end_reference
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty() && !PLACEHOLDER_REFERENCES.iter().any(|p| r.eq_ignore_ascii_case(p)));
    if let Some(reference) = reference {
        texts.push(format!("e2e:{reference}"));
    }
    let text: String = tx.purpose.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    // Too short a text (e.g. "Miete") says too little to merge on.
    if text.chars().count() >= 12 {
        texts.push(format!("txt:{text}"));
    }
    let compact = |value: Option<&str>| -> Option<String> {
        let compact: String = value?.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_uppercase).collect();
        (!compact.is_empty()).then_some(compact)
    };
    if let Some(iban) = compact(tx.counterparty_iban.as_deref()) {
        texts.push(format!("iban:{iban}"));
    }
    if let (Some(creditor), Some(mandate)) =
        (compact(tx.creditor_id.as_deref()), compact(tx.mandate_reference.as_deref()))
    {
        texts.push(format!("mandate:{creditor}/{mandate}"));
    }
    texts
}

/// How much a key text (see [`cross_key_texts`]) says: references and
/// texts identify, counterparty details only support.
fn key_strength(text: &str) -> KeyStrength {
    if text.starts_with("iban:") || text.starts_with("mandate:") {
        KeyStrength::Supporting
    } else {
        KeyStrength::Identifying
    }
}

fn keyed(booking_date: Date, amount: Money, texts: Vec<String>) -> Vec<(CrossKey, KeyStrength)> {
    texts
        .into_iter()
        .map(|text| {
            let strength = key_strength(&text);
            ((booking_date, amount, text), strength)
        })
        .collect()
}

/// A booking that a booked entry from another source may turn out to be:
/// a stored one, or one the user deleted.
struct CrossCandidate<'a> {
    slot: Slot,
    referenced: ReferencedBooking,
    fingerprint: Option<TransactionFingerprint>,
    bank_ref: Option<&'a str>,
    space: Option<TransactionSource>,
    keys: Vec<(CrossKey, KeyStrength)>,
    /// How another source reports it, if that is known.
    also: Option<AlsoReported>,
}

impl<'a> CrossCandidate<'a> {
    fn stored(index: usize, tx: &'a Transaction) -> Self {
        Self {
            slot: Slot::Stored(index),
            referenced: ReferencedBooking::of(tx),
            fingerprint: tx.provenance.fingerprint,
            bank_ref: tx.provenance.bank_ref.as_deref(),
            space: reference_space(tx.provenance.source),
            keys: cross_source_keys(tx),
            also: AlsoReported::noted_on(tx),
        }
    }

    fn dismissed(index: usize, booking: &'a DismissedBooking) -> Self {
        Self {
            slot: Slot::Dismissed(index),
            referenced: ReferencedBooking::of_dismissed(booking),
            fingerprint: booking.fingerprint,
            bank_ref: booking.bank_ref.as_deref(),
            space: reference_space(booking.source),
            keys: keyed(booking.booking_date, booking.amount, booking.cross_keys.clone()),
            also: AlsoReported::noted_on_deleted(booking),
        }
    }
}

/// Recognises booked entries from another source, see the module
/// documentation. Conservative: a key only counts when both sides have it
/// exactly once.
struct CrossSource {
    /// Key → indices into `stored` of booked transactions with that key.
    stored_keys: HashMap<CrossKey, Vec<usize>>,
    /// Each stored candidate, its source, and whether it was claimed.
    stored: Vec<(Slot, Option<TransactionSource>, bool)>,
    /// The candidates (by index into `stored`) of which it is known how
    /// another source reports them, and on which day.
    also: HashMap<usize, AlsoReported>,
    /// How often each key occurs among the batch's booked entries.
    incoming_keys: HashMap<CrossKey, usize>,
    /// How many stored bookings (of any source) have each date and amount.
    stored_bookings: HashMap<(Date, Money), usize>,
    /// How many of the batch's booked entries have each date and amount.
    incoming_bookings: HashMap<(Date, Money), usize>,
}

impl CrossSource {
    /// Of `bookings`, only booked ones count; `noted` are those entries of
    /// the batch were taken for before.
    fn new(bookings: &Bookings<'_>, incoming: &[Transaction], noted: &[Option<Found>]) -> Self {
        // Stored bookings an entry of the batch recognises by its own keys
        // (as `KnownKeys` does) or was taken for before are taken: they
        // still count when judging whether a key is unique, but can't
        // absorb another entry.
        let noted: HashSet<Slot> = noted.iter().flatten().flat_map(Found::slots).copied().collect();
        let mut incoming_refs: HashMap<&str, Vec<&Transaction>> = HashMap::new();
        for tx in incoming {
            if let Some(bank_ref) = tx.provenance.bank_ref.as_deref() {
                incoming_refs.entry(bank_ref).or_default().push(tx);
            }
        }
        let fingerprints = |unreferenced_only: bool| -> HashSet<TransactionFingerprint> {
            incoming
                .iter()
                .filter(|tx| !unreferenced_only || tx.provenance.bank_ref.is_none())
                .filter_map(|tx| tx.provenance.fingerprint)
                .collect()
        };
        let (all_fingerprints, unreferenced_fingerprints) = (fingerprints(false), fingerprints(true));
        let mut cross = Self {
            stored_keys: HashMap::new(),
            stored: Vec::new(),
            also: HashMap::new(),
            incoming_keys: HashMap::new(),
            stored_bookings: HashMap::new(),
            incoming_bookings: HashMap::new(),
        };
        let stored = bookings.stored.iter().filter(|(_, tx)| tx.status.is_booked());
        let dismissed = bookings.dismissed.iter().enumerate().filter(|(_, booking)| booking.booked);
        let candidates = stored
            .map(|(index, tx)| CrossCandidate::stored(*index, tx))
            .chain(dismissed.map(|(index, booking)| CrossCandidate::dismissed(index, booking)));
        for candidate in candidates {
            let referenced = &candidate.referenced;
            *cross.stored_bookings.entry((referenced.booking_date, referenced.amount)).or_default() += 1;
            let Some(fingerprint) = candidate.fingerprint else {
                continue;
            };
            let Some(space) = candidate.space else {
                continue;
            };
            let taken = match candidate.bank_ref {
                // A reused reference alone doesn't take it (see `KnownKeys`).
                Some(bank_ref) => {
                    incoming_refs.get(bank_ref).is_some_and(|txs| txs.iter().any(|t| referenced.is(t)))
                        || unreferenced_fingerprints.contains(&fingerprint)
                }
                None => all_fingerprints.contains(&fingerprint),
            };
            let index = cross.stored.len();
            cross.stored.push((candidate.slot, Some(space), taken || noted.contains(&candidate.slot)));
            if let Some(also) = candidate.also {
                cross.also.insert(index, also);
            }
            for (key, _) in candidate.keys {
                cross.stored_keys.entry(key).or_default().push(index);
            }
        }
        for tx in incoming.iter().filter(|tx| tx.status.is_booked()) {
            *cross.incoming_bookings.entry((tx.booking_date, tx.amount)).or_default() += 1;
            for (key, _) in cross_source_keys(tx) {
                *cross.incoming_keys.entry(key).or_default() += 1;
            }
        }
        cross
    }

    /// The booking from another source that `tx` is; claims it.
    fn claim(&mut self, tx: &Transaction) -> Option<Slot> {
        if !tx.status.is_booked() {
            return None;
        }
        let space = reference_space(tx.provenance.source);
        let day_and_amount = (tx.booking_date, tx.amount);
        let only_booking_of_its_kind = self.stored_bookings.get(&day_and_amount) == Some(&1)
            && self.incoming_bookings.get(&day_and_amount) == Some(&1);
        for (key, strength) in cross_source_keys(tx) {
            if strength == KeyStrength::Supporting && !only_booking_of_its_kind {
                continue;
            }
            if self.incoming_keys.get(&key) != Some(&1) {
                continue;
            }
            let Some([index]) = self.stored_keys.get(&key).map(Vec::as_slice) else {
                continue;
            };
            // One this source reported on another day already: that entry is
            // it, also where this batch doesn't reach back to that day.
            if self
                .also
                .get(index)
                .is_some_and(|also| also.source() == tx.provenance.source && also.day != tx.booking_date)
            {
                continue;
            }
            let (slot, stored_space, claimed) = &mut self.stored[*index];
            if !*claimed && *stored_space != space {
                *claimed = true;
                return Some(*slot);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests;
