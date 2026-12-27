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
//! - one that agrees (at the end of its day or of the day before, as banks
//!   mean either) proves everything since;
//! - the first one that reliably doesn't ends the known part at the last one
//!   that agreed, else at the balance's own day: whatever agrees further
//!   back proves nothing about the days between;
//! - one the bank made on its own day, or that is right after some of the
//!   day's bookings, is no contradiction: more was booked later that day.
//!
//! Before the oldest one that agreed nobody confirms the trace. It is
//! believed back to the first booking, unless something says that bookings
//! may be there twice or don't add up ([`Doubts`]): then only since that.

use std::collections::HashMap;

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
                        trace_kept(account, entries, link, records, today)
                    } else {
                        trace_by_hand(account, &entries.manual, today)
                    }
                }
            })
            .collect()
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

/// The trace of an account whose balance comes from a bank or from files.
fn trace_kept(
    account: &Account,
    entries: Entries,
    link: Option<&AccountLink>,
    records: &[&StatementRecord],
    today: Date,
) -> BalanceTrace {
    let Some(balance_day) = account.balance_date.map(|day| day.min(today)) else {
        return BalanceTrace::only_now(account, account.balance, KnownSince::Never, UnknownBalance::Undated);
    };
    let anchors = Anchors::of(&entries, link, balance_day);
    let stated = stated_balances(records, account.currency());
    let now = i128::from(account.balance.minor());
    let mut found = None;
    let choices = anchors.choices();
    let certain = choices.len() == 1;
    for (with_ahead, with_doubtful) in choices {
        let by_hand = || anchors.by_hand.iter().chain(anchors.doubtful.iter().filter(|_| with_doubtful)).copied();
        let of_bank = || anchors.settled.iter().chain(anchors.ahead.iter().filter(|_| with_ahead)).copied();
        let not_in_it = anchors.later.iter().chain(anchors.ahead.iter().filter(|_| !with_ahead));
        let until = not_in_it.map(|booking| booking.day).min();
        let entered: i128 = by_hand().map(|booking| i128::from(booking.minor)).sum();
        // What the bank's own balance is, without what was entered since.
        let line = Line::new(now - entered, of_bank());
        let evidence = line.compare(&stated, until);
        if certain || evidence.agreed.is_some() {
            found = Some((line, evidence, until, by_hand().collect::<Vec<_>>()));
            break;
        }
    }
    let Some((line, evidence, until, entered)) = found else {
        let known = KnownSince::Day(today);
        return BalanceTrace {
            // It may or may not have those either.
            until: anchors.later.iter().chain(&anchors.ahead).map(|booking| booking.day).min(),
            ..BalanceTrace::only_now(account, account.balance, known, UnknownBalance::Undecided)
        };
    };

    let (since, reason) = known_since(account, &entries, &line, &evidence, link, balance_day);
    let shown = match entered.is_empty() {
        true => line,
        false => Line::new(now, line.bookings.iter().copied().chain(entered)),
    };
    BalanceTrace {
        until,
        opening: shown.opening(),
        ends: shown.ends(),
        ..BalanceTrace::only_now(account, account.balance, KnownSince::Day(since.min(today)), reason)
    }
}

/// Since when the trace `line` is known, given what the stated balances say
/// about it, and why not before.
fn known_since(
    account: &Account,
    entries: &Entries,
    line: &Line<'_>,
    evidence: &Evidence,
    link: Option<&AccountLink>,
    balance_day: Date,
) -> (Date, UnknownBalance) {
    let doubts = Doubts::of(line, &entries.foreign);
    let doubt = doubts.newest(evidence.agreed);
    if evidence.contradicted {
        let twice = matches!(doubt, Some((_, UnknownBalance::Duplicates)));
        let reason = if twice { UnknownBalance::Duplicates } else { UnknownBalance::Disagrees };
        return (evidence.agreed.map_or(balance_day, |agreed| agreed.min(balance_day)), reason);
    }
    // The first sync read these days and found nothing older than the first
    // booking. Many banks give a card's bookings of the last bill only.
    let unsure = account.account_type == AccountType::CreditCard && !entries.sourced.is_empty();
    let read_from = link.filter(|link| link.source_start.is_none() && !unsure).and_then(|link| {
        let offered = link.services.as_ref().and_then(|services| services.retention_days).map_or(i64::MAX, i64::from);
        Some(link.synced_through?.add_days(1 - FIRST_SYNC_DAYS.min(offered.max(1))))
    });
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
    /// The day it was made, or is said to be of, if the bank says so.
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
    fn compare(&self, stated: &[Stated], until: Option<Date>) -> Evidence {
        let mut evidence = Evidence::default();
        for balance in stated.iter().filter(|balance| until.is_none_or(|until| balance.day < until)) {
            let day_before = balance.day.add_days(-1);
            let (before, through) = (self.count_through(day_before), self.count_through(balance.day));
            let agrees_on = if self.after(through) == balance.minor {
                Some(balance.day)
            } else {
                (self.after(before) == balance.minor).then_some(day_before)
            };
            if let Some(day) = agrees_on {
                evidence.agreed = Some(evidence.agreed.map_or(day, |agreed| agreed.min(day)));
                continue;
            }
            // More may have been booked on that day after it was made.
            let unfinished = balance.made.is_some_and(|made| made <= balance.day);
            if !unfinished && !self.is_within_a_day(before, through, balance.minor) {
                evidence.contradicted = true;
                break;
            }
        }
        evidence
    }

    /// Whether `minor` is the balance after some of the bookings `before` to
    /// `through` of one day, which banks list either way round.
    fn is_within_a_day(&self, before: usize, through: usize, minor: i128) -> bool {
        let (start, end) = (self.after(before), self.after(through));
        (before..through).any(|count| {
            let after = self.after(count);
            after == minor || start + (end - after) == minor
        })
    }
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

/// The pairs of `bookings` (by day) that may be one booking from two
/// sources: the same amount, booked at most [`POSSIBLE_DUPLICATE_DAYS`]
/// days apart or one on the other's value date, as an import compares them.
fn pairs(bookings: &[&Booking]) -> Vec<Pair> {
    /// The first and the last day of each source.
    type Sources = Vec<(TransactionSource, Date, Date)>;
    let mut sources: Sources = Vec::new();
    for booking in bookings {
        match sources.iter_mut().find(|(source, _, _)| *source == booking.source) {
            Some((_, _, last)) => *last = booking.day,
            None => sources.push((booking.source, booking.day, booking.day)),
        }
    }
    if sources.len() < 2 {
        return Vec::new();
    }
    let place = |source: TransactionSource| sources.iter().position(|(known, _, _)| *known == source).unwrap_or(0);
    let pair = |a: (usize, Date), b: (usize, Date)| {
        let ((_, first_a, last_a), (_, first_b, last_b)) = (sources[a.0], sources[b.0]);
        let (start, overlap_end) = (first_a.max(first_b), last_a.min(last_b));
        let (earlier, later) = (a.1.min(b.1), a.1.max(b.1));
        (start <= overlap_end && later >= start && earlier <= overlap_end).then_some(Pair {
            earlier,
            later,
            overlap_end,
        })
    };
    let mut pairs = Vec::new();
    // Per amount, the last day of each source; and which sources have it on
    // a day.
    let mut last_days: HashMap<i64, Vec<(usize, Date)>> = HashMap::new();
    let mut on_day: HashMap<(i64, Date), Vec<usize>> = HashMap::new();
    for booking in bookings {
        let source = place(booking.source);
        let seen = last_days.entry(booking.minor).or_default();
        let near = seen
            .iter()
            .filter(|(other, day)| *other != source && day.days_until(booking.day) <= POSSIBLE_DUPLICATE_DAYS);
        pairs.extend(near.filter_map(|&other| pair(other, (source, booking.day))));
        match seen.iter_mut().find(|(other, _)| *other == source) {
            Some((_, day)) => *day = booking.day,
            None => seen.push((source, booking.day)),
        }
        let there = on_day.entry((booking.minor, booking.day)).or_default();
        if !there.contains(&source) {
            there.push(source);
        }
    }
    for booking in bookings {
        let Some(value_day) = booking.value_day else { continue };
        let source = place(booking.source);
        let there = on_day.get(&(booking.minor, value_day)).into_iter().flatten().filter(|other| **other != source);
        pairs.extend(there.filter_map(|&other| pair((other, value_day), (source, booking.day))));
    }
    pairs
}

#[cfg(test)]
mod tests;
