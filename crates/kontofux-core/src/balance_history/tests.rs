/* balance_history/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use super::*;
use crate::depot::{DepotSnapshot, SnapshotSource};
use crate::extras::{keys, ExactAmount, Moment, Record};
use crate::test_support::{big_database, BigDatabase};
use crate::test_util::DEMO_DAY;
use crate::{
    BankExtras, BookingStatus, ImportFormat, StatementRecord, Transaction, TransactionProvenance, TransactionSource,
};

const TODAY: Date = Date::new(2026, 12, 27).unwrap();
/// After the last bookings of [`big_database`].
const YEARS_END: Date = Date::new(2026, 12, 31).unwrap();

fn date(year: i32, month: u32, day: u32) -> Date {
    Date::new(year, month, day).unwrap()
}

/// A day of 2026.
fn day(month: u32, day: u32) -> Date {
    date(2026, month, day)
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn usd(minor: i64) -> Money {
    Money::from_minor(minor, Currency::new("USD").unwrap())
}

/// An account kept by hand that started with `opening` and has these entries.
fn by_hand(database: &mut Database, opening: Money, entries: &[(Date, i64)]) -> u64 {
    let id = database.add_account("Home", format!("By hand {opening:?}"), AccountType::Checking, opening);
    for &(booking_date, minor) in entries {
        let amount = Money::from_minor(minor, opening.currency());
        database.add_transaction(id, Transaction { booking_date, amount, ..Transaction::default() }).unwrap();
    }
    id
}

/// An account of files with this balance on `TODAY` and these bookings.
fn from_file(database: &mut Database, balance: Money, bookings: &[(Date, i64)]) -> u64 {
    let id = database.add_account("Bank", format!("From a file {balance:?}"), AccountType::Checking, balance);
    database.account_mut(id).unwrap().balance_date = Some(TODAY);
    for &(booking_date, minor) in bookings {
        let provenance = TransactionProvenance {
            source: TransactionSource::FileImport(ImportFormat::Csv),
            origin_account_id: Some(id),
            ..TransactionProvenance::default()
        };
        let amount = Money::from_minor(minor, balance.currency());
        let next = database.next_transaction_id();
        database.mark_transaction_ids_used(next);
        let tx = Transaction { id: next, account_id: id, booking_date, amount, provenance, ..Transaction::default() };
        database.transactions.push(tx);
    }
    id
}

fn depot(database: &mut Database, totals: &[(Date, Money)]) -> u64 {
    let id = database.add_account("Bank", "Depot".into(), AccountType::Depot, eur(0));
    for &(as_of, total) in totals {
        let snapshot = DepotSnapshot {
            account_id: id,
            as_of,
            as_of_minutes: None,
            source: SnapshotSource::Bank,
            total: Some(total),
            incomplete: false,
            positions: Vec::new(),
            extras: BankExtras::default(),
        };
        database.add_depot_snapshot(snapshot).unwrap();
    }
    id
}

fn history(database: &Database, period: BalancePeriod) -> BalanceHistory {
    database.balance_history(None, period, TODAY).unwrap()
}

/// The points as (first day, minor units, accounts missing).
fn points(history: &BalanceHistory) -> Vec<(Date, i64, u32)> {
    history.points.iter().map(|point| (point.period_start, point.balance.minor(), point.missing)).collect()
}

fn left_out(history: &BalanceHistory) -> Vec<(u64, Option<Date>, UnknownBalance)> {
    history.left_out.iter().map(|left_out| (left_out.account_id, left_out.since, left_out.reason)).collect()
}

#[test]
fn the_overviews_figures_equal_the_separate_ones() {
    let generated = big_database(BigDatabase { accounts: 3, years: 2, per_month: 10 });
    for database in [Database::seeded(DEMO_DAY), generated, Database::default()] {
        for scope in [None, Some(&[1][..]), Some(&[2, 3][..])] {
            for period in [BalancePeriod::Day, BalancePeriod::Month, BalancePeriod::Year] {
                let figures = database.overview_figures(scope, period, DEMO_DAY);

                assert_eq!(figures.totals, database.total_balances(scope));
                assert_eq!(figures.history, database.balance_history(scope, period, DEMO_DAY));
            }
        }
    }
}

#[test]
fn it_ends_on_the_current_total_with_all_accounts() {
    let database = Database::seeded(DEMO_DAY);
    for period in [BalancePeriod::Day, BalancePeriod::Month, BalancePeriod::Year] {
        let history = database.balance_history(None, period, DEMO_DAY).unwrap();
        let last = history.points.last().unwrap();
        assert_eq!((last.balance, last.missing), (database.total_balances(None).unwrap()[0], 0), "{period:?}");
    }
}

/// The account's balance is the booked one: what the bank only announced
/// neither shifts the past nor adds a period of its own.
#[test]
fn it_has_a_point_per_period_and_counts_booked_transactions_only() {
    let mut database = Database::default();
    let id = by_hand(&mut database, eur(0), &[(day(1, 15), 1_000), (day(3, 1), 10_000), (day(3, 20), -5_000)]);
    for (status, booking_date) in [(BookingStatus::Pending, day(3, 28)), (BookingStatus::Future, day(4, 2))] {
        let tx = Transaction { status, booking_date, amount: eur(300_000), ..Transaction::default() };
        database.add_transaction(id, tx).unwrap();
    }
    let months = history(&database, BalancePeriod::Month);
    // February has no transaction: the balance stays.
    assert_eq!(points(&months), [(day(1, 1), 1_000, 0), (day(2, 1), 1_000, 0), (day(3, 1), 6_000, 0)]);
    assert_eq!(months.left_out, []);
}

#[test]
fn it_groups_by_the_period() {
    let mut database = Database::default();
    by_hand(&mut database, eur(0), &[(day(1, 7), 1), (day(2, 10), 20), (date(2027, 1, 1), 300)]);
    let of = |period| points(&history(&database, period));
    assert_eq!(of(BalancePeriod::Year), [(day(1, 1), 21, 0), (date(2027, 1, 1), 321, 0)]);
    let quarters: Vec<(Date, i64)> =
        of(BalancePeriod::Quarter).into_iter().map(|(day, minor, _)| (day, minor)).collect();
    let expected = [(day(1, 1), 21), (day(4, 1), 21), (day(7, 1), 21), (day(10, 1), 21), (date(2027, 1, 1), 321)];
    assert_eq!(quarters, expected);
    // The 5th of January is a Monday.
    let weeks = of(BalancePeriod::Week);
    assert_eq!(weeks[..2], [(day(1, 5), 1, 0), (day(1, 12), 1, 0)]);
    assert_eq!(weeks[5], (day(2, 9), 21, 0));
    assert_eq!(of(BalancePeriod::Day)[0], (day(1, 7), 1, 0));
}

#[test]
fn it_is_bounded_whatever_the_dates() {
    let mut database = Database::default();
    by_hand(&mut database, eur(0), &[(date(1900, 1, 1), 1), (day(5, 6), 1), (date(9999, 12, 31), 1)]);
    for period in
        [BalancePeriod::Day, BalancePeriod::Week, BalancePeriod::Month, BalancePeriod::Quarter, BalancePeriod::Year]
    {
        let history = history(&database, period);
        assert_eq!(history.points.len(), MAX_BALANCE_POINTS, "{period:?}");
        assert_eq!(history.points.last().unwrap().balance, eur(3), "{period:?}: ends at the current balance");
    }
}

#[test]
fn a_sum_too_large_is_an_error() {
    let mut database = Database::default();
    for _ in 0..2 {
        by_hand(&mut database, eur(0), &[(day(5, 6), i64::MAX)]);
    }
    assert_eq!(database.balance_history(None, BalancePeriod::Month, TODAY), Err(MoneyError::Overflow));
    assert_eq!(database.balances_per_day(None, TODAY), []);
}

#[test]
fn each_currency_has_its_own_series() {
    let mut database = Database::default();
    by_hand(&mut database, usd(1_000), &[(day(5, 1), 300)]);
    by_hand(&mut database, eur(0), &[(day(4, 1), 500), (day(5, 1), 500)]);
    let history = history(&database, BalancePeriod::Month);
    let balances: Vec<(Money, u32)> = history.points.iter().map(|point| (point.balance, point.missing)).collect();
    assert_eq!(balances, [(eur(500), 0), (eur(1_000), 0), (usd(1_300), 0)], "never one's gap in the other's");
    assert_eq!(history.left_out, []);
}

/// An account that joins must not look like money that came in: the points
/// before it say that it is missing.
#[test]
fn an_account_is_left_out_before_it_is_known_and_named() {
    let mut database = Database::default();
    by_hand(&mut database, eur(0), &[(day(1, 5), 200_000), (day(4, 5), 1_000)]);
    let loan = from_file(&mut database, eur(-15_000_000), &[(day(3, 10), 50_000), (day(4, 10), 100_000)]);
    let depot = depot(&mut database, &[(day(4, 20), eur(3_000_000)), (day(5, 10), eur(3_100_000))]);

    let months = history(&database, BalancePeriod::Month);

    let expected = [
        (day(1, 1), 200_000, 2),
        (day(2, 1), 200_000, 2),
        (day(3, 1), 200_000 - 15_100_000, 1),
        (day(4, 1), 201_000 - 15_000_000 + 3_000_000, 0),
        (day(5, 1), 201_000 - 15_000_000 + 3_100_000, 0),
    ];
    assert_eq!(points(&months), expected);
    let named =
        [(depot, Some(day(4, 20)), UnknownBalance::NoStatement), (loan, Some(day(3, 10)), UnknownBalance::NoHistory)];
    assert_eq!(left_out(&months), named, "the one that hides most first");
    // Alone, its line just begins there: nothing to say about it.
    let alone = database.balance_history(Some(&[loan]), BalancePeriod::Month, TODAY).unwrap();
    assert_eq!(points(&alone)[0], (day(3, 1), -15_100_000, 0));
    assert_eq!(alone.left_out, []);
}

/// Why a line is short is said even if it is the only one.
#[test]
fn doubled_bookings_are_named_also_for_one_account() {
    let mut database = Database::default();
    let bookings: Vec<(Date, i64)> = (1..=12).map(|month| (day(month, 5), 100_000)).collect();
    let id = from_file(&mut database, eur(1_200_000), &bookings);
    let copies: Vec<Transaction> = database.transactions.iter().cloned().collect();
    for copy in copies {
        let next = database.next_transaction_id();
        database.mark_transaction_ids_used(next);
        let provenance = TransactionProvenance {
            source: TransactionSource::BankSync { connection_id: 1 },
            ..copy.provenance.clone()
        };
        database.transactions.push(Transaction { id: next, provenance, ..copy });
    }
    let months = history(&database, BalancePeriod::Month);
    assert_eq!(points(&months), [(day(12, 1), 1_200_000, 0)], "nothing below zero");
    assert_eq!(left_out(&months), [(id, Some(day(12, 5)), UnknownBalance::Duplicates)]);
}

#[test]
fn an_account_without_a_dated_balance_is_never_in_it() {
    let mut database = Database::default();
    let undated = from_file(&mut database, eur(0), &[(day(1, 5), 800_000)]);
    database.account_mut(undated).unwrap().balance_date = None;
    let alone = history(&database, BalancePeriod::Month);
    assert_eq!(points(&alone), [], "never -8,000.00");
    assert_eq!(left_out(&alone), [(undated, None, UnknownBalance::Undated)]);

    by_hand(&mut database, eur(0), &[(day(3, 5), 1_000)]);
    let both = history(&database, BalancePeriod::Month);
    assert_eq!(points(&both), [(day(3, 1), 1_000, 1)]);
}

/// Alone, an account kept by hand starts at its first entry (or today). With
/// others it counts with its opening balance before that, named with it: a
/// wallet with a typed balance doesn't take every sum its past.
#[test]
fn accounts_kept_by_hand_count_with_their_opening_balance_in_a_sum() {
    let mut database = Database::default();
    let giro = from_file(&mut database, eur(90_000), &[(day(9, 5), 10_000), (day(11, 5), 1_000)]);
    let cash = by_hand(&mut database, eur(50_000), &[]);
    let wallet = by_hand(&mut database, eur(2_000), &[(day(10, 20), -500), (day(12, 24), -300)]);
    // From zero on: nothing to say.
    by_hand(&mut database, eur(0), &[(day(11, 1), 7)]);

    let months = history(&database, BalancePeriod::Month);

    let expected = [
        (day(9, 1), 89_000 + 50_000 + 2_000, 0),
        (day(10, 1), 89_000 + 50_000 + 1_500, 0),
        (day(11, 1), 90_000 + 50_000 + 1_500 + 7, 0),
        (day(12, 1), 90_000 + 50_000 + 1_200 + 7, 0),
    ];
    assert_eq!(points(&months), expected);
    assert_eq!(months.points.last().unwrap().balance, database.total_balances(None).unwrap()[0]);
    assert_eq!(left_out(&months), []);
    let named: Vec<(u64, Money)> = months.assumed.iter().map(|assumed| (assumed.account_id, assumed.balance)).collect();
    assert_eq!(named, [(cash, eur(50_000)), (wallet, eur(2_000))]);
    // The list says the same.
    let days = [
        (day(9, 5), 141_000),
        (day(10, 20), 140_500),
        (day(11, 1), 140_507),
        (day(11, 5), 141_507),
        (day(12, 24), 141_207),
    ];
    assert_eq!(per_day(&database, None), days);

    // Alone, both start where they are known.
    let alone = |id| database.balance_history(Some(&[id]), BalancePeriod::Month, TODAY).unwrap();
    assert_eq!(points(&alone(cash)), [(day(12, 1), 50_000, 0)]);
    assert_eq!(points(&alone(wallet))[0], (day(10, 1), 1_500, 0));
    assert_eq!((alone(cash).assumed, alone(wallet).assumed), (vec![], vec![]));
    assert_eq!(per_day(&database, Some(&[wallet])), [(day(10, 20), 1_500), (day(12, 24), 1_200)]);
    // Not even on the day of an earlier booking the user moved to it.
    let mut moved = database.clone();
    let booking = moved.transactions.iter().find(|tx| tx.account_id == giro).unwrap().id;
    moved.transaction_mut(booking).unwrap().account_id = wallet;
    assert_eq!(per_day(&moved, Some(&[wallet])), [(day(10, 20), 1_500), (day(12, 24), 1_200)]);
    // Two of them: the line starts with the first entry, whose account needs
    // no word.
    let two = database.balance_history(Some(&[cash, wallet]), BalancePeriod::Month, TODAY).unwrap();
    assert_eq!(points(&two)[0], (day(10, 1), 51_500, 0));
    assert_eq!(two.assumed, [Assumed { account_id: cash, balance: eur(50_000) }]);
}

/// What comes from a bank or a file is never assumed: strict as ever.
#[test]
fn only_accounts_kept_by_hand_are_assumed() {
    let mut database = Database::default();
    by_hand(&mut database, eur(0), &[(day(1, 5), 1_000)]);
    let card = from_file(&mut database, eur(-8_500), &[(day(3, 10), -5_000)]);
    let fund = depot(&mut database, &[(day(2, 20), eur(3_000_000))]);
    let months = history(&database, BalancePeriod::Month);
    assert_eq!(months.assumed, []);
    let named =
        [(card, Some(day(3, 10)), UnknownBalance::NoHistory), (fund, Some(day(2, 20)), UnknownBalance::NoStatement)];
    assert_eq!(left_out(&months), named);
}

fn per_day(database: &Database, account_ids: Option<&[u64]>) -> Vec<(Date, i64)> {
    database.balances_per_day(account_ids, TODAY).into_iter().map(|(day, balance)| (day, balance.minor())).collect()
}

#[test]
fn a_day_has_the_balance_at_its_end() {
    let mut database = Database::default();
    let id = by_hand(&mut database, eur(5_000), &[(day(5, 6), -200), (day(5, 1), 1_000), (day(5, 6), 300)]);
    assert_eq!(per_day(&database, Some(&[id])), [(day(5, 1), 6_000), (day(5, 6), 6_100)]);
    // Pending entries don't count, and a day with only those has none.
    for booking_date in [day(5, 6), day(5, 8)] {
        let status = BookingStatus::Pending;
        let tx = Transaction { status, booking_date, amount: eur(-9_999), ..Transaction::default() };
        database.add_transaction(id, tx).unwrap();
    }
    assert_eq!(per_day(&database, Some(&[id])), [(day(5, 1), 6_000), (day(5, 6), 6_100)]);
}

#[test]
fn accounts_together_have_one_only_where_all_are_known_in_one_currency() {
    let mut database = Database::default();
    let giro = by_hand(&mut database, eur(0), &[(day(1, 5), 200_000), (day(4, 5), 1_000)]);
    let card = from_file(&mut database, eur(-8_500), &[(day(3, 10), -5_000), (day(4, 5), -3_000)]);
    let securities = depot(&mut database, &[(day(4, 20), eur(3_000_000))]);
    let expected = [(day(3, 10), 194_500), (day(4, 5), 192_500)];
    assert_eq!(per_day(&database, Some(&[giro, card])), expected);
    assert_eq!(per_day(&database, None), expected, "without the securities account, whose list has no entries");
    assert_eq!(per_day(&database, Some(&[securities])), []);
    by_hand(&mut database, usd(0), &[]);
    assert_eq!(per_day(&database, None), [], "two currencies");
    assert_eq!(per_day(&database, Some(&[giro])), [(day(1, 5), 200_000), (day(4, 5), 201_000)]);
}

#[test]
fn days_the_balance_doesnt_have_yet_have_none() {
    let mut database = Database::default();
    let id = from_file(&mut database, eur(5_000), &[(day(5, 5), 1_000), (day(6, 5), 700)]);
    database.account_mut(id).unwrap().balance_date = Some(day(5, 31));
    assert_eq!(per_day(&database, None), [(day(5, 5), 5_000)]);
}

/// The chart by day and the list agree on every day the list has.
#[test]
fn the_list_and_the_chart_say_the_same() {
    let demo = Database::seeded(DEMO_DAY);
    let generated = big_database(BigDatabase { accounts: 3, years: 2, per_month: 10 });
    for (database, today) in [(&demo, DEMO_DAY), (&generated, YEARS_END)] {
        for account in database.accounts().filter(|account| account.account_type != AccountType::Depot) {
            let ids = [account.id];
            let days = database.balances_per_day(Some(&ids), today);
            let chart = database.balance_history(Some(&ids), BalancePeriod::Day, today).unwrap();
            let chart: BTreeMap<Date, Money> = chart.points.iter().map(|p| (p.period_start, p.balance)).collect();
            assert!(!days.is_empty() || account.balance.is_zero() || chart.len() <= 1, "{}", account.name);
            for (day, balance) in days {
                assert_eq!(chart.get(&day), Some(&balance), "{} on {day:?}", account.name);
            }
        }
    }
}

/// How long the balances of a long history take. Run in a release build:
/// `cargo test --release -p kontofux-core balances_of_a_huge_history -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn the_balances_of_a_huge_history_are_quick() {
    let one = big_database(BigDatabase { accounts: 1, years: 15, per_month: 560 });
    let many = big_database(BigDatabase { accounts: 10, years: 15, per_month: 56 });
    // Every booking also from a file: compared in pairs.
    let mut doubled = big_database(BigDatabase { accounts: 1, years: 15, per_month: 280 });
    let copies: Vec<Transaction> = doubled.transactions.iter().cloned().collect();
    for mut copy in copies {
        copy.id = doubled.next_transaction_id();
        doubled.mark_transaction_ids_used(copy.id);
        copy.provenance.source = TransactionSource::FileImport(ImportFormat::Csv);
        doubled.transactions.push(copy);
    }
    // With a statement of the bank for every day, all of which agree.
    let mut stated = big_database(BigDatabase { accounts: 1, years: 15, per_month: 560 });
    let trace = stated.balance_traces(None, YEARS_END).pop().unwrap();
    for &(day, minor) in trace.ends() {
        let record = |kind: i64, day: Date, minor: i128| {
            let mut record = Record::builder();
            let amount = ExactAmount::of(eur(i64::try_from(minor).unwrap()));
            record.put(keys::BALANCE_KIND, kind).put(keys::DAY, day).put(keys::AMOUNT, amount);
            record.build().unwrap()
        };
        let mut extras = BankExtras::builder();
        extras.put(keys::PREPARED_AT, Moment { date: day.add_days(1), time: None });
        let opening = trace.at_end_of(day.add_days(-1)).unwrap_or(trace.opening());
        extras.records(keys::BALANCES, vec![record(1, day, opening), record(2, day, minor)]);
        stated.statement_records.push(StatementRecord { account_id: trace.account_id, day, extras: extras.build() });
    }
    println!("{} statements", stated.statement_records.len());
    let databases = [("one account", one), ("ten accounts", many), ("doubled", doubled), ("stated", stated)];
    for (name, database) in databases {
        let count = database.transactions.len();
        let time = |what: &str, work: &dyn Fn() -> usize| {
            let mut taken: Vec<_> = (0..20)
                .map(|_| {
                    let start = std::time::Instant::now();
                    std::hint::black_box(work());
                    start.elapsed()
                })
                .collect();
            taken.sort_unstable();
            println!("{name}, {count} transactions, {what}: {:?} (worst {:?})", taken[10], taken[19]);
            assert!(taken[10].as_millis() < 100, "{what}: {taken:?}");
        };
        time("per day", &|| database.balances_per_day(None, YEARS_END).len());
        let chart = || database.overview_figures(None, BalancePeriod::Day, YEARS_END).history.unwrap().points.len();
        time("overview by day", &chart);
    }
}
