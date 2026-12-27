/* import/duplicates.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Possible duplicates: entries of an imported file that the duplicate
//! detection of a sync (`crate::sync`) doesn't recognise, but that may be a
//! booking the account has from another source (a bank sync, another file
//! format, an entry made by hand). They share no reference with it and
//! their texts may differ, so only the amount and the date tie them: too
//! little to merge on, enough to ask. Each is shown to the user, who decides
//! whether it is imported ([`DuplicateDecisions`]); one the user wasn't
//! asked about is imported, never left out.
//!
//! An entry and a booked transaction are a possible pair if their amounts
//! are equal and their booking dates at most [`POSSIBLE_DUPLICATE_DAYS`]
//! apart, or one's booking date is the other's value date. Pairs are
//! matched one to one: each entry with at most one transaction, each
//! transaction with at most one entry, preferring a similar counterparty,
//! then the nearest date. A pair is [`DuplicateConfidence::Strong`] if
//! neither side has another candidate (among all new entries of the file
//! that go into the account) and the counterparties are similar or the
//! booking dates equal. Words that name the kind of a booking
//! ("Kartenzahlung", "SEPA") or a legal form don't make two counterparties
//! similar.

use std::collections::{HashMap, HashSet};

use crate::{Date, Money, Transaction};

/// How many days apart the booking dates of a possible pair may be.
pub const POSSIBLE_DUPLICATE_DAYS: i64 = 3;

/// Of the bookings with an amount, how many one lookup looks at: more of
/// the same amount within a week can't be told apart anyway, and the cost
/// stays bounded for any file.
const SCAN_LIMIT: usize = 64;

/// How many candidates of an entry are paired at most.
const CANDIDATE_LIMIT: usize = 8;

/// How sure Kontofux is that an entry is the booking it was paired with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DuplicateConfidence {
    /// Neither has another candidate, and the counterparties are similar or
    /// the dates equal: "Skip" is preselected.
    Strong,
    /// "Import" is preselected.
    Weak,
}

/// An entry of an imported file that may be a booking the account has from
/// another source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PossibleDuplicate {
    /// The statement of the file (`crate::ImportPart::position`).
    pub statement: usize,
    /// The entry: its index in the statement's
    /// [`crate::ParsedStatement::transactions`].
    pub entry: usize,
    /// The stored transaction it may be.
    pub existing: u64,
    pub confidence: DuplicateConfidence,
}

impl PossibleDuplicate {
    /// What the preview proposes for it.
    pub fn preselected(&self) -> DuplicateDecision {
        match self.confidence {
            DuplicateConfidence::Strong => DuplicateDecision::Skip,
            DuplicateConfidence::Weak => DuplicateDecision::Import,
        }
    }
}

/// What the user decided about a possible duplicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateDecision {
    /// Import the entry: it is another booking.
    Import,
    /// Leave the entry out: it is the booking the account has.
    Skip,
}

/// The user's decisions about the possible duplicates of an import, each
/// for one pair of entry and stored transaction: a decision counts only for
/// the pair it was made for, so an import that finds other pairs than its
/// preview (the database changed meanwhile) leaves out nothing the user
/// didn't choose to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DuplicateDecisions {
    decided: HashMap<(usize, usize, u64), DuplicateDecision>,
}

impl DuplicateDecisions {
    /// What the preview proposes for each of `candidates`.
    pub fn preselected(candidates: &[PossibleDuplicate]) -> Self {
        let mut decisions = Self::default();
        for candidate in candidates {
            decisions.decide(candidate, candidate.preselected());
        }
        decisions
    }

    pub fn decide(&mut self, candidate: &PossibleDuplicate, decision: DuplicateDecision) {
        self.decided.insert(key(candidate), decision);
    }

    /// The decision about `candidate`, if the user made one.
    pub fn decision(&self, candidate: &PossibleDuplicate) -> Option<DuplicateDecision> {
        self.decided.get(&key(candidate)).copied()
    }
}

fn key(candidate: &PossibleDuplicate) -> (usize, usize, u64) {
    (candidate.statement, candidate.entry, candidate.existing)
}

/// What the merge of one statement of an import needs for possible
/// duplicates, and what it found (`Database::merge_transactions`).
pub(crate) struct PossibleCheck<'a> {
    /// The record of the import, if one is made.
    pub(crate) batch: Option<u64>,
    /// The statement's position in the file.
    pub(crate) statement: usize,
    /// For each entry merged, its index in the statement.
    pub(crate) entries: Vec<usize>,
    pub(crate) decisions: &'a DuplicateDecisions,
    /// The stored transactions an entry of this import was paired with
    /// already, also in an earlier statement of its file, and those an entry
    /// of any of its statements is (`Database::recognised_by`): none is
    /// paired twice, and none with an entry while another is that booking.
    pub(crate) taken: &'a mut HashSet<u64>,
    /// The new entries of the whole file that go into this account, for
    /// whether a stored transaction has another candidate.
    pub(crate) file_entries: &'a FileEntries,
    /// This statement's part among them.
    pub(crate) part: usize,
    pub(crate) found: Vec<PossibleDuplicate>,
    /// Of `found`, the entries left out as the user decided.
    pub(crate) left_out: usize,
}

/// What pairing looks at of a booking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BookingKey {
    pub(crate) amount: Money,
    pub(crate) booking_date: Date,
    pub(crate) value_date: Option<Date>,
}

impl BookingKey {
    pub(crate) fn of(tx: &Transaction) -> Self {
        BookingKey { amount: tx.amount, booking_date: tx.booking_date, value_date: tx.value_date }
    }
}

/// The new entries of a whole file that go into one account, by the part
/// (statement) of the file they are in, as known before any is merged.
#[derive(Default)]
pub(crate) struct FileEntries {
    side: Side,
    part_of: Vec<usize>,
}

impl FileEntries {
    pub(crate) fn new(entries: Vec<(usize, BookingKey)>) -> Self {
        let side = Side::of(entries.iter().map(|(_, key)| *key));
        FileEntries { side, part_of: entries.into_iter().map(|(part, _)| part).collect() }
    }

    /// How many entries of other parts than `part` `key` may be; `None` if
    /// too many to tell.
    fn of_other_parts(&self, key: &BookingKey, part: usize) -> Option<usize> {
        let related = self.side.related(key);
        (related.len() <= CANDIDATE_LIMIT).then(|| related.into_iter().filter(|&i| self.part_of[i] != part).count())
    }
}

/// For each of `entries`, the index into `stored` of the transaction it was
/// paired with, and how sure that is; see the module documentation.
/// `stored` are the transactions an entry may be (booked, of another
/// source, not recognised as any entry); `entries` the new entries of the
/// part `part` of a file, `file` those of all its parts into the account
/// (whose entries of `part` itself `entries` stand for).
pub(crate) fn pair(
    stored: &[&Transaction],
    entries: &[&Transaction],
    file: &FileEntries,
    part: usize,
) -> Vec<Option<(usize, DuplicateConfidence)>> {
    let stored_side = Side::of(stored.iter().map(|tx| BookingKey::of(tx)));
    let entry_side = Side::of(entries.iter().map(|tx| BookingKey::of(tx)));
    let mut pairs: Vec<Pair> = Vec::new();
    let mut entry_unique = vec![false; entries.len()];
    for (entry, tx) in entries.iter().enumerate() {
        let candidates = stored_side.related(&BookingKey::of(tx));
        entry_unique[entry] = candidates.len() == 1;
        pairs.extend(candidates.into_iter().take(CANDIDATE_LIMIT).map(|existing| Pair {
            entry,
            stored: existing,
            similar: similar_parties(tx, stored[existing]),
            distance: distance(tx, stored[existing]),
            same_day: tx.booking_date == stored[existing].booking_date,
        }));
    }
    let mut stored_unique: HashMap<usize, bool> = HashMap::new();
    for pair in &pairs {
        stored_unique.entry(pair.stored).or_insert_with(|| {
            let key = BookingKey::of(stored[pair.stored]);
            let others = file.of_other_parts(&key, part);
            others.is_some_and(|others| others + entry_side.related(&key).len() == 1)
        });
    }
    pairs.sort_by_key(|pair| (!pair.similar, pair.distance, pair.entry, pair.stored));

    let mut result = vec![None; entries.len()];
    let mut taken = HashSet::new();
    for pair in pairs {
        if result[pair.entry].is_some() || taken.contains(&pair.stored) {
            continue;
        }
        taken.insert(pair.stored);
        let unique = entry_unique[pair.entry] && stored_unique[&pair.stored];
        let confidence = match unique && (pair.similar || pair.same_day) {
            true => DuplicateConfidence::Strong,
            false => DuplicateConfidence::Weak,
        };
        result[pair.entry] = Some((pair.stored, confidence));
    }
    result
}

/// A possible pair of an entry and a stored transaction.
struct Pair {
    entry: usize,
    stored: usize,
    similar: bool,
    /// For the order: the nearest first.
    distance: i64,
    /// The booking dates are equal (a value date doesn't count).
    same_day: bool,
}

/// How many days apart two possible duplicates are, for the order: none if
/// one's booking date is the other's value date.
fn distance(a: &Transaction, b: &Transaction) -> i64 {
    if Some(a.booking_date) == b.value_date || a.value_date == Some(b.booking_date) {
        0
    } else {
        a.booking_date.days_until(b.booking_date).abs()
    }
}

/// One side of the pairing, for looking up the bookings of the other side
/// that may be the same.
#[derive(Default)]
struct Side {
    /// By amount: booking dates and indices, ordered by date.
    by_day: HashMap<Money, Vec<(Date, usize)>>,
    /// By amount and value date.
    by_value_day: HashMap<(Money, Date), Vec<usize>>,
}

impl Side {
    fn of(bookings: impl Iterator<Item = BookingKey>) -> Self {
        let mut side = Side { by_day: HashMap::new(), by_value_day: HashMap::new() };
        for (index, tx) in bookings.enumerate() {
            side.by_day.entry(tx.amount).or_default().push((tx.booking_date, index));
            if let Some(value_date) = tx.value_date {
                side.by_value_day.entry((tx.amount, value_date)).or_default().push(index);
            }
        }
        side.by_day.values_mut().for_each(|days| days.sort_unstable());
        side
    }

    /// The bookings of this side `tx` may be, ascending; at most
    /// [`CANDIDATE_LIMIT`] + 1, so that more than the limit shows.
    fn related(&self, tx: &BookingKey) -> Vec<usize> {
        let mut related = Vec::new();
        if let Some(days) = self.by_day.get(&tx.amount) {
            let mut within = |from: Date, to: Date| {
                let start = days.partition_point(|(day, _)| *day < from);
                related
                    .extend(days[start..].iter().take(SCAN_LIMIT).take_while(|(day, _)| *day <= to).map(|(_, i)| *i));
            };
            let window = POSSIBLE_DUPLICATE_DAYS;
            within(tx.booking_date.add_days(-window), tx.booking_date.add_days(window));
            if let Some(value_date) = tx.value_date {
                within(value_date, value_date);
            }
        }
        if let Some(valued) = self.by_value_day.get(&(tx.amount, tx.booking_date)) {
            related.extend(valued.iter().take(SCAN_LIMIT));
        }
        related.sort_unstable();
        related.dedup();
        related.truncate(CANDIDATE_LIMIT + 1);
        related
    }
}

/// Words that say nothing about who a counterparty is: legal forms, fill
/// words, and the kinds of bookings banks put where a name belongs.
const GENERIC_WORDS: &[&str] = &[
    "gmbh",
    "mbh",
    "co",
    "kg",
    "ag",
    "se",
    "ev",
    "inc",
    "ltd",
    "llc",
    "und",
    "and",
    "the",
    "der",
    "die",
    "das",
    "von",
    "kartenzahlung",
    "karte",
    "lastschrift",
    "basislastschrift",
    "sepa",
    "gutschrift",
    "girocard",
    "visa",
    "mastercard",
    "maestro",
    "debit",
    "credit",
    "card",
    "ueberweisung",
    "überweisung",
    "dauerauftrag",
    "zahlung",
    "einzahlung",
    "auszahlung",
    "bargeld",
    "payment",
    "purchase",
    "transfer",
    "online",
    "kauf",
    "lohn",
    "gehalt",
    "entgelt",
    "abschluss",
];

/// Whether the counterparties of `a` and `b` (else their purposes, where a
/// file names none) look like the same, apart from [`GENERIC_WORDS`]: a
/// word of four or more letters in both, or one's letters and digits within
/// the other's.
fn similar_parties(a: &Transaction, b: &Transaction) -> bool {
    let words = |tx: &Transaction| -> Vec<String> {
        let text = if tx.counterparty.trim().is_empty() { &tx.purpose } else { &tx.counterparty };
        text.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty() && !GENERIC_WORDS.contains(word))
            .map(str::to_owned)
            .collect()
    };
    let (a, b) = (words(a), words(b));
    let long = |words: &[String]| -> HashSet<String> {
        words.iter().filter(|word| word.chars().count() >= 4).cloned().collect()
    };
    if !long(&a).is_disjoint(&long(&b)) {
        return true;
    }
    let (a, b) = (a.concat(), b.concat());
    let (shorter, longer) = if a.chars().count() <= b.chars().count() { (a, b) } else { (b, a) };
    shorter.chars().count() >= 4 && longer.contains(&shorter)
}

/// Whether the counterparties of `a` and `b` are the same as far as names can
/// say it, for leaving an entry out without asking (`crate::sync::overlap`):
/// stricter than [`similar_parties`], which proposes. All that the shorter
/// name says beyond [`GENERIC_WORDS`] and numbers is in the longer one, word
/// by word or as its beginning (names are cut). One shared word isn't enough:
/// "REWE Berlin" and "ALDI Berlin", "… sagt Danke". A short name ("dm", "OBI")
/// says enough only where the two are equal in full, numbers included.
/// Nothing but the names counts; without two of them, `None`.
pub(crate) fn same_party(a: &Transaction, b: &Transaction) -> Option<bool> {
    let (a, b) = (a.counterparty.trim().to_lowercase(), b.counterparty.trim().to_lowercase());
    if a.is_empty() || b.is_empty() {
        return None;
    }
    let equal = a.split_whitespace().eq(b.split_whitespace());
    let words = |name: &str| -> Vec<String> {
        let words = name.split(|c: char| !c.is_alphanumeric()).filter(|word| word.chars().any(char::is_alphabetic));
        words.filter(|word| !GENERIC_WORDS.contains(word)).map(str::to_owned).collect()
    };
    let (a, b) = (words(&a), words(&b));
    let length = |words: &[String]| words.iter().map(|word| word.chars().count()).sum::<usize>();
    let (shorter, longer) = if length(&a) <= length(&b) { (a, b) } else { (b, a) };
    let says_enough =
        shorter.iter().any(|word| word.chars().count() >= 4) || length(&shorter) >= 4 || (equal && !shorter.is_empty());
    let within = shorter.iter().all(|word| longer.contains(word)) || longer.concat().starts_with(&shorter.concat());
    Some(says_enough && within)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Currency;

    fn day(day: u32) -> Date {
        Date::new(2026, 5, day).unwrap()
    }

    fn tx(party: &str, minor: i64, booked: Date) -> Transaction {
        Transaction {
            counterparty: party.into(),
            amount: Money::from_minor(minor, Currency::EUR),
            booking_date: booked,
            ..Transaction::default()
        }
    }

    fn paired(stored: &[Transaction], entries: &[Transaction]) -> Vec<Option<(usize, DuplicateConfidence)>> {
        let stored: Vec<&Transaction> = stored.iter().collect();
        let entries: Vec<&Transaction> = entries.iter().collect();
        pair(&stored, &entries, &FileEntries::default(), 0)
    }

    use DuplicateConfidence::{Strong, Weak};

    #[test]
    fn the_same_amount_three_days_apart_is_a_possible_duplicate_four_days_is_not() {
        let stored = [tx("Shop", -1_999, day(10))];
        for (booked, expected) in [(day(7), true), (day(13), true), (day(6), false), (day(14), false)] {
            let found = paired(&stored, &[tx("Other", -1_999, booked)]);
            assert_eq!(found[0].is_some(), expected, "{booked:?}");
        }
    }

    #[test]
    fn a_party_is_the_same_only_if_one_name_says_all_of_the_other() {
        let same = |a: &str, b: &str| {
            let (a, b) = (tx(a, -1, day(1)), tx(b, -1, day(1)));
            assert_eq!(same_party(&a, &b), same_party(&b, &a));
            same_party(&a, &b)
        };
        for (a, b) in [
            ("REWE Markt GmbH", "Rewe Markt"),
            ("REWE", "KARTENZAHLUNG REWE BERLIN 1234"),
            ("Max Mustermann", "MUSTERMANN, MAX"),
            ("Stadtwerke Musterstadt GmbH", "Stadtwerke Musters"),
            ("C&A Mode", "C A MODE 0815"),
            ("dm", "DM"),
            ("OBI  12 ", "obi 12"),
            ("H M", "H M"),
        ] {
            assert_eq!(same(a, b), Some(true), "{a} / {b}");
        }
        for (a, b) in [
            ("REWE Berlin", "ALDI Berlin"),
            ("REWE sagt Danke", "LIDL sagt Danke"),
            ("Kiosk 1234", "Tankstelle 1234"),
            ("Shop", "Bookshop"),
            ("Kartenzahlung", "KARTENZAHLUNG"),
            ("1234", "1234"),
            ("Aral", "Shell"),
            ("dm", "dm 123"),
            ("dm 123", "dm 456"),
            ("H M", "H&M"),
            ("GmbH", "GmbH"),
        ] {
            assert_eq!(same(a, b), Some(false), "{a} / {b}");
        }
        let mut unnamed = tx(" ", -1, day(1));
        unnamed.purpose = "Shop".into();
        assert_eq!(same_party(&unnamed, &tx("Shop", -1, day(1))), None, "the purpose is no name");
    }

    #[test]
    fn another_amount_is_never_a_possible_duplicate() {
        let stored = [tx("Shop", -1_999, day(10))];
        assert_eq!(paired(&stored, &[tx("Shop", -1_998, day(10))]), [None]);
        let dollars =
            Transaction { amount: Money::from_minor(-1_999, Currency::new("USD").unwrap()), ..stored[0].clone() };
        assert_eq!(paired(&stored, &[dollars]), [None]);
    }

    #[test]
    fn a_booking_date_equal_to_the_other_value_date_counts_whatever_the_distance() {
        // Card bookings: the purchase day is the value date, the booking
        // comes much later.
        let stored = [Transaction { value_date: Some(day(1)), ..tx("Shop", -1_999, day(20)) }];
        assert_eq!(paired(&stored, &[tx("Other", -1_999, day(1))]), [Some((0, Weak))]);
        let entry = Transaction { value_date: Some(day(20)), ..tx("Other", -1_999, day(2)) };
        assert_eq!(paired(&[tx("Shop", -1_999, day(20))], std::slice::from_ref(&entry)), [Some((0, Weak))]);
        // Only a similar counterparty makes it sure: a value date is no
        // booking date.
        let entry = Transaction { counterparty: "SHOP 4711".into(), ..entry };
        assert_eq!(paired(&[tx("Shop", -1_999, day(20))], &[entry]), [Some((0, Strong))]);
    }

    #[test]
    fn a_value_date_link_is_paired_before_a_nearer_booking_date() {
        // The card booking whose value date is the purchase day, before an
        // unrelated payment of the amount two days away.
        let linked = Transaction { value_date: Some(day(10)), ..tx("Shop", -1_999, day(25)) };
        let stored = [tx("Other", -1_999, day(12)), linked];
        assert_eq!(paired(&stored, &[tx("Entry", -1_999, day(10))]), [Some((1, Weak))]);
    }

    #[test]
    fn the_kind_of_a_booking_says_nothing_about_who_was_paid() {
        let stored = [tx("Kartenzahlung REWE", -2_350, day(10))];
        assert_eq!(paired(&stored, &[tx("KARTENZAHLUNG LIDL", -2_350, day(12))]), [Some((0, Weak))]);
        let stored = [tx("SEPA-Lastschrift", -2_350, day(10))];
        assert_eq!(paired(&stored, &[tx("Lastschrift", -2_350, day(12))]), [Some((0, Weak))]);
        assert_eq!(paired(&stored, &[tx("SEPA Lastschrift Telekom", -2_350, day(12))]), [Some((0, Weak))]);
    }

    #[test]
    fn another_new_entry_of_the_file_makes_a_stored_booking_unsure() {
        // The entry of this statement is the only candidate of the stored
        // booking here, but another statement of the file has one too.
        let stored = [tx("REWE", -2_350, day(10))];
        let entry = tx("REWE", -2_350, day(10));
        let elsewhere = BookingKey::of(&tx("REWE", -2_350, day(11)));
        let file = FileEntries::new(vec![(0, BookingKey::of(&entry)), (1, elsewhere)]);
        assert_eq!(pair(&[&stored[0]], &[&entry], &file, 0), [Some((0, Weak))]);
        let alone = FileEntries::new(vec![(0, BookingKey::of(&entry))]);
        assert_eq!(pair(&[&stored[0]], &[&entry], &alone, 0), [Some((0, Strong))]);
    }

    #[test]
    fn the_statement_s_own_new_entries_count_as_merged_not_as_known_before() {
        // Before merging, another entry of this statement looked known;
        // merged, it is new and a candidate of the stored booking too.
        let stored = [tx("REWE", -2_350, day(10))];
        let (entry, other) = (tx("REWE", -2_350, day(10)), tx("REWE", -2_350, day(11)));
        let before = FileEntries::new(vec![(0, BookingKey::of(&entry))]);
        assert_eq!(pair(&[&stored[0]], &[&entry, &other], &before, 0), [Some((0, Weak)), None]);
        // And one listed before that the merge recognised doesn't count.
        let listed = FileEntries::new(vec![(0, BookingKey::of(&entry)), (0, BookingKey::of(&other))]);
        assert_eq!(pair(&[&stored[0]], &[&entry], &listed, 0), [Some((0, Strong))]);
    }

    #[test]
    fn a_unique_pair_is_strong_with_a_similar_counterparty_or_the_same_day() {
        let stored = [tx("REWE Markt GmbH", -2_350, day(10))];
        assert_eq!(paired(&stored, &[tx("rewe sagt danke", -2_350, day(12))]), [Some((0, Strong))]);
        assert_eq!(paired(&stored, &[tx("Kartenzahlung", -2_350, day(10))]), [Some((0, Strong))]);
        assert_eq!(paired(&stored, &[tx("Kartenzahlung", -2_350, day(12))]), [Some((0, Weak))]);
    }

    #[test]
    fn letters_within_the_other_counterparty_are_similar_generic_words_are_not() {
        let stored = [tx("PAYPAL *SPOTIFY", -999, day(10))];
        assert_eq!(paired(&stored, &[tx("PayPal", -999, day(12))]), [Some((0, Strong))]);
        let stored = [tx("AMAZONMKTPLACE", -999, day(10))];
        assert_eq!(paired(&stored, &[tx("Amazon", -999, day(12))]), [Some((0, Strong))]);
        let stored = [tx("Muster GmbH", -999, day(10))];
        assert_eq!(paired(&stored, &[tx("Beispiel GmbH", -999, day(12))]), [Some((0, Weak))]);
        let stored = [tx("Max", -999, day(10))];
        assert_eq!(paired(&stored, &[tx("Maxi Markt", -999, day(12))]), [Some((0, Weak))], "too short to say");
        let stored = [tx("Bar Rosso", -999, day(10))];
        assert_eq!(
            paired(&stored, &[tx("Bar Centrale", -999, day(12))]),
            [Some((0, Weak))],
            "a short word says little"
        );
    }

    #[test]
    fn without_a_counterparty_the_purpose_is_compared() {
        let stored = [Transaction { purpose: "NETFLIX.COM 866-579".into(), ..tx("", -1_299, day(10)) }];
        assert_eq!(paired(&stored, &[tx("Netflix", -1_299, day(12))]), [Some((0, Strong))]);
    }

    #[test]
    fn pairs_are_one_to_one_and_ambiguous_ones_weak() {
        // Two coffees in the file, one stored: one entry is paired, the
        // other stays new, and neither pair is sure.
        let stored = [tx("Cafe", -420, day(10))];
        let found = paired(&stored, &[tx("Cafe", -420, day(10)), tx("Cafe", -420, day(11))]);
        assert_eq!(found, [Some((0, Weak)), None]);
        // And the other way round.
        let found = paired(&[tx("Cafe", -420, day(10)), tx("Cafe", -420, day(11))], &[tx("Cafe", -420, day(11))]);
        assert_eq!(found, [Some((1, Weak))]);
    }

    #[test]
    fn a_similar_counterparty_wins_over_a_nearer_date() {
        let stored = [tx("Bakery", -500, day(10)), tx("Butcher", -500, day(12))];
        let found = paired(&stored, &[tx("Butcher Meier", -500, day(10)), tx("Unknown", -500, day(10))]);
        assert_eq!(found, [Some((1, Weak)), Some((0, Weak))]);
    }

    #[test]
    fn the_nearest_dates_are_paired_first() {
        let stored = [tx("Cafe", -420, day(8)), tx("Cafe", -420, day(10))];
        let found = paired(&stored, &[tx("Cafe", -420, day(10)), tx("Cafe", -420, day(9))]);
        assert_eq!(found, [Some((1, Weak)), Some((0, Weak))]);
    }

    #[test]
    fn many_bookings_of_one_amount_stay_bounded_and_weak() {
        let stored: Vec<Transaction> = (0..20_000).map(|_| tx("Cafe", -420, day(10))).collect();
        let entries: Vec<Transaction> = (0..20_000).map(|_| tx("Cafe", -420, day(10))).collect();
        let started = std::time::Instant::now();
        let found = paired(&stored, &entries);
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
        assert!(found.iter().flatten().all(|(_, confidence)| *confidence == Weak));
        let taken: HashSet<usize> = found.iter().flatten().map(|(stored, _)| *stored).collect();
        assert_eq!(taken.len(), found.iter().flatten().count(), "one to one");
    }

    #[test]
    fn decisions_count_only_for_their_pair() {
        let candidate = PossibleDuplicate { statement: 0, entry: 3, existing: 7, confidence: Strong };
        let decisions = DuplicateDecisions::preselected(&[candidate]);
        assert_eq!(decisions.decision(&candidate), Some(DuplicateDecision::Skip));
        assert_eq!(
            decisions.decision(&PossibleDuplicate { confidence: Weak, ..candidate }),
            Some(DuplicateDecision::Skip)
        );
        for other in [
            PossibleDuplicate { existing: 8, ..candidate },
            PossibleDuplicate { entry: 4, ..candidate },
            PossibleDuplicate { statement: 1, ..candidate },
        ] {
            assert_eq!(decisions.decision(&other), None, "{other:?}");
        }
        let weak = PossibleDuplicate { confidence: Weak, ..candidate };
        assert_eq!(DuplicateDecisions::preselected(&[weak]).decision(&weak), Some(DuplicateDecision::Import));
    }
}
