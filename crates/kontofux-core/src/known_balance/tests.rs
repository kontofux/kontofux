/* known_balance/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The worked examples of docs/architecture.md ("Past balances"), by their
// numbers there, and the edges of the rule.

use super::*;
use crate::extras::{Moment, Record};
use crate::sync::ReadFrom;
use crate::{AccountServices, BookingStatus, ImportFormat, StatementFetch, Timestamp, TransactionProvenance};

const TODAY: Date = Date::new(2026, 12, 27).unwrap();
const BANK: TransactionSource = TransactionSource::BankSync { connection_id: 1 };
const CSV: TransactionSource = TransactionSource::FileImport(ImportFormat::Csv);
const OPENING: i64 = 1;
const CLOSING: i64 = 2;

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

/// A database with one account and what is stored of it.
struct Example {
    database: Database,
    id: u64,
}

impl Example {
    /// An account with a balance of a day.
    fn new(balance: i64, balance_date: Option<Date>) -> Self {
        Self::of_type(AccountType::Checking, balance, balance_date)
    }

    fn of_type(account_type: AccountType, balance: i64, balance_date: Option<Date>) -> Self {
        let mut database = Database::empty();
        let id = database.add_account("Bank", "Giro".into(), account_type, eur(balance));
        database.account_mut(id).unwrap().balance_date = balance_date;
        Example { database, id }
    }

    /// Linked to a bank and read completely up to `through`.
    fn linked(mut self, through: Date) -> Self {
        self.database.account_links.push(AccountLink {
            account_id: self.id,
            connection_id: 1,
            backend_ref: None,
            iban: None,
            account_number: None,
            sub_account_id: None,
            last_sync: Some(Timestamp::now()),
            synced_through: Some(through),
            services: None,
            depot_synced_through: None,
            backfill_due: false,
            statement_fetch: StatementFetch::default(),
            source_start: None,
            extras: Default::default(),
        });
        self
    }

    fn link(&mut self) -> &mut AccountLink {
        &mut self.database.account_links[0]
    }

    fn push(&mut self, source: TransactionSource, booking_date: Date, amount: Money) -> &mut Transaction {
        let id = self.database.next_transaction_id();
        self.database.mark_transaction_ids_used(id);
        let origin_account_id = (source != TransactionSource::Manual).then_some(self.id);
        let provenance = TransactionProvenance { source, origin_account_id, ..TransactionProvenance::default() };
        let account_id = self.id;
        self.database.transactions.push(Transaction {
            id,
            account_id,
            booking_date,
            amount,
            provenance,
            ..Transaction::default()
        });
        self.database.transaction_mut(id).unwrap()
    }

    fn booked(mut self, source: TransactionSource, bookings: &[(Date, i64)]) -> Self {
        for &(day, minor) in bookings {
            self.push(source, day, eur(minor));
        }
        self
    }

    /// Entered by the user, who sees the balance change.
    fn entered(mut self, day: Date, minor: i64) -> Self {
        let entry = Transaction { booking_date: day, amount: eur(minor), ..Transaction::default() };
        self.database.add_transaction(self.id, entry).unwrap();
        self
    }

    /// A statement `made` on a day (MT940 doesn't say) with these balances.
    fn stated(mut self, made: Option<Date>, balances: &[(i64, Date, i64)]) -> Self {
        let record = |&(kind, day, minor): &(i64, Date, i64)| {
            let mut record = Record::builder();
            record.put(keys::BALANCE_KIND, kind).put(keys::DAY, day).put(keys::AMOUNT, ExactAmount::of(eur(minor)));
            record.build().unwrap()
        };
        let mut extras = BankExtras::builder();
        extras.put(keys::PREPARED_AT, made.map(|date| Moment { date, time: None }));
        extras.records(keys::BALANCES, balances.iter().map(record).collect());
        let (account_id, day) = (self.id, balances[0].1);
        self.database.statement_records.push(StatementRecord { account_id, day, extras: extras.build() });
        self
    }

    /// A balance of a statement read from the bank on a day, stored as a sync
    /// does; MT940 doesn't say when it was made.
    fn read(mut self, on: Date, (kind, day, minor): (i64, Date, i64)) -> Self {
        let statement = Example::new(0, None).stated(None, &[(kind, day, minor)]);
        let extras = statement.database.statement_records[0].extras.clone();
        let statement = crate::BankStatement { day: Some(day), extras };
        self.database.record_statements(self.id, vec![statement], ReadFrom::Bank, on);
        self
    }

    fn trace(&self) -> BalanceTrace {
        let traces = self.database.balance_traces(Some(&[self.id]), TODAY);
        let [trace] = &traces[..] else { panic!("one account") };
        trace.clone()
    }

    /// Since when the balance is known, and why not before.
    fn known(&self) -> (KnownSince, Option<UnknownBalance>) {
        let trace = self.trace();
        (trace.since, trace.reason)
    }

    fn at(&self, day: Date) -> Option<i64> {
        self.trace().at_end_of(day).map(|minor| i64::try_from(minor).unwrap())
    }
}

fn since(day: Date, reason: UnknownBalance) -> (KnownSince, Option<UnknownBalance>) {
    (KnownSince::Day(day), Some(reason))
}

/// Three years of an account: +1,000.00 a month, 40,000.00 today.
fn years(from_year: i32) -> Vec<(Date, i64)> {
    let months = (from_year..=2026).flat_map(|year| (1..=12).map(move |month| date(year, month, 5)));
    months.map(|day| (day, 100_000)).collect()
}

/// Example 1: years of history, the bank's balances agree.
#[test]
fn a_complete_history_is_known_from_its_first_booking_on() {
    let example = Example::new(4_000_000, Some(TODAY)).linked(TODAY).booked(BANK, &years(2024));
    // The opening and closing balance of the last sync, and one of a file.
    let example = example
        .stated(Some(TODAY), &[(OPENING, day(12, 17), 4_000_000), (CLOSING, day(12, 26), 4_000_000)])
        .stated(None, &[(OPENING, date(2025, 12, 31), 2_800_000), (CLOSING, day(1, 31), 2_900_000)]);
    assert_eq!(example.known(), since(date(2024, 1, 5), UnknownBalance::NoHistory));
    assert_eq!(example.at(date(2024, 1, 5)), Some(500_000));
    assert_eq!(example.at(date(2024, 1, 4)), None, "what was there before isn't known");
    assert_eq!(example.at(day(12, 27)), Some(4_000_000));
}

/// Example 2, the reported one: a file with years and the bank's sync, every
/// booking twice.
#[test]
fn doubled_bookings_are_known_only_since_the_last_balance_that_agrees() {
    let example = || {
        let bookings = years(2024);
        Example::new(4_000_000, Some(TODAY)).linked(TODAY).booked(CSV, &bookings).booked(BANK, &bookings)
    };
    // Nothing the bank stated is stored: known since the last doubled one.
    let unchecked = example();
    assert_eq!(unchecked.known(), since(day(12, 5), UnknownBalance::Duplicates));
    assert_eq!(unchecked.at(day(12, 4)), None);
    // The balance of ten days ago agrees, that of 90 days ago doesn't.
    let checked = example().stated(Some(TODAY), &[(OPENING, day(12, 17), 4_000_000), (OPENING, day(9, 28), 3_700_000)]);
    assert_eq!(checked.known(), since(day(12, 17), UnknownBalance::Duplicates));
    // Many mark all they see as reviewed: that settles nothing here.
    let mut reviewed = example();
    let ids = reviewed.database.transactions.iter().map(|tx| tx.id).collect();
    reviewed.database.set_transactions_reviewed(&ids, true);
    assert_eq!(reviewed.known(), since(day(12, 5), UnknownBalance::Duplicates));
    // Imported again without the doubles.
    let clean = Example::new(4_000_000, Some(TODAY)).linked(TODAY).booked(BANK, &years(2024));
    assert_eq!(clean.known(), since(date(2024, 1, 5), UnknownBalance::NoHistory));
}

/// Example 3: only the days a file and the bank both have are doubled.
#[test]
fn where_two_sources_overlap_the_past_is_known_since_the_overlap_ended() {
    let file: Vec<(Date, i64)> =
        years(2024).into_iter().filter(|(day, _)| day.month() <= 10 || day.year() < 2026).collect();
    let bank: Vec<(Date, i64)> = years(2026).into_iter().filter(|(day, _)| day.month() >= 9).collect();
    let example = Example::new(4_000_000, Some(TODAY)).linked(TODAY).booked(CSV, &file).booked(BANK, &bank);
    assert_eq!(example.known(), since(day(10, 5), UnknownBalance::Duplicates));
    assert_eq!(example.at(day(10, 5)), Some(3_800_000));
    // The bank's balance of September confirms that nothing before the end
    // of the overlap is right; those of November don't change that.
    let checked = example.stated(Some(TODAY), &[(CLOSING, day(11, 30), 3_900_000), (CLOSING, day(9, 20), 3_700_000)]);
    assert_eq!(checked.known(), since(day(11, 30), UnknownBalance::Duplicates));
}

/// Two sources one after the other, as an import that recognises the bank's
/// bookings leaves them: nothing is doubled.
#[test]
fn sources_one_after_the_other_are_no_doubt() {
    let (file, bank): (Vec<_>, Vec<_>) = years(2024).into_iter().partition(|(booked, _)| *booked < day(9, 28));
    let example = Example::new(4_000_000, Some(TODAY)).linked(TODAY).booked(BANK, &bank).booked(CSV, &file);
    assert_eq!(example.known(), since(date(2024, 1, 5), UnknownBalance::NoHistory));
    // Overlapping ones without two bookings of one amount near each other.
    let overlapping = example.booked(CSV, &[(day(10, 20), -1_234)]);
    assert_eq!(overlapping.known(), since(date(2024, 1, 5), UnknownBalance::NoHistory));
    // The same amount two days apart, and booked on the other's value date.
    let near = |days: i64, value_day: Option<Date>| {
        let mut example = Example::new(0, Some(TODAY)).linked(TODAY).booked(BANK, &bank).booked(CSV, &file);
        let booked = day(11, 5).add_days(days);
        example.push(CSV, booked, eur(100_000)).value_date = value_day;
        example.known()
    };
    assert_eq!(near(-3, None), since(day(11, 5), UnknownBalance::Duplicates));
    assert_eq!(near(-4, None), since(date(2024, 1, 5), UnknownBalance::NoHistory));
    assert_eq!(near(-4, Some(day(11, 5))), since(day(11, 5), UnknownBalance::Duplicates));

    // Where one may be twice, more of the days both have may be, up to the
    // last one.
    let more = Example::new(0, Some(TODAY)).linked(TODAY).booked(BANK, &bank).booked(CSV, &file);
    let more = more.booked(CSV, &[(day(11, 4), 100_000), (day(11, 20), -1_234)]);
    assert_eq!(more.known(), since(day(11, 20), UnknownBalance::Duplicates));
    // The same amount on the last day of one and the first of the other: no
    // day has both.
    let seam = Example::new(0, Some(TODAY)).linked(TODAY);
    let seam = seam.booked(CSV, &[(day(8, 1), 5), (day(10, 4), 100_000)]).booked(BANK, &bank);
    assert_eq!(seam.known(), since(day(8, 1), UnknownBalance::NoHistory));
}

/// Two bookings the user looked at are two, whichever of them is marked as
/// reviewed; and the mark is what the views must follow.
#[test]
fn a_reviewed_booking_is_no_sign_of_doubling() {
    let example = || {
        let example = Example::new(500_000, Some(TODAY)).booked(CSV, &[(day(8, 1), 5), (day(11, 4), 100_000)]);
        example.booked(CSV, &[(day(11, 20), -9)]).booked(BANK, &[(day(10, 1), 3), (day(11, 5), 100_000)])
    };
    let doubled = since(day(11, 5), UnknownBalance::Duplicates);
    let trusted = since(day(8, 1), UnknownBalance::NoHistory);
    assert_eq!(example().known(), doubled);
    for id in [2, 5] {
        let mut example = example();
        assert!(example.database.review_decides_pairs(&[id].into()));
        example.database.set_transactions_reviewed(&[id].into(), true);
        assert_eq!(example.known(), trusted, "{id}");
        assert!(example.database.review_decides_pairs(&[id].into()), "the way back, too");
        example.database.set_transactions_reviewed(&[id].into(), false);
        assert_eq!(example.known(), doubled, "{id}");
    }
    let example = example();
    assert!(!example.database.review_decides_pairs(&[1, 3, 4].into()), "no amount two sources have");
    assert!(!example.database.review_decides_pairs(&HashSet::new()));
    // Very many of one amount aren't compared: rather refreshed in vain.
    let many = |count: u64| {
        let example = Example::new(0, Some(TODAY)).booked(CSV, &vec![(day(8, 1), 5); count as usize]);
        example.database.review_decides_pairs(&(1..=count).collect())
    };
    assert_eq!((many(100), many(101)), (false, true));
}

/// Where the mark changes what is known, the views are told so.
#[test]
fn no_review_that_changes_what_is_known_goes_unnoticed() {
    for (days, value_day) in [(0, None), (3, None), (-3, None), (4, None), (6, Some(0)), (-6, Some(0))] {
        let mut example = Example::new(500_000, Some(TODAY)).booked(CSV, &[(day(8, 1), 5), (day(12, 20), -9)]);
        example = example.booked(BANK, &[(day(9, 1), 3), (day(11, 10), 100_000), (day(12, 22), 1)]);
        let near = day(11, 10).add_days(days);
        example.push(CSV, near, eur(100_000)).value_date = value_day.map(|offset| day(11, 10).add_days(offset));
        for id in 1..=example.database.transactions.len() as u64 {
            let told = example.database.review_decides_pairs(&[id].into());
            let before = example.known();
            example.database.set_transactions_reviewed(&[id].into(), true);
            assert!(told || example.known() == before, "{days} {id}");
            example.database.set_transactions_reviewed(&[id].into(), false);
        }
    }
}

/// Marks of possible duplicates count until the user decides, but not those
/// a balance of the bank confirms.
#[test]
fn an_open_possible_duplicate_ends_what_is_known() {
    let mut example = Example::new(4_000_000, Some(TODAY)).linked(TODAY).booked(BANK, &years(2024));
    let mut marked = BankExtras::builder();
    marked.mark(keys::POSSIBLE_DUPLICATE, true);
    example.push(BANK, day(6, 20), eur(-500)).extras = marked.build();
    assert_eq!(example.known(), since(day(6, 20), UnknownBalance::Duplicates));

    let confirmed = Example { database: example.database.clone(), id: example.id };
    let confirmed = confirmed.stated(None, &[(OPENING, date(2025, 12, 31), 2_800_500)]);
    assert_eq!(confirmed.known(), since(date(2024, 1, 5), UnknownBalance::NoHistory));

    let id = example.database.transactions.iter().next_back().unwrap().id;
    example.database.set_transactions_reviewed(&[id].into(), true);
    assert_eq!(example.known(), since(date(2024, 1, 5), UnknownBalance::NoHistory));
}

/// Example 4: the first sync read 90 days. The days it read before the first
/// booking had none, so they are known, too.
#[test]
fn an_account_whose_history_starts_late_is_known_since_the_first_sync_read_it() {
    let bookings = [(day(10, 10), 5_000), (day(12, 1), -2_000)];
    let example = Example::new(500_000, Some(TODAY)).linked(TODAY).booked(BANK, &bookings);
    assert_eq!(example.known(), since(day(9, 29), UnknownBalance::NoHistory));
    assert_eq!(example.at(day(9, 29)), Some(497_000));
    // One without any booking, e.g. savings.
    let still = Example::of_type(AccountType::Savings, 1_000_000, Some(TODAY)).linked(TODAY);
    assert_eq!(still.known(), since(day(9, 29), UnknownBalance::NoHistory));
    // A bank that says it keeps less, and an account taken over.
    let mut example = Example::new(500_000, Some(TODAY)).linked(TODAY).booked(BANK, &bookings);
    let kept_days = AccountServices { retention_days: Some(80), ..crate::test_support::no_bank_services() };
    example.link().services = Some(kept_days);
    assert_eq!(example.known(), since(day(10, 9), UnknownBalance::NoHistory));
    example.link().source_start = Some(day(12, 1));
    assert_eq!(example.known(), since(day(10, 10), UnknownBalance::NoHistory));
    // A balance the bank stated for a day before proves more.
    let example = example.stated(None, &[(OPENING, day(8, 1), 497_000)]);
    assert_eq!(example.known(), since(day(8, 1), UnknownBalance::NoHistory));
}

/// The days the first sync read are known only while their bookings are
/// there: not after the user deleted some, nor until the bank sent them again.
#[test]
fn deleted_bookings_end_what_the_first_sync_proves() {
    let bookings = [(day(10, 10), 5_000), (day(12, 1), -2_000), (day(12, 20), -700)];
    let whole = || Example::new(500_000, Some(TODAY)).linked(TODAY).booked(BANK, &bookings);
    let read = since(day(9, 29), UnknownBalance::NoHistory);
    assert_eq!(whole().known(), read);

    // All deleted, and the next sync brought back only the last days.
    let mut cleared = Example::new(500_000, Some(TODAY)).linked(TODAY).booked(BANK, &bookings[2..]);
    let dismissed = |account_id, booking_date, booked| crate::DismissedBooking {
        account_id,
        booking_date,
        amount: eur(-2_000),
        booked,
        bank_ref: Some("REF".into()),
        fingerprint: None,
        source: BANK,
        cross_keys: Vec::new(),
    };
    cleared.database.dismissed_bookings = vec![dismissed(cleared.id, day(12, 1), true)];
    assert_eq!(cleared.known(), since(day(12, 20), UnknownBalance::NoHistory), "never 5,007.00 on the 1st");
    // Older ones, pending ones and those of other accounts don't matter.
    let mut example = whole();
    example.database.dismissed_bookings = vec![
        dismissed(example.id, day(9, 28), true),
        dismissed(example.id, day(12, 1), false),
        dismissed(example.id + 1, day(12, 1), true),
    ];
    assert_eq!(example.known(), read);
    example.database.dismissed_bookings.push(dismissed(example.id, day(9, 29), true));
    assert_eq!(example.known(), since(day(10, 10), UnknownBalance::NoHistory));

    // "Allow Deleted Transactions Again": unknown until they came.
    assert_eq!(cleared.database.forget_dismissed_bookings(cleared.id), 1);
    assert!(cleared.link().backfill_due);
    assert_eq!(cleared.known(), since(day(12, 20), UnknownBalance::NoHistory));
    cleared.link().backfill_due = false;
    assert_eq!(cleared.known(), read);
    // Not for an account nothing was forgotten of, nor one never read, whose
    // first sync reads as much anyway.
    let again = |cleared: &mut Example, id| {
        cleared.database.dismissed_bookings = vec![dismissed(id, day(12, 1), true)];
        cleared.database.forget_dismissed_bookings(id);
        cleared.link().backfill_due
    };
    let (own, other) = (cleared.id, cleared.id + 1);
    assert!(!again(&mut cleared, other));
    cleared.link().synced_through = None;
    assert!(!again(&mut cleared, own));
}

/// A trace that starts at exactly zero doesn't say what was before: savings
/// may have been emptied then. Only entries made by hand are all there is.
#[test]
fn an_account_of_a_bank_that_starts_from_zero_is_not_known_before() {
    let bookings = [(day(8, 3), 100_000), (day(12, 1), -2_000)];
    let example = |balance| Example::of_type(AccountType::Savings, balance, Some(TODAY)).booked(CSV, &bookings);
    assert_eq!(example(98_000).known(), since(day(8, 3), UnknownBalance::NoHistory));
    assert_eq!(example(98_000).at(day(8, 2)), None);
}

/// Bookings are counted one to one, by their days or by their value dates,
/// and more than half of them must be there, too.
#[test]
fn shared_bookings_are_counted_once() {
    let bookings =
        |from: i64, count: i64| (0..count).map(|n| (day(6, 1).add_days(from + n), -100 - n)).collect::<Vec<_>>();
    // Ten in the bank, the first or some of them in the file, which has more.
    let bank = bookings(0, 10);
    let with_others = |same: usize| {
        let mut file = bank[..same].to_vec();
        file.extend((0..20).map(|n| (day(6, 1 + n % 10), 7_000 + i64::from(n))));
        shared(&file, &bank)
    };
    assert_eq!(with_others(5), (5, 10, false), "half of them isn't most");
    assert_eq!(with_others(6), (6, 10, true));
    // One in the file for three equal ones near it.
    let equal = [(day(6, 1), -5), (day(6, 2), -5), (day(6, 3), -5)];
    assert_eq!(shared(&[(day(6, 1), 1), (day(6, 2), -5), (day(6, 3), 2)], &equal).0, 1);

    // A card's file has the day of the purchase, the bank books it five days
    // later with that value date.
    let purchases: Vec<(Date, i64)> = (0..12).map(|n| (day(6, 1).add_days(2 * n), -1_000 - 7 * n)).collect();
    let mut card = Example::new(0, Some(TODAY)).booked(CSV, &purchases);
    for (bought, minor) in &purchases {
        card.push(BANK, bought.add_days(5), eur(*minor)).value_date = Some(*bought);
    }
    assert_eq!(shared_of(&card), (9, 9, true), "of the days both have, the 6th to the 23rd");
    // One booking isn't there for two, once by each of its days.
    let mut once = Example::new(0, Some(TODAY)).booked(CSV, &[(day(6, 1), 1), (day(6, 30), 1)]);
    once = once.booked(CSV, &(3..9).map(|n| (day(6, n), 70 + i64::from(n))).collect::<Vec<_>>());
    once.push(CSV, day(6, 10), eur(-5)).value_date = Some(day(6, 11));
    for (booked, value_day) in [(day(6, 20), day(6, 10)), (day(6, 22), day(6, 11))] {
        once.push(BANK, booked, eur(-5)).value_date = Some(value_day);
    }
    once = once.booked(BANK, &[(day(6, 2), 3), (day(6, 29), 3)]);
    assert_eq!(shared_of(&once).0, 1);
}

/// No real account has bookings from so many sources: nothing is compared,
/// and nothing trusted.
#[test]
fn an_account_of_very_many_sources_is_not_trusted() {
    let of = |sources: u64| {
        let mut example = Example::new(500_000, Some(TODAY));
        for connection_id in 1..=sources {
            let booked = day(6, 1).add_days(connection_id as i64);
            example.push(TransactionSource::BankSync { connection_id }, booked, eur(connection_id as i64));
        }
        example.known()
    };
    assert_eq!(of(16), since(day(6, 2), UnknownBalance::NoHistory));
    assert_eq!(of(17), since(day(6, 18), UnknownBalance::Duplicates));
}

/// Example 5: a loan and a credit card with 90 days.
#[test]
fn a_loan_and_a_credit_card_are_unknown_before_their_days() {
    let rate = [(day(10, 30), 80_000), (day(11, 30), 80_000), (day(12, 30), 80_000)];
    let loan = Example::of_type(AccountType::Loan, -15_000_000, Some(TODAY)).linked(TODAY).booked(BANK, &rate[..2]);
    assert_eq!(loan.known(), since(day(9, 29), UnknownBalance::NoHistory));
    assert_eq!(loan.at(day(9, 30)), Some(-15_160_000));
    assert_eq!(loan.at(day(9, 28)), None, "never -150,000.00 back to the oldest day of another account");

    // Banks often send only the last bill of a card: nothing is said about
    // the days before its first booking, also if it traces back to zero.
    let spent = [(day(12, 2), -30_000), (day(12, 20), -50_000)];
    let card = Example::of_type(AccountType::CreditCard, -80_000, Some(TODAY)).linked(TODAY).booked(BANK, &spent);
    assert_eq!(card.known(), since(day(12, 2), UnknownBalance::NoHistory));
}

/// Example 6: a file without a balance.
#[test]
fn a_file_without_a_balance_leaves_the_past_unknown() {
    let bookings = [(day(5, 5), 100_000), (day(6, 5), -20_000)];
    let created = Example::new(0, None).booked(CSV, &bookings);
    assert_eq!(created.known(), (KnownSince::Never, Some(UnknownBalance::Undated)));
    assert_eq!(created.at(TODAY), None);
    // Once the user enters the balance and its day.
    let entered = Example::new(300_000, Some(TODAY)).booked(CSV, &bookings);
    assert_eq!(entered.known(), since(day(5, 5), UnknownBalance::NoHistory));
    assert_eq!(entered.at(day(5, 31)), Some(320_000));

    // Newer bookings than the balance aren't in it: no part of the past, and
    // their days have no balance yet.
    let older = Example::new(300_000, Some(day(5, 31))).booked(CSV, &bookings);
    assert_eq!(older.known(), since(day(5, 5), UnknownBalance::NoHistory));
    assert_eq!(older.at(day(5, 31)), Some(300_000));
    // Nor does a balance of those days say anything about the past.
    let older = older.stated(None, &[(CLOSING, day(6, 30), 1), (CLOSING, day(6, 5), 2)]);
    assert_eq!(older.known(), since(day(5, 5), UnknownBalance::NoHistory));
    let trace = older.trace();
    assert!(trace.is_settled(day(5, 31)) && trace.is_settled(day(6, 4)) && !trace.is_settled(day(6, 5)));
}

/// Example 7: kept by hand.
#[test]
fn an_account_kept_by_hand_is_known_from_its_first_entry_on() {
    let cash = Example::new(10_000, None).entered(day(11, 3), -2_000).entered(day(12, 24), -5_000);
    assert_eq!(cash.known(), since(day(11, 3), UnknownBalance::NoHistory));
    assert_eq!((cash.at(day(11, 3)), cash.at(TODAY)), (Some(8_000), Some(3_000)));
    // Its entries are all its changes, also where its balance isn't known.
    let trace = cash.trace();
    assert_eq!(trace.change(day(10, 31), None), Ok(-7_000));
    assert_eq!(trace.change(day(10, 31), Some(day(11, 30))), Ok(-2_000));

    let from_zero = Example::new(0, None).entered(day(11, 3), 2_000);
    assert_eq!(from_zero.known(), (KnownSince::Always, None));
    assert_eq!(from_zero.at(day(1, 1)), Some(0));
    // In a sum with others, the first counts from the start, too.
    assert_eq!((cash.trace().assumed_before(), from_zero.trace().assumed_before()), (Some(10_000), None));
    let in_sum = cash.trace().in_sum();
    assert_eq!((in_sum.at_end_of(day(1, 1)), in_sum.at_end_of(day(11, 3))), (Some(10_000), Some(8_000)));
    // Also if a bank it was linked to sent nothing for it.
    let linked = Example::new(0, None).linked(TODAY).entered(day(11, 3), 2_000);
    assert_eq!(linked.known(), (KnownSince::Always, None));
    // Only a balance: nobody says since when.
    assert_eq!(Example::new(10_000, None).known(), since(TODAY, UnknownBalance::NoHistory));
}

/// Example 8: a booking the bank adds later with an earlier day.
#[test]
fn a_back_dated_booking_makes_older_balances_disagree() {
    let bookings = [(day(11, 5), 100_000), (day(12, 10), -4_000), (day(12, 15), -1_000)];
    let closings = [(CLOSING, day(12, 23), 495_000), (CLOSING, day(12, 12), 500_000), (CLOSING, day(11, 30), 500_000)];
    let example = Example::new(495_000, Some(day(12, 23))).linked(TODAY).booked(BANK, &bookings);
    // The card payment of the 10th came on the 14th.
    let example = example.stated(Some(day(12, 24)), &closings[..1]).stated(Some(day(12, 13)), &closings[1..]);
    assert_eq!(example.known(), since(day(12, 23), UnknownBalance::Disagrees), "on the safe side");
}

/// The same booking, once the bank named a balance from before it later: one
/// from the 20th for the 10th. What was said on the 13th didn't know it yet.
#[test]
fn a_balance_made_later_overrules_what_was_said_before() {
    let bookings = [(day(11, 5), 100_000), (day(12, 10), -4_000), (day(12, 15), -1_000)];
    let example = |opening_made: Option<Date>, opening: (Date, i64)| {
        let example = Example::new(495_000, Some(day(12, 23))).booked(BANK, &bookings);
        let example = example.stated(Some(day(12, 24)), &[(CLOSING, day(12, 23), 495_000)]);
        let example = example.stated(Some(day(12, 13)), &[(CLOSING, day(12, 12), 500_000)]);
        example.stated(opening_made, &[(OPENING, opening.0, opening.1)]).known()
    };
    let known = since(day(11, 5), UnknownBalance::NoHistory);
    let cut = since(day(12, 23), UnknownBalance::Disagrees);
    let after_it = (day(12, 11), 496_000);
    assert_eq!(example(Some(day(12, 20)), after_it), known);
    assert_eq!(example(Some(day(12, 14)), after_it), known, "one day later will do");
    assert_eq!(example(Some(day(12, 13)), after_it), cut, "neither is the later word");
    assert_eq!(example(Some(day(12, 11)), after_it), cut);
    assert_eq!(example(None, after_it), cut, "MT940 doesn't say when");
    // Of the same day, but not of a newer one: that doesn't reach back so far.
    assert_eq!(example(Some(day(12, 20)), (day(12, 12), 496_000)), known);
    assert_eq!(example(Some(day(12, 20)), (day(12, 14), 496_000)), since(day(12, 14), UnknownBalance::Disagrees));
    // Of a day with bookings: it may mean its start or its end.
    assert_eq!(example(Some(day(12, 20)), (day(12, 10), 500_000)), cut);
    assert_eq!(example(Some(day(12, 20)), (day(12, 10), 496_000)), cut);
    // A closing balance of such a day proves the days since, but overrules
    // nothing, either.
    let closing = Example::new(495_000, Some(day(12, 23))).booked(BANK, &bookings);
    let closing = closing.stated(Some(day(12, 13)), &[(CLOSING, day(12, 12), 500_000)]);
    let closing = closing.stated(Some(day(12, 20)), &[(CLOSING, day(12, 10), 496_000)]);
    assert_eq!(closing.known(), cut);
    // Before it, all is as ever.
    assert_eq!(example(Some(day(12, 20)), (day(12, 9), 500_000)), known);
    // One of a moment during its day agrees with nothing, so it overrules
    // nothing either.
    let bookings = [(day(11, 5), 100_000), (day(12, 10), -4_000), (day(12, 10), 500), (day(12, 15), -1_500)];
    let within = Example::new(495_000, Some(day(12, 23))).booked(BANK, &bookings);
    let within = within.stated(Some(day(12, 24)), &[(CLOSING, day(12, 23), 495_000)]);
    let within = within.stated(Some(day(12, 13)), &[(CLOSING, day(12, 12), 500_000)]);
    let within = within.stated(Some(day(12, 20)), &[(CLOSING, day(12, 10), 496_000)]);
    assert_eq!(within.known(), cut);
    // Nor does one that disagrees.
    assert_eq!(example(Some(day(12, 20)), (day(12, 10), 499_000)), cut);
}

/// The reviewer's rent: 1,000.00 on the 1st of every month, December's twice.
/// The opening balance of the 1st of October equals the trace after that
/// day's rent, by chance: it proves nothing, neither against the balance of
/// November nor alone.
#[test]
fn an_equal_payment_every_month_proves_nothing_by_chance() {
    let rent = [(day(10, 1), -100_000), (day(11, 1), -100_000), (day(12, 1), -100_000), (day(12, 1), -100_000)];
    let example = || Example::new(500_000, Some(TODAY)).booked(BANK, &rent);
    let october = |example: Example| example.stated(Some(TODAY), &[(OPENING, day(10, 1), 800_000)]);
    let with_november = |example: Example| example.stated(Some(day(12, 5)), &[(OPENING, day(11, 25), 600_000)]);
    assert_eq!(october(with_november(example())).known(), since(TODAY, UnknownBalance::Disagrees));
    // Also where the balances would confirm more than the first booking: a
    // doubt from before stays one.
    let mut doubtful = october(example());
    let mut marked = BankExtras::builder();
    marked.mark(keys::POSSIBLE_DUPLICATE, true);
    doubtful.database.transaction_mut(4).unwrap().extras = marked.build();
    assert_eq!(doubtful.known(), since(day(12, 1), UnknownBalance::Duplicates));

    // One missing: the closing balance of the 1st of November equals the trace
    // before that day's rent.
    let missing = || Example::new(500_000, Some(TODAY)).booked(BANK, &rent[..2]);
    let cut = since(TODAY, UnknownBalance::Disagrees);
    for made in [Some(day(11, 2)), None] {
        assert_eq!(missing().stated(made, &[(CLOSING, day(11, 1), 600_000)]).known(), cut, "{made:?}");
    }
}

/// A booking there twice or missing changes every older balance, also the
/// later ones the bank names: nothing overrules those.
#[test]
fn a_later_balance_never_hides_a_doubled_or_missing_booking() {
    let right = [(day(11, 5), 100_000), (day(12, 10), -4_000), (day(12, 15), -1_000)];
    let doubled = [right[0], right[1], right[1], right[2]];
    let missing = [right[0], right[2]];
    for bookings in [&doubled[..], &missing] {
        for made in [day(12, 13), day(12, 20), day(12, 26)] {
            let example = Example::new(495_000, Some(day(12, 23))).booked(BANK, bookings);
            let example = example.stated(Some(day(12, 24)), &[(CLOSING, day(12, 23), 495_000)]);
            let example = example.stated(Some(day(12, 13)), &[(CLOSING, day(12, 9), 500_000)]);
            let example = example.stated(Some(made), &[(OPENING, day(12, 8), 500_000)]);
            assert_eq!(example.known(), since(day(12, 23), UnknownBalance::Disagrees), "{made:?}");
        }
    }
}

/// Example 9: a booking the user deleted, and one whose amount they changed.
#[test]
fn deleted_and_edited_bookings_show_only_against_the_banks_balances() {
    let bookings = [(day(3, 5), 100_000), (day(4, 5), -30_000), (day(5, 5), 100_000)];
    let example = || Example::new(500_000, Some(TODAY)).booked(CSV, &bookings);
    let delete = |mut example: Example| {
        example.database.remove_transaction(2).unwrap();
        example
    };
    let edit = |mut example: Example| {
        example.database.transaction_mut(2).unwrap().amount = eur(-3_000);
        example
    };
    // Nothing tells: the past before it is off by its amount (a known limit).
    assert_eq!(delete(example()).known(), since(day(3, 5), UnknownBalance::NoHistory));
    assert_eq!(delete(example()).at(day(3, 5)), Some(400_000), "430,000 before it was deleted");
    let stated = || example().stated(None, &[(CLOSING, day(4, 30), 400_000), (OPENING, day(3, 31), 430_000)]);
    assert_eq!(stated().known(), since(day(3, 5), UnknownBalance::NoHistory));
    for example in [delete(stated()), edit(stated())] {
        assert_eq!(example.known(), since(day(4, 30), UnknownBalance::Disagrees));
    }
}

/// Example 10: two currencies.
#[test]
fn a_booking_in_another_currency_ends_what_is_known() {
    let usd = |minor| Money::from_minor(minor, Currency::new("USD").unwrap());
    let mut example = Example::new(500_000, Some(TODAY)).booked(CSV, &[(day(3, 5), 100_000), (day(5, 5), 100_000)]);
    example.push(CSV, day(4, 5), usd(-5_000));
    assert_eq!(example.known(), since(day(4, 5), UnknownBalance::OtherCurrency), "what it cost in EUR isn't known");
    assert_eq!(example.at(day(4, 5)), Some(400_000));
    // One made by hand never changed the balance.
    let mut cash = Example::new(8_000, None).entered(day(11, 3), -2_000);
    cash.push(TransactionSource::Manual, day(11, 5), usd(-5_000));
    assert_eq!(cash.known(), since(day(11, 3), UnknownBalance::NoHistory));
    assert_eq!(cash.at(day(11, 3)), Some(6_000));
    // A balance the bank states in another currency says nothing.
    let foreign = |example: Example| {
        let mut example = example.stated(None, &[(CLOSING, day(4, 30), 1)]);
        let mut record = example.database.statement_records[0].extras.records(keys::BALANCES)[0].edit();
        record.put(keys::AMOUNT, ExactAmount::of(usd(1)));
        let mut extras = BankExtras::builder();
        extras.records(keys::BALANCES, vec![record.build().unwrap()]);
        example.database.statement_records[0].extras = extras.build();
        example
    };
    let plain = foreign(Example::new(500_000, Some(TODAY)).booked(CSV, &[(day(3, 5), 100_000)]));
    assert_eq!(plain.known(), since(day(3, 5), UnknownBalance::NoHistory));
}

/// Example 11: entries made by hand on an account of a bank.
#[test]
fn the_banks_balance_replaces_entries_made_by_hand() {
    let bookings = [(day(11, 5), 100_000), (day(12, 5), 100_000)];
    let linked = || Example::new(500_000, Some(TODAY)).linked(TODAY).booked(BANK, &bookings);
    // Made before the last sync: the bank's balance doesn't have it.
    let replaced = Example::new(500_000, Some(TODAY)).linked(TODAY).booked(BANK, &bookings[..1]);
    let mut replaced = replaced.entered(day(11, 20), -7_000).booked(BANK, &bookings[1..]);
    replaced.database.account_mut(replaced.id).unwrap().balance = eur(500_000);
    assert_eq!(replaced.known(), since(day(9, 29), UnknownBalance::NoHistory));
    assert_eq!(replaced.at(day(11, 20)), Some(400_000));

    // Also one of today, if the sync after it brought a booking.
    let synced_since = Example::new(500_000, Some(TODAY)).linked(TODAY).booked(BANK, &bookings[..1]);
    let mut synced_since = synced_since.entered(TODAY, -7_000).booked(BANK, &bookings[1..]);
    synced_since.database.account_mut(synced_since.id).unwrap().balance = eur(500_000);
    assert_eq!(synced_since.known(), since(day(9, 29), UnknownBalance::NoHistory));
    assert_eq!(synced_since.at(TODAY), Some(500_000));

    // Made today, after or before the sync: nothing tells.
    let undecided = linked().entered(TODAY, -7_000);
    assert_eq!(undecided.known(), since(TODAY, UnknownBalance::Undecided));
    assert_eq!(undecided.at(TODAY), Some(493_000));
    // The balances the bank stated do, either way.
    let opening = [(OPENING, day(12, 17), 500_000)];
    let after = linked().entered(TODAY, -7_000).stated(Some(TODAY), &opening);
    assert_eq!(after.known(), since(day(9, 29), UnknownBalance::NoHistory));
    assert_eq!((after.at(day(12, 26)), after.at(TODAY)), (Some(500_000), Some(493_000)));
    let mut before = linked().entered(TODAY, -7_000).stated(Some(TODAY), &opening);
    before.database.account_mut(before.id).unwrap().balance = eur(500_000);
    assert_eq!((before.at(day(12, 26)), before.at(TODAY)), (Some(500_000), Some(500_000)));

    // Files only: what was entered after the last one is in the balance.
    let continued = Example::new(500_000, Some(day(12, 5))).booked(CSV, &bookings);
    let continued = continued.entered(day(12, 20), -7_000).entered(day(12, 1), -1_000);
    assert_eq!(continued.known(), since(day(11, 5), UnknownBalance::NoHistory));
    let at = [day(11, 5), day(12, 1), day(12, 5), day(12, 20)].map(|day| continued.at(day).unwrap());
    assert_eq!(at, [400_000, 399_000, 499_000, 492_000]);
}

/// Example 12: on a Saturday, the bank has booked on Monday's date.
#[test]
fn bookings_dated_after_the_last_read_wait_for_a_balance_that_tells() {
    let saturday = day(12, 26);
    let bookings = [(day(12, 1), 100_000), (day(12, 28), -9_000)];
    let example = |balance| Example::new(balance, Some(saturday)).linked(saturday).booked(BANK, &bookings);
    assert_eq!(example(491_000).known(), since(TODAY, UnknownBalance::Undecided));
    let undecided = example(491_000).trace();
    assert!(undecided.is_settled(TODAY) && !undecided.is_settled(day(12, 28)), "Monday's may be without its booking");
    let opening = [(OPENING, day(12, 16), 500_000)];
    // The balance has it (named for Monday), or hasn't.
    for (balance, on_monday) in [(491_000, Some(491_000)), (500_000, None)] {
        let example = example(balance).stated(Some(saturday), &opening);
        assert_eq!(example.known(), since(day(9, 28), UnknownBalance::NoHistory), "{balance}");
        assert_eq!(example.at(saturday), Some(500_000), "{balance}");
        let trace = example.trace();
        assert_eq!(trace.is_settled(day(12, 28)), on_monday.is_some(), "{balance}");
        assert_eq!(trace.at_end_of(day(12, 28)), Some(i128::from(balance)), "{balance}: as named last");
    }
    // That the balance is the bank's of Saturday doesn't say whether Monday's
    // booking is in it, nor does one made before its own day is over. A
    // balance of an earlier day does.
    let named = |balance_day, minor| example(491_000).stated(Some(saturday), &[(CLOSING, balance_day, minor)]);
    assert_eq!(named(saturday, 491_000).known(), since(TODAY, UnknownBalance::Undecided));
    assert_eq!(named(day(12, 28), 491_000).known(), since(TODAY, UnknownBalance::Undecided));
    let friday = named(saturday, 491_000).stated(Some(saturday), &[(CLOSING, day(12, 25), 500_000)]);
    assert_eq!((friday.at(saturday), friday.at(day(12, 28))), (Some(500_000), Some(491_000)));
    // On Sunday nothing is new; on Monday the balance has it.
    let monday = Example::new(491_000, Some(day(12, 28))).linked(day(12, 28)).booked(BANK, &bookings);
    let trace = monday.database.balance_traces(None, day(12, 28)).pop().unwrap();
    assert_eq!((trace.at_end_of(saturday), trace.at_end_of(day(12, 28))), (Some(500_000), Some(491_000)));
    // Read later, but the balance is an older one: not in it.
    let late =
        Example::new(500_000, Some(day(12, 20))).linked(TODAY).booked(BANK, &[bookings[0], (day(12, 22), -9_000)]);
    assert_eq!(late.at(day(12, 1)), Some(500_000));
    assert_eq!(late.known().1, Some(UnknownBalance::NoHistory));
}

/// The day the bank dates its balance itself, also one still to come.
fn dated(mut example: Example, date: Date) -> Example {
    let mut extras = BankExtras::builder();
    extras.put(keys::BALANCE_AT, Moment { date, time: None });
    example.database.account_mut(example.id).unwrap().extras = extras.build();
    example
}

/// An opening balance of a day with bookings proves nothing alone, but where
/// it refutes one of two readings and fits the other, that one is right.
#[test]
fn an_opening_balance_that_refutes_one_reading_tells_the_other() {
    let saturday = day(12, 26);
    let first = (day(12, 1), 100_000);
    let example = |balance, first| {
        let bookings = [first, (day(12, 28), -9_000)];
        Example::new(balance, Some(saturday)).linked(saturday).booked(BANK, &bookings)
    };
    let opening = |example: Example, minor| example.stated(Some(saturday), &[(OPENING, day(12, 1), minor)]);
    let undecided = since(TODAY, UnknownBalance::Undecided);

    let with_it = opening(example(491_000, first), 400_000);
    assert_eq!((with_it.at(saturday), with_it.trace().is_settled(day(12, 28))), (Some(500_000), true));
    let without_it = opening(example(500_000, first), 400_000);
    assert_eq!((without_it.at(saturday), without_it.trace().is_settled(day(12, 28))), (Some(500_000), false));

    // Without any, the day the bank gives its balance tells that it has it;
    // an earlier one doesn't tell that it hasn't.
    assert_eq!(dated(example(491_000, first), day(12, 28)).at(saturday), Some(500_000));
    for date in [saturday, day(12, 27)] {
        assert_eq!(dated(example(491_000, first), date).known(), undecided, "{date:?}");
    }
    assert_eq!(example(491_000, first).known(), undecided);
    // Nor beside an entry made by hand, which may be in it or not, too.
    let entered = dated(example(491_000, first), day(12, 28)).entered(TODAY, -100);
    assert_eq!(entered.known(), undecided);
    // Balances speak first: here one of Friday says it hasn't it.
    let friday = dated(example(500_000, first), day(12, 28));
    let friday = friday.stated(Some(saturday), &[(CLOSING, day(12, 25), 500_000)]);
    assert_eq!((friday.at(saturday), friday.trace().is_settled(day(12, 28))), (Some(500_000), false));

    // A booking of the same amount as Monday's on its day: it fits both.
    let equal = opening(example(491_000, (day(12, 1), -9_000)), 500_000);
    assert_eq!(equal.known(), undecided);
    // One that fits neither tells nothing.
    assert_eq!(opening(example(491_000, first), 1).known(), undecided);
    // An undated closing balance of the end of that day fits as well.
    let undated = |example: Example, date, minor| example.stated(None, &[(CLOSING, date, minor)]);
    assert_eq!(undated(example(491_000, first), day(12, 1), 500_000).at(saturday), Some(500_000));
    // One of the balance's own day tells nothing, also if the bank doesn't say
    // when it was made.
    assert_eq!(undated(example(491_000, first), saturday, 491_000).known(), undecided);
    // The newest one counts: what is wrong before it is another matter.
    let older = opening(example(491_000, first), 400_000);
    assert_eq!(undated(older, day(11, 20), 1).at(saturday), Some(500_000));
    // One of a moment within its day supports nothing, but refutes nothing
    // either where an older one fits.
    let twice = || {
        let bookings = [(day(12, 1), 100_000), (day(12, 10), 40_000), (day(12, 10), 50_000), (day(12, 28), -9_000)];
        let example = Example::new(581_000, Some(saturday)).linked(saturday).booked(BANK, &bookings);
        undated(example, day(12, 10), 540_000)
    };
    assert_eq!(twice().known(), undecided);
    assert_eq!(opening(twice(), 400_000).at(saturday), Some(590_000));

    // An entry made by hand today, made after the last sync.
    let bookings = [(day(11, 5), 100_000), (day(12, 5), 100_000)];
    let linked = Example::new(500_000, Some(TODAY)).linked(TODAY).booked(BANK, &bookings);
    let entered = linked.entered(TODAY, -7_000).stated(Some(TODAY), &[(OPENING, day(12, 5), 400_000)]);
    assert_eq!(entered.known(), since(day(9, 29), UnknownBalance::NoHistory));
    assert_eq!((entered.at(day(12, 26)), entered.at(TODAY)), (Some(500_000), Some(493_000)));
}

/// What a usual account shows on a Sunday after the bank booked on Monday's
/// date, by what the bank's statements name.
#[test]
fn a_sunday_with_a_booking_dated_monday() {
    // 5,000.00 on Sunday, 4,910.00 with Monday's.
    let bookings = [
        (day(11, 5), 300_000),
        (day(12, 10), -20_000),
        (day(12, 17), -30_000),
        (day(12, 23), -10_000),
        (day(12, 23), -5_000),
    ];
    let sunday = |balance: i64| {
        let example = Example::new(balance, Some(TODAY)).linked(TODAY).booked(BANK, &bookings);
        example.booked(BANK, &[(day(12, 28), -9_000)])
    };
    let normal = |example: &Example, case: &str| {
        assert_eq!(example.known(), since(day(9, 29), UnknownBalance::NoHistory), "{case}");
        let days = [day(12, 9), day(12, 17), day(12, 23), TODAY].map(|day| example.at(day).unwrap());
        assert_eq!(days, [565_000, 515_000, 500_000, 500_000], "{case}");
    };
    // The bank's balance has Monday's booking, or hasn't.
    for balance in [491_000, 500_000] {
        // Synchronized daily for weeks: closing balances made after their day.
        let mut daily = sunday(balance);
        for (closing, minor) in [(day(12, 24), 500_000), (day(12, 23), 500_000), (day(12, 17), 515_000)] {
            daily = daily.stated(Some(closing.add_days(1)), &[(CLOSING, closing, minor)]);
        }
        normal(&daily, "daily");
        // One sync so far: its opening balance is of a day with a booking.
        for opening in [515_000, 545_000] {
            let once = sunday(balance).stated(Some(TODAY), &[(OPENING, day(12, 17), opening)]);
            normal(&once, "once");
        }
        // MT940 doesn't say when: each read at noon, before more was booked.
        let mut read_at_noon = sunday(balance);
        let closing = |day: Date, minor| {
            let statement = Example::new(0, None).stated(None, &[(CLOSING, day, minor)]);
            crate::BankStatement { day: Some(day), extras: statement.database.statement_records[0].extras.clone() }
        };
        for (read, minor) in [(day(12, 17), 545_000), (day(12, 23), 505_000)] {
            read_at_noon.database.record_statements(read_at_noon.id, vec![closing(read, minor)], ReadFrom::Bank, read);
        }
        let read_at_noon = read_at_noon.stated(None, &[(OPENING, day(12, 17), 545_000)]);
        normal(&read_at_noon, "at noon");
    }
    // No balance but its own, dated Monday.
    normal(&dated(sunday(491_000), day(12, 28)), "dated Monday");
    // Dated Sunday, nothing tells, and nothing is claimed.
    for balance in [491_000, 500_000] {
        let example = dated(sunday(balance), TODAY);
        assert_eq!(example.known(), since(TODAY, UnknownBalance::Undecided));
        assert_eq!((example.at(TODAY), example.at(day(12, 26))), (Some(balance), None));
    }
}

/// Example 13: balances read during the day.
#[test]
fn a_balance_of_the_day_it_was_made_confirms_but_never_contradicts() {
    let bookings = [(day(11, 5), 100_000), (day(12, 10), 30_000), (day(12, 10), -4_000), (day(12, 15), -1_000)];
    let example = || Example::new(495_000, Some(TODAY)).linked(TODAY).booked(BANK, &bookings);
    let fully = since(day(9, 29), UnknownBalance::NoHistory);
    let cut = since(TODAY, UnknownBalance::Disagrees);
    // At noon of the 10th nobody knew what came.
    let noon = |made, minor| example().stated(made, &[(CLOSING, day(12, 10), minor)]).known();
    assert_eq!(noon(Some(day(12, 10)), 123), fully);
    assert_eq!(noon(Some(day(12, 11)), 123), cut);
    assert_eq!(noon(None, 123), cut, "MT940 doesn't say when");
    // Right between two bookings of the day, whichever way they are listed:
    // 470,000 before them, 496,000 after them. Another statement of the day
    // that has its last word explains it, or nothing does.
    for between in [500_000, 466_000, 470_000] {
        for made in [None, Some(day(12, 11))] {
            assert_eq!(noon(made, between), cut, "{between}");
            let explained = example().stated(made, &[(CLOSING, day(12, 10), between)]);
            let explained = explained.stated(made, &[(CLOSING, day(12, 10), 496_000)]);
            assert_eq!(explained.known(), fully, "{between}");
        }
    }
    // It confirms, though: before it, the marked one doesn't matter.
    let mut marked = example();
    let mut mark = BankExtras::builder();
    mark.mark(keys::POSSIBLE_DUPLICATE, true);
    marked.database.transaction_mut(4).unwrap().extras = mark.build();
    assert_eq!(marked.known(), since(day(12, 15), UnknownBalance::Duplicates));
    let of_noon = Example { database: marked.database.clone(), id: marked.id };
    let of_noon = of_noon.stated(Some(day(12, 10)), &[(CLOSING, day(12, 10), 496_000)]);
    assert_eq!(of_noon.known(), since(day(12, 15), UnknownBalance::Duplicates), "maybe by chance");
    let quiet = Example { database: marked.database.clone(), id: marked.id };
    assert_eq!(quiet.stated(Some(day(12, 9)), &[(CLOSING, day(12, 9), 470_000)]).known(), fully);
    let confirmed = marked.stated(Some(day(12, 11)), &[(CLOSING, day(12, 10), 496_000)]);
    assert_eq!(confirmed.known(), fully);
}

/// December's rent twice, and an undated closing balance read on the 1st of
/// November before that day's rent: it equals the trace after it, by chance.
#[test]
fn an_undated_balance_of_a_day_with_bookings_proves_nothing_by_chance() {
    let rent = [(day(10, 1), -100_000), (day(11, 1), -100_000), (day(12, 1), -100_000), (day(12, 1), -100_000)];
    let example = |made: Option<Date>| {
        let example = Example::new(500_000, Some(TODAY)).booked(BANK, &rent);
        // 7,000.00 at noon, 6,000.00 after the rent; the trace has 7,000.00
        // after it.
        let example = example.stated(made, &[(CLOSING, day(11, 1), 700_000)]);
        example.stated(Some(day(10, 16)), &[(CLOSING, day(10, 15), 700_000)])
    };
    assert_eq!(example(None).known(), since(TODAY, UnknownBalance::Disagrees));
    // Said to be made later, it is a proof (which this one couldn't be).
    assert_eq!(example(Some(day(11, 2))).known(), since(day(11, 1), UnknownBalance::Disagrees));
}

/// A closing balance of a moment within its day, from a bank that doesn't say
/// when, is cleared by an older one that agrees, and only by that.
#[test]
fn an_unclear_balance_counts_against_the_trace_until_an_older_one_agrees() {
    // 500,000 until the 9th, 470,000 on the 10th at noon, 466,000 after it.
    let bookings = [(day(11, 5), 100_000), (day(12, 10), -30_000), (day(12, 10), -4_000), (day(12, 15), -1_000)];
    let example = || {
        let example = Example::new(465_000, Some(TODAY)).booked(BANK, &bookings);
        example.stated(None, &[(CLOSING, day(12, 10), 470_000)])
    };
    let fully = since(day(11, 5), UnknownBalance::NoHistory);
    let cut = since(TODAY, UnknownBalance::Disagrees);
    assert_eq!(example().known(), cut);
    let agrees = [(CLOSING, day(12, 5), 500_000)];
    assert_eq!(example().stated(None, &agrees).known(), fully);
    // One that contradicts before that: known since what agreed after noon.
    let contradicts = [(CLOSING, day(12, 7), 1)];
    let newer = [(CLOSING, day(12, 12), 466_000)];
    let both = example().stated(None, &contradicts).stated(None, &agrees);
    assert_eq!(both.known(), cut);
    let both = example().stated(None, &contradicts).stated(None, &agrees).stated(None, &newer);
    assert_eq!(both.known(), since(day(12, 12), UnknownBalance::Disagrees));
    // Not an opening balance: no bank means a moment within its day by it.
    let opening = Example::new(465_000, Some(TODAY)).booked(BANK, &bookings);
    let opening = opening.stated(None, &[(OPENING, day(12, 10), 470_000)]).stated(None, &agrees);
    assert_eq!(opening.known(), cut);
    // An opening balance that only fits clears nothing.
    let fits = example().stated(Some(TODAY), &[(OPENING, day(11, 5), 400_000)]);
    assert_eq!(fits.known(), cut);

    // Rent of the same amount every month, December's missing: the balances of
    // the 1st look like those before the rent.
    let rent = [(day(10, 1), -100_000), (day(11, 1), -100_000)];
    let missing = Example::new(500_000, Some(TODAY)).booked(BANK, &rent);
    let missing = missing.stated(None, &[(CLOSING, day(11, 1), 600_000)]);
    assert_eq!(missing.stated(None, &[(CLOSING, day(10, 1), 700_000)]).known(), cut);
}

/// MT940 with a statement per booking day, each read on the day after: one
/// late booking of an earlier day ends what is known only before the balances
/// that have it.
#[test]
fn closing_balances_read_after_their_day_prove_it_also_without_a_time() {
    let bookings = [
        (day(11, 5), 100_000),
        (day(12, 3), -500),
        // This one came on the 14th: the statement of the 12th lacks it.
        (day(12, 10), -4_000),
        (day(12, 12), -300),
        (day(12, 15), -1_000),
        (day(12, 18), -700),
    ];
    let closings = [(day(12, 3), 499_800), (day(12, 12), 499_500), (day(12, 15), 494_500), (day(12, 18), 493_800)];
    let example = || Example::new(493_800, Some(TODAY)).booked(BANK, &bookings);
    let read = closings
        .iter()
        .fold(example(), |example, &(closing, minor)| example.read(closing.add_days(1), (CLOSING, closing, minor)));
    assert_eq!(read.known(), since(day(12, 15), UnknownBalance::Disagrees));
    // Stored before that was noted: they prove nothing.
    let undated = closings
        .iter()
        .fold(example(), |example, &(closing, minor)| example.stated(None, &[(CLOSING, closing, minor)]));
    assert_eq!(undated.known(), since(TODAY, UnknownBalance::Disagrees));
}

/// Either meaning of a balance's day, and the other kinds of balances.
#[test]
fn stated_balances_are_of_the_end_of_their_day_or_of_the_day_before() {
    let bookings = [(day(11, 5), 100_000), (day(12, 10), -4_000)];
    let example = |kind, balance_day, minor| {
        let example = Example::new(496_000, Some(TODAY)).booked(CSV, &bookings);
        example.stated(Some(TODAY), &[(kind, balance_day, minor)]).known()
    };
    // 500,000 until the 9th.
    let known = since(day(11, 5), UnknownBalance::NoHistory);
    assert_eq!(example(OPENING, day(12, 10), 500_000), known, "camt: the start of the day");
    assert_eq!(example(OPENING, day(12, 9), 500_000), known, "MT940: the end of the day before");
    assert_eq!(example(OPENING, day(12, 11), 500_000), since(TODAY, UnknownBalance::Disagrees));
    for other_kind in 3..=9 {
        assert_eq!(example(other_kind, day(12, 11), 1), known, "{other_kind}");
    }
    // Before the first booking: the day before is known with it, if it is
    // named.
    assert_eq!(example(OPENING, day(11, 5), 400_000), known);
    assert_eq!(example(OPENING, day(11, 4), 400_000), since(day(11, 4), UnknownBalance::NoHistory));
}

/// "Disagrees, agrees, disagrees, agrees" from old to new: only the newest
/// stretch is proven.
#[test]
fn the_walk_back_stops_at_the_first_contradiction() {
    let bookings = [(day(3, 5), 10_000), (day(6, 5), 10_000), (day(9, 5), 10_000)];
    let example = Example::new(500_000, Some(TODAY)).booked(CSV, &bookings);
    let balances = [
        (CLOSING, day(4, 1), 1),
        (CLOSING, day(5, 1), 480_000),
        (CLOSING, day(7, 1), 2),
        (CLOSING, day(8, 1), 490_000),
        (CLOSING, day(10, 1), 500_000),
    ];
    let example = example.stated(Some(TODAY), &balances);
    assert_eq!(example.known(), since(day(8, 1), UnknownBalance::Disagrees));
}

/// A booking the user moved to another account is still in the balance of
/// the one it came from.
#[test]
fn moved_bookings_count_where_they_came_from() {
    let mut example = Example::new(500_000, Some(TODAY)).booked(CSV, &[(day(3, 5), 10_000), (day(6, 5), 10_000)]);
    let other = example.database.add_account("Bank", "Cash".into(), AccountType::Cash, eur(0));
    example.database.transaction_mut(2).unwrap().account_id = other;
    assert_eq!(example.at(day(3, 5)), Some(490_000));
    let traces = example.database.balance_traces(Some(&[other]), TODAY);
    assert_eq!(traces[0].at_end_of(day(6, 5)), Some(0));
}

/// Pending entries, and dates and amounts at the limits.
#[test]
fn odd_data_is_no_problem() {
    let mut example = Example::new(i64::MAX, Some(date(9999, 12, 31))).linked(TODAY);
    for (booked, minor) in [(Date::MIN, i64::MIN), (day(1, 1), i64::MIN), (Date::MAX, i64::MAX), (TODAY, i64::MAX)] {
        example.push(BANK, booked, eur(minor));
        example.push(CSV, booked, eur(minor)).value_date = Some(Date::MIN);
        example.push(BANK, booked, eur(minor)).status = BookingStatus::Pending;
    }
    let example = example.entered(TODAY, 0).stated(Some(Date::MIN), &[(OPENING, Date::MIN, i64::MAX)]);
    let trace = example.trace();
    assert!(matches!(trace.since, KnownSince::Day(since) if since <= TODAY));
    for day in [Date::MIN, TODAY, Date::MAX] {
        let _ = (trace.at_end_of(day), trace.is_settled(day), trace.change(day, None));
    }
    let _ = example.database.balances_per_day(None, TODAY);
    for period in [crate::BalancePeriod::Day, crate::BalancePeriod::Year] {
        let _ = example.database.balance_history(None, period, TODAY);
    }
}

/// Random histories with a mistake in them: what is said to be known is
/// always right, also where the same amounts come again and again (a rent of
/// the same amount every month hides a mistake best).
#[test]
fn what_is_known_is_right_whatever_is_missing_doubled_or_changed() {
    // Knuth's MMIX constants.
    let mut state = 7u64;
    let mut random = move |below: u64| {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % below
    };
    let start = day(1, 1);
    let mut shortened = 0;
    for round in 0..1_500 {
        let mut bookings: Vec<(Date, i64)> = match round / 5 % 3 {
            // Amounts that never repeat.
            0 => (0..60)
                .map(|n| {
                    (start.add_days(random(350) as i64), (1 << (n % 40)) * if random(3) == 0 { 1 } else { -1 } + n)
                })
                .collect(),
            // A few amounts, again and again.
            1 => (0..60).map(|_| (start.add_days(random(350) as i64), -100 * (1 + random(4) as i64))).collect(),
            // The same payments every month, most on its first day, and little
            // else.
            _ => {
                let mut monthly = vec![(1, -100_000), (1, -5_000), (3, 300_000), (15, -100_000)];
                monthly.truncate(1 + random(4) as usize);
                let of_month = |month| monthly.iter().map(move |(on, minor)| (day(month, *on), *minor));
                let mut bookings: Vec<_> = (1..=12).flat_map(of_month).collect();
                bookings.extend((0..6).map(|_| (start.add_days(random(350) as i64), -100_000)));
                bookings
            }
        };
        bookings.sort_unstable();
        let truth = |bookings: &[(Date, i64)], day: Date| -> i64 {
            1_000_000 + bookings.iter().filter(|(booked, _)| *booked <= day).map(|(_, minor)| minor).sum::<i64>()
        };
        let right = bookings.clone();
        let position = random(bookings.len() as u64) as usize;
        let mistake = round % 5;
        let mut wrong_days = (TODAY, TODAY);
        let mut example = Example::new(truth(&right, TODAY), Some(TODAY)).linked(TODAY);
        example.link().source_start = Some(day(12, 1));
        match mistake {
            0 => _ = bookings.remove(position),
            1 => bookings[position].1 += 77_777_777,
            // The day changes, at most to today.
            2 => {
                let moved = bookings[position].0.add_days(random(20) as i64 - 10).max(start).min(TODAY);
                wrong_days = (moved.min(bookings[position].0), moved.max(bookings[position].0));
                bookings[position].0 = moved;
            }
            // One twice.
            3 => bookings.insert(position, bookings[position]),
            // A part twice, from a file.
            _ => {
                let copied = &right[position / 2..=position];
                example = example.booked(CSV, copied);
            }
        }
        example = example.booked(BANK, &bookings);
        // The bank's closing balances every few days, made on the next day (or
        // it doesn't say when), and some at noon. The oldest is from before the
        // first booking.
        let says_when = random(4) > 1;
        // Else stored as read from the bank now, or as before that was noted.
        let noted = random(2) == 0;
        let starts_the_day = random(2) == 0;
        let mut at = start.add_days(-1);
        let stated = mistake != 4 || random(2) == 0;
        while stated && at < TODAY {
            let made = says_when.then_some(at.add_days(1));
            let next = at.add_days(1);
            let closing = (CLOSING, at, truth(&right, at));
            example = match says_when || !noted {
                true => example.stated(made, &[closing]),
                false => example.read(next, closing),
            };
            let noon = at.add_days(1);
            example = example.stated(Some(noon), &[(CLOSING, noon, random(1_000_000) as i64)]);
            // One read at noon of a day, after some of its bookings, by a bank
            // that doesn't say so.
            let of_day: Vec<i64> = right.iter().filter(|(day, _)| *day == noon).map(|(_, minor)| *minor).collect();
            if !of_day.is_empty() && random(2) == 0 {
                let booked: i64 = of_day[..random(of_day.len() as u64) as usize].iter().sum();
                let at_noon = (CLOSING, noon, truth(&right, at) + booked);
                example = match noted {
                    true => example.read(noon, at_noon),
                    false => example.stated(None, &[at_noon]),
                };
            }
            // An opening balance of ten days before, made later than others: of
            // the start of its day or of its end.
            let opening = at.add_days(-10).max(start.add_days(-1));
            let of = opening.add_days(-i64::from(starts_the_day));
            example = example.stated(made, &[(OPENING, opening, truth(&right, of))]);
            at = at.add_days(3 + random(25) as i64);
        }

        let trace = example.trace();
        let KnownSince::Day(since) = trace.since else { panic!("{:?}", trace.since) };
        assert_eq!(trace.at_end_of(since.add_days(-1)), None);
        for offset in 0..=since.days_until(TODAY) {
            let day = since.add_days(offset);
            // A booking on another day hides between the two days: before and
            // after them, all adds up.
            if wrong_days.0 <= day && day < wrong_days.1 {
                continue;
            }
            assert_eq!(trace.at_end_of(day), Some(i128::from(truth(&right, day))), "round {round}, {day:?}, {mistake}");
        }
        shortened += u32::from(since > start.add_days(20));
    }
    assert!(shortened > 750, "{shortened}");
}

/// Three months of an account up to today: names don't matter here, but the
/// amount in cents, every how many days, and whether it is always the same
/// (as `three_months` in kontofux-banking-app's `file_then_sync_flow.rs`).
fn three_months(with_daily_habits: bool) -> Vec<(Date, i64)> {
    const HABITS: [(i64, i64, bool); 3] = [(-345, 1, true), (-590, 2, true), (-290, 3, true)];
    const REGULAR: [(i64, i64, bool); 11] = [
        (-2_350, 3, false),
        (-1_399, 30, true),
        (-98_000, 30, true),
        (-11_500, 30, true),
        (312_400, 30, true),
        (-1_999, 5, false),
        (-6_010, 11, false),
        (-2_990, 30, true),
        (-10_000, 8, true),
        (-1_275, 4, false),
        (-1_480, 9, false),
    ];
    let habits = if with_daily_habits { &HABITS[..] } else { &[] };
    let mut bookings = Vec::new();
    for (index, (minor, every, same)) in (0i64..).zip(habits.iter().chain(&REGULAR)) {
        for back in (0..=85).filter(|back| (back + index) % every == 0) {
            let spent = if *same { 0 } else { (back * back * 37 + index * 101) % 1_700 };
            bookings.push((TODAY.add_days(-back), minor - spent));
        }
    }
    bookings.sort_unstable();
    bookings
}

/// How many bookings two sources share of how many of the one with fewer, and
/// whether that counts as one being there twice.
fn shared(file: &[(Date, i64)], bank: &[(Date, i64)]) -> (usize, usize, bool) {
    shared_of(&Example::new(0, Some(TODAY)).booked(CSV, file).booked(BANK, bank))
}

/// [`shared`] of the bookings of an account from a file and a bank.
fn shared_of(example: &Example) -> (usize, usize, bool) {
    let mut entries = Entries::default();
    example.database.transactions.iter().for_each(|tx| entries.add(tx, Currency::EUR));
    let line = Line::new(0, entries.sourced.iter());
    let of = |source| Source {
        source,
        bookings: line.bookings.iter().copied().filter(|booking| booking.source == source).collect(),
    };
    let (a, b) = (of(CSV), of(BANK));
    let days = (a.first().max(b.first()), a.last().min(b.last()));
    if days.0 > days.1 {
        return (0, 0, false);
    }
    let (count, fewer) = shared_bookings(&a, &b, days);
    (count, fewer, is_doubled(&a, &b, days))
}

#[test]
fn a_source_there_twice_is_told_from_single_equal_bookings() {
    let back = |days: i64| TODAY.add_days(-days);
    for habits in [false, true] {
        let all = three_months(habits);
        let earlier: Vec<_> = all.iter().map(|(day, minor)| (day.add_days(-1), *minor)).collect();
        let part = |from: i64, to: i64| -> Vec<_> {
            all.iter().copied().filter(|(day, _)| *day >= back(from) && *day <= back(to)).collect()
        };
        let half = |odd: usize| -> Vec<_> {
            all.iter().copied().enumerate().filter(|(n, _)| (n * 7 / 3) % 2 == odd).map(|(_, b)| b).collect()
        };
        // Left out but for one in ten that the file lacked.
        let strays = |from: i64, to: i64| -> Vec<_> {
            let mut kept = part(from, to).into_iter().step_by(10).map(|(day, m)| (day, m - 7)).collect::<Vec<_>>();
            kept.extend(part(to - 1, 0));
            kept
        };
        // There twice: nearly all of them, whatever part it is.
        assert_eq!(shared(&all, &all), (all.len(), all.len(), true), "{habits}");
        let (count, fewer, doubled) = shared(&earlier, &all);
        assert!(doubled && count * 100 >= fewer * 98, "a day earlier: {count} of {fewer}");
        for days in [60, 30, 14, 7] {
            let recent = part(days, 0);
            assert_eq!(shared(&all, &recent), (recent.len(), recent.len(), true), "{habits}, {days} days");
            // A file up to a month ago, the bank from so many days before.
            let (count, fewer, doubled) = shared(&part(85, 30), &part(30 + days, 0));
            assert!(doubled && count == fewer, "{habits}, {days} days in the middle: {count} of {fewer}");
        }
        // Each booking once, in one of the two: only habits of the same amount
        // look alike, and not most of them (57 of 133; without habits none).
        let (count, fewer, doubled) = shared(&half(0), &half(1));
        assert!(!doubled && count * 100 <= fewer * if habits { 45 } else { 0 }, "{habits}: {count} of {fewer}");
        assert!(!shared(&part(85, 20), &strays(85, 20)).2, "{habits}");
        // Too few to tell from chance.
        assert!(!shared(&all[..4], &all[..4]).2 && shared(&all[..5], &all[..5]).2, "{habits}");
    }
}
