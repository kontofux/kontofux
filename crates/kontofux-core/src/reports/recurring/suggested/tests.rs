/* tests.rs
 *
 * Copyright 2027 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Which payments are suggested for a recurring payment whose own one is
// missing, and what the answers do.

use super::super::tests::{
    by_iban, database, date, debit, eur, mark_on, monthly, push, tx, GIRO_IBAN, SAVINGS_IBAN, TELEKOM_IBAN,
};
use super::super::{Analysis, Cadence, RecurringDecision, SeriesStatus};
use crate::reports::BuiltinCategory;
use crate::{AccountType, BookingStatus, Currency, Database, Date, Money, Transaction};

const OTHER_IBAN: &str = "DE02500105170137075030";

/// Rent of 500 € to `payee` on the 10th of May to October 2026; the next one is
/// due on 10 November.
fn rented_from(payee: &dyn Fn(i64, Date) -> Transaction) -> Database {
    let mut database = database();
    for offset in 0..6 {
        push(&mut database, payee(-50_000, monthly((2026, 5), offset, 10)));
    }
    database
}

fn rented() -> Database {
    rented_from(&|minor, day| by_iban("Hausverwaltung", TELEKOM_IBAN, minor, day))
}

/// The same payee with another account.
fn moved(minor: i64, day: Date) -> Transaction {
    by_iban("Hausverwaltung", OTHER_IBAN, minor, day)
}

fn nov(day: u32) -> Date {
    date(2026, 11, day)
}

/// What is suggested: the expected amount of the recurring payment and the
/// payment for it. Both ways to ask agree.
fn suggested(database: &Database, today: Date) -> Vec<(i64, u64)> {
    let analysis = Analysis::build(database, today);
    let mut found = Vec::new();
    for series in analysis.recurring.iter().map(|detected| &detected.series) {
        if let Some(payment) = &series.suggested {
            assert_eq!(analysis.suggested_for(payment.transaction), Some(series));
            found.push((series.expected_amount.minor(), payment.transaction));
        }
    }
    assert_eq!(analysis.suggested_for.len(), found.len());
    found
}

fn with(mut database: Database, payments: &[Transaction]) -> Database {
    for payment in payments {
        push(&mut database, payment.clone());
    }
    database
}

#[test]
fn a_payment_in_place_of_the_missing_one_is_suggested_by_iban_creditor_or_name() {
    let creditor = "DE98ZZZ09999999999";
    let insured = |mandate: &'static str| move |minor, day| debit("Allianz", creditor, mandate, minor, day);
    type Payment<'a> = &'a dyn Fn(i64, Date) -> Transaction;
    let by_name: Payment = &|minor, day| tx("Hausverwaltung", minor, day);
    let renamed: Payment = &|minor, day| debit("Allianz SE", creditor, "M-2", minor, day);
    let same_iban: Payment = &|minor, day| by_iban("Immobilien GmbH", TELEKOM_IBAN, minor, day);
    for (before, now) in [(by_name, &moved as Payment), (&insured("M-1"), renamed), (by_name, &moved)] {
        let database = with(rented_from(before), &[now(-65_000, nov(11))]);
        assert_eq!(suggested(&database, nov(12)), [(50_000, 7)]);
    }
    // By its IBAN, but too much dearer for detection, among one-off payments.
    let mut database = database();
    for year in 2023..=2025 {
        push(&mut database, by_iban("Hausverwaltung", TELEKOM_IBAN, -50_000, date(year, 11, 10)));
    }
    push(&mut database, same_iban(-65_000, nov(11)));
    assert_eq!(suggested(&database, nov(12)), [(50_000, 4)]);
    let other = with(rented(), &[by_iban("Immobilien GmbH", OTHER_IBAN, -65_000, nov(11))]);
    assert_eq!(suggested(&other, nov(12)), [], "a wholly different payee");

    let analysis = Analysis::build(&database, nov(12));
    let payment = analysis.recurring[0].series.suggested.clone().unwrap();
    assert_eq!((payment.date, payment.amount, payment.name.as_str()), (nov(11), eur(65_000), "Immobilien GmbH"));
}

#[test]
fn yes_lets_the_recurring_payment_go_on_with_it() {
    let mut database = with(rented(), &[moved(-65_000, nov(11))]);
    let today = nov(12);
    let before = database.report_settings().clone();
    let analysis = Analysis::build(&database, today);
    database.accept_suggested(&analysis, 7).unwrap();

    assert_eq!(suggested(&database, today), []);
    let now = Analysis::build(&database, today);
    assert_eq!(now.recurring.len(), 1);
    let series = now.series_of_transaction(7).unwrap();
    assert_eq!(series.transactions, [1, 2, 3, 4, 5, 6, 7]);
    assert_eq!((series.expected_amount, series.next_date), (eur(65_000), date(2026, 12, 11)));
    assert!(series.is_reliable());
    // Answered twice, or after the payment is gone.
    assert!(database.accept_suggested(&now, 7).is_err());
    database.transactions.retain(|tx| tx.id != 7);
    assert!(database.accept_suggested(&analysis, 7).is_err());
    let marks = [&before, database.report_settings()].map(|settings| settings.manual_recurring.len());
    assert_eq!(marks, [0, 1]);
}

#[test]
fn no_stays_whatever_the_recurring_payment_becomes() {
    let database = with(rented(), &[moved(-65_000, nov(11))]);
    let today = nov(12);
    let mut answered = database.clone();
    answered.reject_suggested(&Analysis::build(&database, today), 7).unwrap();
    assert_eq!(suggested(&answered, today), []);
    assert!(answered.reject_suggested(&Analysis::build(&answered, today), 7).is_err(), "nothing is asked");
    // Marked by hand since, it is still the same one.
    let latest = answered.transaction(6).unwrap();
    let proposal = Analysis::build(&answered, today).recurring_proposal(&[latest]).unwrap();
    let marked = proposal.manual(Cadence::Monthly, eur(50_000), proposal.following(Cadence::Monthly));
    answered.save_recurring(&proposal, marked).unwrap();
    assert_eq!(suggested(&answered, today), []);
    // It is about this payment only.
    let another = with(answered, &[moved(-65_000, nov(13))]);
    assert_eq!(suggested(&another, nov(14)), [(50_000, 8)]);

    // One marked with 500 € has learned 650 € since.
    let mut learned = super::super::tests::database();
    for (offset, minor) in [-50_000, -57_000, -65_000, -65_000].into_iter().enumerate() {
        push(&mut learned, by_iban("Hausverwaltung", TELEKOM_IBAN, minor, monthly((2026, 7), offset as i64, 10)));
        if offset == 0 {
            mark_on(&mut learned, &[1], Cadence::Monthly, date(2026, 7, 11));
        }
    }
    push(&mut learned, moved(-80_000, nov(11)));
    assert_eq!(suggested(&learned, today), [(65_000, 5)]);
    learned.reject_suggested(&Analysis::build(&learned, today), 5).unwrap();
    assert_eq!(learned.report_settings().rejected_continuations[0].key.amount, eur(50_000));
    assert_eq!(suggested(&learned, today), []);
}

#[test]
fn nothing_is_suggested_where_it_could_be_another() {
    let two = with(rented(), &[moved(-65_000, nov(11)), moved(-60_000, nov(12))]);
    assert_eq!(suggested(&two, nov(13)), [], "two payments");
    let mut one_rejected = two.clone();
    one_rejected.reject_continuation(Analysis::build(&two, nov(13)).recurring[0].series.key.clone(), 7).unwrap();
    assert_eq!(suggested(&one_rejected, nov(13)), [(50_000, 8)], "the other one is left");

    // Two contracts with one payee, both missing.
    let mut contracts = rented();
    for offset in 0..6 {
        let day = monthly((2026, 5), offset, 10);
        push(&mut contracts, debit("Hausverwaltung", "DE98ZZZ09999999999", "GARAGE", -45_000, day));
    }
    assert_eq!(suggested(&with(contracts.clone(), &[moved(-65_000, nov(11))]), nov(12)), []);
    // Once one of them is paid, it can only be the other's.
    let paid = debit("Hausverwaltung", "DE98ZZZ09999999999", "GARAGE", -45_000, nov(10));
    assert_eq!(suggested(&with(contracts, &[moved(-65_000, nov(11)), paid]), nov(12)), [(50_000, 13)]);
}

#[test]
fn only_half_to_double_the_amount_the_same_way_is_suggested() {
    for (minor, fits) in [
        (-25_000, true),
        (-24_999, false),
        (-100_000, true),
        (-100_001, false),
        // The same amount from another mandate or account.
        (-50_000, true),
        (65_000, false),
    ] {
        let found = suggested(&with(rented(), &[moved(minor, nov(11))]), nov(12));
        assert_eq!(!found.is_empty(), fits, "{minor}");
    }
    let dollars =
        Transaction { amount: Money::from_minor(-65_000, Currency::new("USD").unwrap()), ..moved(0, nov(11)) };
    assert_eq!(suggested(&with(rented(), &[dollars]), nov(12)), []);
}

#[test]
fn it_must_come_on_time_and_the_own_one_be_due() {
    // On time are 26 to 35 days after the last one of 10 October.
    for (day, fits) in [(5, false), (6, true), (15, true), (16, false)] {
        let found = suggested(&with(rented(), &[moved(-65_000, nov(day))]), nov(17));
        assert_eq!(!found.is_empty(), fits, "{day} November");
    }
    let early = with(rented(), &[moved(-65_000, nov(8))]);
    assert_eq!(suggested(&early, nov(9)), [], "the own one may still come");
    assert_eq!(suggested(&early, nov(10)), [(50_000, 7)]);
    let own = by_iban("Hausverwaltung", TELEKOM_IBAN, -50_000, nov(12));
    assert_eq!(suggested(&with(early, &[own]), nov(12)), [], "it came");
}

#[test]
fn no_pending_payment_transfer_or_card_bill_is_suggested() {
    let today = nov(12);
    let pending = Transaction { status: BookingStatus::Pending, ..moved(-65_000, nov(11)) };
    assert_eq!(suggested(&with(rented(), &[pending]), today), []);
    let to_savings = by_iban("Hausverwaltung", SAVINGS_IBAN, -65_000, nov(11));
    assert_eq!(suggested(&with(rented(), std::slice::from_ref(&to_savings)), today), []);
    // Nor is one of another category, or what the user says is a transfer.
    let in_category = |builtin, payment: &Transaction| {
        let database = rented();
        let category = database.categories.iter().find(|category| category.builtin == Some(builtin)).unwrap().id;
        with(database, &[Transaction { category_id: Some(category), ..payment.clone() }])
    };
    assert_eq!(suggested(&in_category(BuiltinCategory::Housing, &to_savings), today), []);
    let other = moved(-65_000, nov(11));
    assert_eq!(suggested(&in_category(BuiltinCategory::Transfers, &other), today), []);
    assert_eq!(suggested(&in_category(BuiltinCategory::Housing, &other), today).len(), 1);

    let paid = |minor, day| tx("Kreditkartenabrechnung Visa", minor, day);
    let mut bills = with(rented_from(&paid), &[paid(-65_000, nov(11))]);
    bills.add_account("Bank", "Visa".to_string(), AccountType::CreditCard, eur(0));
    assert_eq!(suggested(&bills, today), []);
    // A payment like a bill's, for a payment that is none.
    let shop = |minor, day| by_iban("Bank", TELEKOM_IBAN, minor, day);
    let bill = Transaction {
        purpose: "Kreditkartenabrechnung Visa".to_string(),
        ..by_iban("Bank", OTHER_IBAN, -65_000, nov(11))
    };
    let mut with_bill = with(rented_from(&shop), &[bill]);
    with_bill.add_account("Bank", "Visa".to_string(), AccountType::CreditCard, eur(0));
    assert_eq!(suggested(&with_bill, today), []);
}

#[test]
fn nothing_is_suggested_for_one_that_ended_or_comes_often() {
    let mut database = with(rented(), &[moved(-65_000, nov(11))]);
    let key = Analysis::build(&database, nov(12)).recurring[0].series.key.clone();
    let ended = RecurringDecision::Ended { last: date(2026, 10, 10) };
    database.set_recurring_override(key, Some(ended)).unwrap();
    assert_eq!(Analysis::build(&database, nov(12)).recurring[0].series.status, SeriesStatus::Ended);
    assert_eq!(suggested(&database, nov(12)), []);

    let mut weekly = super::super::tests::database();
    for week in 0..8 {
        push(&mut weekly, by_iban("Putzhilfe", TELEKOM_IBAN, -6_000, date(2026, 9, 17).add_days(7 * week)));
    }
    push(&mut weekly, by_iban("Putzhilfe", OTHER_IBAN, -8_000, nov(12)));
    assert_eq!(suggested(&weekly, nov(12)), []);
}

#[test]
fn a_payment_on_an_account_kept_twice_is_one() {
    let mut database = with(rented(), &[moved(-65_000, nov(11))]);
    let copy = database.add_account("Bank", "Giro (copy)".to_string(), AccountType::Checking, eur(0));
    database.account_mut(copy).unwrap().iban = Some(GIRO_IBAN.to_string());
    database.set_same_as(copy, Some(1)).unwrap();
    push(&mut database, Transaction { account_id: copy, ..moved(-65_000, nov(11)) });
    let found = suggested(&database, nov(12));
    assert_eq!(found.len(), 1, "{found:?}");
    let analysis = Analysis::build(&database, nov(12));
    database.reject_suggested(&analysis, found[0].1).unwrap();
    assert_eq!(suggested(&database, nov(12)), []);
}

#[test]
fn a_varying_bill_with_a_new_mandate_is_suggested_whatever_its_amount() {
    let creditor = "DE98ZZZ09999999999";
    let mut database = database();
    for (month, minor) in [(7, -8_000), (8, -9_500), (9, -8_800), (10, -9_000)] {
        push(&mut database, debit("Stadtwerke", creditor, "S-1", minor, date(2026, month, 10)));
    }
    // Marked by hand with its last payment.
    let analysis = Analysis::build(&database, date(2026, 10, 12));
    let proposal = analysis.recurring_proposal(&[database.transaction(4).unwrap()]).unwrap();
    let marked = proposal.manual(proposal.cadence, proposal.key.amount, nov(10));
    database.save_recurring(&proposal, marked).unwrap();

    push(&mut database, debit("Stadtwerke", creditor, "S-2", -13_000, nov(10)));
    let today = nov(12);
    let found = suggested(&database, today);
    assert_eq!(found.iter().map(|(_, id)| *id).collect::<Vec<_>>(), [5]);
    let analysis = Analysis::build(&database, today);
    database.accept_suggested(&analysis, 5).unwrap();
    let analysis = Analysis::build(&database, today);
    let goes_on = analysis.series_of_transaction(5).unwrap();
    assert_eq!((goes_on.transactions.len(), goes_on.next_date), (5, date(2026, 12, 10)));
    assert_eq!(analysis.recurring.len(), 1);
}

/// The next one may be late already when the user answers: it is still waited
/// for as any late payment is.
#[test]
fn yes_still_expects_a_payment_that_is_late() {
    let database = with(rented(), &[moved(-65_000, nov(11))]);
    for (day, next) in [(12, date(2026, 12, 11)), (26, date(2026, 12, 11)), (27, date(2027, 1, 11))] {
        let mut database = database.clone();
        let today = date(2026, 12, day);
        database.accept_suggested(&Analysis::build(&database, today), 7).unwrap();
        let analysis = Analysis::build(&database, today);
        let series = analysis.series_of_transaction(7).unwrap();
        assert_eq!((series.next_date, series.is_reliable()), (next, true), "on {day} December");
        let detected = analysis.recurring.iter().find(|detected| detected.series == *series).unwrap();
        assert_eq!(detected.due(today, today.add_days(40)).next(), Some(next), "on {day} December");
    }
}

/// 2,000 € of a partner each month, then twice as much from another account: a
/// 13th salary, and not what comes every month from then on.
#[test]
fn more_income_than_usual_is_not_suggested() {
    for (minor, fits) in [(50_000, true), (40_000, true), (50_001, false), (100_000, false)] {
        let income = |minor: i64, day| by_iban("Erika Mustermann", TELEKOM_IBAN, -minor, day);
        let other = by_iban("Erika Mustermann", OTHER_IBAN, minor, nov(11));
        let mut database = rented_from(&income);
        for offset in 0..7 {
            let day = monthly((2026, 5), offset, 1);
            push(&mut database, Transaction { purpose: "Gehalt".to_string(), ..tx("Musterfirma AG", 300_000, day) });
        }
        let found = suggested(&with(database, &[other]), nov(12));
        assert_eq!(!found.is_empty(), fits, "{minor}");
    }
}

/// "No" stays when the mark's amount is changed since, and when a mark that
/// has learned another amount is removed.
#[test]
fn no_stays_when_the_mark_changes_or_goes() {
    let today = nov(12);
    // Marked with 500 €, 650 € learned since.
    let mut learned = super::super::tests::database();
    for (offset, minor) in [-50_000, -57_000, -65_000, -65_000].into_iter().enumerate() {
        push(&mut learned, by_iban("Hausverwaltung", TELEKOM_IBAN, minor, monthly((2026, 7), offset as i64, 10)));
        if offset == 0 {
            mark_on(&mut learned, &[1], Cadence::Monthly, date(2026, 7, 11));
        }
    }
    push(&mut learned, moved(-80_000, nov(11)));
    learned.reject_suggested(&Analysis::build(&learned, today), 5).unwrap();
    assert_eq!(suggested(&learned, today), []);

    let mut removed = learned.clone();
    let key = removed.report_settings().manual_recurring[0].key.clone();
    assert!(removed.remove_manual_recurring(&key));
    // The detected one expects about the amount learned.
    removed.transactions.retain(|tx| tx.id != 1);
    assert!(!Analysis::build(&removed, today).recurring.is_empty());
    assert_eq!(suggested(&removed, today), []);

    let mut changed = with(rented(), &[moved(-65_000, nov(11))]);
    mark_on(&mut changed, &[6], Cadence::Monthly, date(2026, 10, 12));
    assert_eq!(suggested(&changed, today), [(50_000, 7)]);
    changed.reject_suggested(&Analysis::build(&changed, today), 7).unwrap();
    let analysis = Analysis::build(&changed, today);
    let proposal = analysis.recurring_proposal(&[changed.transaction(6).unwrap()]).unwrap();
    let dearer = proposal.manual(Cadence::Monthly, eur(60_000), nov(10));
    changed.save_recurring(&proposal, dearer).unwrap();
    assert_eq!(Analysis::build(&changed, today).series_of_transaction(6).unwrap().expected_amount, eur(60_000));
    assert_eq!(suggested(&changed, today), []);
}
