/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Payments that continue a recurring payment ("Belongs To"), and what marks
// learn from later payments, on synthetic histories with an injected today.

use std::collections::HashSet;

use super::super::tests::{
    by_iban, database, date, debit, eur, mark_on, monthly, only, push, series, today, tx, TELEKOM_IBAN,
};
use super::super::{
    AmountKind, Analysis, Cadence, Direction, ManualRecurring, PayeeKey, PriceChange, RecurringDecision,
    RecurringProposal, RecurringSeries, ReportScope, SeriesKey, SeriesStatus,
};
use crate::reports::EarlierSeries;
use crate::{Database, Date, Transaction};

const ALLIANZ: &str = "DE98ZZZ09999999999";

fn insurance(mandate: &str, minor: i64, day: Date) -> Transaction {
    debit("Allianz", ALLIANZ, mandate, minor, day)
}

fn proposal(database: &Database, id: u64, today: Date) -> (Analysis, RecurringProposal) {
    let analysis = Analysis::build(database, today);
    let proposal = analysis.recurring_proposal(&[database.transaction(id).unwrap()]).unwrap();
    (analysis, proposal)
}

/// What "Belongs To" offers for the transaction `id`: names and amounts.
fn offered(database: &Database, id: u64, today: Date) -> Vec<(String, i64)> {
    let (analysis, proposal) = proposal(database, id, today);
    let candidates = analysis.recurring_candidates(&proposal);
    candidates.iter().map(|series| (series.name.clone(), series.expected_amount.minor())).collect()
}

/// Says that the transaction `id` belongs to the recurring payment that
/// holds `of`, and confirms what is proposed.
fn join(database: &mut Database, id: u64, of: u64, today: Date) -> RecurringProposal {
    let (analysis, proposal) = proposal(database, id, today);
    let candidates = analysis.recurring_candidates(&proposal);
    let series = candidates.into_iter().find(|series| series.transactions.contains(&of)).expect("offered");
    let joined = analysis.joined(&proposal, series).unwrap();
    let next = joined.proposed_next(joined.cadence, today);
    database.save_recurring(&joined, joined.manual(joined.cadence, joined.key.amount, next)).unwrap();
    joined
}

fn with(database: &Database, id: u64, today: Date) -> RecurringSeries {
    let analysis = Analysis::build(database, today);
    analysis.series_of_transaction(id).unwrap_or_else(|| panic!("{id}: {:#?}", analysis.recurring)).clone()
}

/// The amounts the forecast counts on, by name and day.
fn due(database: &Database, today: Date) -> Vec<(Date, i64)> {
    let analysis = Analysis::build(database, today);
    let end = today.add_days(400);
    let reliable = analysis.recurring.iter().filter(|detected| detected.series.is_reliable());
    let mut due: Vec<(Date, i64)> = reliable
        .flat_map(|d| d.due(today, end).map(|day| (day, d.series.expected_amount.minor())).collect::<Vec<_>>())
        .collect();
    due.sort_unstable();
    due
}

/// No payment is in two series.
fn assert_each_in_one(database: &Database, today: Date) {
    let analysis = Analysis::build(database, today);
    let mut seen = HashSet::new();
    for series in analysis.recurring.iter().map(|detected| &detected.series) {
        for id in &series.transactions {
            assert!(seen.insert(*id), "{id} is in two series: {:#?}", analysis.recurring);
        }
    }
}

/// 480 € each 4 December of 2023 to 2025.
fn insured() -> Database {
    let mut database = database();
    for year in 2023..=2025 {
        push(&mut database, insurance("KFZ-1", -48_000, date(year, 12, 4)));
    }
    database
}

const LATER: (i32, u32, u32) = (2026, 12, 10);

fn later() -> Date {
    date(LATER.0, LATER.1, LATER.2)
}

#[test]
fn a_yearly_payment_goes_on_with_whatever_changed() {
    let paid = date(2026, 12, 4);
    let changed = [
        ("amount", insurance("KFZ-1", -80_000, paid)),
        ("mandate", insurance("KFZ-2", -48_000, paid)),
        ("mandate and amount", insurance("KFZ-2", -56_000, paid)),
        ("IBAN", by_iban("Allianz", TELEKOM_IBAN, -56_000, paid)),
        ("name", tx("Allianz Direct", -56_000, paid)),
        ("everything", debit("Neue Versicherung", "DE02ZZZ00000000001", "N-1", -100_000, paid)),
    ];
    for (what, payment) in changed {
        let mut database = insured();
        let amount = -payment.amount.minor();
        push(&mut database, payment);
        if what == "amount" {
            // One series already, but it still expects the old amount.
            let (_, proposal) = proposal(&database, 4, later());
            assert_eq!(proposal.key.amount, eur(amount), "the new amount is proposed");
            let next = proposal.proposed_next(proposal.cadence, later());
            let marked = proposal.manual(proposal.cadence, proposal.key.amount, next);
            database.save_recurring(&proposal, marked).unwrap();
        } else {
            let joined = join(&mut database, 4, 3, later());
            assert_eq!((joined.cadence, joined.key.amount), (Cadence::Yearly, eur(amount)), "{what}");
            let continued = joined.continued().unwrap();
            assert_eq!((continued.name.as_str(), continued.amount, continued.goes_on), ("Allianz", eur(48_000), true));
        }

        let found = only(&database, later());
        assert_eq!(found.transactions, [1, 2, 3, 4], "{what}");
        assert_eq!((found.expected_amount, found.next_date), (eur(amount), date(2027, 12, 4)), "{what}");
        assert_eq!(due(&database, later()), [(date(2027, 12, 4), amount)], "{what}: the old amount isn't expected");
        let change = (amount != 48_000).then(|| PriceChange { from: eur(48_000), to: eur(amount), since: paid });
        assert_eq!(found.price_change, change, "{what}");
        assert_eq!(Analysis::build(&database, later()).recurring(ReportScope::All).unwrap().series.len(), 1);
    }
}

#[test]
fn removing_the_mark_brings_back_what_was_before() {
    // Detected, or marked by hand ("Has Ended" isn't restored).
    let detected = insured();
    let mut marked = database();
    push(&mut marked, insurance("KFZ-1", -48_000, date(2025, 12, 4)));
    let day = date(2025, 12, 10);
    mark_on(&mut marked, &[1], Cadence::Yearly, day);
    for mut database in [detected, marked] {
        let old = database.transactions.len() as u64;
        push(&mut database, by_iban("Allianz SE", TELEKOM_IBAN, -56_000, date(2026, 12, 4)));
        let before = series(&database, later());
        let settings = database.report_settings().clone();
        join(&mut database, old + 1, old, later());
        assert_eq!(due(&database, later()), [(date(2027, 12, 4), 56_000)]);

        let key = with(&database, old + 1, later()).manual.unwrap().key;
        assert!(database.remove_manual_recurring(&key));
        assert_eq!(series(&database, later()), before);
        assert_eq!(*database.report_settings(), settings);
    }
}

#[test]
fn an_ended_payment_goes_on_with_a_later_one() {
    let mut database = insured();
    let ended = only(&database, today());
    database.set_recurring_override(ended.key, Some(RecurringDecision::Ended { last: date(2025, 12, 4) })).unwrap();
    // The owner found the new amount only later, and other payees are offered, too.
    push(&mut database, by_iban("Allianz SE", TELEKOM_IBAN, -56_000, date(2026, 12, 4)));
    for offset in 0..6 {
        push(&mut database, debit("Netflix", "DE02ZZZ00000000001", "NF-1", -1_299, monthly((2026, 6), offset, 5)));
    }
    let offered = offered(&database, 4, later());
    assert_eq!(offered, [("Allianz".to_string(), 48_000), ("Netflix".to_string(), 1_299)], "the likeliest first");

    join(&mut database, 4, 3, later());

    let found = with(&database, 4, later());
    assert_eq!((found.status, found.decision, found.transactions.len()), (SeriesStatus::Active, None, 4));
    assert!(database.recurring_overrides().is_empty());
}

#[test]
fn a_payment_by_the_old_key_after_the_change_goes_on_by_itself() {
    // Rent of 500 € by IBAN, detected or marked by hand after one payment;
    // the user took a payment to somebody else for its continuation.
    for marked in [false, true] {
        let mut database = database();
        for offset in if marked { 5..6 } else { 0..6 } {
            push(&mut database, by_iban("Vermieter", TELEKOM_IBAN, -50_000, monthly((2026, 5), offset, 1)));
        }
        let old = database.transactions.len() as u64;
        if marked {
            mark_on(&mut database, &[old], Cadence::Monthly, date(2026, 10, 2));
        }
        push(&mut database, tx("Hausverwaltung", -60_000, date(2026, 11, 2)));
        join(&mut database, old + 1, old, date(2026, 11, 3));
        let expected = due(&database, date(2026, 11, 3));
        assert!(expected.iter().all(|&(_, amount)| amount == 60_000), "{expected:?}");

        push(&mut database, by_iban("Vermieter", TELEKOM_IBAN, -50_000, date(2026, 11, 4)));

        let day = date(2026, 11, 5);
        let (new, rest) = (with(&database, old + 1, day), with(&database, old + 2, day));
        assert_eq!(new.transactions.len() as u64, old + 1, "marked: {marked}");
        assert_eq!((rest.transactions.clone(), rest.expected_amount), (vec![old + 2], eur(50_000)));
        let expected = due(&database, day);
        assert!(expected.contains(&(date(2026, 12, 2), 60_000)), "{expected:?}");
        assert!(expected.contains(&(date(2026, 12, 4), 50_000)), "in doubt it counts: {expected:?}");
        assert_each_in_one(&database, day);
    }
}

#[test]
fn the_old_amount_of_the_same_payee_soon_after_the_new_one_is_another_payment() {
    let mut database = database();
    for offset in 0..6 {
        push(&mut database, by_iban("Stadtwerke", TELEKOM_IBAN, -50_000, monthly((2026, 5), offset, 15)));
    }
    push(&mut database, by_iban("Stadtwerke", TELEKOM_IBAN, -60_000, date(2026, 11, 4)));
    let day = date(2026, 11, 5);
    let (_, proposal) = proposal(&database, 7, day);
    assert_eq!(proposal.key.amount, eur(60_000));
    let marked = proposal.manual(Cadence::Monthly, eur(60_000), date(2026, 12, 4));
    database.save_recurring(&proposal, marked).unwrap();
    assert!(due(&database, day).iter().all(|&(_, amount)| amount == 60_000));
    push(&mut database, by_iban("Stadtwerke", TELEKOM_IBAN, -50_000, date(2026, 11, 15)));

    let expected = due(&database, today());
    assert!(expected.contains(&(date(2026, 12, 4), 60_000)), "{expected:?}");
    assert!(expected.contains(&(date(2026, 12, 15), 50_000)), "{expected:?}");
    assert_each_in_one(&database, today());
}

#[test]
fn a_change_again_adds_to_the_past() {
    let mut database = insured();
    push(&mut database, by_iban("Allianz SE", TELEKOM_IBAN, -56_000, date(2026, 12, 4)));
    join(&mut database, 4, 3, later());
    push(&mut database, tx("Ergo", -70_000, date(2027, 12, 6)));
    let day = date(2027, 12, 8);
    join(&mut database, 5, 4, day);

    let found = only(&database, day);
    assert_eq!(found.transactions, [2, 3, 4, 5], "those of the last four years");
    assert_eq!(due(&database, day), [(date(2028, 12, 6), 70_000)]);
    let earlier: Vec<(Date, i64)> =
        found.manual.unwrap().earlier.iter().map(|earlier| (earlier.until, earlier.key.amount.minor())).collect();
    assert!(earlier.contains(&(date(2026, 12, 3), 48_000)), "{earlier:?}");
    assert!(earlier.contains(&(date(2027, 12, 5), 56_000)), "{earlier:?}");
    assert_each_in_one(&database, day);
}

#[test]
fn an_older_payment_joins_the_past_of_one_that_goes_on() {
    let mut database = database();
    push(&mut database, tx("Netflix International", -999, date(2026, 5, 5)));
    for offset in 0..6 {
        push(&mut database, debit("Netflix", "DE02ZZZ00000000001", "NF-1", -1_299, monthly((2026, 6), offset, 5)));
    }
    let before = due(&database, today());

    let joined = join(&mut database, 1, 7, today());

    assert!(!joined.continued().unwrap().goes_on);
    let found = only(&database, today());
    assert_eq!(found.transactions.len(), 7);
    assert_eq!((found.expected_amount, found.next_date), (eur(1_299), date(2026, 12, 5)));
    assert_eq!(due(&database, today()), before);

    // One that ended stays ended.
    let key = found.manual.unwrap().key;
    database.remove_manual_recurring(&key);
    database.set_recurring_override(key, Some(RecurringDecision::Ended { last: date(2026, 11, 5) })).unwrap();
    join(&mut database, 1, 7, today());
    assert_eq!(only(&database, today()).status, SeriesStatus::Ended);
}

#[test]
fn only_one_that_can_go_on_is_offered() {
    let mut database = database();
    // Two subscriptions side by side, one salary and one in dollars.
    for offset in 0..6 {
        push(&mut database, debit("Netflix", "DE02ZZZ00000000001", "NF-1", -1_299, monthly((2026, 6), offset, 5)));
        push(&mut database, debit("Spotify", "DE02ZZZ00000000002", "SP-1", -1_099, monthly((2026, 6), offset, 9)));
        push(&mut database, by_iban("Employer", TELEKOM_IBAN, 300_000, monthly((2026, 5), offset, 28)));
    }
    assert_eq!(offered(&database, 2, today()), [], "both run since the same month");
    push(&mut database, tx("Disney", -1_199, date(2026, 11, 12)));
    let names: Vec<String> = offered(&database, 19, today()).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["Netflix", "Spotify"], "no income, the nearer due date first");
}

#[test]
fn a_payment_that_ran_a_while_can_still_be_joined() {
    let mut database = database();
    for offset in 0..6 {
        push(&mut database, debit("Strom", "DE02ZZZ00000000001", "S-1", -8_000, monthly((2026, 1), offset, 5)));
    }
    for offset in 0..5 {
        push(&mut database, debit("Strom Neu", "DE02ZZZ00000000002", "N-1", -9_900, monthly((2026, 7), offset, 5)));
    }
    assert_eq!(series(&database, today()).len(), 2);
    join(&mut database, 9, 3, today());
    let found = only(&database, today());
    assert_eq!((found.transactions.len(), found.expected_amount), (11, eur(9_900)));
    assert_each_in_one(&database, today());
}

#[test]
fn a_marked_payment_learns_the_latest_amount_step_by_step() {
    let mut database = database();
    push(&mut database, tx("Gärtner Weber", -10_000, date(2026, 6, 5)));
    mark_on(&mut database, &[1], Cadence::Monthly, date(2026, 6, 6));
    for (offset, minor) in [-11_200, -12_500, -13_900].into_iter().enumerate() {
        push(&mut database, tx("Gärtner Weber", minor, monthly((2026, 7), offset as i64, 5)));
    }
    // Far from it, and too soon to be the next.
    push(&mut database, tx("Gärtner Weber", -40_000, date(2026, 9, 20)));
    push(&mut database, tx("Gärtner Weber", -15_500, date(2026, 9, 12)));
    let day = date(2026, 9, 25);
    let found = only(&database, day);
    assert_eq!(found.transactions, [1, 2, 3, 4]);
    assert_eq!((found.expected_amount, found.key.amount), (eur(13_900), eur(13_900)));
    assert_eq!(found.price_change.map(|change| change.from), Some(eur(12_500)));

    // The amount the user confirms then counts until the next payment.
    let (_, proposal) = proposal(&database, 2, day);
    assert_eq!((proposal.key.amount, proposal.transaction), (eur(13_900), 4));
    let marked = proposal.manual(Cadence::Monthly, eur(20_000), date(2026, 10, 5));
    database.save_recurring(&proposal, marked).unwrap();
    let found = only(&database, day);
    assert_eq!((found.expected_amount, found.transactions), (eur(20_000), vec![1, 2, 3, 4]));
    push(&mut database, tx("Gärtner Weber", -20_500, date(2026, 10, 5)));
    let found = only(&database, date(2026, 10, 6));
    assert_eq!((found.expected_amount, found.transactions.len()), (eur(20_500), 5));
}

#[test]
fn a_varying_bill_learns_the_median_of_its_later_payments() {
    let mut database = database();
    let phone = |minor: i64, offset: i64| debit("Telekom", ALLIANZ, "T-1", minor, monthly((2026, 1), offset, 5));
    for (offset, minor) in [-3_000, -4_100, -3_500, -4_400, -3_200].into_iter().enumerate() {
        push(&mut database, phone(minor, offset as i64));
    }
    let day = date(2026, 5, 6);
    assert_eq!(only(&database, day).amount_kind, AmountKind::Variable);
    let (_, proposal) = proposal(&database, 5, day);
    let marked = proposal.manual(Cadence::Monthly, eur(5_000), date(2026, 6, 5));
    database.save_recurring(&proposal, marked).unwrap();
    assert_eq!(only(&database, day).expected_amount, eur(5_000));
    for (offset, minor) in [-4_600, -5_400, -4_900].into_iter().enumerate() {
        push(&mut database, phone(minor, offset as i64 + 5));
    }
    let found = only(&database, date(2026, 8, 6));
    assert_eq!((found.expected_amount, found.transactions.len()), (eur(4_900), 8));
}

/// Payments of the amounts on the days of the months from `month` of 2026 on,
/// to one payee by IBAN.
fn contracts(database: &mut Database, month: u32, payments: &[&[(u32, i64)]]) {
    for (offset, payments) in payments.iter().enumerate() {
        for &(day, minor) in *payments {
            let day = monthly((2026, month), offset as i64, day);
            push(database, by_iban("Allianz", TELEKOM_IBAN, minor, day));
        }
    }
}

/// Two contracts of 500 € on the 1st and 600 € on the 3rd, both marked after
/// their payments of October, and what was paid since.
fn two_contracts(since: &[&[(u32, i64)]]) -> Database {
    let mut database = database();
    contracts(&mut database, 10, &[&[(1, -50_000), (3, -60_000)]]);
    let day = date(2026, 10, 5);
    mark_on(&mut database, &[1], Cadence::Monthly, day);
    mark_on(&mut database, &[2], Cadence::Monthly, day);
    contracts(&mut database, 11, since);
    database
}

#[test]
fn a_payment_near_two_marks_goes_to_the_one_without_a_nearer_one() {
    let mut database = two_contracts(&[&[(1, -56_000), (3, -60_000)]]);
    // Also on the days on which the first would have been given up.
    for day in [date(2026, 11, 4), date(2026, 11, 20)] {
        assert_eq!(with(&database, 1, day).transactions, [1, 3]);
        assert_eq!(with(&database, 2, day).transactions, [2, 4]);
        let expected = due(&database, day);
        assert_eq!(expected[..2], [(date(2026, 12, 1), 56_000), (date(2026, 12, 3), 60_000)]);
        assert_each_in_one(&database, day);
    }
    contracts(&mut database, 12, &[&[(1, -56_000), (3, -60_000)]]);
    let day = date(2026, 12, 20);
    assert_eq!(due(&database, day)[..2], [(date(2027, 1, 1), 56_000), (date(2027, 1, 3), 60_000)]);
    assert_each_in_one(&database, day);
}

#[test]
fn both_contracts_are_expected_whatever_their_days_are() {
    for second in 2..=28 {
        for (one, other) in [(56_000, 60_000), (50_000, 57_000), (54_000, 57_000)] {
            let mut database = database();
            contracts(&mut database, 8, &[&[(1, -50_000), (second, -60_000)]]);
            let day = date(2026, 8, 29);
            mark_on(&mut database, &[1], Cadence::Monthly, day);
            mark_on(&mut database, &[2], Cadence::Monthly, day);
            let since: &[(u32, i64)] = &[(1, -one), (second, -other)];
            contracts(&mut database, 9, &[since, since]);
            let day = date(2026, 10, 29);
            let context = format!("{one} and {other} on the 1st and {second}.");
            assert_eq!(with(&database, 1, day).transactions, [1, 3, 5], "{context}");
            assert_eq!(with(&database, 2, day).transactions, [2, 4, 6], "{context}");
            let expected = due(&database, day);
            assert_eq!(expected[..2], [(date(2026, 11, 1), one), (date(2026, 11, second), other)], "{context}");
        }
    }
}

#[test]
fn a_payment_that_became_cheaper_stays_with_its_mark() {
    let mut database = two_contracts(&[&[(1, -50_000), (3, -57_000)]]);
    for day in [date(2026, 11, 4), date(2026, 11, 20)] {
        assert_eq!(with(&database, 1, day).transactions, [1, 3]);
        assert_eq!(with(&database, 2, day).transactions, [2, 4]);
        assert_eq!(due(&database, day)[..2], [(date(2026, 12, 1), 50_000), (date(2026, 12, 3), 57_000)]);
    }
    contracts(&mut database, 12, &[&[(1, -50_000), (3, -57_000)]]);
    let day = date(2026, 12, 20);
    assert_eq!(due(&database, day)[..2], [(date(2027, 1, 1), 50_000), (date(2027, 1, 3), 57_000)]);
    assert_each_in_one(&database, day);
}

#[test]
fn marks_share_payments_by_what_they_learned_not_by_what_was_stored() {
    // The first goes up step by step to more than the second one was marked with.
    let mut database = database();
    contracts(&mut database, 4, &[&[(1, -50_000), (3, -64_000)]]);
    let day = date(2026, 4, 5);
    mark_on(&mut database, &[1], Cadence::Monthly, day);
    mark_on(&mut database, &[2], Cadence::Monthly, day);
    let since: Vec<Vec<(u32, i64)>> =
        [-54_000, -58_000, -62_000, -65_000, -65_000].iter().map(|&minor| vec![(1, minor), (3, -64_000)]).collect();
    contracts(&mut database, 5, &since.iter().map(Vec::as_slice).collect::<Vec<_>>());
    for day in [date(2026, 9, 5), date(2026, 9, 25)] {
        assert_eq!(with(&database, 1, day).transactions, [1, 3, 5, 7, 9, 11]);
        assert_eq!(with(&database, 2, day).transactions, [2, 4, 6, 8, 10, 12]);
        assert_eq!(due(&database, day)[..2], [(date(2026, 10, 1), 65_000), (date(2026, 10, 3), 64_000)]);
        assert_each_in_one(&database, day);
    }
}

#[test]
fn every_payment_near_marks_of_one_payee_stays_in_a_series() {
    // The second goes up to 800 €, and two payments more than there are marks
    // come soon after, about the old amounts.
    let mut database = two_contracts(&[&[(1, -50_000), (3, -80_000)]]);
    let day = date(2026, 11, 5);
    let (_, proposal) = proposal(&database, 4, day);
    let marked = proposal.manual(Cadence::Monthly, eur(80_000), date(2026, 12, 3));
    database.save_recurring(&proposal, marked).unwrap();
    contracts(&mut database, 11, &[&[(12, -59_000), (14, -48_000)]]);
    contracts(&mut database, 12, &[&[(1, -50_000), (3, -80_000)]]);
    let day = date(2026, 12, 4);
    let analysis = Analysis::build(&database, day);
    for id in 1..=8 {
        assert!(analysis.series_of_transaction(id).is_some(), "{id}: {:#?}", analysis.recurring);
    }
    let expected = due(&database, day);
    assert!(expected.contains(&(date(2027, 1, 1), 50_000)), "{expected:?}");
    assert!(expected.contains(&(date(2027, 1, 3), 80_000)), "{expected:?}");
    assert_each_in_one(&database, day);
}

#[test]
fn a_mark_that_is_due_comes_before_one_that_is_not() {
    let mut database = database();
    let paid = |minor, day| by_iban("Allianz", TELEKOM_IBAN, minor, day);
    push(&mut database, paid(-50_000, date(2025, 2, 1)));
    push(&mut database, paid(-60_000, date(2025, 4, 1)));
    mark_on(&mut database, &[1], Cadence::Yearly, date(2025, 4, 2));
    mark_on(&mut database, &[2], Cadence::Yearly, date(2025, 4, 2));
    push(&mut database, paid(-56_000, date(2026, 2, 1)));
    for day in [date(2026, 2, 2), date(2026, 2, 20)] {
        assert_eq!(due(&database, day)[..2], [(date(2026, 4, 1), 60_000), (date(2027, 2, 1), 56_000)]);
        assert_eq!(with(&database, 1, day).transactions, [1, 3]);
    }
    push(&mut database, paid(-60_000, date(2026, 4, 1)));
    let day = date(2026, 4, 2);
    assert_eq!(due(&database, day), [(date(2027, 2, 1), 56_000), (date(2027, 4, 1), 60_000)]);
    assert_eq!(with(&database, 2, day).transactions, [2, 4]);
    assert_each_in_one(&database, day);
}

#[test]
fn a_mark_that_is_due_comes_first_even_if_the_other_has_the_same_amount() {
    let mut database = database();
    let paid = |minor, day| by_iban("Allianz", TELEKOM_IBAN, minor, day);
    push(&mut database, paid(-50_000, date(2024, 2, 1)));
    push(&mut database, paid(-60_000, date(2024, 4, 1)));
    mark_on(&mut database, &[1], Cadence::Yearly, date(2024, 4, 2));
    mark_on(&mut database, &[2], Cadence::Yearly, date(2024, 4, 2));
    push(&mut database, paid(-50_000, date(2025, 2, 1)));
    push(&mut database, paid(-57_000, date(2025, 4, 1)));
    // The first now costs what the second does.
    push(&mut database, paid(-57_000, date(2026, 2, 1)));
    for day in [date(2026, 2, 2), date(2026, 2, 20)] {
        assert_eq!(with(&database, 1, day).transactions, [1, 3, 5]);
        assert_eq!(due(&database, day)[..2], [(date(2026, 4, 1), 57_000), (date(2027, 2, 1), 57_000)]);
        assert_each_in_one(&database, day);
    }
}

#[test]
fn marks_that_learned_the_same_amount_keep_their_days() {
    for order in [[1, 2], [2, 1]] {
        let mut database = database();
        contracts(&mut database, 7, &[&[(3, -50_000), (20, -60_000)]]);
        for id in order {
            mark_on(&mut database, &[id], Cadence::Monthly, date(2026, 7, 21));
        }
        // Both cost 570 € from August on.
        let cycle: &[(u32, i64)] = &[(3, -57_000), (20, -57_000)];
        contracts(&mut database, 8, &[cycle, cycle, cycle]);
        for day in [date(2026, 10, 21), date(2026, 11, 2)] {
            assert_eq!(with(&database, 1, day).transactions, [1, 3, 5, 7], "{order:?}");
            assert_eq!(with(&database, 2, day).transactions, [2, 4, 6, 8], "{order:?}");
            assert_eq!(due(&database, day)[..2], [(date(2026, 11, 3), 57_000), (date(2026, 11, 20), 57_000)]);
            assert_each_in_one(&database, day);
        }
    }
}

#[test]
fn a_payment_in_between_takes_no_other_contracts_payment() {
    // 500 €, then 560 € on the 1st, 600 € on the 8th, and 560 € once more in
    // November.
    for order in [[1, 2], [2, 1]] {
        let mut database = database();
        contracts(&mut database, 9, &[&[(1, -50_000), (8, -60_000)]]);
        for id in order {
            mark_on(&mut database, &[id], Cadence::Monthly, date(2026, 9, 9));
        }
        let usual: &[(u32, i64)] = &[(1, -56_000), (8, -60_000)];
        let more: &[(u32, i64)] = &[(1, -56_000), (8, -60_000), (20, -56_000)];
        contracts(&mut database, 10, &[usual, more, &[(1, -56_000)]]);
        let day = date(2026, 12, 2);
        assert!(due(&database, day).contains(&(date(2026, 12, 8), 60_000)), "{order:?}: {:?}", due(&database, day));
        assert_eq!(with(&database, 1, day).transactions, [1, 3, 5, 7, 8], "{order:?}");
        assert_eq!(with(&database, 2, day).transactions, [2, 4, 6], "{order:?}");
        assert_each_in_one(&database, day);
    }
}

#[test]
fn a_payment_after_a_late_one_goes_to_the_mark_with_its_amount() {
    // 600 € on the 3rd, marked first, and 500 €, later 560 €, on the 1st.
    let mut database = database();
    contracts(&mut database, 9, &[&[(1, -50_000), (3, -60_000)]]);
    let day = date(2026, 9, 5);
    mark_on(&mut database, &[2], Cadence::Monthly, day);
    mark_on(&mut database, &[1], Cadence::Monthly, day);
    // November's comes on the 12th.
    contracts(&mut database, 10, &[&[(1, -56_000), (3, -60_000)], &[(3, -60_000), (12, -56_000)], &[(1, -56_000)]]);
    let day = date(2026, 12, 2);
    assert_eq!(with(&database, 1, day).transactions, [1, 3, 6, 7]);
    assert!(due(&database, day).contains(&(date(2026, 12, 3), 60_000)), "{:?}", due(&database, day));
    push(&mut database, by_iban("Allianz", TELEKOM_IBAN, -60_000, date(2026, 12, 3)));
    let day = date(2026, 12, 4);
    assert_eq!(with(&database, 1, day).transactions, [1, 3, 6, 7]);
    assert_eq!(with(&database, 2, day).transactions, [2, 4, 5, 8]);
    assert_eq!(due(&database, day)[..2], [(date(2027, 1, 1), 56_000), (date(2027, 1, 3), 60_000)]);
    assert_each_in_one(&database, day);
}

/// Payments one month apart from January 2026 on, the first `marked` of them
/// paid when the last of those was marked with its amount.
fn marked_after(marked: usize, amounts: &[i64], payment: impl Fn(i64, Date) -> Transaction) -> Database {
    let mut database = database();
    for (offset, &minor) in amounts.iter().enumerate() {
        if offset == marked {
            mark_on(&mut database, &[marked as u64], Cadence::Monthly, monthly((2026, 1), marked as i64 - 1, 6));
        }
        push(&mut database, payment(minor, monthly((2026, 1), offset as i64, 5)));
    }
    database
}

#[test]
fn a_single_odd_payment_sets_no_expected_amount() {
    let salary = |minor, day| by_iban("Employer", TELEKOM_IBAN, minor, day);
    let debited = |minor, day| debit("Strom", ALLIANZ, "S-1", minor, day);
    type Payment<'a> = &'a dyn Fn(i64, Date) -> Transaction;
    let odd: [(&[i64], i64, Payment); 2] = [
        (&[300_000, 300_000, 300_000, 300_000, 300_000, 600_000, 300_000], 300_000, &salary),
        (&[-8_000, -8_000, -8_000, -8_000, -8_000, -8_000, -2_000, -8_000], 8_000, &debited),
    ];
    for (amounts, usual, payment) in odd {
        // Marked before or just before the odd one; then the next normal one.
        for marked in [1, amounts.len() - 2] {
            for paid in [amounts.len() - 1, amounts.len()] {
                let database = marked_after(marked, &amounts[..paid], payment);
                let day = monthly((2026, 1), paid as i64 - 1, 6);
                let found = only(&database, day);
                assert_eq!((found.expected_amount, found.transactions.len()), (eur(usual), paid));
                assert_eq!(found.price_change, None);
                assert_eq!(due(&database, day)[0], (monthly((2026, 1), paid as i64, 5), usual));
            }
        }
    }
}

#[test]
fn a_new_amount_counts_once_it_came_twice_or_by_the_same_mandate() {
    let amounts = [-8_000, -8_000, -8_000, -8_000, -8_000, -12_000, -12_000];
    let paid_by = |payment: &dyn Fn(i64, Date) -> Transaction, paid: usize| {
        only(&marked_after(3, &amounts[..paid], payment), monthly((2026, 1), paid as i64 - 1, 6)).expected_amount
    };
    let transferred = |minor, day| by_iban("Strom", TELEKOM_IBAN, minor, day);
    assert_eq!([6, 7].map(|paid| paid_by(&transferred, paid)), [eur(8_000), eur(12_000)]);
    // A mandate stands for one contract.
    let debited = |minor, day| debit("Strom", ALLIANZ, "S-1", minor, day);
    assert_eq!([6, 7].map(|paid| paid_by(&debited, paid)), [eur(12_000), eur(12_000)]);
}

#[test]
fn an_odd_bill_among_varying_ones_moves_the_expected_amount_little() {
    let amounts = [-3_000, -4_100, -3_500, -4_400, -3_500, -7_000, -4_000];
    let phone = |minor, day| debit("Telekom", ALLIANZ, "T-1", minor, day);
    let expected = |paid: usize| {
        only(&marked_after(5, &amounts[..paid], phone), monthly((2026, 1), paid as i64 - 1, 6)).expected_amount
    };
    assert_eq!((expected(6), expected(7)), (eur(3_500), eur(4_000)));
}

#[test]
fn marks_of_one_payee_replace_each_other_only_for_the_same_payment() {
    let key =
        |minor| SeriesKey { payee: PayeeKey::Iban(TELEKOM_IBAN.into()), direction: Direction::Out, amount: eur(minor) };
    let mark = |minor, earlier: &[i64]| ManualRecurring {
        key: key(minor),
        cadence: Cadence::Monthly,
        next: None,
        transaction: 1,
        earlier: earlier.iter().map(|&minor| EarlierSeries { key: key(minor), until: date(2026, 10, 1) }).collect(),
    };
    let stored = |marks: &[ManualRecurring]| -> Vec<i64> {
        let mut database = database();
        for mark in marks {
            database.set_manual_recurring(None, mark.clone()).unwrap();
        }
        database.report_settings().manual_recurring.iter().map(|mark| mark.key.amount.minor()).collect()
    };
    assert_eq!(stored(&[mark(50_000, &[]), mark(55_000, &[])]), [55_000], "the same one, marked again");
    assert_eq!(stored(&[mark(50_000, &[]), mark(55_000, &[50_000])]), [50_000, 55_000], "the one it continues");
    assert_eq!(stored(&[mark(55_000, &[80_000]), mark(50_000, &[])]), [55_000, 50_000], "one that continues another");

    // The continued mark is back when the other one is removed.
    let mut database = database();
    contracts(&mut database, 9, &[&[(1, -50_000)]]);
    mark_on(&mut database, &[1], Cadence::Monthly, date(2026, 9, 2));
    let before = database.report_settings().clone();
    push(&mut database, by_iban("Allianz", TELEKOM_IBAN, -58_000, date(2026, 10, 1)));
    let day = date(2026, 10, 2);
    join(&mut database, 2, 1, day);
    assert_eq!(due(&database, day)[0], (date(2026, 11, 1), 58_000));
    assert_eq!(only(&database, day).transactions, [1, 2]);
    assert!(database.remove_manual_recurring(&key(58_000)));
    assert_eq!(*database.report_settings(), before);
}

#[test]
fn a_pending_payment_stays_marked_when_its_booking_names_the_payee_differently() {
    let mut database = insured();
    push(&mut database, tx("Allianz", -56_000, date(2026, 12, 4)));
    join(&mut database, 4, 3, later());
    // Its booking has a new id and knows the mandate.
    database.transactions.extract(|tx| tx.id == 4);
    let booking = insurance("KFZ-2", -56_000, date(2026, 12, 5));
    database.transactions.push(Transaction { id: 9, ..booking });
    database.rename_transaction(4, 9);

    let found = only(&database, later());
    assert_eq!((found.transactions, found.expected_amount), (vec![1, 2, 3, 9], eur(56_000)));
    assert_eq!(due(&database, later()), [(date(2027, 12, 5), 56_000)]);
}

#[test]
fn too_many_earlier_keys_leave_out_the_oldest() {
    let key =
        |minor| SeriesKey { payee: PayeeKey::Name("verein".into()), direction: Direction::Out, amount: eur(minor) };
    let mut database = insured();
    push(&mut database, tx("Verein", -56_000, date(2026, 12, 4)));
    let earlier: Vec<EarlierSeries> = (1..=20)
        .map(|index| EarlierSeries { key: key(index * 1_000_000), until: date(2020, 1, 1).add_days(index) })
        .collect();
    let marked = ManualRecurring { key: key(56_000), cadence: Cadence::Yearly, next: None, transaction: 4, earlier };
    database.set_manual_recurring(None, marked).unwrap();
    join(&mut database, 4, 3, later());
    let stored = &database.report_settings().manual_recurring[0].earlier;
    assert_eq!(stored.len(), ManualRecurring::MAX_EARLIER);
    assert_eq!(only(&database, later()).transactions, [1, 2, 3, 4], "the newest are kept");
}

#[test]
fn another_contract_with_the_old_payee_stays() {
    let mut database = database();
    // Two contracts with one insurer whose amounts are close to each other.
    for offset in 0..6 {
        push(&mut database, by_iban("Allianz", TELEKOM_IBAN, -30_000, monthly((2026, 5), offset, 1)));
        push(&mut database, by_iban("Allianz", TELEKOM_IBAN, -33_000, monthly((2026, 5), offset, 15)));
    }
    let day = date(2026, 11, 3);
    assert_eq!(series(&database, day).len(), 2);
    push(&mut database, tx("Ergo", -40_000, date(2026, 11, 2)));

    join(&mut database, 13, 11, day);

    let found = series(&database, day);
    assert_eq!(found.len(), 2, "{found:#?}");
    assert_eq!(with(&database, 13, day).transactions, [1, 3, 5, 7, 9, 11, 13]);
    let other = with(&database, 12, day);
    assert_eq!((other.transactions, other.next_date), (vec![2, 4, 6, 8, 10, 12], date(2026, 11, 15)));
    assert_each_in_one(&database, day);
}

#[test]
fn a_mark_from_long_ago_stays_with_the_series_that_became_dearer() {
    let mut database = database();
    for (year, minor) in [(2023, -10_000), (2024, -11_200), (2025, -12_500), (2026, -13_900)] {
        for month in 1..=if year == 2026 { 11 } else { 12 } {
            push(&mut database, debit("Verein", ALLIANZ, "V-1", minor, date(year, month, 5)));
        }
    }
    let first = database.transactions[0].clone();
    let key = SeriesKey {
        payee: PayeeKey::Mandate { creditor_id: ALLIANZ.into(), mandate: "V-1".into() },
        direction: Direction::Out,
        amount: eur(10_000),
    };
    let mark = ManualRecurring { key, cadence: Cadence::Monthly, next: None, transaction: first.id, earlier: vec![] };
    database.set_manual_recurring(None, mark.clone()).unwrap();

    let found = only(&database, today());

    assert_eq!((found.expected_amount, found.next_date), (eur(13_900), date(2026, 12, 5)));
    assert_eq!(found.manual, Some(mark));
    assert_each_in_one(&database, today());
}

/// 500 € to the landlord on the 10th of May to October 2026, and 650 € to a
/// new one on 8 November (id 7).
fn with_new_landlord() -> Database {
    let mut database = database();
    for month in 5..=10 {
        push(&mut database, by_iban("Altbau GmbH", TELEKOM_IBAN, -50_000, date(2026, month, 10)));
    }
    push(&mut database, by_iban("Neubau GmbH", "DE02500105170137075030", -65_000, date(2026, 11, 8)));
    database
}

#[test]
fn a_new_payee_goes_on_though_the_old_one_was_paid_once_more() {
    let mut database = with_new_landlord();
    push(&mut database, by_iban("Altbau GmbH", TELEKOM_IBAN, -50_000, date(2026, 11, 10)));
    let today = date(2026, 11, 20);
    assert_eq!(offered(&database, 7, today), [("Altbau GmbH".to_string(), 50_000)]);
    let joined = join(&mut database, 7, 6, today);
    assert!(joined.continued().unwrap().goes_on);
    let goes_on = with(&database, 7, today);
    assert_eq!((goes_on.expected_amount, goes_on.transactions.len()), (eur(65_000), 8));
    let due = due(&database, today);
    assert_eq!(due[0], (date(2026, 12, 8), 65_000));
    assert!(due.iter().all(|(_, minor)| *minor == 65_000), "{due:?}");
    assert_each_in_one(&database, today);
}

#[test]
fn a_payment_in_place_of_a_missing_one_is_an_older_one() {
    // Paid to the other one in November only.
    let mut database = with_new_landlord();
    push(&mut database, by_iban("Altbau GmbH", TELEKOM_IBAN, -50_000, date(2026, 12, 10)));
    let today = date(2026, 12, 12);
    assert!(!join(&mut database.clone(), 7, 6, today).continued().unwrap().goes_on);
    // By the same payee on its usual day, so the amount didn't change.
    let mut same_payee = self::database();
    for month in 5..=10 {
        push(&mut same_payee, tx("Altbau GmbH", -50_000, date(2026, month, 10)));
    }
    push(&mut same_payee, tx("Altbau GmbH", -65_000, date(2026, 11, 8)));
    push(&mut same_payee, tx("Altbau GmbH", -50_000, date(2026, 11, 10)));
    assert!(!join(&mut same_payee, 7, 6, date(2026, 11, 20)).continued().unwrap().goes_on);
    // Paid twice since: the old one goes on.
    push(&mut database, by_iban("Altbau GmbH", TELEKOM_IBAN, -50_000, date(2026, 11, 10)));
    let joined = join(&mut database, 7, 6, today);
    assert!(!joined.continued().unwrap().goes_on);
    assert_eq!(due(&database, today)[0], (date(2027, 1, 10), 50_000));
}

/// A payment that became the dearer one of another contract leaves the payee's
/// other contract alone, though the amounts are now close to each other.
#[test]
fn a_contract_that_became_dearer_takes_none_of_the_payees_other_one() {
    let to_insurer = |minor, day| by_iban("Allianz", TELEKOM_IBAN, minor, day);
    // Household each 1 March, the car each 15 November, or both monthly.
    let mut yearly = database();
    for year in 2024..=2026 {
        push(&mut yearly, to_insurer(-60_000, date(year, 3, 1)));
    }
    for year in 2023..=2025 {
        push(&mut yearly, to_insurer(-45_000, date(year, 11, 15)));
    }
    push(&mut yearly, to_insurer(-65_000, date(2026, 11, 15)));
    let mut both_monthly = database();
    for month in 9..=11 {
        push(&mut both_monthly, to_insurer(-60_000, date(2026, month, 1)));
    }
    for month in 8..=10 {
        push(&mut both_monthly, to_insurer(-45_000, date(2026, month, 15)));
    }
    push(&mut both_monthly, to_insurer(-65_000, date(2026, 11, 15)));

    for (database, household, car) in [
        (yearly, [date(2027, 3, 1), date(2028, 3, 1)], [date(2027, 11, 15), date(2028, 11, 15)]),
        (both_monthly, [date(2026, 12, 1), date(2027, 1, 1)], [date(2026, 12, 15), date(2027, 1, 15)]),
    ] {
        let today = date(2026, 11, 16);
        let mut answered = database.clone();
        answered.accept_suggested(&Analysis::build(&database, today), 7).unwrap();
        let mut joined = database;
        join(&mut joined, 7, 6, today);
        for mut database in [answered, joined] {
            for (today, paid) in [(today, None), (household[0].add_days(1), Some(household[0]))] {
                if let Some(paid) = paid {
                    push(&mut database, to_insurer(-60_000, paid));
                }
                let due = due(&database, today);
                let first = |minor| due.iter().find(|(_, due)| *due == minor).map(|(day, _)| *day);
                assert_eq!(first(60_000), Some(household[usize::from(paid.is_some())]), "{today}: {due:?}");
                assert_eq!(first(65_000), Some(car[0]), "{today}: {due:?}");
                assert_each_in_one(&database, today);
                assert_eq!(with(&database, 7, today).transactions, [4, 5, 6, 7]);
            }
        }
    }
}

/// The user marks an odd payment and types the usual amount: that is the
/// recurring payment meant.
#[test]
fn an_odd_payment_marked_with_the_usual_amount_is_in_that_recurring_payment() {
    let mut database = database();
    for month in 6..=11 {
        push(&mut database, by_iban("Altbau GmbH", TELEKOM_IBAN, -50_000, date(2026, month, 1)));
    }
    push(&mut database, by_iban("Altbau GmbH", TELEKOM_IBAN, -200_000, date(2026, 11, 14)));
    let today = date(2026, 11, 16);
    let (analysis, proposal) = proposal(&database, 7, today);
    assert!(analysis.series_of_transaction(7).is_none());
    let marked = proposal.manual(Cadence::Monthly, eur(50_000), date(2026, 12, 1));
    database.set_manual_recurring(None, marked).unwrap();
    assert_eq!(only(&database, today).transactions, [1, 2, 3, 4, 5, 6, 7]);
}

/// The payments detection looks at reach back two years. A contract whose
/// payments go further back is another one still once the marked payment is
/// older than that.
#[test]
fn a_mark_of_years_ago_takes_none_of_the_payees_other_contract() {
    let to_insurer = |minor, day| tx("Allianz", minor, day);
    for first_year in [2021, 2025] {
        let mut database = database();
        let mut marked = 0;
        for year in 2021..=2027 {
            for month in 1..=12 {
                if year >= first_year {
                    push(&mut database, to_insurer(-5_500, date(year, month, 1)));
                }
                if month == 11 {
                    push(&mut database, to_insurer(-6_000, date(year, 11, 15)));
                    if year == 2024 {
                        marked = database.transactions.len() as u64;
                    }
                }
            }
        }
        let until = |today: Date| {
            let mut database = database.clone();
            database.transactions.retain(|tx| tx.booking_date <= today);
            database
        };
        let then = date(2024, 11, 16);
        let (_, proposal) = proposal(&until(then), marked, then);
        let mark = proposal.manual(Cadence::Yearly, eur(6_000), date(2025, 11, 15));
        for (today, yearly) in [(date(2026, 1, 2), date(2026, 11, 15)), (date(2027, 1, 2), date(2027, 11, 15))] {
            let mut database = until(today);
            database.set_manual_recurring(None, mark.clone()).unwrap();
            let due = due(&database, today);
            let first = |minor| due.iter().find(|(_, due)| *due == minor).map(|(day, _)| *day);
            let case = format!("{first_year}, {today}: {due:?}");
            assert_eq!(first(5_500), Some(date(today.year(), 2, 1)), "{case}");
            assert_eq!(first(6_000), Some(yearly), "{case}");
        }
    }
}

/// A new contract marked on its first, partial payment with its full amount:
/// the payee's other one of about that amount goes on beside it.
#[test]
fn a_partial_first_payment_takes_none_of_the_payees_other_contract() {
    let to_insurer = |minor, day| by_iban("Allianz", TELEKOM_IBAN, minor, day);
    let mut database = database();
    for year in 2024..=2026 {
        push(&mut database, to_insurer(-60_000, date(year, 3, 1)));
    }
    push(&mut database, to_insurer(-30_000, date(2026, 11, 15)));
    let today = date(2026, 11, 16);
    let (_, proposal) = proposal(&database, 4, today);
    database.set_manual_recurring(None, proposal.manual(Cadence::Yearly, eur(65_000), date(2027, 1, 1))).unwrap();

    let first = |database: &Database, today, minor| {
        due(database, today).iter().find(|(_, due)| *due == minor).map(|(day, _)| *day)
    };
    assert_eq!(first(&database, today, 60_000), Some(date(2027, 3, 1)));
    assert_eq!(first(&database, today, 65_000), Some(date(2027, 1, 1)));
    push(&mut database, to_insurer(-65_000, date(2027, 1, 1)));
    let today = date(2027, 1, 2);
    assert_eq!(first(&database, today, 60_000), Some(date(2027, 3, 1)));
    assert_eq!(first(&database, today, 65_000), Some(date(2028, 1, 1)));
}

/// The same where the user expects it not long before the other contract's: a
/// yearly payment comes up to about two weeks early or late.
#[test]
fn an_odd_payment_is_of_the_contract_that_comes_when_the_next_is_expected() {
    let to_insurer = |minor, day| by_iban("Allianz", TELEKOM_IBAN, minor, day);
    let mut database = database();
    for year in 2024..=2026 {
        push(&mut database, to_insurer(-60_000, date(year, 3, 1)));
    }
    push(&mut database, to_insurer(-30_000, date(2026, 11, 15)));
    let today = date(2026, 11, 16);
    let (_, proposal) = proposal(&database, 4, today);
    let cases = [
        (60_000, date(2027, 2, 9), false),
        (60_000, date(2027, 2, 16), true),
        (60_000, date(2027, 3, 16), true),
        // Nor with another amount than that contract's.
        (61_200, date(2027, 3, 1), true),
        (61_300, date(2027, 3, 1), false),
        (58_700, date(2027, 3, 1), false),
    ];
    for (typed, next, is_it) in cases {
        let mut database = database.clone();
        database.set_manual_recurring(None, proposal.manual(Cadence::Yearly, eur(typed), next)).unwrap();
        let other = Some((date(2027, 3, 1), 60_000)).filter(|_| !is_it);
        let mut expected: Vec<(Date, i64)> = [(next, typed)].into_iter().chain(other).collect();
        expected.sort_unstable();
        assert_eq!(due(&database, today), expected, "{typed}, {next:?}");
    }
}

/// Two contracts with one payee, due on the same day: the partial first
/// payment of the new one doesn't make them one, before nor after that day.
#[test]
fn a_partial_first_payment_takes_no_contract_due_the_same_day() {
    let to_insurer = |minor, day| by_iban("Allianz", TELEKOM_IBAN, minor, day);
    let mut database = database();
    for year in 2024..=2026 {
        push(&mut database, to_insurer(-60_000, date(year, 1, 1)));
    }
    push(&mut database, to_insurer(-30_000, date(2026, 11, 15)));
    let today = date(2026, 11, 16);
    let (_, proposal) = proposal(&database, 4, today);
    database.set_manual_recurring(None, proposal.manual(Cadence::Yearly, eur(65_000), date(2027, 1, 1))).unwrap();
    assert_eq!(due(&database, today), [(date(2027, 1, 1), 60_000), (date(2027, 1, 1), 65_000)]);
    for order in [[-60_000, -65_000], [-65_000, -60_000]] {
        let mut database = database.clone();
        for minor in order {
            push(&mut database, to_insurer(minor, date(2027, 1, 1)));
        }
        let due = due(&database, date(2027, 1, 2));
        assert_eq!(due, [(date(2028, 1, 1), 60_000), (date(2028, 1, 1), 65_000)], "{order:?}");
    }
}

/// Nor one whose amount changed before, nor one the odd payment came in place
/// of: both amounts are fixed, and the one typed is another.
#[test]
fn an_odd_payment_is_of_no_fixed_payment_of_another_amount() {
    let to_landlord = |minor, day| by_iban("Altbau GmbH", TELEKOM_IBAN, minor, day);
    let dearer = [-50_000, -50_000, -50_000, -50_000, -54_000, -54_000, -54_000];
    let cases = [
        (&[-60_000; 6][..], (1, -30_000), 65_000),
        (&dearer, (1, -30_000), 59_000),
        // Dearer since two payments, and the odd one not among them.
        (&dearer[..6], (14, -300_000), 59_000),
    ];
    for (amounts, (odd_day, odd_amount), typed) in cases {
        let mut database = database();
        for (month, &minor) in (4..).zip(amounts) {
            push(&mut database, to_landlord(minor, date(2026, month, 1)));
        }
        let last = amounts.len() as u64;
        let odd = last + 1;
        let month = if odd_day == 1 { 4 + last as u32 } else { 3 + last as u32 };
        push(&mut database, to_landlord(odd_amount, date(2026, month, odd_day)));
        let today = date(2026, month, 16);
        let (_, proposal) = proposal(&database, odd, today);
        let next = monthly((2026, month), 1, 1);
        database.set_manual_recurring(None, proposal.manual(Cadence::Monthly, eur(typed), next)).unwrap();
        assert_eq!(with(&database, odd, today).transactions, [odd], "{typed}");
        assert_eq!(with(&database, last, today).transactions, (1..=last).collect::<Vec<_>>(), "{typed}");
    }
}

/// The amount typed is compared with what the payments were when the odd one
/// was marked: they may have become dearer since, also beyond the two years
/// detection looks back.
#[test]
fn an_odd_payment_stays_in_its_recurring_payment_as_that_becomes_dearer() {
    let rent = |minor, day| by_iban("Altbau GmbH", TELEKOM_IBAN, minor, day);
    for (months, today) in [(8, date(2023, 7, 2)), (48, date(2026, 11, 2))] {
        let mut database = database();
        for month in 6..=11 {
            push(&mut database, rent(-50_000, date(2022, month, 1)));
        }
        push(&mut database, rent(-200_000, date(2022, 11, 14)));
        let (_, proposal) = proposal(&database, 7, date(2022, 11, 16));
        let mark = proposal.manual(Cadence::Monthly, eur(50_000), date(2022, 12, 1));
        database.set_manual_recurring(None, mark).unwrap();
        for month in 0..months {
            let minor = if month < 3 { -50_000 } else { -54_000 };
            push(&mut database, rent(minor, date(2022 + (11 + month) / 12, (11 + month as u32) % 12 + 1, 1)));
        }
        let found = only(&database, today);
        assert!(found.transactions.contains(&7));
        assert_eq!(found.expected_amount, eur(54_000), "{months}");
    }
}

/// A mandate stands for one contract: a varying bill that holds the marked
/// payment is the one meant, however odd that payment was.
#[test]
fn an_odd_bill_by_a_mandate_stays_in_its_varying_bills() {
    let mut database = database();
    for (month, minor) in (7..).zip([-3_000, -4_100, -3_500, -4_400, -7_000]) {
        push(&mut database, debit("Telekom", ALLIANZ, "T-1", minor, date(2026, month, 5)));
    }
    let today = date(2026, 11, 6);
    let (_, proposal) = proposal(&database, 5, today);
    database.set_manual_recurring(None, proposal.manual(Cadence::Monthly, eur(4_400), date(2026, 12, 15))).unwrap();
    assert_eq!(only(&database, today).transactions, [1, 2, 3, 4, 5]);
    assert_eq!(due(&database, today)[0], (date(2026, 12, 15), 4_400));
}

/// A varying bill without a mandate: the proposed amount is its amount, and so
/// is a rounded one; another one isn't.
#[test]
fn an_odd_bill_by_an_iban_is_of_the_bills_about_the_typed_amount() {
    let mut database = database();
    for (month, minor) in (7..).zip([-3_000, -4_100, -3_500, -4_400, -7_000]) {
        push(&mut database, by_iban("Stadtwerke", TELEKOM_IBAN, minor, date(2026, month, 5)));
    }
    let today = date(2026, 11, 6);
    let (_, proposal) = proposal(&database, 5, today);
    assert_eq!(proposal.key.amount, eur(4_400));
    for (typed, is_it) in [(4_400, true), (5_000, true), (5_600, false)] {
        let mut database = database.clone();
        database.set_manual_recurring(None, proposal.manual(Cadence::Monthly, eur(typed), date(2026, 12, 5))).unwrap();
        assert_eq!(Analysis::build(&database, today).recurring.len() == 1, is_it, "{typed}");
    }
}

/// The dialog of a recurring payment proposes it as it is: saved unchanged,
/// its next day and amount stay, whatever was paid beside it last.
#[test]
fn a_recurring_payment_saved_unchanged_stays_as_it_is() {
    let insurer = {
        let to_insurer = |minor, day| by_iban("Allianz", TELEKOM_IBAN, minor, day);
        let mut database = database();
        push(&mut database, to_insurer(-65_000, date(2026, 11, 15)));
        let (_, first) = proposal(&database, 1, date(2026, 11, 16));
        database.set_manual_recurring(None, first.manual(Cadence::Yearly, eur(65_000), date(2027, 11, 15))).unwrap();
        // Much too soon: it says nothing.
        push(&mut database, to_insurer(-60_000, date(2027, 3, 1)));
        (database, 2, 1, date(2027, 3, 2))
    };
    let landlord = {
        let mut database = with_new_landlord();
        push(&mut database, by_iban("Altbau GmbH", TELEKOM_IBAN, -50_000, date(2026, 11, 10)));
        join(&mut database, 7, 6, date(2026, 11, 20));
        (database, 8, 7, date(2026, 11, 20))
    };
    for (mut database, last, counting, today) in [insurer, landlord] {
        let before = with(&database, counting, today);
        let due_before = due(&database, today);
        let (_, proposal) = proposal(&database, last, today);
        assert_eq!(proposal.transaction, counting);
        let next = proposal.proposed_next(proposal.cadence, today);
        let manual = proposal.manual(proposal.cadence, proposal.key.amount, next);
        database.save_recurring(&proposal, manual).unwrap();
        let after = with(&database, counting, today);
        assert_eq!((after.next_date, after.expected_amount), (before.next_date, before.expected_amount));
        assert_eq!((after.transactions, due(&database, today)), (before.transactions, due_before));
    }
}

/// Once the payments of then are older than what detection looks at, the
/// series is still the one the user meant; also if its day changes later.
#[test]
fn an_odd_payment_stays_in_its_recurring_payment_for_years() {
    let rent = |day| by_iban("Altbau GmbH", TELEKOM_IBAN, -50_000, day);
    for changes in [false, true] {
        let mut database = database();
        for month in 6..=11 {
            push(&mut database, rent(date(2022, month, 1)));
        }
        push(&mut database, by_iban("Altbau GmbH", TELEKOM_IBAN, -200_000, date(2022, 11, 14)));
        let (_, proposal) = proposal(&database, 7, date(2022, 11, 16));
        let mark = proposal.manual(Cadence::Monthly, eur(50_000), date(2022, 12, 1));
        database.set_manual_recurring(None, mark).unwrap();
        let months = if changes { 7 } else { 48 };
        for month in 0..months {
            let day = if changes && month >= 3 { 12 } else { 1 };
            push(&mut database, rent(date(2022 + (11 + month) / 12, (11 + month as u32) % 12 + 1, day)));
        }
        let today = if changes { date(2023, 6, 13) } else { date(2026, 11, 2) };
        let next = if changes { date(2023, 7, 12) } else { date(2026, 12, 1) };
        let found = only(&database, today);
        assert!(found.transactions.contains(&7));
        assert_eq!((found.next_date, found.expected_amount), (next, eur(50_000)), "changes: {changes}");
    }
}

/// A late payment was marked and the next one came on time: detection knows
/// both, so it is no payment too soon.
#[test]
fn a_payment_on_time_after_a_late_marked_one_counts() {
    let rent = |day| by_iban("Altbau GmbH", TELEKOM_IBAN, -50_000, day);
    let mut database = database();
    for month in 4..=10 {
        push(&mut database, rent(date(2026, month, 1)));
    }
    push(&mut database, rent(date(2026, 11, 20)));
    let (_, proposal) = proposal(&database, 8, date(2026, 11, 21));
    let mark = proposal.manual(Cadence::Monthly, eur(50_000), date(2026, 12, 20));
    push(&mut database, rent(date(2026, 12, 1)));
    // A date before the marked payment, which no dialog gives, says nothing.
    for next in [None, Some(date(2026, 10, 1))] {
        let mut database = database.clone();
        database.set_manual_recurring(None, ManualRecurring { next, ..mark.clone() }).unwrap();
        let series = only(&database, date(2026, 12, 2));
        assert_eq!((series.last_date, series.next_date), (date(2026, 12, 1), date(2027, 1, 1)));
        database.transactions.retain(|tx| tx.id < 9);
        assert!(only(&database, date(2026, 11, 21)).next_date > date(2026, 11, 20), "{next:?}");
    }
}

/// An odd payment marked with another cadence than the payee's other payments
/// have is another contract, also if one of them is expected that day.
#[test]
fn an_odd_payment_of_another_cadence_takes_no_contract() {
    let to_insurer = |minor, day| by_iban("Allianz", TELEKOM_IBAN, minor, day);
    let mut database = database();
    for month in 5..=11 {
        push(&mut database, to_insurer(-60_000, date(2026, month, 1)));
    }
    push(&mut database, to_insurer(-30_000, date(2026, 11, 15)));
    let today = date(2026, 11, 16);
    let (_, proposal) = proposal(&database, 8, today);
    database.set_manual_recurring(None, proposal.manual(Cadence::Yearly, eur(65_000), date(2026, 12, 1))).unwrap();
    let due = due(&database, today);
    assert_eq!(due[..3], [(date(2026, 12, 1), 60_000), (date(2026, 12, 1), 65_000), (date(2027, 1, 1), 60_000)]);
}

/// A payment of about the amount that comes much too soon is in the recurring
/// payment, but says nothing about its amount or day.
#[test]
fn a_payment_much_too_soon_changes_neither_amount_nor_day() {
    let to_insurer = |minor, day| by_iban("Allianz", TELEKOM_IBAN, minor, day);
    let mut database = database();
    push(&mut database, to_insurer(-65_000, date(2026, 11, 15)));
    let (_, proposal) = proposal(&database, 1, date(2026, 11, 16));
    database.set_manual_recurring(None, proposal.manual(Cadence::Yearly, eur(65_000), date(2027, 11, 15))).unwrap();
    push(&mut database, to_insurer(-60_000, date(2027, 3, 1)));
    let today = date(2027, 3, 2);
    let series = only(&database, today);
    assert_eq!((series.next_date, series.expected_amount), (date(2027, 11, 15), eur(65_000)));
    assert_eq!(series.transactions, [1, 2]);

    // The next one counts again, and then the day of the month is its.
    push(&mut database, to_insurer(-68_000, date(2027, 11, 17)));
    let series = with(&database, 3, date(2027, 11, 18));
    assert_eq!((series.next_date, series.expected_amount), (date(2028, 11, 17), eur(68_000)));
}

/// The old payee's extra payment says nothing about when the new one is paid.
#[test]
fn the_next_payment_follows_the_new_payees_last_one() {
    let mut database = database();
    for month in 5..=11 {
        push(&mut database, by_iban("Altbau GmbH", TELEKOM_IBAN, -5_000, date(2026, month, 10)));
    }
    let new = by_iban("Neubau GmbH", "DE02500105170137075030", -6_000, date(2026, 10, 22));
    push(&mut database, new);
    let today = date(2026, 11, 12);
    let (analysis, proposal) = proposal(&database, 8, today);
    let old = analysis.series_of_transaction(7).unwrap();
    let joined = analysis.joined(&proposal, old).unwrap();
    assert!(joined.continued().unwrap().goes_on);
    let proposed = joined.proposed_next(joined.cadence, today);
    assert_eq!(proposed, date(2026, 11, 22));

    for chosen in [proposed, date(2026, 11, 24)] {
        let mut database = database.clone();
        database.save_recurring(&joined, joined.manual(joined.cadence, joined.key.amount, chosen)).unwrap();
        let goes_on = with(&database, 8, today);
        assert_eq!((goes_on.next_date, goes_on.last_date), (chosen, date(2026, 11, 10)));
        assert_eq!(due(&database, today)[0], (chosen, 6_000));
    }
}
