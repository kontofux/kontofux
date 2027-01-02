/* known_balance.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! How far back an account's balance is known, and what it was then (design
//! and worked examples: docs/architecture.md, "Past balances").
//!
//! Only today's balance is stored. A past one is that less what was booked
//! since, which is right only if every booking since is there, once. So a
//! past balance is shown only where that can be known; nothing is estimated.
//! This is the one place that decides it, for the balance history, the
//! balance per day and the change of a period.
//!
//! **Kept by hand** (no booking nor balance came from a bank or a file): every change
//! of the balance is an entry, so it is known from the first one on, and
//! before it, too, if it started at zero.
//!
//! **Kept by a bank or by files:** the balance is the one they named, of its
//! day (without a day nothing is known). Traced back from it are the booked
//! bookings the bank or the files brought in up to that day, also those the
//! user moved to another account. Entries made by hand aren't: the next
//! balance the bank names replaces what they changed (see [`Anchors`] for
//! those made since). The trace is compared with the opening and closing
//! balances the bank stated in its statements ([`Stated`]), from the newest
//! back:
//!
//! - one that agrees proves everything since;
//! - the first one that doesn't ends the known part at the last one that
//!   agreed, else at the balance's own day: whatever agrees further back
//!   proves nothing about the days between.
//!
//! A coincidence must not pass for a proof: with a rent of the same amount
//! every month, a balance from before the rent equals the one after it once
//! another rent is there twice. So a balance that may mean two moments (an
//! opening one: banks mean the start or the end of its day; one made during
//! its day, or by a bank that doesn't say when) proves something only if its
//! day has no bookings ([`Verdict`]).
//! And two things are no contradiction: a balance of a moment within a day
//! whose last word agrees, and one a later statement overrules. Banks book
//! some payments days later with an earlier date, which older balances lack
//! for good. If one made later agrees, of the same or an older day and a day
//! without bookings, all bookings since that day add up to what the bank says
//! now. Bookings that are there twice or missing don't pass that way, unless
//! two such mistakes cancel each other out, or a booking is there with
//! another day: then only the days between the two are off.
//!
//! Before the oldest one that agreed nobody confirms the trace. It is
//! believed back to the first booking, unless something says that bookings may be there twice
//! or don't add up ([`Doubts`]): then only since that.
//!
//! **In a sum of several accounts** one kept by hand counts with its opening
//! balance before its first entry, too ([`BalanceTrace::in_sum`]): the
//! user's own word, and named with its amount. Else an account that only has
//! a balance, like some cash, would leave every sum without a past.

use std::collections::{HashMap, HashSet};

use crate::extras::{keys, ExactAmount};
use crate::{
    Account, AccountLink, AccountType, BankExtras, Currency, Database, Date, Money, StatementRecord, Transaction,
    TransactionSource, POSSIBLE_DUPLICATE_DAYS,
};

/// How many days the first synchronization of an account reads.
pub const FIRST_SYNC_DAYS: i64 = 90;

/// The first day at whose end an account's balance is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownSince {
    /// Kept by hand from zero on: it was zero before its first entry.
    Always,
    Day(Date),
    /// Not even today's is certain.
    Never,
}

/// Why an account's balance isn't known before [`BalanceTrace::since`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownBalance {
    /// Its balance has no day, e.g. one made from a file without a balance.
    Undated,
    /// Nothing older is there.
    NoHistory,
    /// A securities account: no older statement of its holdings.
    NoStatement,
    /// Bookings may be there twice.
    Duplicates,
    /// The bookings don't add up to a balance the bank stated.
    Disagrees,
    /// A booking in another currency: what it changed isn't known.
    OtherCurrency,
    /// An entry may be a part of the balance or not; the next balance from
    /// the bank tells.
    Undecided,
}

/// What an account's balance was, as far as it is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalanceTrace {
    pub account_id: u64,
    /// The currency of its amounts.
    pub currency: Currency,
    pub since: KnownSince,
    /// Why not before; `None` for [`KnownSince::Always`].
    pub reason: Option<UnknownBalance>,
    /// Kept by hand: its entries are all its changes.
    by_hand: bool,
    /// Today's balance.
    now: i128,
    /// The first booking the balance doesn't have yet, if there is one: from
    /// its day on, the balance is only the latest one named.
    until: Option<Date>,
    /// The balance before the first day of `ends`.
    opening: i128,
    /// The days it changed on, oldest first, with the balance at their end.
    ends: Vec<(Date, i128)>,
}

impl BalanceTrace {
    /// Nothing but the balance `now`, from `since` on.
    fn only_now(account: &Account, now: Money, since: KnownSince, reason: UnknownBalance) -> Self {
        BalanceTrace {
            account_id: account.id,
            currency: now.currency(),
            since,
            reason: (since != KnownSince::Always).then_some(reason),
            by_hand: false,
            now: i128::from(now.minor()),
            until: None,
            opening: i128::from(now.minor()),
            ends: Vec::new(),
        }
    }

    /// The balance at the end of `day` in minor units, if it is known. From
    /// the balance's own day on it is the one named last, as everywhere else
    /// (see [`Self::is_settled`]).
    pub fn at_end_of(&self, day: Date) -> Option<i128> {
        self.knows(day).then(|| self.level(day))
    }

    /// This trace as it counts in a sum of several accounts: that of an
    /// account kept by hand has its opening balance before its first entry
    /// (see [`Self::assumed_before`]).
    #[must_use]
    pub fn in_sum(mut self) -> Self {
        if self.by_hand {
            self.since = KnownSince::Always;
            self.reason = None;
        }
        self
    }

    /// The balance [`Self::in_sum`] counts with before the first entry of an
    /// account kept by hand, in minor units; `None` for one that has none to
    /// count with, or whose balance is known anyway.
    pub fn assumed_before(&self) -> Option<i128> {
        (self.by_hand && self.since != KnownSince::Always).then_some(self.opening)
    }

    /// Whether the balance at the end of `day` has all bookings Kontofux has
    /// up to that day.
    pub fn is_settled(&self, day: Date) -> bool {
        self.knows(day) && self.until.is_none_or(|until| day < until)
    }

    fn knows(&self, day: Date) -> bool {
        match self.since {
            KnownSince::Always => true,
            KnownSince::Day(since) => day >= since,
            KnownSince::Never => false,
        }
    }

    fn level(&self, day: Date) -> i128 {
        match self.ends.partition_point(|(end, _)| *end <= day) {
            0 => self.opening,
            index => self.ends[index - 1].1,
        }
    }

    /// The balance before the first of [`Self::ends`].
    pub fn opening(&self) -> i128 {
        self.opening
    }

    /// The days the balance changed on, oldest first, with the balance at
    /// their end.
    pub fn ends(&self) -> &[(Date, i128)] {
        &self.ends
    }

    /// How the balance changed from the end of `before` to the end of
    /// `through` (`None`: to today's). That of an account kept by hand is
    /// known even where the balance isn't.
    pub fn change(&self, before: Date, through: Option<Date>) -> Result<i128, UnknownBalance> {
        if !self.by_hand && !self.knows(before) {
            return Err(self.reason.unwrap_or(UnknownBalance::NoHistory));
        }
        Ok(through.map_or(self.now, |through| self.level(through)) - self.level(before))
    }
}

/// A booked entry of an account.
struct Booking {
    day: Date,
    minor: i64,
    value_day: Option<Date>,
    id: u64,
    source: TransactionSource,
    /// Marked as a possible duplicate.
    marked: bool,
    /// The user has reviewed it: it is no other booking.
    reviewed: bool,
}

/// What the pass over the transactions finds of one account.
#[derive(Default)]
struct Entries {
    /// From a bank or a file, in stored order.
    sourced: Vec<Booking>,
    /// Those in another currency than the account's: their days.
    foreign: Vec<Date>,
    /// Made by hand in the account's currency.
    manual: Vec<Booking>,
}

impl Entries {
    fn add(&mut self, tx: &Transaction, currency: Currency) {
        let source = tx.provenance.source;
        let booking = || Booking {
            day: tx.booking_date,
            minor: tx.amount.minor(),
            value_day: tx.value_date.filter(|value| *value != tx.booking_date),
            id: tx.id,
            source,
            marked: tx.extras.has(keys::POSSIBLE_DUPLICATE),
            reviewed: tx.checkmark,
        };
        match (source == TransactionSource::Manual, tx.amount.currency() == currency) {
            (true, true) => self.manual.push(booking()),
            // It never moved the balance (`Database::add_transaction`).
            (true, false) => {}
            (false, true) => self.sourced.push(booking()),
            (false, false) => self.foreign.push(tx.booking_date),
        }
    }
}

impl Database {
    /// What the balance of each of the given accounts (`None`: all) was, as
    /// far as it is known on `today`. One pass over the transactions.
    pub fn balance_traces(&self, account_ids: Option<&[u64]>, today: Date) -> Vec<BalanceTrace> {
        let in_scope = |account: &&Account| account_ids.is_none_or(|ids| ids.contains(&account.id));
        let accounts: Vec<&Account> = self.accounts().filter(in_scope).collect();
        let cash = accounts.iter().filter(|account| account.account_type != AccountType::Depot);
        let places: HashMap<u64, usize> = cash.enumerate().map(|(place, account)| (account.id, place)).collect();
        let currencies: Vec<Currency> =
            accounts.iter().filter(|a| a.account_type != AccountType::Depot).map(|a| a.currency()).collect();
        let mut entries: Vec<Entries> = currencies.iter().map(|_| Entries::default()).collect();
        for tx in self.transactions.iter().filter(|tx| tx.status.is_booked()) {
            // A booking the user moved is still in the balance of the
            // account it came from.
            let account = match tx.provenance.source {
                TransactionSource::Manual => tx.account_id,
                _ => tx.provenance.origin_account_id.unwrap_or(tx.account_id),
            };
            if let Some(&place) = places.get(&account) {
                entries[place].add(tx, currencies[place]);
            }
        }
        let mut stated: HashMap<u64, Vec<&StatementRecord>> = HashMap::new();
        for record in self.statement_records.iter().filter(|record| places.contains_key(&record.account_id)) {
            stated.entry(record.account_id).or_default().push(record);
        }
        let mut deleted: HashMap<u64, Date> = HashMap::new();
        for dismissed in self.dismissed_bookings.iter().filter(|dismissed| dismissed.booked) {
            let newest = deleted.entry(dismissed.account_id).or_insert(dismissed.booking_date);
            *newest = dismissed.booking_date.max(*newest);
        }
        let mut entries = entries.into_iter();
        accounts
            .into_iter()
            .map(|account| match account.account_type {
                AccountType::Depot => self.depot_trace(account, today),
                _ => {
                    let entries = entries.next().unwrap_or_default();
                    let link = self.account_link(account.id).filter(|link| link.last_sync.is_some());
                    let records = stated.get(&account.id).map(Vec::as_slice).unwrap_or_default();
                    let sourced = !entries.sourced.is_empty() || !entries.foreign.is_empty();
                    // Without any booking, a balance from a bank or a file
                    // shows by its day.
                    let named = account.balance_date.is_some() && (link.is_some() || !records.is_empty());
                    if sourced || named {
                        let deleted = deleted.get(&account.id).copied();
                        trace_kept(account, &entries, Origin { link, records, deleted }, today)
                    } else {
                        trace_by_hand(account, &entries.manual, today)
                    }
                }
            })
            .collect()
    }

    /// Whether marking the transactions `ids` as reviewed or not may change
    /// since when a balance is known: one of them and a booking of its
    /// account from another source may be the same. (`true` also where a mark
    /// changes nothing, never `false` where one does.)
    pub fn review_decides_pairs(&self, ids: &HashSet<u64>) -> bool {
        /// So many equal amounts aren't compared one by one.
        const MANY: usize = 100;
        let sourced = |tx: &&Transaction| tx.status.is_booked() && tx.provenance.source != TransactionSource::Manual;
        let key = |tx: &Transaction| (tx.provenance.origin_account_id.unwrap_or(tx.account_id), tx.amount);
        let mut marked: HashMap<(u64, Money), Vec<&Transaction>> = HashMap::new();
        for tx in self.transactions_with_ids(ids).filter(sourced) {
            marked.entry(key(tx)).or_default().push(tx);
        }
        if marked.is_empty() {
            return false;
        }
        self.transactions.iter().filter(sourced).any(|tx| {
            let Some(same_amount) = marked.get(&key(tx)) else { return false };
            same_amount.len() > MANY
                || same_amount
                    .iter()
                    .any(|other| other.provenance.source != tx.provenance.source && are_near(other, tx))
        })
    }

    /// A securities account's value: known from its first statement with a
    /// total on, each until the next one.
    fn depot_trace(&self, account: &Account, today: Date) -> BalanceTrace {
        let now = self.current_value(account);
        let snapshots = self.depot_snapshots(account.id);
        let totals: Vec<(Date, Money)> =
            snapshots.iter().filter_map(|snapshot| Some((snapshot.as_of, snapshot.total?))).collect();
        // One valued in another currency before isn't comparable.
        let start = totals.iter().rposition(|(_, total)| total.currency() != now.currency()).map_or(0, |at| at + 1);
        let ends: Vec<(Date, i128)> =
            totals[start..].iter().map(|(day, total)| (*day, i128::from(total.minor()))).collect();
        match ends.first() {
            Some(&(first, _)) => BalanceTrace {
                ends,
                ..BalanceTrace::only_now(account, now, KnownSince::Day(first), UnknownBalance::NoStatement)
            },
            None => {
                let holds_nothing =
                    now.is_zero() && snapshots.is_empty() && self.security_entries(account.id).next().is_none();
                let since = if holds_nothing { KnownSince::Always } else { KnownSince::Day(today) };
                BalanceTrace::only_now(account, now, since, UnknownBalance::NoStatement)
            }
        }
    }
}

/// The trace of an account kept by hand.
fn trace_by_hand(account: &Account, manual: &[Booking], today: Date) -> BalanceTrace {
    let now = i128::from(account.balance.minor());
    let line = Line::new(now, manual.iter());
    let since = match line.first_day() {
        _ if line.opening() == 0 => KnownSince::Always,
        Some(first) => KnownSince::Day(first),
        None => KnownSince::Day(today),
    };
    BalanceTrace {
        by_hand: true,
        opening: line.opening(),
        ends: line.ends(),
        ..BalanceTrace::only_now(account, account.balance, since, UnknownBalance::NoHistory)
    }
}

/// What is stored of where an account's bookings came from.
#[derive(Clone, Copy)]
struct Origin<'a> {
    /// Its link to a bank, if it was ever synchronized.
    link: Option<&'a AccountLink>,
    records: &'a [&'a StatementRecord],
    /// The day of the newest booking the user deleted that is remembered as
    /// such.
    deleted: Option<Date>,
}

impl Origin<'_> {
    /// The first of the days the first sync read ([`FIRST_SYNC_DAYS`] before
    /// the last one), if the account still has all bookings of these days:
    /// not after some were deleted, nor while the bank's next answer is to
    /// bring them back. An account another source had before was read only
    /// from its first day here on.
    fn read_from(&self) -> Option<Date> {
        let link = self.link.filter(|link| link.source_start.is_none() && !link.backfill_due)?;
        let offered = link.services.as_ref().and_then(|services| services.retention_days).map_or(i64::MAX, i64::from);
        let from = link.synced_through?.add_days(1 - FIRST_SYNC_DAYS.min(offered.max(1)));
        self.deleted.is_none_or(|deleted| deleted < from).then_some(from)
    }
}

/// The trace of an account whose balance comes from a bank or from files.
fn trace_kept(account: &Account, entries: &Entries, origin: Origin<'_>, today: Date) -> BalanceTrace {
    let Some(balance_day) = account.balance_date.map(|day| day.min(today)) else {
        return BalanceTrace::only_now(account, account.balance, KnownSince::Never, UnknownBalance::Undated);
    };
    let anchors = Anchors::of(entries, origin.link, balance_day);
    let stated = stated_balances(origin.records, account.currency());
    let now = i128::from(account.balance.minor());
    let readings: Vec<Reading<'_>> =
        anchors.choices().into_iter().map(|choice| Reading::of(&anchors, choice, now, &stated, balance_day)).collect();
    // The bank dates its own balance, also of a day still to come; what
    // Kontofux keeps as its day is at most that of the sync.
    let dated = account.extras.get(keys::BALANCE_AT).map(|moment| moment.date);
    let Some(chosen) = choose(&readings, &anchors, balance_day, dated) else {
        let known = KnownSince::Day(today);
        return BalanceTrace {
            // It may or may not have those either.
            until: anchors.later.iter().chain(&anchors.ahead).map(|booking| booking.day).min(),
            ..BalanceTrace::only_now(account, account.balance, known, UnknownBalance::Undecided)
        };
    };
    let Reading { line, evidence, until, entered, .. } = &readings[chosen];

    let (since, reason) = known_since(account, entries, line, evidence, origin, balance_day);
    let since = KnownSince::Day(since.min(today));
    let shown = Line::new(now, line.bookings.iter().chain(entered).copied());
    BalanceTrace {
        until: *until,
        opening: shown.opening(),
        ends: shown.ends(),
        ..BalanceTrace::only_now(account, account.balance, since, reason)
    }
}

/// One way to read which entries the balance has (see [`Anchors::choices`]).
struct Reading<'a> {
    /// With the bookings dated ahead.
    with_ahead: bool,
    /// The bank's bookings traced back from its own balance: without what was
    /// entered by hand since.
    line: Line<'a>,
    evidence: Evidence,
    /// The first booking the balance doesn't have.
    until: Option<Date>,
    /// The entries made by hand it has.
    entered: Vec<&'a Booking>,
}

impl<'a> Reading<'a> {
    fn of(
        anchors: &Anchors<'a>,
        (with_ahead, with_doubtful): (bool, bool),
        now: i128,
        stated: &[Stated],
        balance_day: Date,
    ) -> Self {
        let of_bank = anchors.settled.iter().chain(anchors.ahead.iter().filter(|_| with_ahead)).copied();
        let not_in_it = anchors.later.iter().chain(anchors.ahead.iter().filter(|_| !with_ahead));
        let until = not_in_it.map(|booking| booking.day).min();
        let doubtful = anchors.doubtful.iter().filter(|_| with_doubtful);
        let entered: Vec<&Booking> = anchors.by_hand.iter().chain(doubtful).copied().collect();
        let sum: i128 = entered.iter().map(|booking| i128::from(booking.minor)).sum();
        let line = Line::new(now - sum, of_bank);
        let evidence = line.compare(stated, until, balance_day);
        Reading { with_ahead, line, evidence, until, entered }
    }
}

/// The index of the right one of `readings`, if that can be told:
///
/// - there is only one;
/// - a stated balance agrees with it. That the balance is what the bank says
///   for its day doesn't tell whether it has what is dated ahead: only a
///   balance of an earlier day does;
/// - it is the only one the balances of earlier days support while they
///   refute every other: one of them must be right;
/// - the bank dates its balance (`dated`) on or after the last of the bookings
///   dated ahead: it has them. (A date before says nothing: some banks date
///   the balance today and include them.)
fn choose(readings: &[Reading<'_>], anchors: &Anchors<'_>, balance_day: Date, dated: Option<Date>) -> Option<usize> {
    if readings.len() == 1 {
        return Some(0);
    }
    let told = readings.iter().position(|reading| {
        let agreed = reading.evidence.agreed;
        match reading.with_ahead || anchors.ahead.is_empty() {
            true => agreed.is_some(),
            false => agreed.is_some_and(|agreed| agreed < balance_day),
        }
    });
    let only_supported = || {
        let supported = readings.iter().position(|reading| reading.evidence.supported == Some(true))?;
        let refuted = readings.iter().filter(|reading| reading.evidence.supported == Some(false)).count();
        (refuted + 1 == readings.len()).then_some(supported)
    };
    let by_date = || {
        let last = anchors.ahead.iter().map(|booking| booking.day).max()?;
        let has_them = anchors.doubtful.is_empty() && dated.is_some_and(|dated| dated >= last);
        readings.iter().position(|reading| has_them && reading.with_ahead)
    };
    told.or_else(only_supported).or_else(by_date)
}

/// Since when the trace `line` is known, given what the stated balances say
/// about it, and why not before.
fn known_since(
    account: &Account,
    entries: &Entries,
    line: &Line<'_>,
    evidence: &Evidence,
    origin: Origin<'_>,
    balance_day: Date,
) -> (Date, UnknownBalance) {
    let doubts = Doubts::of(line, &entries.foreign);
    let doubt = doubts.newest(evidence.agreed);
    if evidence.contradicted {
        let twice = matches!(doubt, Some((_, UnknownBalance::Duplicates)));
        let reason = if twice { UnknownBalance::Duplicates } else { UnknownBalance::Disagrees };
        let since = evidence.agreed.map_or(balance_day, |agreed| agreed.min(balance_day));
        return (since, reason);
    }
    // Also a trace that starts at exactly zero says nothing about the days
    // before: it may have been emptied then.
    //
    // The first sync found nothing older than the first booking. Many banks
    // give a card's bookings of the last bill only.
    let card = account.account_type == AccountType::CreditCard && !entries.sourced.is_empty();
    let read_from = origin.read_from().filter(|_| !card);
    let start = [evidence.agreed, line.first_day(), read_from].into_iter().flatten().min();
    let start = start.map_or(balance_day, |start| start.min(balance_day));
    match doubt {
        Some((day, reason)) if day > start => (day, reason),
        _ => (start, UnknownBalance::NoHistory),
    }
}

/// Which entries the balance of an account kept by a bank or by files has.
///
/// The bank's bookings up to the balance's day are in it, those after it
/// aren't. Two kinds of entries can't be told from what is stored alone;
/// the balances the bank stated decide (see [`trace_kept`]), and without them
/// the past isn't known until the next one comes:
///
/// - bookings dated after the last read (`ahead`): on a weekend a bank may
///   book on Monday's date and name Monday's balance, of which Kontofux
///   believes only that it is today's;
/// - entries made by hand on or after the balance's day (`doubtful`): made
///   after the last sync they changed the balance, made before it the bank's
///   replaced it.
///
/// An entry made by hand with a day before that counts as replaced. If it was
/// made after the last sync, the past is off by it until the next one: the
/// one case nothing tells about. Without a bank link nothing but a new file
/// replaces the balance, so entries made after the newest booking of a file
/// are in it (`by_hand`).
struct Anchors<'a> {
    settled: Vec<&'a Booking>,
    ahead: Vec<&'a Booking>,
    later: Vec<&'a Booking>,
    by_hand: Vec<&'a Booking>,
    doubtful: Vec<&'a Booking>,
}

impl<'a> Anchors<'a> {
    fn of(entries: &'a Entries, link: Option<&AccountLink>, balance_day: Date) -> Self {
        let (settled, newer): (Vec<_>, Vec<_>) = entries.sourced.iter().partition(|booking| booking.day <= balance_day);
        let read_through = link.and_then(|link| link.synced_through);
        let (ahead, later) = newer.into_iter().partition(|booking| {
            matches!(booking.source, TransactionSource::BankSync { .. })
                && read_through.is_none_or(|through| booking.day > through)
        });
        let newest = entries.sourced.iter().map(|booking| booking.id).max();
        let made_since = entries.manual.iter().filter(|entry| newest.is_none_or(|newest| entry.id > newest));
        let (by_hand, doubtful) = match link {
            None => (made_since.collect(), Vec::new()),
            Some(_) => (Vec::new(), made_since.filter(|entry| entry.day >= balance_day).collect()),
        };
        Anchors { settled, ahead, later, by_hand, doubtful }
    }

    /// The choices to try, the likeliest first: with the bookings ahead, and
    /// with the doubtful entries.
    fn choices(&self) -> Vec<(bool, bool)> {
        let possible = |&(ahead, doubtful): &(bool, bool)| {
            (!ahead || !self.ahead.is_empty()) && (!doubtful || !self.doubtful.is_empty())
        };
        [(false, false), (true, false), (false, true), (true, true)].into_iter().filter(possible).collect()
    }
}

/// A balance the bank stated for a day.
struct Stated {
    day: Date,
    closing: bool,
    minor: i128,
    /// The day its statement was made, if the bank says so.
    prepared: Option<Date>,
    /// That day, or the one the balance is said to be of if that is earlier.
    made: Option<Date>,
}

/// The opening and closing booked balances in `currency` the statements
/// name, the newest first.
fn stated_balances(records: &[&StatementRecord], currency: Currency) -> Vec<Stated> {
    // The numbers of `keys::BALANCE_KIND`; the others are of a page, not
    // final, or not of what is booked.
    const OPENING: i64 = 1;
    const CLOSING: i64 = 2;
    let of_statement = |extras: &'_ BankExtras| -> Vec<Stated> {
        let prepared = extras.get(keys::PREPARED_AT).map(|moment| moment.date);
        let balances = extras.records(keys::BALANCES).iter().filter_map(|balance| {
            let kind = balance.get(keys::BALANCE_KIND)?;
            let amount = balance.get(keys::AMOUNT).and_then(ExactAmount::to_money)?;
            if !matches!(kind, OPENING | CLOSING) || amount.currency() != currency {
                return None;
            }
            let of = balance.get(keys::AS_OF).map(|moment| moment.date);
            Some(Stated {
                day: balance.get(keys::DAY)?,
                closing: kind == CLOSING,
                minor: i128::from(amount.minor()),
                prepared,
                made: prepared.into_iter().chain(of).min(),
            })
        });
        balances.collect()
    };
    let mut stated: Vec<Stated> = records.iter().flat_map(|record| of_statement(&record.extras)).collect();
    stated.sort_by_key(|stated| std::cmp::Reverse((stated.day, stated.closing)));
    stated
}

/// What the stated balances say about a trace.
#[derive(Debug, Default, PartialEq, Eq)]
struct Evidence {
    /// The oldest day whose balance one confirms.
    agreed: Option<Date>,
    /// An older one reliably says otherwise.
    contradicted: bool,
    /// What the newest balance of a day before the account's own says that
    /// says anything: whether it fits (also where that proves nothing), or
    /// contradicts.
    supported: Option<bool>,
}

/// The balance traced back over some bookings.
struct Line<'a> {
    now: i128,
    /// By day, those of one day in stored order.
    bookings: Vec<&'a Booking>,
    /// The sum of the first n bookings, for n from 0.
    sums: Vec<i128>,
}

impl<'a> Line<'a> {
    fn new(now: i128, bookings: impl Iterator<Item = &'a Booking>) -> Self {
        let mut bookings: Vec<&Booking> = bookings.collect();
        bookings.sort_by_key(|booking| booking.day);
        let mut sums = Vec::with_capacity(bookings.len() + 1);
        let mut sum = 0;
        sums.push(sum);
        for booking in &bookings {
            sum += i128::from(booking.minor);
            sums.push(sum);
        }
        Line { now, bookings, sums }
    }

    fn first_day(&self) -> Option<Date> {
        self.bookings.first().map(|booking| booking.day)
    }

    /// The balance after the first `count` bookings.
    fn after(&self, count: usize) -> i128 {
        self.now - (self.sums[self.bookings.len()] - self.sums[count])
    }

    fn opening(&self) -> i128 {
        self.after(0)
    }

    /// How many bookings there are up to the end of `day`.
    fn count_through(&self, day: Date) -> usize {
        self.bookings.partition_point(|booking| booking.day <= day)
    }

    /// The days with bookings and the balance at their end.
    fn ends(&self) -> Vec<(Date, i128)> {
        let mut ends: Vec<(Date, i128)> = Vec::new();
        for (index, booking) in self.bookings.iter().enumerate() {
            let end = self.after(index + 1);
            match ends.last_mut() {
                Some((day, balance)) if *day == booking.day => *balance = end,
                _ => ends.push((booking.day, end)),
            }
        }
        ends
    }

    /// Walks back over the `stated` balances (the newest first) to the first
    /// one that contradicts the trace. Those from `until` on, the day of the
    /// first booking the trace doesn't have, say nothing about it.
    fn compare(&self, stated: &[Stated], until: Option<Date>, balance_day: Date) -> Evidence {
        let known = until.map_or(0, |until| stated.partition_point(|balance| balance.day >= until));
        let stated = &stated[known..];
        let verdicts = self.verdicts(stated);
        let overruled = overruled_until(stated, &verdicts);
        let mut evidence = Evidence::default();
        // One that is unclear counts as a contradiction unless an older one
        // agrees: then all bookings since that day add up.
        let mut unclear = false;
        for ((balance, verdict), overruled) in stated.iter().zip(verdicts).zip(overruled) {
            // Later booked with an earlier date?
            let outdated = || balance.prepared.is_some_and(|made| overruled.is_some_and(|later| later > made));
            let says = match verdict {
                Verdict::Agrees { .. } | Verdict::Fits => Some(true),
                Verdict::Contradicts if !outdated() => Some(false),
                Verdict::Contradicts | Verdict::Unclear | Verdict::SaysNothing => None,
            };
            if balance.day < balance_day {
                evidence.supported = evidence.supported.or(says);
            }
            match verdict {
                Verdict::Agrees { .. } => {
                    evidence.agreed = Some(evidence.agreed.map_or(balance.day, |agreed| agreed.min(balance.day)));
                    unclear = false;
                }
                Verdict::Unclear => unclear = true,
                Verdict::Contradicts if says.is_some() => {
                    evidence.contradicted = true;
                    break;
                }
                Verdict::Contradicts | Verdict::Fits | Verdict::SaysNothing => {}
            }
        }
        evidence.contradicted |= unclear;
        evidence
    }

    /// What each of the `stated` balances (the newest day first) says.
    fn verdicts(&self, stated: &[Stated]) -> Vec<Verdict> {
        let mut verdicts = Vec::with_capacity(stated.len());
        for of_day in stated.chunk_by(|a, b| a.day == b.day) {
            let day = of_day[0].day;
            let (before, through) = (self.count_through(day.add_days(-1)), self.count_through(day));
            let (start, end) = (self.after(before), self.after(through));
            let quiet = before == through;
            let is_final = |balance: &Stated| balance.closing && balance.made.is_none_or(|made| made > day);
            let last_word = of_day.iter().any(|balance| is_final(balance) && balance.minor == end);
            verdicts.extend(of_day.iter().map(|balance| {
                let minor = balance.minor;
                if minor == end && (quiet || is_final(balance)) {
                    // Made at noon, it could be the end of the day by chance.
                    let sure = quiet || balance.made.is_some();
                    return if sure { Verdict::Agrees { quiet } } else { Verdict::Fits };
                }
                // More may have been booked that day after it was made.
                let unfinished = balance.made.is_some_and(|made| made <= day);
                // Banks list the bookings of a day either way round.
                let within = || {
                    let mut after = (before..through).map(|count| self.after(count));
                    after.any(|after| after == minor || start + (end - after) == minor)
                };
                if !balance.closing && (minor == start || minor == end) {
                    Verdict::Fits
                } else if unfinished || (last_word && within()) {
                    Verdict::SaysNothing
                } else if balance.closing && within() {
                    Verdict::Unclear
                } else {
                    Verdict::Contradicts
                }
            }));
        }
        verdicts
    }
}

/// What a stated balance says about a trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// It is the balance at the end of its day; `quiet`: a day without
    /// bookings in the trace, so there is no other it could mean.
    Agrees {
        quiet: bool,
    },
    Contradicts,
    /// An opening balance of a day with bookings that is the one at its start
    /// or its end: banks mean either. Or a closing one that is the one at its
    /// end, if the bank doesn't say when it was made. With equal payments
    /// every month both can be by chance: it proves nothing alone.
    Fits,
    /// A closing balance of a moment within its day, whose last word isn't
    /// there: made at noon (MT940 doesn't say when), or something is wrong.
    Unclear,
    /// It may be right, but tells nothing: more came after it was made, or
    /// another one has the last word of its day.
    SaysNothing,
}

/// For each of the `stated` balances (the newest day first) the day the last
/// statement was made that names one of the same or an older day which agrees
/// with the trace beyond doubt: it overrules what was said before.
fn overruled_until(stated: &[Stated], verdicts: &[Verdict]) -> Vec<Option<Date>> {
    let mut overruled = vec![None; stated.len()];
    let mut last = None;
    let mut end = stated.len();
    while end > 0 {
        let day = stated[end - 1].day;
        let start = stated[..end].partition_point(|balance| balance.day > day);
        let agreeing = (start..end).filter(|&index| verdicts[index] == Verdict::Agrees { quiet: true });
        last = agreeing.map(|index| stated[index].prepared).max().unwrap_or_default().max(last);
        overruled[start..end].fill(last);
        end = start;
    }
    overruled
}

/// What makes the trace of the bank's bookings doubtful where no stated
/// balance confirms it: bookings that may be there twice, and those in
/// another currency.
struct Doubts {
    /// The days of bookings marked as possible duplicates, and of those in
    /// another currency.
    days: Vec<(Date, UnknownBalance)>,
    pairs: Vec<Pair>,
}

/// Two bookings of the same amount near each other from two sources whose
/// days overlap: maybe one booking.
struct Pair {
    earlier: Date,
    later: Date,
    /// The last day both sources have bookings of.
    overlap_end: Date,
}

impl Doubts {
    fn of(line: &Line<'_>, foreign: &[Date]) -> Self {
        let marked = line.bookings.iter().filter(|booking| booking.marked);
        let days = marked
            .map(|booking| (booking.day, UnknownBalance::Duplicates))
            .chain(foreign.iter().map(|day| (*day, UnknownBalance::OtherCurrency)))
            .collect();
        Doubts { days, pairs: pairs(&line.bookings) }
    }

    /// The newest day at whose end the trace is still free of doubts, if
    /// there are any before `agreed`, the oldest day a stated balance
    /// confirms: what is newer is confirmed with it.
    ///
    /// Where sources overlap and one booking may be there twice, more of
    /// them may: none of the days both have count.
    fn newest(&self, agreed: Option<Date>) -> Option<(Date, UnknownBalance)> {
        let open = |day: Date| agreed.is_none_or(|agreed| day <= agreed);
        let days = self.days.iter().copied().filter(|(day, _)| open(*day));
        let pairs = self.pairs.iter().filter(|pair| open(pair.earlier)).map(|pair| {
            let end = pair.later.max(pair.overlap_end);
            let end = if open(end) { end } else { agreed.unwrap_or(end) };
            (end, UnknownBalance::Duplicates)
        });
        // Of one day, the possible duplicates are what the user can check.
        days.chain(pairs).max_by_key(|(day, reason)| (*day, *reason == UnknownBalance::Duplicates))
    }
}

/// Whether two bookings of one amount are near enough for [`pairs`].
fn are_near(a: &Transaction, b: &Transaction) -> bool {
    a.booking_date.days_until(b.booking_date).abs() <= POSSIBLE_DUPLICATE_DAYS
        || a.value_date == Some(b.booking_date)
        || b.value_date == Some(a.booking_date)
}

/// The bookings of one source of an account.
struct Source<'a> {
    source: TransactionSource,
    /// By day.
    bookings: Vec<&'a Booking>,
}

impl Source<'_> {
    fn first(&self) -> Date {
        self.bookings.first().map_or(Date::MAX, |booking| booking.day)
    }

    fn last(&self) -> Date {
        self.bookings.last().map_or(Date::MIN, |booking| booking.day)
    }
}

/// The pairs of `bookings` (by day) that may be one booking from two
/// sources: the same amount, booked at most [`POSSIBLE_DUPLICATE_DAYS`]
/// days apart or one on the other's value date, as an import compares them.
///
/// Not those with one the user reviewed ([`Database::review_decides_pairs`]):
/// they looked at it. But many mark all they see as reviewed: where one
/// source is there twice as a whole ([`is_doubled`]), the marks settle
/// nothing.
fn pairs(bookings: &[&Booking]) -> Vec<Pair> {
    /// More sources than any real account has: they aren't compared.
    const MAX_SOURCES: usize = 16;
    let mut sources: Vec<Source<'_>> = Vec::new();
    for booking in bookings {
        let known = sources.iter().position(|source| source.source == booking.source);
        if known.is_none() && sources.len() == MAX_SOURCES {
            let (earlier, later) = (bookings[0].day, bookings[bookings.len() - 1].day);
            return vec![Pair { earlier, later, overlap_end: later }];
        }
        match known {
            Some(index) => sources[index].bookings.push(booking),
            None => sources.push(Source { source: booking.source, bookings: vec![booking] }),
        }
    }
    let mut pairs = Vec::new();
    for (index, a) in sources.iter().enumerate() {
        for b in &sources[index + 1..] {
            let (start, end) = (a.first().max(b.first()), a.last().min(b.last()));
            if start <= end {
                pairs_of(a, b, (start, end), &mut pairs);
            }
        }
    }
    pairs
}

/// Adds the [`pairs`] of two sources that both have bookings from `start` to
/// `end`.
fn pairs_of(a: &Source<'_>, b: &Source<'_>, (start, end): (Date, Date), pairs: &mut Vec<Pair>) {
    let doubled = is_doubled(a, b, (start, end));
    let mut add = |one: Date, other: Date| {
        let (earlier, later) = (one.min(other), one.max(other));
        if later >= start && earlier <= end {
            pairs.push(Pair { earlier, later, overlap_end: end });
        }
    };
    let open = |source: &Source<'_>| -> HashMap<i64, Vec<(Date, Option<Date>)>> {
        let mut days: HashMap<i64, Vec<(Date, Option<Date>)>> = HashMap::new();
        for booking in source.bookings.iter().filter(|booking| doubled || !booking.reviewed) {
            days.entry(booking.minor).or_default().push((booking.day, booking.value_day));
        }
        days
    };
    let (of_a, of_b) = (open(a), open(b));
    for (of, others) in [(&of_a, &of_b), (&of_b, &of_a)] {
        for (minor, days) in of {
            let Some(others) = others.get(minor) else { continue };
            let last_through = |day: Date| others.partition_point(|(other, _)| *other <= day).checked_sub(1);
            for &(day, value_day) in days {
                if let Some(other) = last_through(day).map(|index| others[index].0) {
                    if other.days_until(day) <= POSSIBLE_DUPLICATE_DAYS {
                        add(other, day);
                    }
                }
                if let Some(value_day) =
                    value_day.filter(|value| last_through(*value).is_some_and(|i| others[i].0 == *value))
                {
                    add(value_day, day);
                }
            }
        }
    }
}

/// How many bookings of a source must be there from another one, too, and
/// more than which part of them, for the source to be there twice as a whole.
const DOUBLED_AT_LEAST: usize = 5;
const DOUBLED_PART: (usize, usize) = (1, 2);

/// Whether, of the days from `start` to `end` that both sources have, one
/// source is in the other as a whole rather than in single bookings: counted
/// one to one, reviewed or not, [`DOUBLED_AT_LEAST`] bookings of the one with
/// fewer, and more than [`DOUBLED_PART`] of them, are in the other, too.
fn is_doubled(a: &Source<'_>, b: &Source<'_>, (start, end): (Date, Date)) -> bool {
    let (shared, fewer) = shared_bookings(a, b, (start, end));
    let (part, whole) = DOUBLED_PART;
    shared >= DOUBLED_AT_LEAST && shared * whole > fewer * part
}

/// How many bookings from `start` to `end` two sources share, each counted
/// once, and how many the one with fewer has there.
fn shared_bookings(a: &Source<'_>, b: &Source<'_>, (start, end): (Date, Date)) -> (usize, usize) {
    let within = |source: &Source<'_>| {
        let from = source.bookings.partition_point(|booking| booking.day < start);
        let to = source.bookings.partition_point(|booking| booking.day <= end);
        from..to.max(from)
    };
    let (of_a, of_b) = (within(a), within(b));
    let (few, many) = if of_a.len() <= of_b.len() { (&a.bookings[of_a], b) } else { (&b.bookings[of_b], a) };
    let mut by_amount: HashMap<i64, Vec<(&Booking, bool)>> = HashMap::new();
    // Also a partner just outside of these days.
    for booking in &many.bookings {
        by_amount.entry(booking.minor).or_default().push((booking, false));
    }
    // By booking day first: both in order, so the earliest one still free is
    // the one to take.
    let mut next: HashMap<i64, usize> = HashMap::new();
    let mut rest = Vec::new();
    let mut shared = 0;
    for booking in few {
        let Some(others) = by_amount.get_mut(&booking.minor) else { continue };
        let index = next.entry(booking.minor).or_default();
        while others.get(*index).is_some_and(|(other, _)| other.day.days_until(booking.day) > POSSIBLE_DUPLICATE_DAYS) {
            *index += 1;
        }
        match others.get_mut(*index) {
            Some((other, taken)) if booking.day.days_until(other.day) <= POSSIBLE_DUPLICATE_DAYS => {
                *taken = true;
                *index += 1;
                shared += 1;
            }
            _ => rest.push(*booking),
        }
    }
    // Then by value day.
    let mut free: HashMap<(i64, Date), Vec<usize>> = HashMap::new();
    for (minor, others) in &by_amount {
        for (index, (other, _)) in others.iter().enumerate().filter(|(_, (_, taken))| !taken) {
            for day in [Some(other.day), other.value_day].into_iter().flatten() {
                free.entry((*minor, day)).or_default().push(index);
            }
        }
    }
    for booking in rest {
        let Some(others) = by_amount.get_mut(&booking.minor) else { continue };
        let days = [booking.value_day, Some(booking.day)].into_iter().flatten();
        let found = days.into_iter().find_map(|day| {
            let candidates = free.get_mut(&(booking.minor, day))?;
            // One may be there under both of its days.
            std::iter::from_fn(|| candidates.pop()).find(|index| !others[*index].1)
        });
        if let Some(index) = found {
            others[index].1 = true;
            shared += 1;
        }
    }
    (shared, few.len())
}

#[cfg(test)]
mod tests;
