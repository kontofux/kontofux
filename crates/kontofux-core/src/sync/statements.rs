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
//! the entries that are no bookings which it doesn't list.

use std::collections::HashMap;

use crate::extras::{keys, Key, Record, Scope};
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

/// What tells the statements of an account apart.
type Identity = (Date, Option<Box<str>>);

fn identity(day: Date, extras: &BankExtras) -> Identity {
    (day, extras.text(keys::STATEMENT_NUMBER).map(Into::into))
}

impl Database {
    /// Keeps what `statements` of the account, read on `today`, say. Nothing
    /// for an account that doesn't exist.
    pub(crate) fn record_statements(&mut self, account_id: u64, statements: Vec<BankStatement>, today: Date) {
        self.record_up_to(MAX_STATEMENTS_PER_ACCOUNT, account_id, statements, today);
    }

    fn record_up_to(&mut self, most: usize, account_id: u64, statements: Vec<BankStatement>, today: Date) {
        let Some(account) = self.account(account_id) else { return };
        let mut read: Vec<StatementRecord> = Vec::new();
        let mut places: HashMap<Identity, usize> = HashMap::new();
        for BankStatement { day, extras } in statements {
            let extras = without_known(extras, account);
            if extras.is_empty() {
                continue;
            }
            // A day still to come is not believed, like a balance's.
            let day = day.map_or(today, |day| day.min(today));
            match places.entry(identity(day, &extras)) {
                // Two statements of one read, e.g. the pending entries after
                // the booked ones: neither is later than the other.
                std::collections::hash_map::Entry::Occupied(place) => {
                    read[*place.get()].extras.fill_from(&extras);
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

/// What a statement read again says (`latest`) with what was `stored` of
/// it. The latest values win, but a read of fewer days lists fewer entries:
/// the stored ones it doesn't list stay (unless there is no room for them),
/// and of the entries that couldn't be read, the read that counted more is
/// kept.
fn merged(latest: &BankExtras, stored: &BankExtras) -> BankExtras {
    let mut merged = latest.with_entries_of(stored, &ENTRY_LISTS, Scope::Statement).unwrap_or_else(|| latest.clone());
    let unreadable = |extras: &BankExtras| extras.get(keys::UNREADABLE).unwrap_or(0);
    if unreadable(stored) > unreadable(&merged) {
        let mut without = merged.edit();
        [keys::UNREADABLE.number(), keys::UNREADABLE_ENTRIES.number()].into_iter().for_each(|key| without.remove(key));
        merged = without.build();
    }
    merged.fill_from(stored);
    merged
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
        database.record_statements(id, vec![first, statement(Some(day(9)), "6", "other")], TODAY);
        let mut again = statement(Some(day(10)), "7", "new").extras.edit();
        again.text(keys::STATEMENT_ID, "B");

        let again = BankStatement { day: Some(day(10)), extras: again.build() };
        database.record_statements(id, vec![again.clone()], TODAY);

        assert_eq!(kept(&database), [(day(10), Some("7"), Some("new")), (day(9), Some("6"), Some("other"))]);
        let extras = &database.statement_records[0].extras;
        assert_eq!(extras.text(keys::STATEMENT_ID), Some("B"), "no identity: banks make a new one each time");
        assert_eq!(extras.get(keys::UNREADABLE), Some(2), "not repeated");

        let before = database.clone();
        database.record_statements(id, vec![again], TODAY);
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
        database.record_statements(id, vec![read(&[], &["60 days ago", "1.005 EUR"], vec![rate(2)])], TODAY);

        database.record_statements(id, vec![read(&["Announcement"], &["1.005 EUR"], vec![rate(2)])], TODAY);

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
        database.record_statements(id, pages, TODAY);
        database.record_statements(id, vec![statement(Some(day(11)), "7/1", "c")], TODAY);
        assert_eq!(database.statement_records.len(), 3);

        let other = database.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
        database.record_statements(other, vec![statement(Some(day(10)), "7/1", "d")], TODAY);
        assert_eq!(database.statement_records.len(), 4, "another account");
    }

    #[test]
    fn two_statements_of_one_read_are_both_kept_as_far_as_they_differ() {
        let (mut database, id) = database();
        let booked = statement(Some(day(16)), "", "booked");
        let mut pending = BankExtras::builder();
        pending.text(keys::NOTES, "pending").put(keys::UNREADABLE, 1);
        database.record_statements(id, vec![booked, BankStatement { day: None, extras: pending.build() }], TODAY);
        assert_eq!(kept(&database), [(TODAY, None, Some("booked"))]);
        assert_eq!(database.statement_records[0].extras.get(keys::UNREADABLE), Some(1));
    }

    #[test]
    fn a_statement_without_a_day_or_of_a_later_one_is_of_the_day_it_was_read() {
        let (mut database, id) = database();
        let statements = vec![statement(None, "1", "a"), statement(Some(day(30)), "2", "b")];
        database.record_statements(id, statements, TODAY);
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
        database.record_statements(id, vec![identified("Alex Example", Currency::EUR)], TODAY);
        assert!(database.statement_records.is_empty(), "it says nothing");
        let usd = Currency::new("USD").unwrap();
        database.record_statements(id, vec![identified("A. Example", usd)], TODAY);
        let extras = &database.statement_records[0].extras;
        assert_eq!((extras.text(keys::NAME), extras.text(keys::BIC)), (Some("A. Example"), None));
        assert_eq!(extras.get(keys::CURRENCY), Some(usd));
    }

    #[test]
    fn the_oldest_statements_go_beyond_the_most_of_an_account() {
        let (mut database, id) = database();
        let other = database.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
        database.record_statements(other, vec![statement(Some(day(1)), "1", "other")], TODAY);
        let of = |days: &[u32]| days.iter().map(|d| statement(Some(day(*d)), &d.to_string(), "x")).collect::<Vec<_>>();
        database.record_up_to(3, id, of(&[5, 3, 4]), TODAY);
        database.record_up_to(3, id, of(&[6, 2, 3]), TODAY);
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
            database.record_statements(id, statements, Date::MAX);
        }
        let last = first.add_days(MAX_STATEMENTS_PER_ACCOUNT as i64 - 1);
        let again = (0..10).map(|d| statement(Some(last.add_days(d - 5)), "1/1", "new")).collect();
        let start = std::time::Instant::now();
        database.record_statements(1, again, Date::MAX);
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
        database.record_statements(id, statements, TODAY);
        let newest = database.newest_statement(id, |extras| extras.text(keys::NOTES).is_some());
        assert_eq!(newest.map(|record| record.day), Some(day(5)));
        assert!(database.newest_statement(id + 1, |_| true).is_none());
    }
}
