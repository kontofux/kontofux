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

// Transfers between own accounts: pair matching, accounts outside
// Kontofux, the user's marks and suggestions, on small hand-made histories
// in calendar months.

use std::collections::HashSet;

use super::*;
use crate::reports::Direction;
use crate::reports::{
    Analysis, LineKind, OtherAccountKind, PeriodMode, ReportDataError, ReportScope, Selection, TransferMark,
};
use crate::{AccountType, Database, Transaction};

const GIRO_IBAN: &str = "DE89370400440532013000";
const SAVINGS_IBAN: &str = "DE02120300000000202051";
const DEPOT_IBAN: &str = "DE02500105170137075030";
const JOINT_IBAN: &str = "DE12500105170648489890";
const SHOP_IBAN: &str = "DE02100100100006820101";
const GIRO: u64 = 1;
const SAVINGS: u64 = 2;
const CARD: u64 = 3;

fn date(day: u32) -> Date {
    Date::new(2026, 2, day).unwrap()
}

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

/// A checking (1, "Max Mustermann") and a savings account (2) with IBANs,
/// a credit card without one (3); calendar months.
fn database() -> Database {
    let mut database = Database::empty();
    let giro = database.add_account("Bank", "Giro".to_string(), AccountType::Checking, eur(0));
    let savings = database.add_account("Bank", "Savings".to_string(), AccountType::Savings, eur(0));
    let card = database.add_account("Bank", "Visa".to_string(), AccountType::CreditCard, eur(0));
    assert_eq!((giro, savings, card), (GIRO, SAVINGS, CARD));
    database.account_mut(GIRO).unwrap().iban = Some(GIRO_IBAN.to_string());
    database.account_mut(GIRO).unwrap().owner = Some("Max Mustermann".to_string());
    database.account_mut(SAVINGS).unwrap().iban = Some(SAVINGS_IBAN.to_string());
    database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
    database
}

fn tx(account_id: u64, counterparty: &str, minor: i64, day: Date) -> Transaction {
    Transaction {
        account_id,
        counterparty: counterparty.to_string(),
        amount: eur(minor),
        booking_date: day,
        ..Transaction::default()
    }
}

fn to(iban: &str, tx: Transaction) -> Transaction {
    Transaction { counterparty_iban: Some(iban.to_string()), ..tx }
}

fn push(database: &mut Database, mut tx: Transaction) -> u64 {
    tx.id = database.transactions.iter().map(|t| t.id).max().unwrap_or(0) + 1;
    let id = tx.id;
    database.transactions.push(tx);
    id
}

fn analyse(database: &Database) -> Analysis {
    Analysis::build(database, date(20))
}

fn transfer(analysis: &Analysis, id: u64) -> Option<Transfer> {
    analysis.assignment(id).unwrap().transfer
}

fn paired(account: u64) -> Option<Transfer> {
    Some(Transfer { counterpart: TransferCounterpart::Account(account), found: TransferFound::Pair })
}

#[test]
fn a_transfer_booked_after_a_weekend_pairs_with_its_other_side() {
    let mut database = database();
    // Sent on Friday, booked on Monday; no IBANs on either side.
    let sent = push(&mut database, tx(GIRO, "Max Mustermann", -50_000, date(6)));
    let arrived = push(&mut database, tx(SAVINGS, "Max Mustermann", 50_000, date(9)));
    // Six days apart: too far to be sure.
    let late_out = push(&mut database, tx(GIRO, "", -7_000, date(10)));
    let late_in = push(&mut database, tx(SAVINGS, "", 7_000, date(16)));

    let analysis = analyse(&database);

    assert_eq!(transfer(&analysis, sent), paired(SAVINGS));
    assert_eq!(transfer(&analysis, arrived), paired(GIRO));
    assert_eq!((transfer(&analysis, late_out), transfer(&analysis, late_in)), (None, None));
    // Found transfers count as "Own Accounts" and cancel with all accounts.
    let own = analysis.assignment(sent).unwrap();
    assert_eq!(own.source, crate::reports::AssignmentSource::OwnTransfer);
    let report = analysis.period_report(ReportScope::All, 0).unwrap().unwrap();
    assert_eq!((report.income, report.spending), (eur(7_000), eur(7_000)));
}

#[test]
fn two_fitting_bookings_match_neither() {
    let mut database = database();
    let out = push(&mut database, tx(GIRO, "", -50_000, date(6)));
    let first = push(&mut database, tx(SAVINGS, "", 50_000, date(7)));
    let second = push(&mut database, tx(CARD, "", 50_000, date(8)));

    let analysis = analyse(&database);

    for id in [out, first, second] {
        assert_eq!(transfer(&analysis, id), None, "ambiguous: {id}");
    }
}

#[test]
fn a_booking_already_matched_is_not_reused() {
    let mut database = database();
    // The IBAN says where the money went: the savings account.
    let out = push(&mut database, to(SAVINGS_IBAN, tx(GIRO, "Me", -50_000, date(6))));
    let arrived = push(&mut database, tx(SAVINGS, "", 50_000, date(7)));
    let unrelated = push(&mut database, tx(CARD, "", 50_000, date(7)));
    // Two transfers of one amount on one day pair one by one only if
    // unique: here the second has its own partner a week later (its text
    // says it is a transfer: amount and date alone aren't enough).
    let again_out = push(&mut database, Transaction { purpose: "Umbuchung".into(), ..tx(GIRO, "", -50_000, date(14)) });
    let again_in = push(&mut database, tx(CARD, "", 50_000, date(15)));

    let analysis = analyse(&database);

    let by_iban = Transfer { counterpart: TransferCounterpart::Account(SAVINGS), found: TransferFound::Iban };
    assert_eq!(transfer(&analysis, out), Some(by_iban));
    assert_eq!(transfer(&analysis, arrived), paired(GIRO));
    assert_eq!(transfer(&analysis, unrelated), None, "the card's money came from elsewhere");
    assert_eq!(transfer(&analysis, again_out), paired(CARD));
    assert_eq!(transfer(&analysis, again_in), paired(GIRO));
}

#[test]
fn a_payment_to_someone_else_pairs_only_with_an_account_without_known_iban() {
    let mut database = database();
    // To a shop: can't have arrived on the savings account (its IBAN is
    // known and isn't the shop's).
    let to_shop = push(&mut database, to(SHOP_IBAN, tx(GIRO, "Shop", -12_000, date(6))));
    let on_savings = push(&mut database, tx(SAVINGS, "", 12_000, date(7)));
    // The card bill, collected by the card's bank: arrives on the card,
    // whose IBAN isn't known.
    let bill = push(&mut database, to(SHOP_IBAN, tx(GIRO, "Kartenbank", -30_000, date(10))));
    let settled = push(&mut database, tx(CARD, "Ausgleich", 30_000, date(11)));

    let analysis = analyse(&database);

    assert_eq!((transfer(&analysis, to_shop), transfer(&analysis, on_savings)), (None, None));
    assert_eq!(transfer(&analysis, bill), paired(CARD));
    assert_eq!(transfer(&analysis, settled), paired(GIRO));
}

#[test]
fn money_from_someone_else_pairs_only_with_a_known_transfer() {
    let mut database = database();
    // Dinner paid by card; a friend pays their share back from their own
    // account: income and spending, never a transfer.
    let dinner = push(&mut database, tx(CARD, "Restaurant", -5_000, date(6)));
    let repaid = push(&mut database, to(SHOP_IBAN, tx(GIRO, "Friend", 5_000, date(7))));
    // From the card (its IBAN unknown to Kontofux) to the checking account:
    // the card's booking names the checking account.
    let payout = push(&mut database, to(GIRO_IBAN, tx(CARD, "Max Mustermann", -8_000, date(10))));
    let arrived = push(&mut database, to(SHOP_IBAN, tx(GIRO, "Kartenbank", 8_000, date(11))));
    // The same once the user marked the card's booking as a transfer.
    let marked = push(&mut database, tx(CARD, "Auszahlung", -9_000, date(14)));
    let marked_in = push(&mut database, to(SHOP_IBAN, tx(GIRO, "Kartenbank", 9_000, date(15))));
    database.set_transfer_marks(&[marked].into(), Some(TransferMark::Transfer));

    let analysis = analyse(&database);

    assert_eq!((transfer(&analysis, dinner), transfer(&analysis, repaid)), (None, None));
    assert_eq!(transfer(&analysis, arrived), paired(CARD));
    assert_eq!(transfer(&analysis, payout).map(|t| t.counterpart), Some(TransferCounterpart::Account(GIRO)));
    assert_eq!(transfer(&analysis, marked_in), paired(CARD));
    let marked_found = Transfer { counterpart: TransferCounterpart::Account(GIRO), found: TransferFound::Marked };
    assert_eq!(transfer(&analysis, marked), Some(marked_found));
}

#[test]
fn money_to_accounts_outside_kontofux_is_moved_not_spent() {
    let mut database = database();
    let depot = database.add_other_account("Depot", DEPOT_IBAN, OtherAccountKind::Savings).unwrap();
    let joint = database.add_other_account("Joint Account", JOINT_IBAN, OtherAccountKind::Everyday).unwrap();
    push(&mut database, tx(GIRO, "ACME GmbH", 300_000, date(1)));
    let saved = push(&mut database, to(DEPOT_IBAN, tx(GIRO, "Depot", -100_000, date(2))));
    push(&mut database, to(JOINT_IBAN, tx(GIRO, "Joint", -30_000, date(3))));
    push(&mut database, to(JOINT_IBAN, tx(GIRO, "Joint", 20_000, date(4))));
    push(&mut database, tx(GIRO, "REWE", -50_000, date(5)));

    let analysis = analyse(&database);
    let report = analysis.period_report(ReportScope::All, 0).unwrap().unwrap();

    let to_depot = Transfer { counterpart: TransferCounterpart::OtherAccount(depot), found: TransferFound::Iban };
    assert_eq!(transfer(&analysis, saved), Some(to_depot));
    assert_eq!((report.moved_out, report.moved_in), (eur(130_000), eur(20_000)));
    assert_eq!(report.left_over, eur(140_000), "the balance change");
    assert_eq!(report.saved, eur(250_000), "salary less purchases");
    assert_eq!(report.savings_rate_permille, Some(833));
    let line =
        |kind| report.moved_out_by_account.iter().find(|l| l.kind == kind).map(|l| (l.amount, l.children[0].kind));
    let depot_line = LineKind::Account(TransferCounterpart::OtherAccount(depot));
    assert_eq!(line(LineKind::Savings), Some((eur(100_000), depot_line)));
    let joint_line = LineKind::Account(TransferCounterpart::OtherAccount(joint));
    assert_eq!(line(LineKind::OtherAccounts), Some((eur(30_000), joint_line)));
    let from = report.moved_in_by_account.iter().find(|l| l.kind == LineKind::OtherAccounts).unwrap();
    assert_eq!(from.amount, eur(20_000));
    assert_eq!(analysis.drill_down(ReportScope::All, 0, Selection::Savings(Direction::Out)), [saved]);
}

#[test]
fn the_users_mark_wins_over_detection_both_ways() {
    let mut database = database();
    // Detected by IBAN, but the user says it isn't a transfer.
    let not = push(&mut database, to(SAVINGS_IBAN, tx(GIRO, "Me", -10_000, date(2))));
    // Cash handed to oneself on another account: marked, other side unknown.
    let cash = push(&mut database, tx(GIRO, "Bargeld", -7_000, date(3)));
    // Two marked bookings that pair.
    let out = push(&mut database, tx(GIRO, "", -4_000, date(5)));
    let back = push(&mut database, tx(SAVINGS, "", 4_000, date(6)));
    // Would pair, but the user said one isn't a transfer.
    let kept_out = push(&mut database, tx(GIRO, "", -3_000, date(8)));
    let kept_in = push(&mut database, tx(SAVINGS, "", 3_000, date(9)));
    database.set_transfer_marks(&HashSet::from([not, kept_in]), Some(TransferMark::NotTransfer));
    database.set_transfer_marks(&HashSet::from([cash, out, back]), Some(TransferMark::Transfer));

    let analysis = analyse(&database);

    assert_eq!(transfer(&analysis, not), None);
    let unknown = Transfer { counterpart: TransferCounterpart::Unknown, found: TransferFound::Marked };
    assert_eq!(transfer(&analysis, cash), Some(unknown));
    let marked =
        |account| Some(Transfer { counterpart: TransferCounterpart::Account(account), found: TransferFound::Marked });
    assert_eq!((transfer(&analysis, out), transfer(&analysis, back)), (marked(SAVINGS), marked(GIRO)));
    assert_eq!((transfer(&analysis, kept_out), transfer(&analysis, kept_in)), (None, None));

    let report = analysis.period_report(ReportScope::All, 0).unwrap().unwrap();
    // The one that isn't a transfer is spending; the cash moved elsewhere.
    assert_eq!(report.moved_out, eur(7_000));
    let other = report.moved_out_by_account.iter().find(|l| l.kind == LineKind::OtherAccounts).unwrap();
    assert_eq!(other.children[0].kind, LineKind::Account(TransferCounterpart::Unknown));
    assert_eq!(report.spending, eur(10_000 + 3_000));
    assert_eq!(report.income, eur(3_000));

    // Taking the marks back leaves it to detection again.
    database.set_transfer_marks(&HashSet::from([not]), None);
    assert!(transfer(&analyse(&database), not).is_some());
}

#[test]
fn suggestions_are_named_payees_and_remember_the_users_decision() {
    let mut database = database();
    // Named like the account holder, at another bank.
    let elsewhere = push(&mut database, to(SHOP_IBAN, tx(GIRO, "MUSTERMANN, MAX", -25_000, date(3))));
    let elsewhere_back = push(&mut database, to(SHOP_IBAN, tx(GIRO, "Herr Max Mustermann", 5_000, date(12))));
    // A text saying so, no IBAN.
    let text = Transaction { purpose: "Umbuchung auf Tagesgeld".to_string(), ..tx(GIRO, "Bank", -10_000, date(4)) };
    let moved = push(&mut database, text);
    // Not suggested: a direct debit, an ordinary payment, a marked one, one
    // found already.
    let debit = Transaction {
        purpose: "Umbuchung".to_string(),
        mandate_reference: Some("M-1".to_string()),
        ..tx(GIRO, "Versicherung", -9_000, date(5))
    };
    push(&mut database, debit);
    push(&mut database, tx(GIRO, "Max Muster", -1_000, date(6)));
    let marked = Transaction { purpose: "Übertrag".to_string(), ..tx(GIRO, "Anna", -2_000, date(7)) };
    let marked = push(&mut database, marked);
    database.set_transfer_marks(&HashSet::from([marked]), Some(TransferMark::NotTransfer));
    push(
        &mut database,
        to(SAVINGS_IBAN, Transaction { purpose: "Umbuchung".to_string(), ..tx(GIRO, "", -1, date(8)) }),
    );

    let suggestions = analyse(&database).transfer_suggestions().to_vec();

    assert_eq!(suggestions.len(), 2, "{suggestions:?}");
    assert_eq!(suggestions[0].transactions, [elsewhere, elsewhere_back], "the newest group first");
    assert_eq!(
        (suggestions[0].reason, suggestions[0].iban.as_deref(), suggestions[0].total, suggestions[0].moved),
        (SuggestionReason::OwnName, Some(SHOP_IBAN), eur(-20_000), eur(30_000))
    );
    assert_eq!(suggestions[0].name, "Herr Max Mustermann");
    assert_eq!(
        (suggestions[1].transactions.as_slice(), suggestions[1].reason),
        ([moved].as_slice(), SuggestionReason::TransferText)
    );

    // Rejected: never suggested again, also for new transactions.
    database.set_transfer_rejected(suggestions[0].key.clone(), true).unwrap();
    push(&mut database, to(SHOP_IBAN, tx(GIRO, "Max Mustermann", -1_000, date(15))));
    // Confirmed: marked as transfers.
    database.set_transfer_marks(&suggestions[1].transactions.iter().copied().collect(), Some(TransferMark::Transfer));
    let analysis = analyse(&database);
    assert!(analysis.transfer_suggestions().is_empty());
    assert_eq!(transfer(&analysis, moved).map(|t| t.found), Some(TransferFound::Marked));
    // "Always…": adding the account outside Kontofux finds the next ones.
    database.add_other_account("Tagesgeld", SHOP_IBAN, OtherAccountKind::Savings).unwrap();
    assert!(transfer(&analyse(&database), elsewhere).is_some_and(|t| t.found == TransferFound::Iban));
    // Taking the rejection back suggests it again (once it isn't found).
    database.set_transfer_rejected(suggestions[0].key.clone(), false).unwrap();
    assert!(database.report_settings().rejected_transfers.is_empty());
}

#[test]
fn accounts_outside_kontofux_are_checked() {
    let mut database = database();
    let depot =
        database.add_other_account("  Depot ", "de02 5001 0517 0137 0750 30", OtherAccountKind::Savings).unwrap();
    assert_eq!(database.other_accounts()[0].name, "Depot");
    assert_eq!(database.other_accounts()[0].iban, DEPOT_IBAN, "normalised");
    assert!(database.is_own_iban("DE02 5001 0517 0137 0750 30") && database.is_own_iban(GIRO_IBAN));
    assert!(!database.is_own_iban(SHOP_IBAN));

    let add = |database: &mut Database, name: &str, iban: &str| {
        database.add_other_account(name, iban, OtherAccountKind::Everyday)
    };
    assert_eq!(add(&mut database, "Again", DEPOT_IBAN), Err(ReportDataError::IbanTaken));
    assert_eq!(add(&mut database, "Giro", GIRO_IBAN), Err(ReportDataError::IbanTaken), "an account in Kontofux");
    assert_eq!(add(&mut database, "X", "DE00123"), Err(ReportDataError::InvalidIban));
    assert_eq!(add(&mut database, " ", JOINT_IBAN), Err(ReportDataError::NameEmpty));
    assert_eq!(add(&mut database, &"x".repeat(61), JOINT_IBAN), Err(ReportDataError::NameTooLong));
    assert_eq!(database.other_accounts().len(), 1, "nothing changed");

    database.update_other_account(depot, "Broker", DEPOT_IBAN, OtherAccountKind::Everyday).unwrap();
    assert_eq!(database.other_accounts()[0].kind, OtherAccountKind::Everyday, "its own IBAN isn't taken");
    assert_eq!(
        database.update_other_account(99, "X", JOINT_IBAN, OtherAccountKind::Savings),
        Err(ReportDataError::UnknownOtherAccount)
    );
    assert!(database.remove_other_account(depot));
    assert!(!database.remove_other_account(depot));
    let next = add(&mut database, "Joint", JOINT_IBAN).unwrap();
    assert!(next > depot, "ids aren't reused");

    let mandate = PayeeKey::Mandate { creditor_id: "DE98ZZZ09999999999".to_string(), mandate: "M".to_string() };
    assert_eq!(database.set_transfer_rejected(mandate, true), Err(ReportDataError::InvalidPayee));
    let lower_case = PayeeKey::Iban("de02100100100006820101".to_string());
    assert_eq!(database.set_transfer_rejected(lower_case, true), Err(ReportDataError::InvalidPayee));
    let name = PayeeKey::Name("max mustermann".to_string());
    database.set_transfer_rejected(name.clone(), true).unwrap();
    database.set_transfer_rejected(name, true).unwrap();
    assert_eq!(database.report_settings().rejected_transfers.len(), 1, "no duplicates");
}

#[test]
fn pair_matching_stays_fast_with_many_transfers() {
    let mut database = database();
    let start = Date::new(2016, 11, 1).unwrap();
    // 100,000 bookings over ten years: 30,000 transfers (both sides, often
    // of the same amount), the rest purchases.
    database.transactions = (0..100_000u64)
        .map(|i| {
            let day = start.add_days((i * 3_650 / 100_000) as i64);
            let amount = (i / 2 % 300) as i64 * 100 + 100;
            let tx = match i % 10 {
                0 | 2 | 4 => Transaction { purpose: "Umbuchung".into(), ..tx(GIRO, "", -amount, day) },
                1 | 3 | 5 => tx(if i % 4 == 1 { SAVINGS } else { CARD }, "", amount, day.add_days(1)),
                _ => Transaction {
                    purpose: "Kartenzahlung girocard Filiale 4711".into(),
                    ..tx(GIRO, "REWE Markt GmbH", -((i % 5_000) as i64) - 1, day)
                },
            };
            Transaction { id: i + 1, ..tx }
        })
        .collect();

    let started = std::time::Instant::now();
    let analysis = Analysis::build(&database, Date::new(2026, 11, 17).unwrap());
    let elapsed = started.elapsed();

    let found = database.transactions.iter().filter(|tx| transfer(&analysis, tx.id).is_some()).count();
    assert!(found > 10_000, "{found}");
    let limit = if cfg!(debug_assertions) { 10 } else { 1 };
    assert!(elapsed.as_secs() < limit, "built in {elapsed:?}");
}

#[test]
fn amount_and_date_alone_never_pair() {
    let mut database = database();
    database.account_mut(SAVINGS).unwrap().account_number = Some("0000202051".to_string());
    let with = |purpose: &str, tx: Transaction| Transaction { purpose: purpose.to_string(), ..tx };
    // Cash from the machine, and an unrelated deposit on savings; a card
    // payment on the checking account and a refund on the card.
    let atm = push(&mut database, with("Geldautomat", tx(GIRO, "", -5_000, date(2))));
    let deposit = push(&mut database, with("Bareinzahlung", tx(SAVINGS, "", 5_000, date(3))));
    let purchase = push(&mut database, with("Kartenzahlung", tx(GIRO, "Shop", -4_000, date(2))));
    let refund = push(&mut database, with("Gutschrift", tx(CARD, "Shop", 4_000, date(3))));
    // Evidence: the savings account's IBAN (with spaces), its account
    // number (with leading zeros), its name, a card statement paid to the
    // card.
    let by_iban = push(&mut database, with("Sparen DE02 1203 0000 0000 2020 51", tx(GIRO, "", -6_000, date(9))));
    let by_iban_in = push(&mut database, tx(SAVINGS, "", 6_000, date(10)));
    let by_number = push(&mut database, with("Konto 0000202051", tx(GIRO, "", -7_000, date(12))));
    let by_number_in = push(&mut database, tx(SAVINGS, "", 7_000, date(12)));
    let by_name = push(&mut database, tx(GIRO, "Savings", -8_000, date(14)));
    let by_name_in = push(&mut database, tx(SAVINGS, "", 8_000, date(15)));
    let statement = push(&mut database, tx(GIRO, "Kreditkartenabrechnung", -30_000, date(16)));
    let settled = push(&mut database, tx(CARD, "Ausgleich", 30_000, date(17)));
    // Not evidence: a number running on, or a name inside a word.
    let longer = push(&mut database, with("Ref 12020519", tx(GIRO, "", -9_000, date(20))));
    let longer_in = push(&mut database, tx(SAVINGS, "", 9_000, date(20)));
    let inside = push(&mut database, tx(GIRO, "Savingsbank", -9_500, date(21)));
    let inside_in = push(&mut database, tx(SAVINGS, "", 9_500, date(21)));

    let analysis = analyse(&database);

    for id in [atm, deposit, purchase, refund, longer, longer_in, inside, inside_in] {
        assert_eq!(transfer(&analysis, id), None, "no evidence: {id}");
    }
    for (out, incoming) in [(by_iban, by_iban_in), (by_number, by_number_in), (by_name, by_name_in)] {
        assert_eq!((transfer(&analysis, out), transfer(&analysis, incoming)), (paired(SAVINGS), paired(GIRO)));
    }
    assert_eq!((transfer(&analysis, statement), transfer(&analysis, settled)), (paired(CARD), paired(GIRO)));
}

#[test]
fn equal_transfers_close_together_pair_in_date_order() {
    let mut database = database();
    let to_savings = |day| to(SAVINGS_IBAN, tx(GIRO, "Me", -10_000, date(day)));
    let sent = [push(&mut database, to_savings(3)), push(&mut database, to_savings(5))];
    let arrived =
        [push(&mut database, tx(SAVINGS, "", 10_000, date(4))), push(&mut database, tx(SAVINGS, "", 10_000, date(6)))];
    // Later: three arrive for two sent, so one came from elsewhere and none
    // of them pairs.
    for day in [16, 18] {
        push(&mut database, to_savings(day));
    }
    let crowded: Vec<u64> = [17, 18, 19].map(|day| push(&mut database, tx(SAVINGS, "", 10_000, date(day)))).into();

    let analysis = analyse(&database);

    let by_iban = Transfer { counterpart: TransferCounterpart::Account(SAVINGS), found: TransferFound::Iban };
    for (out, incoming) in sent.into_iter().zip(arrived) {
        assert_eq!(transfer(&analysis, out), Some(by_iban));
        assert_eq!(transfer(&analysis, incoming), paired(GIRO));
    }
    for id in crowded {
        assert_eq!(transfer(&analysis, id), None, "{id}");
    }
    // With all accounts, the first week's moves are no income.
    let report = analysis.period_report(ReportScope::All, 0).unwrap().unwrap();
    assert_eq!(report.income, eur(30_000), "only the three unexplained arrivals");
}

// -- An account kept twice ("Keep as a Separate Account") ---------------------

/// The database with a separate copy of the checking account (4), as
/// another source keeps it: the same account at the bank.
fn with_copy_of_giro() -> (Database, u64) {
    let mut database = database();
    let copy = database.add_account("Bank", "Giro (aggregator)".to_string(), AccountType::Checking, eur(0));
    database.account_mut(copy).unwrap().iban = Some(GIRO_IBAN.to_string());
    database.set_same_as(copy, Some(GIRO)).unwrap();
    (database, copy)
}

#[test]
fn bookings_of_an_account_kept_twice_never_pair_with_each_other() {
    let (mut database, copy) = with_copy_of_giro();
    // The same transfer from both sources, then one between the copy and
    // savings: each copy's bookings are the other's twins, not transfers.
    let out = push(&mut database, tx(GIRO, "Max Mustermann", -50_000, date(6)));
    let twin_in = push(&mut database, tx(copy, "Max Mustermann", 50_000, date(6)));

    let analysis = analyse(&database);

    assert_eq!((transfer(&analysis, out), transfer(&analysis, twin_in)), (None, None));
}

#[test]
fn the_iban_of_an_account_kept_twice_names_its_original() {
    let (mut database, copy) = with_copy_of_giro();
    // A fee naming the account itself, on either of the two: no transfer.
    let fee = push(&mut database, to(GIRO_IBAN, tx(GIRO, "Bank", -500, date(3))));
    let fee_on_copy = push(&mut database, to(GIRO_IBAN, tx(copy, "Bank", -500, date(3))));
    // Money from savings to the account goes to the original.
    let saved = push(&mut database, to(GIRO_IBAN, tx(SAVINGS, "Max Mustermann", -10_000, date(4))));

    let analysis = analyse(&database);

    assert_eq!((transfer(&analysis, fee), transfer(&analysis, fee_on_copy)), (None, None));
    let by_iban = Transfer { counterpart: TransferCounterpart::Account(GIRO), found: TransferFound::Iban };
    assert_eq!(transfer(&analysis, saved), Some(by_iban));
}

#[test]
fn a_booking_naming_an_account_kept_twice_pairs_with_its_original() {
    let (mut database, copy) = with_copy_of_giro();
    database.account_mut(copy).unwrap().name = "Haushaltskonto".to_string();
    // Savings names the copy; both sources report the money arriving.
    let out = push(&mut database, tx(SAVINGS, "Haushaltskonto", -2_000, date(5)));
    let arrived = push(&mut database, tx(GIRO, "", 2_000, date(5)));
    let twin = push(&mut database, tx(copy, "", 2_000, date(5)));

    let analysis = analyse(&database);

    assert_eq!((transfer(&analysis, out), transfer(&analysis, arrived)), (paired(GIRO), paired(SAVINGS)));
    assert_eq!(transfer(&analysis, twin), None);
}
