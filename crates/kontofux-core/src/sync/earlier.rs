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
//!   code. It is a piece of the purpose now. A code written right behind
//!   such a value (`BIC+BYLADEM1001PURP+SALA Wages`) was lost with it.
//! - camt: where a booking names only the account's own side, that was the
//!   counterparty; now there is none. Where it names only the other side in
//!   the place of the own one, or a bank as the payee, there was no name.
//!   Where the own side is identified by an IBAN in another element, that
//!   side was the counterparty instead of the other one.
//!
//! So, for an entry that nothing else recognises, this works out what those
//! versions would have read of it (`EarlierReading::readings`) and looks
//! for a booking with the fingerprint of that. A fingerprint holds the date,
//! the amount, the counterparty and the purpose as they were read, also if
//! the user changed or deleted the booking since. What isn't in it must
//! agree as well: the status, the end-to-end reference and the mandate, the
//! account of the counterparty, the purpose code, and the bank's references
//! if both have one. That holds also where an entry has the fingerprint of
//! such a booking exactly ([`EarlierReading::confirmed`]): what one of two
//! bookings of a day, amount and counterparty says now may be what the
//! other one said then.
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
//!   day stay two, and a third is new. Where entries compete for bookings,
//!   the strongest evidence decides first: the values both have and that are
//!   equal (IBAN, references, purpose code), then how little the reading
//!   assumes; among equals the entry with the fewest choices.
//! - An entry learns from a booking only where no other entry may be it: also
//!   not where one has its fingerprint exactly and another one's earlier
//!   reading leads to it.
//!
//! What can still go wrong: a booking comes in twice if, besides being read
//! differently, it lacks a reference and the user's account has no name or
//! IBAN to compare the own side with. And two bookings of the same day,
//! amount, counterparty and references can't be told apart if all that
//! distinguished them was the lost text: if only one of them was stored, one
//! of the entries is taken for it.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use super::recognise::{cross_key_texts, Bookings, Found, Slot};
use crate::extras::keys;
use crate::fingerprint::{normalize_text, FingerprintKey};
use crate::sepa::normalize_iban;
use crate::{Account, Database, Date, DismissedBooking, ImportFormat, Money, Transaction, TransactionSource};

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
    threads: Threads,
}

/// Whether an earlier version lost a part of a booking's purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TextLost(pub bool);

/// What an earlier version may have read of an entry.
struct Reading {
    key: FingerprintKey,
    code: Code,
    side: Side,
    /// How many pieces of the purpose it lacked.
    lost: usize,
    /// How much this reading assumes the earlier version read otherwise:
    /// the fewer, the more likely it is.
    assumed: usize,
}

/// What an earlier version had as the purpose code.
#[derive(Clone)]
enum Code {
    /// The entry's.
    Entrys,
    /// The entry's, or none: it was glued to an `IBAN+` or `BIC+` value
    /// that the earlier version couldn't read, and lost with it.
    EntrysOrLost,
    /// The entry's with the piece of the purpose at this index glued to it.
    Glued(usize),
}

/// Whose account an earlier version had as the counterparty's.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    /// The other side's, as now.
    Other,
    /// The account's own: it took that side for the counterparty.
    Own,
    /// Either: the entry as it is read now, which it may have read so.
    Either,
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

    /// As it is compared with `entry` whatever the status and the bank's
    /// reference were then (those of a pending entry, say).
    fn compared_with(self, entry: &Transaction) -> Self {
        Stored { booked: entry.status.is_booked(), bank_ref: None, ..self }
    }
}

/// How strongly a booking and a reading of an entry agree: by the values
/// both have and that are equal, then by what the reading assumes.
type Evidence = (usize, Reverse<usize>);

/// A booking an entry may be, how strongly they agree, and whether the
/// reading that agrees lost a part of the purpose.
type Candidate = (Slot, Evidence, bool);

/// The bookings an entry may be: those not taken by another entry yet,
/// and those taken.
struct Candidates {
    /// The entry's index.
    index: usize,
    free: Vec<Candidate>,
    taken: Vec<Slot>,
}

/// The fewest entries whose candidates are searched on more than one
/// thread: each may take hundreds of fingerprints.
const PARALLEL_FROM: usize = 512;

/// How many threads a search of many entries may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Threads {
    /// As many as the machine has.
    Available,
    /// This many, also for fewer entries than [`PARALLEL_FROM`].
    #[cfg(test)]
    Exactly(usize),
    /// This many, of which the OS refuses all but `granted`.
    #[cfg(test)]
    Refused { asked: usize, granted: usize },
}

impl Threads {
    /// How many to use for `entries`; 1: none besides the calling one.
    fn for_entries(self, entries: usize) -> usize {
        match self {
            Threads::Available if entries < PARALLEL_FROM => 1,
            Threads::Available => std::thread::available_parallelism().map_or(1, usize::from),
            #[cfg(test)]
            Threads::Exactly(asked) | Threads::Refused { asked, .. } => asked,
        }
    }

    /// Starts the thread for the `part`th part of a search.
    fn spawn<'scope, T: Send + 'scope>(
        self,
        scope: &'scope std::thread::Scope<'scope, '_>,
        #[cfg_attr(not(test), allow(unused_variables))] part: usize,
        search: impl FnOnce() -> T + Send + 'scope,
    ) -> std::io::Result<std::thread::ScopedJoinHandle<'scope, T>> {
        #[cfg(test)]
        if let Threads::Refused { granted, .. } = self {
            if part >= granted {
                return Err(std::io::Error::other("refused for the test"));
            }
        }
        std::thread::Builder::new().spawn_scoped(scope, search)
    }
}

/// What `search` finds for each of `entries`, in their order; on all cores
/// if they are many (a file or "Fetch Older" of years), as the window waits.
fn in_parallel<T: Send>(entries: &[usize], threads: Threads, search: impl Fn(usize) -> Option<T> + Sync) -> Vec<T> {
    let search_part = |part: &[usize]| part.iter().filter_map(|index| search(*index)).collect::<Vec<T>>();
    let count = threads.for_entries(entries.len());
    if count < 2 || entries.is_empty() {
        return search_part(entries);
    }
    let search_part = &search_part;
    std::thread::scope(|scope| {
        let parts: Vec<_> = entries
            .chunks(entries.len().div_ceil(count))
            .enumerate()
            .map(|(number, part)| threads.spawn(scope, number, move || search_part(part)).map_err(|_| part))
            .collect();
        parts
            .into_iter()
            .flat_map(|part| match part {
                // A search panics only on a bug: as it would on one thread.
                Ok(thread) => thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                // The OS refused a thread (too many, no memory): this one
                // searches its part.
                Err(part) => search_part(part),
            })
            .collect()
    })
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
            threads: Threads::Available,
        })
    }

    /// Searches many entries on `threads`.
    #[cfg(test)]
    pub fn on(self, threads: Threads) -> Self {
        EarlierReading { threads, ..self }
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
        let stored = Stored::transaction(tx).compared_with(entry);
        let texts = cross_key_texts(entry);
        let mut found = None;
        self.readings(entry, |reading| {
            let agrees = reading.key == fingerprint.key && self.agrees(&stored, entry, &texts, reading).is_some();
            if agrees {
                found = Some(TextLost(reading.lost > 0));
            }
            !agrees
        });
        found
    }

    /// Of the bookings that `found` for `entry` by its fingerprint, those
    /// that it may be: a booking an earlier version stored only if what
    /// isn't in the fingerprint agrees too. The same fingerprint alone may
    /// be another booking's of the day, amount and counterparty whose text
    /// that version read as this entry's is read now.
    pub fn confirmed(&self, bookings: &Bookings<'_>, found: Found, entry: &Transaction) -> Option<Found> {
        let texts = cross_key_texts(entry);
        let own = self.own_reading(entry);
        let agrees = |stored: Stored<'_>| self.agrees(&stored.compared_with(entry), entry, &texts, &own).is_some();
        let slots = found.slots().iter().copied().filter(|slot| match slot {
            Slot::Stored(index) => {
                bookings.transaction(*index).is_some_and(|tx| !self.stored(tx) || agrees(Stored::transaction(tx)))
            }
            Slot::Dismissed(index) => {
                bookings.dismissed.get(*index).is_some_and(|booking| agrees(Stored::dismissed(booking)))
            }
        });
        Found::of(slots)
    }

    /// Finds the entries of `incoming` that nothing else `found` among the
    /// `bookings` not `taken` yet; `text_lost` becomes true for those of
    /// whose purpose a part was lost. Returns the `taken` bookings that such
    /// an entry may be as well: it isn't clear either that the entry that
    /// took one is that booking.
    pub fn recognise(
        &self,
        bookings: &Bookings<'_>,
        incoming: &[Transaction],
        taken: &HashSet<Slot>,
        found: &mut [Option<Found>],
        text_lost: &mut [bool],
    ) -> HashSet<Slot> {
        // Taken ones too: an entry that may be one of them makes it unclear
        // whose it is.
        let mut by_key: HashMap<FingerprintKey, Vec<Slot>> = HashMap::new();
        let stored = bookings.stored.iter().filter(|(_, tx)| self.stored(tx));
        let stored = stored.map(|(index, tx)| (Slot::Stored(*index), tx.provenance.fingerprint));
        let dismissed = bookings.dismissed.iter().enumerate();
        let dismissed = dismissed.map(|(index, booking)| (Slot::Dismissed(index), booking.fingerprint));
        for (slot, fingerprint) in stored.chain(dismissed) {
            if let Some(fingerprint) = fingerprint {
                by_key.entry(fingerprint.key).or_default().push(slot);
            }
        }
        if by_key.is_empty() {
            return HashSet::new();
        }
        let known = |slot: &Slot| match slot {
            Slot::Stored(index) => bookings.transaction(*index).map(Stored::transaction),
            Slot::Dismissed(index) => bookings.dismissed.get(*index).map(|booking| Stored::dismissed(booking)),
        };

        // Every booking each entry may be, with the strongest evidence for
        // it: whether a choice was clear depends on every entry that could
        // have been it.
        let candidates_of = |index: usize| {
            let entry = &incoming[index];
            let texts = cross_key_texts(entry);
            let mut candidates = Candidates { index, free: Vec::new(), taken: Vec::new() };
            self.readings(entry, |reading| {
                let Some(same_key) = by_key.get(&reading.key) else { return true };
                for slot in same_key {
                    let Some(stored) = known(slot) else { continue };
                    let Some(equal) = self.agrees(&stored, entry, &texts, reading) else { continue };
                    if taken.contains(slot) {
                        if !candidates.taken.contains(slot) {
                            candidates.taken.push(*slot);
                        }
                        continue;
                    }
                    let evidence = (equal, Reverse(reading.assumed));
                    // Two readings may be the same (of a text with two
                    // equal pieces, say): the strongest counts.
                    match candidates.free.iter_mut().find(|(known, ..)| known == slot) {
                        Some(known) if known.1 >= evidence => {}
                        Some(known) => *known = (*slot, evidence, reading.lost > 0),
                        None => candidates.free.push((*slot, evidence, reading.lost > 0)),
                    }
                }
                true
            });
            (!candidates.free.is_empty() || !candidates.taken.is_empty()).then_some(candidates)
        };
        let mut unfound: Vec<usize> = (0..incoming.len()).filter(|&index| found[index].is_none()).collect();
        if let Some(days) = self.days(bookings, unfound.len()) {
            unfound.retain(|&index| days.contains(&(incoming[index].booking_date, incoming[index].amount)));
        }
        let candidates: Vec<Candidates> = in_parallel(&unfound, self.threads, candidates_of);
        let mut wanted: HashMap<Slot, usize> = HashMap::new();
        for (slot, ..) in candidates.iter().flat_map(|candidates| &candidates.free) {
            *wanted.entry(*slot).or_default() += 1;
        }

        // Each booking for one entry: the strongest evidence first, among
        // equals the entry with the fewest choices, so that one with two
        // doesn't take the only one of another.
        let mut pairs: Vec<(Evidence, usize, usize, usize)> = Vec::new();
        for (place, candidates) in candidates.iter().enumerate() {
            for (choice, (_, evidence, _)) in candidates.free.iter().enumerate() {
                pairs.push((*evidence, candidates.free.len(), place, choice));
            }
        }
        pairs.sort_by_key(|(evidence, choices, place, choice)| (Reverse(*evidence), *choices, *place, *choice));
        let mut used: HashSet<Slot> = HashSet::new();
        let mut done = vec![false; candidates.len()];
        for (_, _, place, choice) in pairs {
            let Candidates { index, free, taken } = &candidates[place];
            let (slot, _, lost) = free[choice];
            if done[place] || used.contains(&slot) {
                continue;
            }
            done[place] = true;
            used.insert(slot);
            let clear = free.len() == 1 && wanted.get(&slot) == Some(&1) && taken.is_empty();
            // Not clear which one it is: known, but not to learn from.
            found[*index] = Some(match clear {
                true => Found::One(slot),
                false => Found::Several(free.iter().map(|(slot, ..)| *slot).collect()),
            });
            text_lost[*index] = lost;
        }
        candidates.into_iter().flat_map(|candidates| candidates.taken).collect()
    }

    /// The days and amounts of the bookings an earlier version stored, as
    /// their fingerprints have them: an entry of another day or amount is
    /// none of them, however it was read. Worth knowing for many entries
    /// only, as each booking's fingerprint is computed again. `None` if it
    /// isn't known of each: the user changed one since (its day or amount,
    /// maybe), or deleted one (that keeps the day and amount it had then).
    pub(super) fn days(&self, bookings: &Bookings<'_>, entries: usize) -> Option<HashSet<(Date, Money)>> {
        if entries < PARALLEL_FROM || bookings.dismissed.iter().any(|booking| booking.fingerprint.is_some()) {
            return None;
        }
        let stored: Vec<usize> = (0..bookings.stored.len()).collect();
        let changed = AtomicBool::new(false);
        let day_of = |at: usize| {
            let (_, tx) = bookings.stored[at];
            let fingerprint = tx.provenance.fingerprint.filter(|_| self.stored(tx))?;
            // One is enough to know nothing.
            if changed.load(Ordering::Relaxed) || fingerprint.key != tx.fingerprint_key() {
                changed.store(true, Ordering::Relaxed);
                return Some(None);
            }
            Some(Some((tx.booking_date, tx.amount)))
        };
        in_parallel(&stored, self.threads, day_of).into_iter().collect()
    }

    /// Shows `visit` what an earlier version may have read of `entry`
    /// instead of what it says now, the entry as it is read now first, until
    /// it returns false.
    fn readings(&self, entry: &Transaction, mut visit: impl FnMut(&Reading) -> bool) {
        let camt = is_camt(entry);
        if !visit(&self.own_reading(entry)) {
            return;
        }
        if camt != Some(false) && !self.other_names(entry, &mut visit) {
            return;
        }
        if camt != Some(true) {
            lost_pieces(entry, &mut visit);
        }
    }

    /// `entry` read as it is now, whatever number it has among equal ones:
    /// counted over the texts read now, which may be more of them.
    fn own_reading(&self, entry: &Transaction) -> Reading {
        let key = entry.provenance.fingerprint.map_or_else(|| entry.fingerprint_key(), |fingerprint| fingerprint.key);
        Reading { key, code: code_of(entry), side: Side::Either, lost: 0, assumed: 0 }
    }

    /// `entry` with another counterparty: none, or the account's own side;
    /// false if `visit` said to stop.
    fn other_names(&self, entry: &Transaction, visit: &mut impl FnMut(&Reading) -> bool) -> bool {
        let counterparty = entry.counterparty.trim();
        let mut names: Vec<(&str, Side)> = Vec::with_capacity(3);
        if !counterparty.is_empty() {
            names.push(("", Side::Other));
        }
        for holder in [entry.extras.text(keys::OWN_NAME), self.holder].into_iter().flatten() {
            if holder != counterparty && !names.contains(&(holder, Side::Own)) {
                names.push((holder, Side::Own));
            }
        }
        names.into_iter().all(|(name, side)| {
            let key = FingerprintKey::compute(entry.booking_date, entry.amount, name, &entry.purpose);
            visit(&Reading { key, code: Code::Entrys, side, lost: 0, assumed: 1 })
        })
    }

    /// Whether what isn't in the fingerprint of `stored` agrees with
    /// `reading` of `entry`, whose [`cross_key_texts`] are `texts`; if it
    /// does, how many of those values both have.
    fn agrees(&self, stored: &Stored<'_>, entry: &Transaction, texts: &[String], reading: &Reading) -> Option<usize> {
        let mut equal = 0;
        let mut same = |prefix: &str| {
            let (stored, entry) = (text_of(&stored.texts, prefix), text_of(texts, prefix));
            equal += usize::from(stored.is_some() && stored == entry);
            stored == entry
        };
        let references_agree = same("e2e:") && same("mandate:");
        let refs_agree = match (stored.bank_ref, entry.provenance.bank_ref.as_deref()) {
            (Some(stored), Some(entry)) => stored == entry,
            _ => true,
        };
        // An IBAN was lost, or read as it is now; that of the own side is
        // the account's. Of an account without one (a file's), it is
        // whatever a camt named as the only side and no longer does.
        let iban = text_of(&stored.texts, "iban:");
        let own = || match self.iban.as_deref() {
            Some(own) => iban == Some(own),
            None => is_camt(entry) == Some(true) && text_of(texts, "iban:").is_none(),
        };
        let other = || iban == text_of(texts, "iban:");
        let iban_agrees = iban.is_none()
            || match reading.side {
                Side::Other => other(),
                Side::Own => own(),
                Side::Either => other() || own(),
            };
        equal += usize::from(iban.is_some() && iban_agrees);
        let code_agrees = match stored.purpose_code {
            None => true,
            Some(stored) => {
                let stored = stored.map(without_spaces);
                let entrys = entry.purpose_code.as_deref().map(without_spaces);
                let agrees = match &reading.code {
                    Code::Entrys => stored == entrys,
                    Code::EntrysOrLost => stored.is_none() || stored == entrys,
                    Code::Glued(piece) => {
                        let piece = entry.purpose.lines().nth(*piece).unwrap_or_default();
                        let glued =
                            entry.purpose_code.as_deref().map(|code| without_spaces(code) + &without_spaces(piece));
                        stored.is_some() && stored == glued
                    }
                };
                equal += usize::from(agrees && stored.is_some());
                agrees
            }
        };
        let agrees =
            stored.booked == entry.status.is_booked() && refs_agree && iban_agrees && code_agrees && references_agree;
        agrees.then_some(equal)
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

/// What an earlier version had as the purpose code of `entry`, where it read
/// the rest of the entry as it is read now or lost a piece of the purpose
/// behind `IBAN+` or `BIC+`: in an MT940 a code written right behind such a
/// value (`BIC+BYLADEM1001PURP+SALA`) went with it, then the entry has an
/// IBAN or BIC now.
fn code_of(entry: &Transaction) -> Code {
    let swallowing = entry.counterparty_iban.is_some() || entry.counterparty_bic.is_some();
    match entry.purpose_code.is_some() && swallowing && is_camt(entry) != Some(true) {
        true => Code::EntrysOrLost,
        false => Code::Entrys,
    }
}

/// `entry` without the pieces of its purpose that may have been behind
/// `IBAN+` or `BIC+`, or behind `PURP+` and so in the purpose code, for
/// `visit` until it returns false.
fn lost_pieces(entry: &Transaction, visit: &mut impl FnMut(&Reading) -> bool) {
    let pieces: Vec<String> = entry.purpose.lines().map(normalize_text).collect();
    let swallowing = usize::from(entry.counterparty_iban.is_some()) + usize::from(entry.counterparty_bic.is_some());
    let has_code = entry.purpose_code.is_some();
    let most = (swallowing + usize::from(has_code)).min(MAX_LOST_PIECES).min(pieces.len());
    if most == 0 || pieces.len() > MAX_PIECES {
        return;
    }
    let booking = FingerprintKey::of_booking(entry.booking_date, entry.amount, &entry.counterparty);
    let code = code_of(entry);
    for lost in 1u32..1 << pieces.len() {
        let count = lost.count_ones() as usize;
        if count > most {
            continue;
        }
        let is_lost = |index: usize| lost & (1 << index) != 0;
        let kept = pieces.iter().enumerate().filter(|(index, _)| !is_lost(*index)).map(|(_, piece)| piece.as_str());
        let key = booking.with_purpose(kept);
        if count <= swallowing {
            let reading = Reading { key, code: code.clone(), side: Side::Other, lost: count, assumed: count };
            if !visit(&reading) {
                return;
            }
        }
        if has_code && count <= swallowing + 1 {
            for piece in (0..pieces.len()).filter(|index| is_lost(*index)) {
                let reading =
                    Reading { key, code: Code::Glued(piece), side: Side::Other, lost: count, assumed: count + 1 };
                if !visit(&reading) {
                    return;
                }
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
