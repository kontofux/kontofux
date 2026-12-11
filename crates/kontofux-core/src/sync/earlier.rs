/* sync/earlier.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Bookings that Kontofux 0.0.1 or 0.0.2 stored and the bank (or a file)
//! reports again.
//!
//! The statement readers of those versions read some texts differently from
//! today's, so a booking without a usable bank reference, which is
//! recognised by its texts, would come in a second time:
//!
//! - MT940: text behind `IBAN+` or `BIC+` was lost, together with the IBAN
//!   or BIC, and text behind `PURP+` was taken for a part of the purpose
//!   code. It is a piece of the purpose now.
//! - camt: where a booking names only the account's own side, that was the
//!   counterparty; now there is none. Where it names only the other side in
//!   the place of the own one, or a bank as the payee, there was no name.
//!   Where the own side is identified by an IBAN in another element, that
//!   side was the counterparty instead of the other one.
//!
//! So, for an entry that nothing else recognises, this works out what those
//! versions would have read of it ([`EarlierReading::readings`]) and looks
//! for a booking with the fingerprint of that. A fingerprint holds the date,
//! the amount, the counterparty and the purpose as they were read, also if
//! the user changed or deleted the booking since. What isn't in it must
//! agree as well: the status, the end-to-end reference and the mandate, the
//! account of the counterparty, the purpose code, and the bank's references
//! if both have one.
//!
//! It is strict, as a booking taken for another one is lost, while one that
//! comes in twice is visible:
//!
//! - Only a transaction stored by such a version counts. Opening a database
//!   of theirs notes the highest id they gave ([`mark`],
//!   `keys::READ_EARLIER_THROUGH`); an account without the note, such as
//!   every new one, has no part in any of this. (Deleted bookings have no
//!   id: those of a noted account all count.)
//! - Each booking is taken for one entry at most: two equal payments of a
//!   day stay two, and a third is new.
//!
//! What can still go wrong: a booking comes in twice if, besides being read
//! differently, it lacks a reference and the user's account has no name or
//! IBAN to compare the own side with. And two bookings of the same day,
//! amount, counterparty and references can't be told apart if all that
//! distinguished them was the lost text: if only one of them was stored, the
//! first one listed is taken for it.

use std::collections::{HashMap, HashSet};

use super::recognise::{cross_key_texts, Bookings, Found, Slot};
use crate::extras::keys;
use crate::fingerprint::FingerprintKey;
use crate::sepa::normalize_iban;
use crate::{Account, Database, DismissedBooking, ImportFormat, Transaction, TransactionSource};

/// The most pieces of a purpose that may have been lost or glued: one
/// behind each of `IBAN+`, `BIC+` and `PURP+`.
const MAX_LOST_PIECES: usize = 3;
/// The most pieces of a purpose tried: an MT940 has at most 14 subfields
/// for them.
const MAX_PIECES: usize = 14;

/// How earlier versions read the bookings of one account.
pub(super) struct EarlierReading<'a> {
    /// The highest id they gave a transaction.
    through: u64,
    holder: Option<&'a str>,
    /// Without spaces, upper case.
    iban: Option<String>,
}

/// Whether an earlier version lost a part of a booking's purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TextLost(pub bool);

/// What an earlier version may have read of an entry.
struct Reading {
    key: FingerprintKey,
    /// What it had as the purpose code, where that isn't the entry's.
    purpose_code: Option<String>,
    /// It took the account's own side for the counterparty.
    own_side: bool,
    /// It lacked a part of the purpose.
    text_lost: bool,
}

/// What is known of a booking besides its fingerprint.
struct Stored<'a> {
    booked: bool,
    bank_ref: Option<&'a str>,
    /// See [`cross_key_texts`].
    texts: Vec<String>,
    /// `None`: not known.
    purpose_code: Option<Option<&'a str>>,
}

impl<'a> Stored<'a> {
    fn transaction(tx: &'a Transaction) -> Self {
        Stored {
            booked: tx.status.is_booked(),
            bank_ref: tx.provenance.bank_ref.as_deref(),
            texts: cross_key_texts(tx),
            purpose_code: Some(tx.purpose_code.as_deref()),
        }
    }

    fn dismissed(booking: &'a DismissedBooking) -> Self {
        Stored {
            booked: booking.booked,
            bank_ref: booking.bank_ref.as_deref(),
            texts: booking.cross_keys.clone(),
            purpose_code: None,
        }
    }
}

/// The text of the kind `prefix` (`e2e:`, …) among `texts`.
fn text_of<'a>(texts: &'a [String], prefix: &str) -> Option<&'a str> {
    texts.iter().find_map(|text| text.strip_prefix(prefix))
}

fn without_spaces(text: &str) -> String {
    text.chars().filter(|character| !character.is_whitespace()).collect()
}

impl<'a> EarlierReading<'a> {
    /// `None` if no earlier version stored a booking of `account`.
    pub fn of(account: &'a Account) -> Option<Self> {
        let through = account.extras.get(keys::READ_EARLIER_THROUGH)?;
        Some(EarlierReading {
            through: u64::try_from(through).ok()?,
            holder: account.owner.as_deref().map(str::trim).filter(|owner| !owner.is_empty()),
            iban: account.iban.as_deref().map(normalize_iban).filter(|iban| !iban.is_empty()),
        })
    }

    /// Whether an earlier version stored `tx`.
    fn stored(&self, tx: &Transaction) -> bool {
        tx.id <= self.through && tx.provenance.source != TransactionSource::Manual
    }

    /// Whether an earlier version may have read `entry` as `tx`, whatever the
    /// status and the bank's reference were then (those of a pending entry,
    /// say), and whether a part of the purpose was lost.
    pub fn read_as(&self, tx: &Transaction, entry: &Transaction) -> Option<TextLost> {
        let fingerprint = tx.provenance.fingerprint.filter(|_| self.stored(tx))?;
        let stored = Stored { booked: entry.status.is_booked(), bank_ref: None, ..Stored::transaction(tx) };
        self.readings(entry)
            .iter()
            .find(|reading| reading.key == fingerprint.key && self.agrees(&stored, entry, reading))
            .map(|reading| TextLost(reading.text_lost))
    }

    /// Finds the entries of `incoming` that nothing else `found` among the
    /// `bookings` not `taken` yet; `text_lost` becomes true for those of
    /// whose purpose a part was lost.
    pub fn recognise(
        &self,
        bookings: &Bookings<'_>,
        incoming: &[Transaction],
        taken: &HashSet<Slot>,
        found: &mut [Option<Found>],
        text_lost: &mut [bool],
    ) {
        let mut by_key: HashMap<FingerprintKey, Vec<Slot>> = HashMap::new();
        let stored = bookings.stored.iter().filter(|(_, tx)| self.stored(tx));
        let stored = stored.map(|(index, tx)| (Slot::Stored(*index), tx.provenance.fingerprint));
        let dismissed = bookings.dismissed.iter().enumerate();
        let dismissed = dismissed.map(|(index, booking)| (Slot::Dismissed(index), booking.fingerprint));
        for (slot, fingerprint) in stored.chain(dismissed).filter(|(slot, _)| !taken.contains(slot)) {
            if let Some(fingerprint) = fingerprint {
                by_key.entry(fingerprint.key).or_default().push(slot);
            }
        }
        if by_key.is_empty() {
            return;
        }
        let known = |slot: &Slot| match slot {
            Slot::Stored(index) => bookings.transaction(*index).map(Stored::transaction),
            Slot::Dismissed(index) => bookings.dismissed.get(*index).map(|booking| Stored::dismissed(booking)),
        };

        // All candidates first: whether a choice was clear depends on every
        // entry that could have been it.
        let candidates: Vec<(usize, Vec<Slot>, bool)> = (0..incoming.len())
            .filter(|&index| found[index].is_none())
            .filter_map(|index| {
                let entry = &incoming[index];
                let mut slots: Vec<Slot> = Vec::new();
                let mut text_lost = false;
                for reading in self.readings(entry) {
                    let Some(same_key) = by_key.get(&reading.key) else { continue };
                    for slot in same_key {
                        // Two readings may be the same (of a text with two
                        // equal pieces, say).
                        let agrees = !slots.contains(slot)
                            && known(slot).is_some_and(|stored| self.agrees(&stored, entry, &reading));
                        if agrees {
                            slots.push(*slot);
                            text_lost |= reading.text_lost;
                        }
                    }
                }
                (!slots.is_empty()).then_some((index, slots, text_lost))
            })
            .collect();
        let mut wanted: HashMap<Slot, usize> = HashMap::new();
        for slot in candidates.iter().flat_map(|(_, slots, _)| slots) {
            *wanted.entry(*slot).or_default() += 1;
        }
        let mut used: HashSet<Slot> = HashSet::new();
        for (index, slots, lost) in candidates {
            let Some(slot) = slots.iter().copied().find(|slot| !used.contains(slot)) else { continue };
            used.insert(slot);
            let clear = slots.len() == 1 && wanted.get(&slot) == Some(&1);
            // Not clear which one it is: known, but not to learn from.
            found[index] = Some(if clear { Found::One(slot) } else { Found::Several(slots) });
            text_lost[index] = lost;
        }
    }

    /// What an earlier version may have read of `entry` instead of what it
    /// says now.
    fn readings(&self, entry: &Transaction) -> Vec<Reading> {
        let camt = is_camt(entry);
        let mut readings = Vec::new();
        if camt != Some(false) {
            self.other_names(entry, &mut readings);
        }
        if camt != Some(true) {
            lost_pieces(entry, &mut readings);
        }
        readings
    }

    /// `entry` with another counterparty: none, or the account's own side.
    fn other_names(&self, entry: &Transaction, readings: &mut Vec<Reading>) {
        let counterparty = entry.counterparty.trim();
        let mut names: Vec<(&str, bool)> = Vec::with_capacity(3);
        if !counterparty.is_empty() {
            names.push(("", false));
        }
        for holder in [entry.extras.text(keys::OWN_NAME), self.holder].into_iter().flatten() {
            if holder != counterparty && !names.contains(&(holder, true)) {
                names.push((holder, true));
            }
        }
        readings.extend(names.into_iter().map(|(name, own_side)| Reading {
            key: FingerprintKey::compute(entry.booking_date, entry.amount, name, &entry.purpose),
            purpose_code: None,
            own_side,
            text_lost: false,
        }));
    }

    /// Whether what isn't in the fingerprint of `stored` agrees with
    /// `reading` of `entry`.
    fn agrees(&self, stored: &Stored<'_>, entry: &Transaction, reading: &Reading) -> bool {
        let texts = cross_key_texts(entry);
        let same = |prefix: &str| text_of(&stored.texts, prefix) == text_of(&texts, prefix);
        let refs_agree = match (stored.bank_ref, entry.provenance.bank_ref.as_deref()) {
            (Some(stored), Some(entry)) => stored == entry,
            _ => true,
        };
        // An IBAN was lost, or read as it is now; that of the own side is
        // the account's.
        let iban = text_of(&stored.texts, "iban:");
        let iban_agrees = match reading.own_side {
            true => iban.is_none() || iban == self.iban.as_deref(),
            false => iban.is_none() || iban == text_of(&texts, "iban:"),
        };
        let code = reading.purpose_code.clone().or_else(|| entry.purpose_code.as_deref().map(without_spaces));
        let code_agrees = stored.purpose_code.is_none_or(|stored| stored.map(without_spaces) == code);
        stored.booked == entry.status.is_booked()
            && refs_agree
            && iban_agrees
            && code_agrees
            && same("e2e:")
            && same("mandate:")
    }
}

/// Whether `entry` comes from a camt; `None` if that can't be told (a bank
/// sends an MT940 or a camt without codes).
fn is_camt(entry: &Transaction) -> Option<bool> {
    match entry.provenance.source {
        TransactionSource::FileImport(format) => Some(format == ImportFormat::Camt),
        // Nearly every booking of a camt has one, an MT940 can't.
        _ => entry.extras.text(keys::ISO_CODE).map(|_| true),
    }
}

/// `entry` without the pieces of its purpose that may have been behind
/// `IBAN+` or `BIC+`, or behind `PURP+` and so in the purpose code.
fn lost_pieces(entry: &Transaction, readings: &mut Vec<Reading>) {
    let pieces: Vec<&str> = entry.purpose.lines().collect();
    let swallowing = usize::from(entry.counterparty_iban.is_some()) + usize::from(entry.counterparty_bic.is_some());
    let code = entry.purpose_code.as_deref();
    let most = (swallowing + usize::from(code.is_some())).min(MAX_LOST_PIECES).min(pieces.len());
    if most == 0 || pieces.len() > MAX_PIECES {
        return;
    }
    for lost in 1u32..1 << pieces.len() {
        let count = lost.count_ones() as usize;
        if count > most {
            continue;
        }
        let is_lost = |index: usize| lost & (1 << index) != 0;
        let kept: Vec<&str> =
            pieces.iter().enumerate().filter(|(index, _)| !is_lost(*index)).map(|(_, piece)| *piece).collect();
        let key = FingerprintKey::compute(entry.booking_date, entry.amount, &entry.counterparty, &kept.join("\n"));
        if count <= swallowing {
            readings.push(Reading { key, purpose_code: None, own_side: false, text_lost: true });
        }
        if let Some(code) = code.filter(|_| count <= swallowing + 1) {
            for (_, piece) in pieces.iter().enumerate().filter(|(index, _)| is_lost(*index)) {
                let purpose_code = Some(without_spaces(code) + &without_spaces(piece));
                readings.push(Reading { key, purpose_code, own_side: false, text_lost: true });
            }
        }
    }
}

/// Notes on every account with bookings from a bank or a file that the
/// version of Kontofux that stored `database` read them, as it read some
/// differently. For databases of schema versions 1 and 2, when they are
/// migrated.
pub(crate) fn mark(database: &mut Database) {
    let mut through: HashMap<u64, u64> = HashMap::new();
    for tx in database.transactions.iter().filter(|tx| tx.provenance.source != TransactionSource::Manual) {
        let account = tx.provenance.origin_account_id.unwrap_or(tx.account_id);
        let highest = through.entry(account).or_default();
        *highest = tx.id.max(*highest);
    }
    for booking in &database.dismissed_bookings {
        through.entry(booking.account_id).or_default();
    }
    for account in database.account_groups.iter_mut().flat_map(|group| &mut group.accounts) {
        if let Some(through) = through.get(&account.id) {
            let mut extras = account.extras.edit();
            extras.put(keys::READ_EARLIER_THROUGH, i64::try_from(*through).unwrap_or(i64::MAX));
            account.extras = extras.build();
        }
    }
}
