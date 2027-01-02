/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Calendar months in 2026. The card's bill is made up on the 21st and debited
// on the 2nd; 10 € a day are usually spent with it.

use super::*;
use crate::reports::planned::tests::{
    add, at, date, eur, link, outlook, payment, scheduled, store, tx, world, CLUB, GIRO, LANDLORD, TODAY,
};
use crate::reports::{ExpectedSource, LaterBill, Outlook, TransferMark};
use crate::{
    BookingStatus, CardPayment, Currency, HeldItems, ImportFormat, ListedStandingOrder, Money, StandingOrderPeriod,
    StandingOrderSchedule, Transaction, TransactionSource,
};

const CARD: u64 = 3;
/// How a bank calls the bill on the account it is paid from.
const BILL: &str = "Kreditkartenabrechnung";

fn nov(day: u32) -> Date {
    date(2026, 11, day)
}

fn dec(day: u32) -> Date {
    date(2026, 12, day)
}

fn add_card(database: &mut Database, name: &str, statement_day: u8, debit_day: Option<u8>) -> u64 {
    let card = database.add_account("Cards", name.to_string(), AccountType::CreditCard, eur(0));
    database.set_reference_account(card, Some(GIRO)).unwrap();
    let payment = CardPayment { statement_day, debit_day, repayment: Repayment::InFull };
    database.set_card_payment(card, Some(payment)).unwrap();
    card
}

/// Changes what the card owes and shows it.
fn on_card(database: &mut Database, card: u64, name: &str, minor: i64, day: Date) {
    add(database, Transaction { account_id: card, ..tx(name, None, minor, day) });
    let account = database.account_mut(card).unwrap();
    account.balance = eur(account.balance.minor() + minor);
}

fn buy(database: &mut Database, card: u64, minor: i64, day: Date) {
    on_card(database, card, "Laden", -minor, day);
}

/// A payment to the card both accounts show.
fn pay(database: &mut Database, card: u64, minor: i64, day: Date) {
    add(database, tx(BILL, None, -minor, day));
    on_card(database, card, "Zahlung", minor, day);
}

/// 520 € are on the card for the bill of 21 November, and since July every
/// bill was paid; without what is after `today`.
fn history(today: Date) -> Database {
    history_with(today, pay)
}

fn history_with(today: Date, pay: impl Fn(&mut Database, u64, i64, Date)) -> Database {
    let mut database = world();
    assert_eq!(add_card(&mut database, "Visa", 21, Some(2)), CARD);
    for (month, bought) in [(7, 10_000), (8, 31_000), (9, 30_000), (10, 31_000), (11, 52_000)] {
        if date(2026, month, 12) <= today {
            buy(&mut database, CARD, bought, date(2026, month, 12));
        }
        if month < 11 {
            let day = banking_day_on_or_after(date(2026, month + 1, 2));
            pay(&mut database, CARD, bought, day);
        }
    }
    database
}

/// The bills among the payments: day, what is on it so far, what is expected
/// until the statement day.
fn bills_in(outlook: &Outlook) -> Vec<(Date, i64, i64)> {
    let bill = |payment: &crate::reports::ExpectedPayment| match payment.source {
        ExpectedSource::CardBill { so_far, until_then, .. } => {
            assert_eq!(-payment.amount.minor(), so_far.minor() + until_then.minor());
            assert_eq!(payment.account, GIRO);
            Some((payment.date, so_far.minor(), until_then.minor()))
        }
        _ => None,
    };
    outlook.payments.iter().filter_map(bill).collect()
}

/// The bills of `database`, if nothing else is expected to be paid.
fn only_bills(database: &Database, today: Date) -> Vec<(Date, i64, i64)> {
    let outlook = outlook(database, today, ReportScope::Account(GIRO));
    let bills = bills_in(&outlook);
    assert_eq!(bills.len(), outlook.payments.len(), "{:#?}", outlook.payments);
    let paid: i64 = bills.iter().map(|(_, so_far, until_then)| so_far + until_then).sum();
    assert_eq!(outlook.periods[1].expected_end, eur(200_000 - paid), "no earlier bill is everyday spending");
    bills
}

#[test]
fn a_bill_is_made_up_and_debited_on_its_days() {
    let days = |statement_day, debit_day, month: Date| {
        let bill = BillCycle { statement_day, debit_day }.bill(month, 0);
        (bill.previous, bill.statement, bill.debit)
    };
    // The debit day comes before the statement day, after it, or is the same.
    assert_eq!(days(21, 2, nov(16)), (date(2026, 10, 21), nov(21), dec(2)));
    assert_eq!(days(5, 20, nov(16)), (date(2026, 10, 5), nov(5), nov(20)));
    assert_eq!(days(7, 7, nov(16)), (date(2026, 10, 7), nov(7), dec(7)));
    assert_eq!(days(21, 2, dec(1)), (nov(21), dec(21), date(2027, 1, 4)), "2 January is a Saturday");
    // Months without the day.
    assert_eq!(days(31, 22, date(2027, 2, 5)), (date(2027, 1, 31), date(2027, 2, 28), date(2027, 3, 22)));
    assert_eq!(days(29, 15, date(2028, 2, 5)), (date(2028, 1, 29), date(2028, 2, 29), date(2028, 3, 15)));
    assert_eq!(days(31, 30, date(2027, 1, 5)), (dec(31), date(2027, 1, 31), date(2027, 3, 1)));
    assert_eq!(days(30, 31, date(2027, 4, 5)), (date(2027, 3, 30), date(2027, 4, 30), date(2027, 4, 30)));

    // The 22nd is a Sunday: a bank may debit it on the Friday before.
    let bill = BillCycle { statement_day: 31, debit_day: 22 }.bill(date(2026, 10, 1), 0);
    assert_eq!((bill.debit, bill.earliest), (nov(23), nov(20)));
}

#[test]
fn the_bills_of_some_days_are_all_there_once() {
    for (statement_day, debit_day) in [(21, 2), (5, 20), (31, 30), (1, 31), (31, 1), (15, 15)] {
        let cycle = BillCycle { statement_day, debit_day };
        let bills: Vec<BillDays> = cycle.debited(dec(1), date(2027, 11, 30)).collect();
        assert!((11..=13).contains(&bills.len()), "{cycle:?}: {}", bills.len());
        assert!(bills.windows(2).all(|pair| pair[1].previous == pair[0].statement), "{cycle:?}");
        assert!(bills.iter().all(|bill| bill.debit >= bill.statement && bill.debit >= dec(1)), "{cycle:?}");
    }
    let cycle = BillCycle { statement_day: 21, debit_day: 2 };
    assert_eq!(cycle.debited(dec(2), dec(2)).count(), 1);
    assert_eq!(cycle.debited(dec(3), date(2027, 1, 3)).count(), 0);
    assert!(cycle.debited(Date::MAX, Date::MAX).count() <= 62, "it ends");
}

#[test]
fn the_bill_is_what_is_owed_on_the_statement_day() {
    assert_eq!(only_bills(&history(TODAY), TODAY), [(dec(2), 52_000, 5_000)]);
    assert_eq!(only_bills(&history(nov(20)), nov(20)), [(dec(2), 52_000, 1_000)]);
    let mut database = history(nov(21));
    buy(&mut database, CARD, 3_000, nov(21));
    assert_eq!(only_bills(&database, nov(21)), [(dec(2), 55_000, 0)]);
    // What is bought later is on the next one.
    buy(&mut database, CARD, 4_000, nov(22));
    assert_eq!(only_bills(&database, nov(22)), [(dec(2), 55_000, 0)]);
    let both = [(dec(2), 55_000, 0), (date(2027, 1, 4), 4_000, 20_000)];
    assert_eq!(only_bills(&database, dec(1)), both, "every bill of the two periods");
}

#[test]
fn a_pending_purchase_is_on_the_bill() {
    let mut database = history(TODAY);
    let pending = Transaction { account_id: CARD, status: BookingStatus::Pending, ..tx("Laden", None, -700, TODAY) };
    add(&mut database, pending);
    assert_eq!(only_bills(&database, TODAY), [(dec(2), 52_700, 5_000)]);
    assert_eq!(only_bills(&database, nov(22)), [(dec(2), 52_700, 0)], "still pending after the statement day");
}

#[test]
fn what_is_debited_after_the_forecast_is_said() {
    let later = |today| outlook(&history(today), today, ReportScope::Account(GIRO)).later_bills;
    let bill = |bought_after, debit| vec![LaterBill { card: "Visa".to_string(), bought_after, debit }];
    assert_eq!(later(TODAY), bill(nov(21), date(2027, 1, 4)));
    assert_eq!(later(dec(1)), bill(dec(21), date(2027, 2, 2)));
}

#[test]
fn a_booked_or_pending_bill_is_not_expected_again() {
    let mut database = history(nov(22));
    buy(&mut database, CARD, 4_000, nov(22));
    let next = |so_far| [(date(2027, 1, 4), so_far, 18_000)];

    let mut booked = database.clone();
    pay(&mut booked, CARD, 52_000, dec(2));
    assert_eq!(only_bills(&booked, dec(3)), next(4_000));

    // The card doesn't show it yet.
    let mut only_here = database.clone();
    add(&mut only_here, tx(BILL, None, -52_000, dec(2)));
    assert_eq!(only_bills(&only_here, dec(3)), next(4_000));

    let mut pending = database.clone();
    add(&mut pending, Transaction { status: BookingStatus::Pending, ..tx(BILL, None, -52_000, dec(2)) });
    assert_eq!(bills_in(&outlook(&pending, dec(3), ReportScope::Account(GIRO))), next(4_000));

    // Another amount than expected is still this bill; the rest stays owed.
    let mut other = database;
    pay(&mut other, CARD, 50_000, dec(2));
    assert_eq!(only_bills(&other, dec(3)), next(6_000));
}

#[test]
fn a_small_payment_after_the_debit_day_is_not_the_bill() {
    let mut database = history(nov(22));
    pay(&mut database, CARD, 2_000, dec(2));
    assert_eq!(only_bills(&database, dec(3)), [(dec(2), 50_000, 0), (date(2027, 1, 4), 0, 18_000)]);
}

#[test]
fn a_payment_only_the_card_shows_is_still_expected_for_a_while() {
    let mut database = history(nov(22));
    // Read today at the latest.
    database.account_links.clear();
    on_card(&mut database, CARD, "Zahlung", 52_000, dec(2));
    let id = database.transactions.last().unwrap().id;
    database.set_transfer_marks(&HashSet::from([id]), Some(TransferMark::Transfer));
    let next = |usual| (date(2027, 1, 4), 0, usual);
    assert_eq!(only_bills(&database, dec(2)), [(dec(2), 52_000, 0), next(19_000)]);
    assert_eq!(only_bills(&database, dec(6)), [(dec(2), 52_000, 0), next(15_000)]);
    assert_eq!(only_bills(&database, dec(7)), [next(14_000)], "paid from elsewhere");
}

#[test]
fn what_is_bought_since_the_card_was_read_is_estimated() {
    let mut database = history(TODAY);
    link(&mut database, CARD, CLUB, at(nov(13), 6));
    assert_eq!(only_bills(&database, TODAY), [(dec(2), 52_000, 8_000)]);
    assert_eq!(only_bills(&database, nov(25)), [(dec(2), 52_000, 8_000)], "also after the statement day");
}

#[test]
fn the_usual_spending_is_only_for_days_after_the_card_was_read() {
    for pay in [pay, on_giro] {
        let mut database = history_with(TODAY, pay);
        buy(&mut database, CARD, 4_321, TODAY);
        let read_on = |database: &Database, day| {
            let mut database = database.clone();
            link(&mut database, CARD, CLUB, at(day, 7));
            database
        };
        // What was really bought up to today, and five days of 10 €.
        let today = read_on(&database, TODAY);
        assert_eq!(only_bills(&today, TODAY), [(dec(2), 56_321, 5_000)]);
        assert_eq!(only_bills(&today, nov(18)), [(dec(2), 56_321, 5_000)], "two days ago");
        // Of the days since then, too, as soon as it is read again.
        buy(&mut database, CARD, 1_000, nov(17));
        assert_eq!(only_bills(&read_on(&database, nov(18)), nov(18)), [(dec(2), 57_321, 3_000)]);
        assert_eq!(only_bills(&read_on(&database, nov(21)), nov(21)), [(dec(2), 57_321, 0)]);
    }
}

#[test]
fn a_bill_debited_on_the_day_before_is_the_bill() {
    let mut database = history(nov(22));
    pay(&mut database, CARD, 50_000, dec(1));
    assert_eq!(only_bills(&database, dec(1)), [(date(2027, 1, 4), 2_000, 20_000)]);
}

#[test]
fn a_bill_paid_after_the_next_statement_day_is_not_on_the_next_one() {
    let mut database = world();
    add_card(&mut database, "Visa", 5, Some(4));
    let july = |day| date(2026, 7, day);
    buy(&mut database, CARD, 50_000, date(2026, 6, 1));
    buy(&mut database, CARD, 40_000, date(2026, 6, 20));
    assert_eq!(only_bills(&database, july(2)), [(july(6), 50_000, 0), (date(2026, 8, 4), 40_000, 0)]);
    pay(&mut database, CARD, 50_000, july(6));
    assert_eq!(only_bills(&database, july(7)), [(date(2026, 8, 4), 40_000, 0)], "4 July is a Saturday");
    pay(&mut database, CARD, 40_000, date(2026, 8, 4));
    assert_eq!(only_bills(&database, date(2026, 8, 5)), []);
}

#[test]
fn a_payment_the_card_shows_later_counts_once() {
    let lagging = |database: &mut Database, minor: i64, day, on_card_day| {
        add(database, tx(BILL, None, -minor, day));
        on_card(database, CARD, "Zahlung", minor, on_card_day);
    };
    // The next statement day is between both.
    let mut database = world();
    add_card(&mut database, "Visa", 5, Some(4));
    buy(&mut database, CARD, 50_000, nov(1));
    buy(&mut database, CARD, 40_000, nov(20));
    lagging(&mut database, 50_000, dec(4), dec(7));
    assert_eq!(only_bills(&database, dec(8)), [(date(2027, 1, 4), 40_000, 0)]);
    // So is that of the bill it lowers.
    let mut database = history(nov(22));
    lagging(&mut database, 20_000, nov(20), nov(23));
    assert_eq!(only_bills(&database, nov(24)), [(dec(2), 32_000, 0)]);
    // The card shows it first.
    let mut database = world();
    add_card(&mut database, "Visa", 5, Some(4));
    buy(&mut database, CARD, 50_000, nov(1));
    buy(&mut database, CARD, 40_000, nov(20));
    let mut part = database.clone();
    lagging(&mut database, 50_000, dec(7), dec(4));
    assert_eq!(only_bills(&database, dec(8)), [(date(2027, 1, 4), 40_000, 0)]);
    lagging(&mut part, 20_000, dec(7), dec(4));
    assert_eq!(only_bills(&part, dec(8)), [(dec(4), 30_000, 0), (date(2027, 1, 4), 40_000, 0)]);
}

#[test]
fn a_card_kept_from_files_is_known_up_to_its_newest_data() {
    let imported = |mut database: Database, balance_date| {
        for index in 0..database.transactions.len() {
            let tx = database.transactions.make_mut(index);
            if tx.account_id == CARD {
                tx.provenance.source = TransactionSource::FileImport(ImportFormat::Mt940);
            }
        }
        database.account_mut(CARD).unwrap().balance_date = balance_date;
        database
    };
    assert_eq!(only_bills(&imported(history(TODAY), None), TODAY), [(dec(2), 52_000, 9_000)], "the 12th");
    assert_eq!(only_bills(&imported(history(TODAY), Some(nov(14))), TODAY), [(dec(2), 52_000, 7_000)]);
    // An entry made by hand since is known, too; without any entry the balance.
    let known_to = |database: &Database| Analysis::build(database, dec(15)).known_to[2];
    let mut added = imported(history(TODAY), Some(nov(14)));
    buy(&mut added, CARD, 100, nov(18));
    assert_eq!(known_to(&added), nov(18));
    assert_eq!(known_to(&history(TODAY)), dec(15), "kept by hand");
    let mut only_balance = world();
    add_card(&mut only_balance, "Visa", 21, Some(2));
    assert_eq!(known_to(&only_balance), dec(15));
    only_balance.account_mut(CARD).unwrap().balance_date = Some(nov(14));
    assert_eq!(known_to(&only_balance), nov(14));

    let mut database = history(nov(22));
    buy(&mut database, CARD, 4_000, nov(22));
    let mut database = imported(database, Some(nov(25)));
    add(&mut database, tx(BILL, None, -52_000, dec(2)));
    assert_eq!(only_bills(&database, dec(15)), [(date(2027, 1, 4), 4_000, 26_000)], "paid since");
}

#[test]
fn a_payment_the_card_shows_with_any_text_is_one() {
    let collected = |database: &mut Database, card: u64, minor: i64, day| {
        add(database, tx(BILL, Some(CLUB), -minor, day));
        on_card(database, card, "Vielen Dank", minor, day);
    };
    // The bank collects it for an account that isn't the card's.
    let with_iban = |today| {
        let mut database = history_with(today, collected);
        database.account_mut(CARD).unwrap().iban = Some(LANDLORD.to_string());
        database
    };
    let database = with_iban(TODAY);
    assert!(!Analysis::build(&database, TODAY).books_payments[2]);
    assert_eq!(only_bills(&database, TODAY), [(dec(2), 52_000, 5_000)]);
    let database = with_iban(nov(22));
    assert_eq!(only_bills(&database, nov(22)), [(dec(2), 52_000, 0)]);
}

/// A payment only the account shows.
fn on_giro(database: &mut Database, _: u64, minor: i64, day: Date) {
    add(database, tx(BILL, None, -minor, day));
}

#[test]
fn a_refund_of_a_bill_s_amount_is_no_payment_of_a_card_that_shows_none() {
    let mut database = history_with(nov(22), on_giro);
    on_card(&mut database, CARD, "Laden", 31_000, nov(3));
    assert!(Analysis::build(&database, nov(22)).books_payments[2], "taken for the other side of the bill");
    assert_eq!(only_bills(&database, nov(22)), [(dec(2), 52_000, 0)], "in doubt it lowers nothing");
}

#[test]
fn a_bill_that_may_be_for_a_card_without_days_is_told_by_its_amount() {
    let mut database = history_with(nov(21), on_giro);
    database.add_account("Cards", "Visa in Raten".to_string(), AccountType::CreditCard, eur(-90_000));
    assert_eq!(only_bills(&database, nov(21)), [(dec(2), 52_000, 0)]);
    // One of another amount isn't this card's, whatever its day.
    on_giro(&mut database, CARD, 9_000, dec(2));
    let bills = bills_in(&outlook(&database, dec(3), ReportScope::Account(GIRO)));
    assert_eq!(bills[0], (dec(2), 52_000, 0));
}

#[test]
fn bills_of_neighbouring_days_are_told_apart_by_their_amounts() {
    let mut database = world();
    add_card(&mut database, "Visa", 21, Some(2));
    let second = add_card(&mut database, "Visa Gold", 21, Some(3));
    buy(&mut database, CARD, 52_000, nov(12));
    buy(&mut database, second, 7_000, nov(12));
    // Both a day late.
    on_giro(&mut database, CARD, 52_000, dec(3));
    on_giro(&mut database, second, 7_000, dec(4));
    assert_eq!(only_bills(&database, dec(5)), []);
}

#[test]
fn bills_that_may_be_for_several_cards_count_once() {
    let mut database = history_with(nov(21), on_giro);
    let second = add_card(&mut database, "Visa Gold", 21, Some(2));
    for month in 7..=11 {
        buy(&mut database, second, 7_000, date(2026, month, 12));
        if month < 11 {
            on_giro(&mut database, second, 7_000, banking_day_on_or_after(date(2026, month + 1, 2)));
        }
    }
    assert_eq!(only_bills(&database, nov(21)), [(dec(2), 52_000, 0), (dec(2), 7_000, 0)]);
    on_giro(&mut database, second, 7_000, dec(2));
    let first_only = only_bills(&database, dec(3));
    assert_eq!(first_only[0], (dec(2), 52_000, 0), "the nearest amount is paid");
    on_giro(&mut database, CARD, 52_000, dec(2));
    assert!(only_bills(&database, dec(3)).iter().all(|(day, ..)| *day > dec(3)));
}

#[test]
fn a_card_kept_twice_has_its_bills_once() {
    let mut database = history(TODAY);
    let copy = database.add_account("Cards", "Visa again".to_string(), AccountType::CreditCard, eur(-52_000));
    database.account_mut(copy).unwrap().same_as = Some(CARD);
    let all = outlook(&database, TODAY, ReportScope::All);
    assert_eq!((all.balance_now, bills_in(&all)), (eur(200_000), vec![(dec(2), 52_000, 5_000)]));

    // Its bank tells the copy more; the days are only set for the first.
    buy(&mut database, copy, 3_000, nov(15));
    link(&mut database, copy, CLUB, at(nov(16), 6));
    database.set_same_as(copy, Some(CARD)).unwrap();
    let bills = only_bills(&database, TODAY);
    assert_eq!(bills.iter().map(|(day, so_far, _)| (*day, *so_far)).collect::<Vec<_>>(), [(dec(2), 55_000)]);
    let CardBillPreview::Bills { next: Some((day, amount)), .. } =
        preview(&database, TODAY, CARD, GIRO, in_full(21, Some(2)))
    else {
        panic!("it can be foreseen");
    };
    assert_eq!((day, amount.minor()), (bills[0].0, bills[0].1 + bills[0].2));
    // Both have days: those of the newer one count, once.
    database.set_reference_account(copy, Some(GIRO)).unwrap();
    database.set_card_payment(copy, Some(in_full(21, Some(3)))).unwrap();
    let bills = only_bills(&database, TODAY);
    assert_eq!(bills.iter().map(|(day, so_far, _)| (*day, *so_far)).collect::<Vec<_>>(), [(dec(3), 55_000)]);
}

#[test]
fn bills_come_on_banking_days_and_after_short_months() {
    let mut database = world();
    add_card(&mut database, "Visa", 31, Some(14));
    let day = |month, day| date(2027, month, day);
    buy(&mut database, CARD, 5_000, day(1, 20));
    buy(&mut database, CARD, 3_000, day(2, 5));
    // Both are Sundays; February ends on the 28th.
    assert_eq!(only_bills(&database, day(2, 10)), [(day(2, 15), 5_000, 0), (day(3, 15), 3_000, 0)]);
}

#[test]
fn a_missing_bill_is_waited_for_ten_days() {
    let mut database = history(nov(22));
    // Never read, or today.
    let links = std::mem::take(&mut database.account_links);
    let first = |today| only_bills(&database, today)[0];
    assert_eq!(first(dec(3)), (dec(2), 52_000, 0), "late");
    assert_eq!(first(dec(12)), (dec(2), 52_000, 0));
    let (day, so_far, _) = first(dec(13));
    assert_eq!((day, so_far), (date(2027, 1, 4), 52_000), "still owed");

    // It can't be missing on an account that wasn't read since.
    let read = |day| {
        let mut database = database.clone();
        database.account_links = links.clone();
        database.account_links[0].last_sync = Some(at(day, 6));
        only_bills(&database, dec(14))[0].0
    };
    assert_eq!((read(nov(25)), read(dec(12)), read(dec(13))), (dec(2), dec(2), date(2027, 1, 4)));
}

#[test]
fn a_payment_before_the_debit_lowers_the_bill() {
    let mut database = history(nov(22));
    pay(&mut database, CARD, 20_000, nov(24));
    assert_eq!(only_bills(&database, nov(25)), [(dec(2), 32_000, 0)]);
    pay(&mut database, CARD, 32_000, nov(26));
    assert_eq!(only_bills(&database, nov(27)), [], "paid early");
    let mut database = history(nov(22));
    pay(&mut database, CARD, 30_000, nov(24));
    assert_eq!(only_bills(&database, nov(25)), [(dec(2), 22_000, 0)], "most of it, but too early for the debit");
    // One before the statement day is in what is owed already.
    let mut database = history(TODAY);
    pay(&mut database, CARD, 20_000, TODAY);
    assert_eq!(only_bills(&database, TODAY), [(dec(2), 32_000, 5_000)]);
}

#[test]
fn a_bill_that_looks_like_a_recurring_payment_counts_once() {
    let mut database = world();
    add_card(&mut database, "Visa", 21, Some(2));
    for month in 3..=11 {
        buy(&mut database, CARD, 30_000, date(2026, month, 12));
        if month < 11 {
            pay(&mut database, CARD, 30_000, date(2026, month + 1, 2));
        }
    }
    let unlinked = {
        let mut database = database.clone();
        database.set_card_payment(CARD, None).unwrap();
        outlook(&database, nov(21), ReportScope::Account(GIRO))
    };
    let days: Vec<Date> = unlinked.payments.iter().map(|payment| payment.date).collect();
    assert_eq!(days, [dec(2)], "a series without what the user said");
    assert_eq!(only_bills(&database, nov(21)), [(dec(2), 30_000, 0)]);
}

#[test]
fn a_card_that_never_shows_payments_has_its_purchases_on_the_bill() {
    let paid = |database: &mut Database, _: u64, minor: i64, day| {
        add(database, tx(BILL, None, -minor, day));
    };
    let mut database = history_with(TODAY, paid);
    assert_eq!(only_bills(&database, TODAY), [(dec(2), 52_000, 5_000)]);
    buy(&mut database, CARD, 4_000, nov(22));
    assert_eq!(only_bills(&database, nov(22)), [(dec(2), 52_000, 0)]);
    assert_eq!(only_bills(&database, dec(1)), [(dec(2), 52_000, 0), (date(2027, 1, 4), 4_000, 20_000)]);
}

#[test]
fn a_card_without_history_owes_what_its_balance_says() {
    let mut database = world();
    add_card(&mut database, "Visa", 21, Some(2));
    database.account_mut(CARD).unwrap().balance = eur(-52_000);
    assert_eq!(only_bills(&database, nov(25)), [(dec(2), 52_000, 0)]);
    buy(&mut database, CARD, 4_000, nov(24));
    assert_eq!(only_bills(&database, nov(25)), [(dec(2), 52_000, 0)], "bought after the statement day");
}

#[test]
fn a_credit_is_not_debited() {
    let mut database = history(TODAY);
    on_card(&mut database, CARD, "Laden", 57_000, TODAY);
    assert_eq!(only_bills(&database, TODAY), [], "exactly nothing");
    on_card(&mut database, CARD, "Laden", 90_000, TODAY);
    assert_eq!(only_bills(&database, TODAY), []);
    // One that only the usual spending takes up.
    let mut database = history(TODAY);
    on_card(&mut database, CARD, "Laden", 54_000, TODAY);
    assert_eq!(only_bills(&database, TODAY), [(dec(2), 0, 3_000)]);
}

#[test]
fn a_card_counts_by_its_bills_or_by_its_balance() {
    let database = history(TODAY);
    let all = outlook(&database, TODAY, ReportScope::All);
    assert_eq!((all.balance_now, bills_in(&all)), (eur(200_000), vec![(dec(2), 52_000, 5_000)]));
    assert_eq!(all.periods[1].expected_end, eur(200_000 - 57_000), "nor is its spending everyday spending");
    let bank = database.account_groups.iter().find(|group| group.name == "Bank").unwrap().id;
    assert_eq!(bills_in(&outlook(&database, TODAY, ReportScope::Group(bank))), [(dec(2), 52_000, 5_000)]);

    // On its own it is as it was.
    let card = outlook(&database, TODAY, ReportScope::Account(CARD));
    assert_eq!((card.balance_now, bills_in(&card)), (eur(-52_000), vec![]));

    let mut unlinked = database.clone();
    unlinked.set_card_payment(CARD, None).unwrap();
    let unlinked = outlook(&unlinked, TODAY, ReportScope::All);
    assert_eq!((unlinked.balance_now, bills_in(&unlinked)), (eur(200_000 - 52_000), vec![]));

    // Without any bill nothing would say what is on it.
    let mut credit = world();
    add_card(&mut credit, "Visa", 21, Some(2));
    on_card(&mut credit, CARD, "Laden", 5_000, TODAY);
    let credit = outlook(&credit, TODAY, ReportScope::All);
    assert_eq!((credit.balance_now, bills_in(&credit)), (eur(205_000), vec![]));
}

#[test]
fn every_account_on_its_own_has_the_bills_of_its_cards() {
    let mut database = history(TODAY);
    database.add_account("Bank", "Second".to_string(), AccountType::Checking, eur(50_000));
    let accounts = Analysis::build(&database, TODAY).account_outlooks(ReportScope::All).unwrap();
    let ends: Vec<Money> = accounts.iter().map(|account| account.periods[1].expected_end).collect();
    assert_eq!(ends, [eur(200_000 - 57_000), eur(50_000)]);
}

/// An order to the card every month.
fn standing_order(minor: i64, execution_day: u8) -> ListedStandingOrder {
    ListedStandingOrder {
        payment: payment("Visa", CLUB, minor),
        schedule: StandingOrderSchedule {
            period: StandingOrderPeriod::Monthly,
            cycle: 1,
            execution_day,
            first_execution: None,
            last_execution: None,
        },
        suspension: None,
        change: crate::Availability::Offered,
        suspend: crate::Availability::Offered,
        delete: crate::Availability::Offered,
        backend_ref: None,
        extras: crate::BankExtras::default(),
    }
}

#[test]
fn what_the_user_ordered_for_the_card_is_not_added_to_its_bill() {
    let mut database = history(nov(22));
    database.account_mut(CARD).unwrap().iban = Some(CLUB.to_string());
    let expected = |database: &Database, scope| {
        let outlook = outlook(database, nov(22), scope);
        let payments = outlook.payments.iter().map(|payment| (payment.date, payment.amount.minor()));
        payments.collect::<Vec<_>>()
    };
    let with_transfer = |minor, day| {
        let mut database = database.clone();
        let transfer = scheduled(payment("Visa", CLUB, minor), day);
        store(&mut database, GIRO, HeldItems::ScheduledTransfers(vec![transfer]), at(nov(22), 6));
        database
    };
    for scope in [ReportScope::Account(GIRO), ReportScope::All] {
        assert_eq!(expected(&with_transfer(20_000, nov(25)), scope), [(nov(25), -20_000), (dec(2), -32_000)]);
        assert_eq!(expected(&with_transfer(50_000, dec(2)), scope), [(dec(2), -50_000), (dec(2), -2_000)]);
        let both = [(dec(2), -52_000), (dec(10), -60_000)];
        assert_eq!(expected(&with_transfer(60_000, dec(10)), scope), both, "too late for the debit");
    }

    let order = standing_order(10_000, 27);
    store(&mut database, GIRO, HeldItems::StandingOrders(vec![order]), at(nov(22), 6));
    for scope in [ReportScope::Account(GIRO), ReportScope::All] {
        let due = [(nov(27), -10_000), (dec(2), -42_000), (dec(27), -10_000)];
        assert_eq!(expected(&database, scope), due, "too little to be the bill");
    }
}

#[test]
fn a_standing_order_is_the_bill_on_any_day() {
    let due = |database: &Database, today| {
        let outlook = outlook(database, today, ReportScope::Account(GIRO));
        outlook.payments.iter().map(|payment| (payment.date, payment.amount.minor())).collect::<Vec<_>>()
    };
    let with_order = |day| {
        let mut database = history(nov(22));
        database.account_mut(CARD).unwrap().iban = Some(CLUB.to_string());
        let order = standing_order(40_000, day);
        store(&mut database, GIRO, HeldItems::StandingOrders(vec![order]), at(nov(22), 6));
        database
    };
    let mut late_in_the_month = with_order(15);
    add(&mut late_in_the_month, tx("Visa", Some(CLUB), -40_000, nov(16)));
    on_card(&mut late_in_the_month, CARD, "Zahlung", 40_000, nov(16));
    assert_eq!(due(&late_in_the_month, nov(22)), [(dec(15), -40_000)], "long after the debit day");

    let mut run = with_order(27);
    add(&mut run, tx("Visa", Some(CLUB), -40_000, nov(27)));
    on_card(&mut run, CARD, "Zahlung", 40_000, nov(27));
    assert_eq!(due(&run, nov(28)), [(dec(27), -40_000)], "the rest is on the next bill");
}

#[test]
fn two_cards_have_their_own_bills() {
    let mut database = history(TODAY);
    let second = add_card(&mut database, "Mastercard", 5, Some(20));
    buy(&mut database, second, 7_000, nov(3));
    assert_eq!(only_bills(&database, TODAY), [(nov(20), 7_000, 0), (dec(2), 52_000, 5_000)]);
    pay(&mut database, second, 7_000, nov(20));
    assert_eq!(only_bills(&database, nov(21)), [(dec(2), 52_000, 0)]);
}

#[test]
fn only_a_card_paid_in_full_from_a_checking_account_in_its_currency_is_foreseen() {
    let none = |change: &dyn Fn(&mut Database)| {
        let mut database = history(TODAY);
        change(&mut database);
        let analysis = Analysis::build(&database, TODAY);
        assert_eq!(analysis.linked_cards, [], "not foreseen");
        assert_eq!(bills_in(&analysis.outlook(ReportScope::All).unwrap().unwrap()), []);
    };
    let paid = |debit_day, repayment| Some(CardPayment { statement_day: 21, debit_day, repayment });
    none(&|database| database.set_card_payment(CARD, paid(None, Repayment::InFull)).unwrap());
    none(&|database| database.set_card_payment(CARD, paid(Some(2), Repayment::Fixed(eur(5_000)))).unwrap());
    none(&|database| database.set_reference_account(CARD, None).unwrap());
    none(&|database| database.set_reference_account(CARD, Some(2)).unwrap());
    none(&|database| {
        database.account_mut(CARD).unwrap().balance = Money::from_minor(-52_000, Currency::new("USD").unwrap())
    });
}

/// The bank gives back what was debited for a bill.
fn credit(minor: i64, day: Date) -> Transaction {
    Transaction { return_reason: Some("AC04".to_string()), ..tx(BILL, None, minor, day) }
}

#[test]
fn a_bill_that_came_back_is_on_the_next_one_of_a_card_that_shows_it() {
    let next = |so_far, usual| [(date(2027, 1, 4), so_far, usual)];
    let mut database = history(nov(22));
    pay(&mut database, CARD, 52_000, dec(2));
    assert_eq!(only_bills(&database, dec(7)), next(0, 14_000));
    add(&mut database, credit(52_000, dec(5)));
    assert_eq!(only_bills(&database, dec(7)), next(52_000, 14_000), "the card doesn't show it yet");
    on_card(&mut database, CARD, "Rücklastschrift", -52_000, dec(6));
    assert_eq!(only_bills(&database, dec(7)), next(52_000, 14_000), "once");
    // The bank tries again.
    pay(&mut database, CARD, 52_000, dec(10));
    assert_eq!(only_bills(&database, dec(11)), next(0, 10_000));

    // Neither the payment nor its return are on the card yet.
    let mut lagging = history(nov(22));
    add(&mut lagging, tx(BILL, None, -52_000, dec(2)));
    add(&mut lagging, credit(52_000, dec(5)));
    assert_eq!(only_bills(&lagging, dec(7)), next(52_000, 14_000));
}

#[test]
fn a_bill_that_came_back_is_on_the_next_one_of_a_card_that_shows_no_payments() {
    let next = |so_far, usual| [(date(2027, 1, 4), so_far, usual)];
    let mut database = history_with(nov(22), on_giro);
    on_giro(&mut database, CARD, 52_000, dec(2));
    let paid = database.clone();
    assert_eq!(only_bills(&paid, dec(7)), next(0, 14_000));
    add(&mut database, credit(52_000, dec(5)));
    buy(&mut database, CARD, 3_000, dec(6));
    assert_eq!(only_bills(&database, dec(7)), next(55_000, 14_000));
    // Another payment isn't the one that came back; the same amount is.
    let mut other = database.clone();
    on_giro(&mut other, CARD, 1_000, dec(10));
    assert_eq!(only_bills(&other, dec(11)), next(55_000, 10_000));
    on_giro(&mut database, CARD, 52_000, dec(10));
    assert_eq!(only_bills(&database, dec(11)), next(3_000, 10_000));

    // The bill of the month before came back: that of 2 December doesn't pay
    // it again, though it is as high.
    let mut before = history_with(nov(22), on_giro);
    on_card(&mut before, CARD, "Erstattung", 21_000, nov(13));
    add(&mut before, credit(31_000, nov(25)));
    on_giro(&mut before, CARD, 31_000, dec(2));
    assert_eq!(only_bills(&before, dec(3)), next(31_000, 18_000));
}

#[test]
fn only_money_that_is_back_makes_a_bill_owed_again() {
    let mut paid = history_with(nov(22), on_giro);
    on_giro(&mut paid, CARD, 52_000, dec(2));
    let bill = paid.transactions.last().unwrap().id;
    let index = paid.transactions.iter().position(|tx| tx.id == bill).unwrap();
    paid.transactions.make_mut(index).mandate_reference = Some("M-1".to_string());
    let bills = |credit: Transaction| {
        let mut database = paid.clone();
        add(&mut database, credit);
        bills_in(&outlook(&database, dec(7), ReportScope::Account(GIRO)))
    };
    let next = |so_far| [(date(2027, 1, 4), so_far, 14_000)];
    let of = |mandate: &str| Transaction { mandate_reference: Some(mandate.to_string()), ..credit(52_000, dec(5)) };
    assert_eq!(bills(of("M-1")), next(52_000));
    assert_eq!(bills(credit(52_000, dec(5))), next(52_000), "it doesn't say which");
    assert_eq!(bills(of("M-2")), next(0), "another debit");
    assert_eq!(bills(tx(BILL, None, 52_000, dec(5))), next(0), "no return");
    assert_eq!(bills(credit(51_000, dec(5))), next(0));
    assert_eq!(bills(credit(52_000, dec(1))), next(0), "before the bill");
    assert_eq!(bills(Transaction { status: BookingStatus::Pending, ..credit(52_000, dec(5)) }), next(0));
}

#[test]
fn a_bill_that_came_back_changes_no_usual_spending() {
    let mut ordinary = history(TODAY);
    // At another shop each month, so that it is no recurring payment.
    for (month, shop) in [(7, "Supermarkt"), (8, "Baumarkt"), (9, "Reisebüro"), (10, "Möbelhaus")] {
        add(&mut ordinary, tx(shop, None, -40_000, date(2026, month, 10)));
    }
    let mut returned = ordinary.clone();
    // Most months, as what is usual doesn't follow a single odd one.
    for (month, minor) in [(8, 10_000), (9, 31_000), (10, 30_000)] {
        add(&mut returned, credit(minor, date(2026, month, 5)));
        on_card(&mut returned, CARD, "Rücklastschrift", -minor, date(2026, month, 5));
        pay(&mut returned, CARD, minor, date(2026, month, 9));
    }
    let of = |database: &Database| outlook(database, TODAY, ReportScope::Account(GIRO));
    let (ordinary, returned) = (of(&ordinary), of(&returned));
    assert_eq!(bills_in(&returned), bills_in(&ordinary));
    assert_eq!(bills_in(&returned), [(dec(2), 52_000, 5_000)]);
    let everyday = 200_000 - 57_000 - ordinary.periods[1].expected_end.minor();
    assert!(everyday >= 40_000 && ordinary.payments.len() == 1, "{everyday}, {:#?}", ordinary.payments);
    assert_eq!(returned.periods[1].expected_end, ordinary.periods[1].expected_end);
}

fn preview(database: &Database, today: Date, card: u64, payer: u64, payment: CardPayment) -> CardBillPreview {
    Analysis::build(database, today).card_bill_preview(card, payer, payment).unwrap()
}

const fn in_full(statement_day: u8, debit_day: Option<u8>) -> CardPayment {
    CardPayment { statement_day, debit_day, repayment: Repayment::InFull }
}

#[test]
fn the_next_bill_is_told_before_the_days_are_stored() {
    use CardBillPreview::{Bills, Impossible, NotKnown};
    let mut database = history(TODAY);
    database.set_card_payment(CARD, None).unwrap();
    let of = |database: &Database, today, payer, payment| preview(database, today, CARD, payer, payment);
    let next = |day, minor| Bills { next: Some((day, eur(minor))), earlier: EarlierBills::Found };
    assert_eq!(of(&database, TODAY, GIRO, in_full(21, Some(2))), next(dec(2), 57_000));
    assert_eq!(of(&database, TODAY, GIRO, in_full(14, Some(20))), next(nov(20), 52_000));
    // In no forecast of calendar months yet.
    let mut paid = history(nov(22));
    pay(&mut paid, CARD, 52_000, dec(2));
    assert_eq!(of(&paid, dec(3), GIRO, in_full(21, Some(2))), next(date(2027, 1, 4), 18_000));

    assert_eq!(of(&database, TODAY, GIRO, in_full(21, None)), Impossible);
    assert_eq!(of(&database, TODAY, 2, in_full(21, Some(2))), Impossible, "a savings account");
    assert_eq!(of(&database, TODAY, CARD, in_full(21, Some(2))), Impossible);
    let fixed = CardPayment { repayment: Repayment::Fixed(eur(5_000)), ..in_full(21, Some(2)) };
    assert_eq!(of(&database, TODAY, GIRO, fixed), Impossible);
    assert_eq!(of(&database, TODAY, 99, in_full(21, Some(2))), NotKnown);
    // The type is only changed in the dialog yet.
    let mut other = database.clone();
    other.set_account_type(CARD, AccountType::Loan).unwrap();
    assert_eq!(of(&other, TODAY, GIRO, in_full(21, Some(2))), NotKnown);

    on_card(&mut database, CARD, "Laden", 90_000, TODAY);
    let nothing = Bills { next: None, earlier: EarlierBills::Found };
    assert_eq!(of(&database, TODAY, GIRO, in_full(21, Some(2))), nothing);
}

#[test]
fn bills_that_were_not_found_are_said() {
    let earlier = |database: &Database| match preview(database, TODAY, CARD, GIRO, in_full(21, Some(2))) {
        CardBillPreview::Bills { earlier, .. } => earlier,
        other => panic!("{other:?}"),
    };
    assert_eq!(earlier(&history(TODAY)), EarlierBills::Found);
    let unnamed = history_with(TODAY, |database, _, minor, day| {
        add(database, tx("Ausgleich", None, -minor, day));
    });
    assert_eq!(earlier(&unnamed), EarlierBills::Missing);
    // Nothing was bought, or not while both accounts were known.
    let mut new = world();
    add_card(&mut new, "Visa", 21, Some(2));
    assert_eq!(earlier(&new), EarlierBills::Found);
    buy(&mut new, CARD, 5_000, nov(12));
    assert_eq!(earlier(&new), EarlierBills::Found);

    // One bill for two cards: of neither, as long as the other's days miss.
    let mut both = history_with(TODAY, |database, card, minor, day| on_giro(database, card, minor + 40_000, day));
    let second = add_card(&mut both, "Visa Gold", 21, None);
    assert_eq!(earlier(&both), EarlierBills::Unclear);
    both.set_card_payment(second, Some(in_full(21, Some(2)))).unwrap();
    assert_eq!(earlier(&both), EarlierBills::Found);
}

#[test]
fn a_card_s_bill_is_told_among_those_of_several_before_its_days_are_stored() {
    let mut database = history_with(nov(22), on_giro);
    let second = add_card(&mut database, "Visa Gold", 21, Some(2));
    buy(&mut database, second, 7_000, nov(12));
    on_giro(&mut database, CARD, 52_000, dec(2));
    database.set_card_payment(CARD, None).unwrap();
    let CardBillPreview::Bills { next, earlier } = preview(&database, dec(3), CARD, GIRO, in_full(21, Some(2))) else {
        panic!("it can be foreseen");
    };
    assert_eq!((next.map(|(day, _)| day), earlier), (Some(date(2027, 1, 4)), EarlierBills::Found), "paid already");
}

/// The card's payments still to come, with those the user ordered.
fn all_to_come(database: &Database, today: Date) -> Vec<(Date, i64)> {
    let outlook = outlook(database, today, ReportScope::Account(GIRO));
    outlook.payments.iter().map(|payment| (payment.date, payment.amount.minor())).collect()
}

/// A transfer to the card its bank still has to carry out.
fn order_to_card(database: &mut Database, minor: i64, day: Date, today: Date) {
    database.account_mut(CARD).unwrap().iban = Some(CLUB.to_string());
    let transfer = scheduled(payment("Visa", CLUB, minor), day);
    store(database, GIRO, HeldItems::ScheduledTransfers(vec![transfer]), at(today, 6));
}

#[test]
fn a_bill_that_came_back_and_is_ordered_to_be_paid_again_counts_once() {
    // 14 days of 10 € are spent until the statement day.
    for pay in [pay, on_giro] {
        let mut database = history_with(nov(22), pay);
        pay(&mut database, CARD, 52_000, dec(2));
        add(&mut database, credit(52_000, dec(5)));
        assert_eq!(all_to_come(&database, dec(7)), [(date(2027, 1, 4), -66_000)]);
        for day in [dec(10), dec(28)] {
            let mut ordered = database.clone();
            order_to_card(&mut ordered, 52_000, day, dec(7));
            assert_eq!(all_to_come(&ordered, dec(7)), [(day, -52_000), (date(2027, 1, 4), -14_000)]);
        }
        // Another amount pays only its part: on the bill is the rest, or, for a
        // card that shows no payments, in doubt all.
        let mut part = database.clone();
        order_to_card(&mut part, 20_000, dec(28), dec(7));
        assert_eq!(all_to_come(&part, dec(7)), [(dec(28), -20_000), (date(2027, 1, 4), -46_000)]);
    }
}

#[test]
fn a_bill_that_came_back_after_the_statement_day_is_on_the_first_one_debited_then() {
    let january = |day| date(2027, 1, day);
    for pay in [pay, on_giro] {
        let mut database = history_with(nov(22), pay);
        pay(&mut database, CARD, 52_000, dec(2));
        buy(&mut database, CARD, 30_000, dec(12));
        assert_eq!(only_bills(&database, dec(29)), [(january(4), 30_000, 0)]);
        add(&mut database, credit(52_000, dec(28)));
        assert_eq!(only_bills(&database, dec(29)), [(january(4), 82_000, 0)], "in the forecast at once");

        let mut again = database.clone();
        pay(&mut again, CARD, 52_000, dec(30));
        assert_eq!(only_bills(&again, dec(30)), [(january(4), 30_000, 0)]);
        let before = (dec(31), [(dec(31), -52_000), (january(4), -30_000)]);
        let after = (january(8), [(january(4), -30_000), (january(8), -52_000)]);
        for (day, due) in [before, after] {
            let mut ordered = database.clone();
            order_to_card(&mut ordered, 52_000, day, dec(29));
            assert_eq!(all_to_come(&ordered, dec(29)), due);
        }

        // The bill was made up without it: it is on the next one then.
        pay(&mut database, CARD, 30_000, january(4));
        let bills = only_bills(&database, january(5));
        assert_eq!(
            bills.iter().map(|(day, so_far, _)| (*day, *so_far)).collect::<Vec<_>>(),
            [(date(2027, 2, 2), 52_000)]
        );
    }

    // The card shows it, too.
    let mut shown = history(nov(22));
    pay(&mut shown, CARD, 52_000, dec(2));
    buy(&mut shown, CARD, 30_000, dec(12));
    add(&mut shown, credit(52_000, dec(28)));
    on_card(&mut shown, CARD, "Rücklastschrift", -52_000, dec(29));
    assert_eq!(only_bills(&shown, dec(29)), [(january(4), 82_000, 0)]);
    // It was paid early: only what came back is left.
    pay(&mut shown, CARD, 30_000, dec(29));
    assert_eq!(only_bills(&shown, dec(29)), [(january(4), 52_000, 0)]);
}

#[test]
fn a_bill_that_came_back_counts_once_where_the_debit_is_just_before_the_statement_day() {
    for shows in [true, false] {
        let mut database = world();
        add_card(&mut database, "Visa", 5, Some(4));
        buy(&mut database, CARD, 50_000, nov(1));
        buy(&mut database, CARD, 40_000, nov(20));
        let debit: fn(&mut Database, u64, i64, Date) = if shows { pay } else { on_giro };
        debit(&mut database, CARD, 50_000, dec(4));
        add(&mut database, credit(50_000, dec(8)));
        if shows {
            on_card(&mut database, CARD, "Rücklastschrift", -50_000, dec(8));
        }
        assert_eq!(only_bills(&database, dec(9)), [(date(2027, 1, 4), 90_000, 0)]);
        // Both bills are to come: it is on the first only.
        buy(&mut database, CARD, 7_000, dec(10));
        let both = [(date(2027, 1, 4), 90_000, 0), (date(2027, 2, 4), 7_000, 0)];
        assert_eq!(only_bills(&database, date(2027, 1, 2)), both);
    }

    // 4 July is a Saturday: the bill is debited on the 6th, after the next
    // statement day, and the card shows the return only then.
    let july = |day| date(2026, 7, day);
    let mut database = world();
    add_card(&mut database, "Visa", 5, Some(4));
    buy(&mut database, CARD, 30_000, date(2026, 5, 1));
    pay(&mut database, CARD, 30_000, date(2026, 6, 4));
    buy(&mut database, CARD, 50_000, date(2026, 6, 2));
    buy(&mut database, CARD, 40_000, date(2026, 6, 20));
    add(&mut database, credit(30_000, july(3)));
    on_card(&mut database, CARD, "Rücklastschrift", -30_000, july(6));
    assert_eq!(only_bills(&database, july(6)), [(july(6), 50_000, 0), (date(2026, 8, 4), 70_000, 0)]);
}

#[test]
fn a_bill_that_came_back_after_another_was_due_is_on_the_one_after_that() {
    for pay in [pay, on_giro] {
        // That of 2 November came back; that of 2 December is late.
        let mut database = history_with(nov(22), pay);
        add(&mut database, credit(31_000, dec(5)));
        assert_eq!(only_bills(&database, dec(7)), [(dec(2), 52_000, 0), (date(2027, 1, 4), 31_000, 14_000)]);
    }
}

#[test]
fn a_bill_that_came_back_is_debited_beside_a_standing_order() {
    let mut database = history(nov(22));
    database.account_mut(CARD).unwrap().iban = Some(CLUB.to_string());
    store(&mut database, GIRO, HeldItems::StandingOrders(vec![standing_order(40_000, 27)]), at(nov(22), 6));
    add(&mut database, tx("Visa", Some(CLUB), -40_000, nov(27)));
    on_card(&mut database, CARD, "Zahlung", 40_000, nov(27));
    assert_eq!(all_to_come(&database, nov(28)), [(dec(27), -40_000)]);
    add(&mut database, credit(31_000, nov(25)));
    let due = [(dec(2), -31_000), (dec(27), -40_000)];
    assert_eq!(all_to_come(&database, nov(28)), due, "what the order left is on the next bill");
}

#[test]
fn a_bill_that_came_back_on_its_own_day_is_not_paid() {
    for pay in [pay, on_giro] {
        let mut database = history_with(nov(22), pay);
        pay(&mut database, CARD, 52_000, dec(2));
        add(&mut database, credit(52_000, dec(2)));
        assert_eq!(only_bills(&database, dec(3)), [(date(2027, 1, 4), 52_000, 18_000)]);
    }
}

/// A return entered on a card by nobody isn't missed for long: what its balance
/// says counts then.
#[test]
fn a_return_a_card_never_shows_is_added_for_ten_days() {
    let mut database = history(nov(22));
    database.account_links.clear();
    pay(&mut database, CARD, 52_000, dec(2));
    add(&mut database, credit(52_000, dec(5)));
    let january = |so_far, usual| [(date(2027, 1, 4), so_far, usual)];
    assert_eq!(only_bills(&database, dec(15)), january(52_000, 6_000));
    assert_eq!(only_bills(&database, dec(16)), january(0, 5_000));
    // Paid again, it isn't owed again later; nor is it twice with its fee.
    let mut again = database.clone();
    pay(&mut again, CARD, 52_000, dec(8));
    assert_eq!(only_bills(&again, dec(9)), january(0, 12_000));
    assert_eq!(only_bills(&again, dec(20)), [], "its balance is a credit");
    // The card never showed the payment itself: its balance owes it anyway.
    let mut never = history(nov(22));
    on_giro(&mut never, CARD, 52_000, dec(2));
    add(&mut never, credit(52_000, dec(14)));
    assert_eq!(only_bills(&never, dec(20)), january(52_000, 1_000));
    let mut with_fee = database.clone();
    buy(&mut with_fee, CARD, 52_350, dec(6));
    assert_eq!(only_bills(&with_fee, dec(20)), january(52_350, 1_000));
}

/// What was paid again from elsewhere, or to an IBAN that says nothing of the
/// card, isn't owed any more, as the card shows.
#[test]
fn what_came_back_adds_no_more_than_the_card_owes() {
    let january = date(2027, 1, 4);
    for text in ["Zahlung", "Danke"] {
        let mut database = history(nov(22));
        pay(&mut database, CARD, 52_000, dec(2));
        buy(&mut database, CARD, 30_000, dec(12));
        add(&mut database, credit(52_000, dec(28)));
        on_card(&mut database, CARD, "Rücklastschrift", -52_000, dec(28));
        assert_eq!(only_bills(&database, dec(29)), [(january, 82_000, 0)]);
        // A part of it only lowers what is owed.
        let mut part = database.clone();
        on_card(&mut part, CARD, text, 20_000, dec(30));
        assert_eq!(bills_in(&outlook(&part, dec(30), ReportScope::Account(GIRO)))[0], (january, 62_000, 0), "{text}");
        add(&mut database, tx("Inkasso", Some(LANDLORD), -52_000, dec(30)));
        on_card(&mut database, CARD, text, 52_000, dec(30));
        for day in [dec(30), date(2027, 1, 3)] {
            let outlook = outlook(&database, day, ReportScope::Account(GIRO));
            assert_eq!(bills_in(&outlook)[0], (january, 30_000, 0), "{text} on {day}");
        }
    }
}

/// The same with a purchase that is still pending, with an earlier bill that is
/// still to come, and for a card whose balance says nothing of its payments.
#[test]
fn what_the_card_owes_has_its_pending_purchases_and_earlier_bills() {
    let january = date(2027, 1, 4);
    let mut database = history(nov(22));
    pay(&mut database, CARD, 52_000, dec(2));
    let bought = tx("Laden", None, -30_000, dec(12));
    add(&mut database, Transaction { account_id: CARD, status: BookingStatus::Pending, ..bought });
    add(&mut database, credit(52_000, dec(28)));
    assert_eq!(only_bills(&database, dec(29))[0], (january, 82_000, 0));

    let mut two = world();
    add_card(&mut two, "Visa", 5, Some(4));
    buy(&mut two, CARD, 30_000, date(2026, 10, 1));
    pay(&mut two, CARD, 30_000, nov(4));
    buy(&mut two, CARD, 50_000, nov(1));
    buy(&mut two, CARD, 40_000, nov(20));
    add(&mut two, credit(30_000, dec(8)));
    on_card(&mut two, CARD, "Rücklastschrift", -30_000, dec(8));
    assert_eq!(only_bills(&two, dec(9)), [(dec(4), 50_000, 0), (january, 70_000, 0)]);
    on_card(&mut two, CARD, "Danke", 30_000, dec(9));
    assert_eq!(only_bills(&two, dec(9)), [(dec(4), 50_000, 0), (january, 40_000, 0)]);

    let mut silent = history_with(nov(22), on_giro);
    on_giro(&mut silent, CARD, 52_000, dec(2));
    buy(&mut silent, CARD, 30_000, dec(12));
    add(&mut silent, credit(52_000, dec(28)));
    silent.account_mut(CARD).unwrap().balance = eur(0);
    assert_eq!(only_bills(&silent, dec(29)), [(january, 82_000, 0)]);
}

/// Debited and returned on one day, before the day of the debit: that payment
/// doesn't pay itself again.
#[test]
fn a_part_that_came_back_on_its_own_day_is_not_paid_again() {
    // The card that shows its payments still owes all of the bill; for the other
    // one, the bill was debited, and only that is back.
    for (pay, owed) in [(pay as fn(&mut Database, u64, i64, Date), 52_000), (on_giro, 30_000)] {
        let mut database = history_with(nov(22), pay);
        pay(&mut database, CARD, 30_000, dec(1));
        add(&mut database, credit(30_000, dec(1)));
        assert_eq!(only_bills(&database, dec(3)), [(date(2027, 1, 4), owed, 18_000)]);
    }
}

#[test]
fn a_return_with_a_fee_on_the_card_counts_once() {
    let mut database = history(nov(22));
    pay(&mut database, CARD, 52_000, dec(2));
    add(&mut database, credit(52_000, dec(5)));
    let bills = |taken: Transaction| {
        let mut database = database.clone();
        let account = database.account_mut(CARD).unwrap();
        account.balance = eur(account.balance.minor() + taken.amount.minor());
        add(&mut database, Transaction { account_id: CARD, ..taken });
        only_bills(&database, dec(7))
    };
    let next = |so_far| [(date(2027, 1, 4), so_far, 14_000)];
    assert_eq!(bills(credit(-52_350, dec(6))), next(52_350));
    assert_eq!(bills(tx("Laden", None, -52_350, dec(6))), next(104_350), "a purchase");
    assert_eq!(bills(credit(-51_000, dec(6))), next(103_000), "of another payment");
    assert_eq!(bills(credit(-70_000, dec(6))), next(122_000), "of another payment");
}

#[test]
fn a_bill_debited_again_is_its_card_s_where_it_could_be_another_s() {
    let with_two = |first: i64, second: i64| {
        let mut database = world();
        add_card(&mut database, "Visa", 21, Some(2));
        let gold = add_card(&mut database, "Visa Gold", 21, Some(2));
        for (card, minor) in [(CARD, first), (gold, second)] {
            buy(&mut database, card, minor, nov(12));
            on_giro(&mut database, card, minor, dec(2));
        }
        add(&mut database, credit(first, dec(4)));
        database
    };
    let january = date(2027, 1, 4);
    let mut database = with_two(52_000, 7_000);
    assert_eq!(only_bills(&database, dec(7)), [(january, 52_000, 0)]);
    on_giro(&mut database, CARD, 52_000, dec(8));
    assert_eq!(only_bills(&database, dec(9)), [], "neither owed nor everyday spending");
    // One from before the first came back is another card's.
    let mut before = with_two(52_000, 7_000);
    let of_mandate = |mandate: &str, tx| Transaction { mandate_reference: Some(mandate.to_string()), ..tx };
    for (index, tx) in before.transactions.clone().iter().enumerate().filter(|(_, tx)| tx.account_id == GIRO) {
        *before.transactions.make_mut(index) = of_mandate("M-1", Transaction::clone(tx));
    }
    add(&mut before, of_mandate("M-2", tx(BILL, None, -52_000, dec(3))));
    let other = before.transactions.last().unwrap().id;
    let analysis = Analysis::build(&before, dec(7));
    assert_eq!((analysis.returned_bills.len(), analysis.shared_bills.get(&other)), (1, None));
    // Also if nothing was bought with the other card.
    let mut unused = with_two(52_000, 0);
    on_giro(&mut unused, CARD, 52_000, dec(8));
    assert_eq!(only_bills(&unused, dec(9)), []);
    // Of the same amount, one of them is still paid.
    assert_eq!(only_bills(&with_two(30_000, 30_000), dec(7)), [(january, 30_000, 0)]);
}

#[test]
fn the_dialog_and_the_forecast_tell_the_same_bill() {
    let returned = |pay: fn(&mut Database, u64, i64, Date)| {
        let mut database = history_with(nov(22), pay);
        pay(&mut database, CARD, 52_000, dec(2));
        buy(&mut database, CARD, 30_000, dec(12));
        add(&mut database, credit(52_000, dec(28)));
        database
    };
    let mut two = history_with(nov(21), on_giro);
    let gold = add_card(&mut two, "Visa Gold", 21, Some(2));
    buy(&mut two, gold, 7_000, nov(12));
    let mut read_before = history(TODAY);
    link(&mut read_before, CARD, CLUB, at(nov(13), 6));
    let mut ordered = history(nov(22));
    order_to_card(&mut ordered, 20_000, nov(25), nov(22));
    let cases = [
        (history(TODAY), TODAY),
        (history_with(TODAY, on_giro), TODAY),
        (returned(pay), dec(29)),
        (returned(on_giro), dec(29)),
        (two, nov(22)),
        (read_before, TODAY),
        (ordered, nov(22)),
    ];
    let mut compared = 0;
    for (case, (mut database, today)) in cases.into_iter().enumerate() {
        for (statement_day, debit_day) in [(21, 2), (5, 20), (14, 20), (5, 4), (31, 15)] {
            database.set_card_payment(CARD, None).unwrap();
            let payment = in_full(statement_day, Some(debit_day));
            let CardBillPreview::Bills { next, .. } = preview(&database, today, CARD, GIRO, payment) else {
                panic!("it can be foreseen");
            };
            database.set_card_payment(CARD, Some(payment)).unwrap();
            for scope in [ReportScope::Account(GIRO), ReportScope::All] {
                let outlook = outlook(&database, today, scope);
                let of_card = |payment: &&crate::reports::ExpectedPayment| matches!(&payment.source, ExpectedSource::CardBill { card, .. } if *card == CARD);
                let first = outlook.payments.iter().find(of_card).map(|bill| (bill.date, -bill.amount.minor()));
                let told = next.map(|(day, amount)| (day, amount.minor()));
                // The dialog also tells one after the forecast's end.
                let told = told.filter(|(day, _)| *day <= outlook.periods[1].end);
                assert_eq!(first, told, "case {case}, {statement_day}/{debit_day}");
                compared += usize::from(told.is_some());
            }
        }
    }
    assert!(compared > 50, "{compared}");
}
