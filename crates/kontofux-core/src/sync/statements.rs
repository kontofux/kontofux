/* sync/statements.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Keeping what the banks' statements say beyond their transactions
//! ([`StatementRecord`]): balances, totals, the period, notes, interest
//! conditions and entries that are no transactions.
//!
//! An account has one record per day and statement number. The bank's
//! identification of a statement can't tell them apart: for an overlapping
//! range it makes a new one each time. What is read later is the bank's last
//! word and replaces what it says again; what it doesn't repeat (a sync
//! reads fewer days of the same statement than the last one) stays, also
//! the entries that are no bookings which it doesn't list, and the balances
//! of other days: the oldest ones say how far back the history is right
//! (`crate::known_balance`).

use std::collections::HashMap;

use crate::extras::{keys, Key, Moment, Record, Scope};
use crate::{Account, BankExtras, Database, Date, StatementRecord};

/// The most statements kept per account: decades of daily ones. Beyond
/// that, the oldest are forgotten.
pub const MAX_STATEMENTS_PER_ACCOUNT: usize = 20_000;

/// What a bank said in one statement beyond its transactions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BankStatement {
    /// The day of its closing balance, else of its last booking, if it names
    /// either.
    pub day: Option<Date>,
    pub extras: BankExtras,
}

/// Where statements were read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadFrom {
    /// Asked of the bank: they say what it knows on the day of the read.
    Bank,
    /// A file, which may be from any day.
    File,
}

/// What tells the statements of an account apart.
type Identity = (Date, Option<Box<str>>);

fn identity(day: Date, extras: &BankExtras) -> Identity {
    (day, extras.text(keys::STATEMENT_NUMBER).map(Into::into))
}

impl Database {
    /// Keeps what `statements` of the account, read on `today`, say. Nothing
    /// for an account that doesn't exist.
    pub(crate) fn record_statements(
        &mut self,
        account_id: u64,
        statements: Vec<BankStatement>,
        from: ReadFrom,
        today: Date,
    ) {
        self.record_up_to(MAX_STATEMENTS_PER_ACCOUNT, account_id, statements, from, today);
    }

    fn record_up_to(
        &mut self,
        most: usize,
        account_id: u64,
        statements: Vec<BankStatement>,
        from: ReadFrom,
        today: Date,
    ) {
        let Some(account) = self.account(account_id) else { return };
        let mut read: Vec<StatementRecord> = Vec::new();
        let mut places: HashMap<Identity, usize> = HashMap::new();
        for BankStatement { day, extras } in statements {
            let extras = with_moment_read(without_known(extras, account), from, today);
            if extras.is_empty() {
                continue;
            }
            // A day still to come is not believed, like a balance's.
            let day = day.map_or(today, |day| day.min(today));
            match places.entry(identity(day, &extras)) {
                // Two statements of one read, e.g. the pending entries after
                // the booked ones: neither is later than the other.
                std::collections::hash_map::Entry::Occupied(place) => {
                    let first = &mut read[*place.get()].extras;
                    let mut both = first.clone();
                    both.fill_from(&extras);
                    *first = with_balances(both, first, &extras, |a, b| {
                        says_the_same(a, b) && a.get(keys::AMOUNT) == b.get(keys::AMOUNT)
                    });
                }
                std::collections::hash_map::Entry::Vacant(place) => {
                    place.insert(read.len());
                    read.push(StatementRecord { account_id, day, extras });
                }
            }
        }
        if read.is_empty() {
            return;
        }

        let mut count = 0;
        for stored in self.statement_records.iter_mut().filter(|record| record.account_id == account_id) {
            count += 1;
            if let Some(place) = places.remove(&identity(stored.day, &stored.extras)) {
                stored.extras = merged(&read[place].extras, &stored.extras);
            }
        }
        let mut new: Vec<usize> = places.into_values().collect();
        new.sort_unstable();
        count += new.len();
        self.statement_records.extend(new.into_iter().map(|place| read[place].clone()));
        self.forget_oldest_statements(account_id, count.saturating_sub(most));
    }

    /// Removes the `excess` oldest statements of the account.
    fn forget_oldest_statements(&mut self, account_id: u64, excess: usize) {
        if excess == 0 {
            return;
        }
        let of_account = |record: &&StatementRecord| record.account_id == account_id;
        let mut days: Vec<Date> = self.statement_records.iter().filter(of_account).map(|record| record.day).collect();
        days.sort_unstable();
        let last = days[excess - 1];
        // Of several on the last of these days the first ones go.
        let mut left = excess;
        self.statement_records.retain(|record| {
            let forget = left > 0 && record.account_id == account_id && record.day <= last;
            left -= usize::from(forget);
            !forget
        });
    }

    /// The newest statement of the account that `says` something.
    pub fn newest_statement(&self, account_id: u64, says: impl Fn(&BankExtras) -> bool) -> Option<&StatementRecord> {
        let of_account = self.statement_records.iter().filter(|record| record.account_id == account_id);
        of_account.filter(|record| says(&record.extras)).max_by_key(|record| record.day)
    }
}

/// The lists of a statement's entries that are no bookings, in the order
/// `keys::NESTED` numbers them.
const ENTRY_LISTS: [Key<[Record]>; 3] = [keys::INFORMATION_ENTRIES, keys::UNUSABLE_ENTRIES, keys::UNCOUNTED_MOVEMENTS];

/// The number of a closing balance in [`keys::BALANCE_KIND`].
const CLOSING: i64 = 2;
/// The most balances one statement keeps from several reads.
const MAX_BALANCES: usize = 100;

/// What a statement read again says (`latest`) with what was `stored` of
/// it. The latest values win, but a read of fewer days lists fewer entries:
/// the stored ones it doesn't list stay (unless there is no room for them),
/// and of the entries that couldn't be read, the read that counted more is
/// kept. Of the balances, one of the same kind and day is replaced.
fn merged(latest: &BankExtras, stored: &BankExtras) -> BankExtras {
    let mut merged = latest.with_entries_of(stored, &ENTRY_LISTS, Scope::Statement).unwrap_or_else(|| latest.clone());
    let unreadable = |extras: &BankExtras| extras.get(keys::UNREADABLE).unwrap_or(0);
    if unreadable(stored) > unreadable(&merged) {
        let mut without = merged.edit();
        [keys::UNREADABLE.number(), keys::UNREADABLE_ENTRIES.number()].into_iter().for_each(|key| without.remove(key));
        merged = without.build();
    }
    merged.fill_from(stored);
    with_balances(merged, latest, stored, says_the_same)
}

/// Whether two balances are of the same kind and day.
fn says_the_same(a: &Record, b: &Record) -> bool {
    a.get(keys::BALANCE_KIND) == b.get(keys::BALANCE_KIND) && a.get(keys::DAY) == b.get(keys::DAY)
}

/// `merged`, made of what the statements `first` and `other` say, with the
/// balances of both: those of `first`, then those of `other` that aren't
/// `known` among them (beyond [`MAX_BALANCES`] only the oldest of these). The
/// credit lines go with their balances, numbered anew; where `first` names
/// any, those of `other`'s known balances are left out.
///
/// A balance of `other` that is of the day the bank made that statement, or
/// a later one, isn't that day's last word. It notes when that was
/// ([`keys::AS_OF`]), as `merged` says only when `first` was made.
fn with_balances(
    merged: BankExtras,
    first: &BankExtras,
    other: &BankExtras,
    known: impl Fn(&Record, &Record) -> bool,
) -> BankExtras {
    let others = other.records(keys::BALANCES);
    if others.is_empty() {
        return merged;
    }
    let mut balances = first.records(keys::BALANCES).to_vec();
    let own = balances.len();
    let mut added: Vec<usize> =
        (0..others.len()).filter(|&at| !balances.iter().any(|balance| known(balance, &others[at]))).collect();
    added.sort_by_key(|&at| others[at].get(keys::DAY));
    added.truncate(MAX_BALANCES.saturating_sub(own));
    added.sort_unstable();

    let made = other.get(keys::PREPARED_AT);
    balances.extend(added.iter().map(|&at| {
        let balance = &others[at];
        let day = balance.get(keys::DAY);
        let unfinished = made.filter(|made| day.is_some_and(|day| day >= made.date));
        match unfinished.filter(|_| balance.get(keys::AS_OF).is_none()) {
            Some(made) => {
                let mut noted = balance.edit();
                noted.put(keys::AS_OF, made);
                noted.build().unwrap_or_else(|| balance.clone())
            }
            None => balance.clone(),
        }
    }));

    // Where the balances of `other` are now, from 1.
    let own_lines = first.records(keys::CREDIT_LINES);
    let place = |number: i64| {
        let at = usize::try_from(number.checked_sub(1)?).ok()?;
        let balance = others.get(at)?;
        let place = match added.iter().position(|&added| added == at) {
            Some(index) => own + index,
            None if own_lines.is_empty() => balances[..own].iter().position(|own| known(own, balance))?,
            None => return None,
        };
        i64::try_from(place + 1).ok()
    };
    let lines = other.records(keys::CREDIT_LINES).iter().filter_map(|line| {
        let mut moved = line.edit();
        moved.put(keys::BALANCE_NUMBER, place(line.get(keys::BALANCE_NUMBER)?)?);
        moved.build()
    });
    let lines: Vec<Record> = own_lines.iter().cloned().chain(lines).collect();

    let mut joined = merged.edit();
    for (list, records) in [(keys::BALANCES, balances), (keys::CREDIT_LINES, lines)] {
        joined.remove(list.number());
        joined.records(list, records);
    }
    let joined = joined.build();
    match joined.check(Scope::Statement) {
        Ok(()) => joined,
        Err(_) => merged,
    }
}

/// `extras` of a statement read on `today`, where the bank doesn't say when it
/// was made (MT940): its closing balances note the day of the read
/// ([`keys::AS_OF`]). One read from the bank after its day has that day's last
/// word; one read on its day, or before it, hasn't, which would be lost once
/// later days are read. A file may have been made at any time, also at noon
/// of a day long past: from one only those of the day of the import or later
/// note it, as they can't have the last word.
fn with_moment_read(extras: BankExtras, from: ReadFrom, today: Date) -> BankExtras {
    let notes = |balance: &Record| {
        balance.get(keys::BALANCE_KIND) == Some(CLOSING)
            && balance.get(keys::AS_OF).is_none()
            && balance.get(keys::DAY).is_some_and(|day| from == ReadFrom::Bank || day >= today)
    };
    let balances = extras.records(keys::BALANCES);
    if extras.get(keys::PREPARED_AT).is_some() || !balances.iter().any(notes) {
        return extras;
    }
    let noted = balances.iter().map(|balance| {
        let mut noted = balance.edit();
        if notes(balance) {
            noted.put(keys::AS_OF, Moment { date: today, time: None });
        }
        noted.build().unwrap_or_else(|| balance.clone())
    });
    let noted = noted.collect();
    let mut changed = extras.edit();
    changed.records(keys::BALANCES, noted);
    changed.build()
}

/// `extras` without what the account has fields for, as the bank says it
/// again in every statement.
fn without_known(extras: BankExtras, account: &Account) -> BankExtras {
    let known = [
        (keys::NAME, account.owner.as_deref()),
        (keys::IBAN, account.iban.as_deref()),
        (keys::BIC, account.bic.as_deref()),
        (keys::ACCOUNT_NUMBER, account.account_number.as_deref()),
        (keys::BANK_CODE, account.bank_code.as_deref()),
    ];
    let known = known.into_iter().filter(|(key, known)| known.is_some() && extras.text(*key) == *known);
    let mut known: Vec<u16> = known.map(|(key, _)| key.number()).collect();
    if extras.get(keys::CURRENCY) == Some(account.currency()) {
        known.push(keys::CURRENCY.number());
    }
    if known.is_empty() {
        return extras;
    }
    let mut kept = extras.edit();
    known.into_iter().for_each(|key| kept.remove(key));
    kept.build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extras::ExactAmount;
    use crate::{AccountType, Currency, Money};

    const TODAY: Date = Date::new(2026, 11, 16).unwrap();

    fn day(day: u32) -> Date {
        Date::new(2026, 11, day).unwrap()
    }

    fn statement(on: Option<Date>, number: &str, notes: &str) -> BankStatement {
        let mut extras = BankExtras::builder();
        extras.text(keys::STATEMENT_NUMBER, number).text(keys::NOTES, notes);
        BankStatement { day: on, extras: extras.build() }
    }

    fn database() -> (Database, u64) {
        let mut database = Database::empty();
        let id = database.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        (database, id)
    }

    /// Day, number and note of each record.
    fn kept(database: &Database) -> Vec<(Date, Option<&str>, Option<&str>)> {
        let records = database.statement_records.iter();
        records.map(|r| (r.day, r.extras.text(keys::STATEMENT_NUMBER), r.extras.text(keys::NOTES))).collect()
    }

    #[test]
    fn a_later_read_of_a_statement_replaces_what_it_repeats() {
        let (mut database, id) = database();
        let mut first = statement(Some(day(10)), "7", "old").extras.edit();
        first.text(keys::STATEMENT_ID, "A").put(keys::UNREADABLE, 2);
        let first = BankStatement { day: Some(day(10)), extras: first.build() };
        database.record_statements(id, vec![first, statement(Some(day(9)), "6", "other")], ReadFrom::Bank, TODAY);
        let mut again = statement(Some(day(10)), "7", "new").extras.edit();
        again.text(keys::STATEMENT_ID, "B");

        let again = BankStatement { day: Some(day(10)), extras: again.build() };
        database.record_statements(id, vec![again.clone()], ReadFrom::Bank, TODAY);

        assert_eq!(kept(&database), [(day(10), Some("7"), Some("new")), (day(9), Some("6"), Some("other"))]);
        let extras = &database.statement_records[0].extras;
        assert_eq!(extras.text(keys::STATEMENT_ID), Some("B"), "no identity: banks make a new one each time");
        assert_eq!(extras.get(keys::UNREADABLE), Some(2), "not repeated");

        let before = database.clone();
        database.record_statements(id, vec![again], ReadFrom::Bank, TODAY);
        assert_eq!(database, before);
    }

    /// The first sync of a day reads 90 days, the second one 10: the
    /// entries that are no bookings of the first stay beside the second's.
    #[test]
    fn a_shorter_read_of_a_statement_keeps_the_entries_it_doesnt_list() {
        let entry = |purpose: &str| {
            let mut record = Record::builder();
            record.text(keys::PURPOSE, purpose);
            record.build().unwrap()
        };
        let rate = |owner: i64| {
            let mut record = Record::builder();
            record.put(keys::LIST, i64::from(keys::EXCHANGE_RATES.number())).put(keys::OWNER_NUMBER, owner);
            record.put(keys::EXCHANGE_FROM, Currency::new("USD").unwrap());
            record.build().unwrap()
        };
        let read = |info: &[&str], unusable: &[&str], nested: Vec<Record>| {
            let mut extras = statement(Some(day(10)), "7", "").extras.edit();
            extras.records(keys::INFORMATION_ENTRIES, info.iter().map(|text| entry(text)).collect());
            extras.records(keys::UNUSABLE_ENTRIES, unusable.iter().map(|text| entry(text)).collect());
            extras.records(keys::NESTED, nested);
            BankStatement { day: Some(day(10)), extras: extras.build() }
        };
        let (mut database, id) = database();
        database.record_statements(
            id,
            vec![read(&[], &["60 days ago", "1.005 EUR"], vec![rate(2)])],
            ReadFrom::Bank,
            TODAY,
        );

        database.record_statements(
            id,
            vec![read(&["Announcement"], &["1.005 EUR"], vec![rate(2)])],
            ReadFrom::Bank,
            TODAY,
        );

        let extras = &database.statement_records[0].extras;
        let texts = |key| extras.records(key).iter().map(|record| record.text(keys::PURPOSE)).collect::<Vec<_>>();
        assert_eq!(texts(keys::INFORMATION_ENTRIES), [Some("Announcement")]);
        assert_eq!(texts(keys::UNUSABLE_ENTRIES), [Some("1.005 EUR"), Some("60 days ago")]);
        let owners: Vec<_> = extras.records(keys::NESTED).iter().map(|record| record.get(keys::OWNER_NUMBER)).collect();
        assert_eq!(owners, [Some(2)], "the rate of the entry it was of");
    }

    #[test]
    fn statements_are_told_apart_by_day_and_number() {
        let (mut database, id) = database();
        let pages = vec![statement(Some(day(10)), "7/1", "a"), statement(Some(day(10)), "7/2", "b")];
        database.record_statements(id, pages, ReadFrom::Bank, TODAY);
        database.record_statements(id, vec![statement(Some(day(11)), "7/1", "c")], ReadFrom::Bank, TODAY);
        assert_eq!(database.statement_records.len(), 3);

        let other = database.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
        database.record_statements(other, vec![statement(Some(day(10)), "7/1", "d")], ReadFrom::Bank, TODAY);
        assert_eq!(database.statement_records.len(), 4, "another account");
    }

    #[test]
    fn two_statements_of_one_read_are_both_kept_as_far_as_they_differ() {
        let (mut database, id) = database();
        let booked = statement(Some(day(16)), "", "booked");
        let mut pending = BankExtras::builder();
        pending.text(keys::NOTES, "pending").put(keys::UNREADABLE, 1);
        database.record_statements(
            id,
            vec![booked, BankStatement { day: None, extras: pending.build() }],
            ReadFrom::Bank,
            TODAY,
        );
        assert_eq!(kept(&database), [(TODAY, None, Some("booked"))]);
        assert_eq!(database.statement_records[0].extras.get(keys::UNREADABLE), Some(1));
    }

    const OPENING: i64 = 1;

    /// A statement of the 10th made on `made`: its balances (kind, day and
    /// amount) and credit lines (the number of a balance, and a name).
    fn with_balances_of(made: Date, balances: &[(i64, Date, i64)], lines: &[(i64, &str)]) -> BankStatement {
        let mut extras = BankExtras::builder();
        extras.put(keys::PREPARED_AT, Moment { date: made, time: None });
        let balance = |&(kind, day, minor): &(i64, Date, i64)| {
            let mut record = Record::builder();
            let amount = ExactAmount::of(Money::from_minor(minor, Currency::EUR));
            record.put(keys::BALANCE_KIND, kind).put(keys::DAY, day).put(keys::AMOUNT, amount);
            record.build().unwrap()
        };
        let line = |&(number, name): &(i64, &str)| {
            let mut record = Record::builder();
            record.put(keys::BALANCE_NUMBER, number).text(keys::LABEL, name);
            record.build().unwrap()
        };
        extras.records(keys::BALANCES, balances.iter().map(balance).collect());
        extras.records(keys::CREDIT_LINES, lines.iter().map(line).collect());
        BankStatement { day: Some(day(10)), extras: extras.build() }
    }

    /// Kind, day of the month, amount and the day it is said to be of, and
    /// the credit lines with the number of their balance.
    type Balances<'a> = (Vec<(i64, u32, i64, Option<u32>)>, Vec<(i64, &'a str)>);

    fn balances_kept(database: &Database) -> Balances<'_> {
        let [record] = &database.statement_records[..] else { panic!("one statement") };
        let balance = |record: &Record| {
            let amount = record.get(keys::AMOUNT).and_then(ExactAmount::to_money).unwrap();
            let as_of = record.get(keys::AS_OF).map(|moment| moment.date.day());
            (record.get(keys::BALANCE_KIND).unwrap(), record.get(keys::DAY).unwrap().day(), amount.minor(), as_of)
        };
        let line = |record: &'_ Record| record.get(keys::BALANCE_NUMBER).unwrap();
        let lines = record.extras.records(keys::CREDIT_LINES);
        (
            record.extras.records(keys::BALANCES).iter().map(balance).collect(),
            lines.iter().map(|record| (line(record), record.text(keys::LABEL).unwrap())).collect(),
        )
    }

    /// The first sync of a day reads 90 days, the next one 10: the opening
    /// balance of the first proves far more of the history.
    #[test]
    fn a_shorter_read_of_a_statement_keeps_the_older_balances() {
        let (mut database, id) = database();
        let first = [(OPENING, day(1), 500), (CLOSING, day(10), 900)];
        database.record_statements(
            id,
            vec![with_balances_of(day(10), &first, &[(1, "old"), (2, "now")])],
            ReadFrom::Bank,
            TODAY,
        );

        let second = [(CLOSING, day(10), 950), (OPENING, day(8), 700)];
        let again = with_balances_of(day(11), &second, &[(1, "newer")]);
        database.record_statements(id, vec![again.clone()], ReadFrom::Bank, TODAY);

        // The closing balance is the later read's; the old opening one comes
        // after its own, and its credit line with it.
        let expected = (
            vec![(CLOSING, 10, 950, None), (OPENING, 8, 700, None), (OPENING, 1, 500, None)],
            vec![(1, "newer"), (3, "old")],
        );
        assert_eq!(balances_kept(&database), expected);

        let before = database.clone();
        database.record_statements(id, vec![again], ReadFrom::Bank, TODAY);
        assert_eq!(database, before, "read again, nothing changes");
    }

    #[test]
    fn credit_lines_only_the_earlier_read_names_go_to_the_same_balances() {
        let (mut database, id) = database();
        let first = [(OPENING, day(1), 500), (CLOSING, day(10), 900)];
        database.record_statements(
            id,
            vec![with_balances_of(day(10), &first, &[(2, "closing"), (1, "old")])],
            ReadFrom::Bank,
            TODAY,
        );
        let second = [(CLOSING, day(10), 950)];
        database.record_statements(id, vec![with_balances_of(day(11), &second, &[])], ReadFrom::Bank, TODAY);
        assert_eq!(balances_kept(&database).1, [(1, "closing"), (2, "old")]);
    }

    /// Which moment a balance is of would be lost with the time its
    /// statement was made: read at noon, it isn't the day's last word.
    #[test]
    fn a_kept_balance_of_the_day_it_was_made_says_so() {
        let (mut database, id) = database();
        let first = [(CLOSING, day(9), 800), (CLOSING, day(10), 900), (OPENING, day(10), 810)];
        database.record_statements(id, vec![with_balances_of(day(10), &first, &[])], ReadFrom::Bank, TODAY);
        database.record_statements(id, vec![with_balances_of(day(12), &[], &[])], ReadFrom::Bank, TODAY);
        let kept = [(CLOSING, 9, 800, None), (CLOSING, 10, 900, Some(10)), (OPENING, 10, 810, Some(10))];
        assert_eq!(balances_kept(&database).0, kept);
    }

    /// MT940 doesn't say when a statement was made. From the bank, a closing
    /// balance notes the day it was read: after its day it has that day's last
    /// word, on its day it hasn't. A file may be of any time.
    #[test]
    fn a_closing_balance_notes_the_day_it_was_read_where_the_bank_doesnt_say_when_it_was_made() {
        let statement = |on: u32, balances: &[(i64, Date, i64)]| {
            let mut extras = with_balances_of(day(on), balances, &[]).extras.edit();
            extras.remove(keys::PREPARED_AT.number());
            BankStatement { day: Some(day(10)), extras: extras.build() }
        };
        let read = |from: ReadFrom, on: u32, statement: BankStatement| {
            let (mut database, id) = database();
            database.record_statements(id, vec![statement], from, day(on));
            let kept = balances_kept(&database).0;
            (database, id, kept)
        };
        let balances = [(OPENING, day(10), 1), (CLOSING, day(9), 2), (CLOSING, day(10), 3), (CLOSING, day(11), 4)];
        let with = |notes: [Option<u32>; 3]| {
            let [ninth, tenth, eleventh] = notes;
            [(OPENING, 10, 1, None), (CLOSING, 9, 2, ninth), (CLOSING, 10, 3, tenth), (CLOSING, 11, 4, eleventh)]
        };
        for (from, on, notes) in [
            (ReadFrom::Bank, 10, [Some(10), Some(10), Some(10)]),
            (ReadFrom::Bank, 12, [Some(12), Some(12), Some(12)]),
            (ReadFrom::File, 10, [None, Some(10), Some(10)]),
            (ReadFrom::File, 12, [None, None, None]),
        ] {
            assert_eq!(read(from, on, statement(on, &balances)).2, with(notes), "{from:?} on the {on}th");
        }

        // Read again a day later: the later word, with its day.
        for (from, note) in [(ReadFrom::Bank, Some(11)), (ReadFrom::File, None)] {
            let (mut database, id, _) = read(from, 10, statement(10, &balances));
            database.record_statements(id, vec![statement(11, &[(CLOSING, day(10), 5)])], from, day(11));
            let now = balances_kept(&database).0;
            let tenth: Vec<_> = now.into_iter().filter(|(kind, on, ..)| (*kind, *on) == (CLOSING, 10)).collect();
            assert_eq!(tenth, [(CLOSING, 10, 5, note)], "{from:?}");
        }
        // One read at noon that is kept beside later ones stays one of noon.
        let (mut database, id, _) = read(ReadFrom::Bank, 10, statement(10, &balances[2..3]));
        for on in [11, 12] {
            database.record_statements(id, vec![statement(on, &[(CLOSING, day(9), 2)])], ReadFrom::Bank, day(on));
        }
        assert_eq!(balances_kept(&database).0, [(CLOSING, 9, 2, Some(12)), (CLOSING, 10, 3, Some(10))]);

        // A time the bank gives stays.
        let mut timed = statement(10, &[(CLOSING, day(10), 3)]);
        let at_noon = Moment { date: day(10), time: crate::extras::TimeOfDay::new(12 * 3_600, None).ok() };
        let mut balance = timed.extras.records(keys::BALANCES)[0].edit();
        balance.put(keys::AS_OF, at_noon);
        let mut extras = timed.extras.edit();
        extras.records(keys::BALANCES, vec![balance.build().unwrap()]);
        timed.extras = extras.build();
        let (database, ..) = read(ReadFrom::Bank, 12, timed);
        assert_eq!(database.statement_records[0].extras.records(keys::BALANCES)[0].get(keys::AS_OF), Some(at_noon));
        // Where the bank says when it was made, nothing is noted.
        assert_eq!(read(ReadFrom::Bank, 12, with_balances_of(day(12), &balances, &[])).2, with([None; 3]));
    }

    #[test]
    fn two_statements_of_one_read_keep_the_balances_of_both() {
        let (mut database, id) = database();
        let one = with_balances_of(day(12), &[(OPENING, day(9), 1), (CLOSING, day(10), 2)], &[(1, "a")]);
        let two = with_balances_of(day(12), &[(OPENING, day(9), 1), (CLOSING, day(10), 3)], &[(2, "b")]);
        database.record_statements(id, vec![one, two], ReadFrom::Bank, TODAY);
        let kept = vec![(OPENING, 9, 1, None), (CLOSING, 10, 2, None), (CLOSING, 10, 3, None)];
        assert_eq!(balances_kept(&database), (kept, vec![(1, "a"), (3, "b")]), "neither is later than the other");
    }

    #[test]
    fn of_many_balances_the_oldest_stay() {
        let (mut database, id) = database();
        let start = Date::new(2026, 1, 1).unwrap();
        // One read a day of a statement whose day stays the same.
        for read in 0..150 {
            let opening = [(OPENING, start.add_days(read), read)];
            database.record_statements(id, vec![with_balances_of(day(12), &opening, &[])], ReadFrom::Bank, TODAY);
        }
        let kept: Vec<i64> = balances_kept(&database).0.into_iter().map(|(_, _, minor, _)| minor).collect();
        assert_eq!(kept.len(), MAX_BALANCES);
        assert_eq!((kept[0], kept.iter().min()), (149, Some(&0)), "the newest and the oldest");
    }

    #[test]
    fn a_statement_without_a_day_or_of_a_later_one_is_of_the_day_it_was_read() {
        let (mut database, id) = database();
        let statements = vec![statement(None, "1", "a"), statement(Some(day(30)), "2", "b")];
        database.record_statements(id, statements, ReadFrom::Bank, TODAY);
        assert!(database.statement_records.iter().all(|record| record.day == TODAY));
    }

    #[test]
    fn what_the_account_says_itself_is_not_kept_again() {
        let (mut database, id) = database();
        let account = database.account_mut(id).unwrap();
        (account.owner, account.bic) = (Some("Alex Example".into()), Some("DEMODEFFXXX".into()));
        let identified = |name: &str, currency| {
            let mut extras = BankExtras::builder();
            extras.text(keys::NAME, name).text(keys::BIC, "DEMODEFFXXX").put(keys::CURRENCY, currency);
            BankStatement { day: Some(day(1)), extras: extras.build() }
        };
        database.record_statements(id, vec![identified("Alex Example", Currency::EUR)], ReadFrom::Bank, TODAY);
        assert!(database.statement_records.is_empty(), "it says nothing");
        let usd = Currency::new("USD").unwrap();
        database.record_statements(id, vec![identified("A. Example", usd)], ReadFrom::Bank, TODAY);
        let extras = &database.statement_records[0].extras;
        assert_eq!((extras.text(keys::NAME), extras.text(keys::BIC)), (Some("A. Example"), None));
        assert_eq!(extras.get(keys::CURRENCY), Some(usd));
    }

    #[test]
    fn the_oldest_statements_go_beyond_the_most_of_an_account() {
        let (mut database, id) = database();
        let other = database.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
        database.record_statements(other, vec![statement(Some(day(1)), "1", "other")], ReadFrom::Bank, TODAY);
        let of = |days: &[u32]| days.iter().map(|d| statement(Some(day(*d)), &d.to_string(), "x")).collect::<Vec<_>>();
        database.record_up_to(3, id, of(&[5, 3, 4]), ReadFrom::Bank, TODAY);
        database.record_up_to(3, id, of(&[6, 2, 3]), ReadFrom::Bank, TODAY);
        let days: Vec<(u64, u32)> = database.statement_records.iter().map(|r| (r.account_id, r.day.day())).collect();
        assert_eq!(days, [(other, 1), (id, 5), (id, 4), (id, 6)]);
    }

    /// Ten accounts with the most statements each, of which the days of a
    /// usual sync come again. Run in a release build.
    #[test]
    #[ignore = "a measurement"]
    fn statements_join_a_long_history_quickly() {
        let mut database = Database::empty();
        let first = Date::new(1970, 1, 1).unwrap();
        for account in 0..10 {
            let name = format!("Account {account}");
            let id = database.add_account("Bank", name, AccountType::Checking, Money::zero(Currency::EUR));
            let days = (0..MAX_STATEMENTS_PER_ACCOUNT as i64).map(|d| first.add_days(d));
            let statements = days.map(|day| statement(Some(day), "1/1", "a note of usual length")).collect();
            database.record_statements(id, statements, ReadFrom::Bank, Date::MAX);
        }
        let last = first.add_days(MAX_STATEMENTS_PER_ACCOUNT as i64 - 1);
        let again = (0..10).map(|d| statement(Some(last.add_days(d - 5)), "1/1", "new")).collect();
        let start = std::time::Instant::now();
        database.record_statements(1, again, ReadFrom::Bank, Date::MAX);
        let taken = start.elapsed();
        println!("10 statements into {}: {taken:?}", database.statement_records.len());
        assert!(taken.as_millis() < 100, "{taken:?}");
    }

    #[test]
    fn the_newest_statement_that_says_something_is_found() {
        let (mut database, id) = database();
        let statements = vec![
            statement(Some(day(3)), "3", "c"),
            statement(Some(day(5)), "5", "e"),
            statement(Some(day(7)), "7", ""),
        ];
        database.record_statements(id, statements, ReadFrom::Bank, TODAY);
        let newest = database.newest_statement(id, |extras| extras.text(keys::NOTES).is_some());
        assert_eq!(newest.map(|record| record.day), Some(day(5)));
        assert!(database.newest_statement(id + 1, |_| true).is_none());
    }
}
