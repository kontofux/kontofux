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

use super::*;
use crate::reports::{CategoryColor, CategoryPlacement, CategoryRole, TransferCounterpart, TransferFound};
use crate::{AccountLink, Date, Money};

const GIRO_IBAN: &str = "DE89370400440532013000";
const SAVINGS_IBAN: &str = "DE97500105170000000001";
const LANDLORD_IBAN: &str = "DE70500105170000000002";
const PAYPAL_CREDITOR: &str = "LU83ZZZ0000000000000000000001";

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

/// The default categories, a checking and a savings account (ids 1, 2).
fn database() -> Database {
    let mut database = Database::empty();
    let giro = database.add_account("Daily", "Giro".to_string(), AccountType::Checking, eur(0));
    database.account_mut(giro).unwrap().iban = Some(GIRO_IBAN.to_string());
    database.add_account("Savings", "Box".to_string(), AccountType::Savings, eur(0));
    database
}

fn payment(counterparty: &str, purpose: &str, minor: i64) -> Transaction {
    Transaction {
        id: 1,
        account_id: 1,
        counterparty: counterparty.to_string(),
        purpose: purpose.to_string(),
        amount: eur(minor),
        booking_date: Date::new(2026, 5, 4).unwrap(),
        ..Transaction::default()
    }
}

fn key(database: &Database, key: BuiltinCategory) -> u64 {
    database.categories().iter().find(|c| c.builtin == Some(key)).unwrap().id
}

fn rule(category_id: u64, conditions: Vec<RuleCondition>) -> CategoryRule {
    CategoryRule { id: 0, category_id, conditions, enabled: true }
}

fn categorise(database: &Database, tx: &Transaction) -> Assignment {
    Categoriser::new(database).categorise(tx)
}

#[test]
fn builtin_rules_categorise_well_known_merchants() {
    let database = database();
    for (counterparty, purpose, minor, expected) in [
        ("REWE Markt GmbH", "Kartenzahlung", -4_210, BuiltinCategory::Supermarket),
        ("ALDI TALK", "Aufladung", -1_500, BuiltinCategory::InternetPhone),
        ("Aldi Süd", "Einkauf", -2_000, BuiltinCategory::Supermarket),
        ("PayPal Europe", "Ihr Einkauf bei Netflix", -1_399, BuiltinCategory::Subscriptions),
        ("Uber Eats", "Bestellung", -2_100, BuiltinCategory::EatingOut),
        ("Uber BV", "Fahrt", -1_800, BuiltinCategory::TaxiSharing),
        ("Familienkasse", "Kindergeld 05/2026", 25_500, BuiltinCategory::Benefits),
        ("Müller Drogerie", "", -900, BuiltinCategory::Drugstore),
        ("MUELLER DROGERIE", "", -900, BuiltinCategory::Drugstore),
    ] {
        let tx = payment(counterparty, purpose, minor);
        assert_eq!(categorise(&database, &tx).category_id, Some(key(&database, expected)), "{counterparty}");
    }
}

#[test]
fn contains_matches_whole_words_only() {
    let database = database();
    assert_eq!(
        categorise(&database, &payment("JET Tankstelle", "", -6_000)).source,
        AssignmentSource::Builtin("fuel-tankstelle")
    );
    let projekt = payment("Projekt GmbH", "Projektjet Rechnung", -6_000);
    assert_eq!(categorise(&database, &projekt).source, AssignmentSource::Uncategorised);
    // A needle inside a longer word, also after umlauts and ß are spelled out.
    for (counterparty, purpose) in [("Stromberg GmbH", "Rechnung"), ("Fa. Strasser", "Großstromabnehmer")] {
        assert_eq!(
            categorise(&database, &payment(counterparty, purpose, -100)).source,
            AssignmentSource::Uncategorised,
            "{counterparty}"
        );
    }
    for (purpose, minor) in [("ABSCHLAG STROM 05/2026", -100), ("Bezüge Mai", 200_000), ("BEZUEGE MAI", 200_000)] {
        assert_ne!(categorise(&database, &payment("X", purpose, minor)).category_id, None, "{purpose}");
    }
}

#[test]
fn common_words_dont_make_a_merchant() {
    let database = database();
    for (counterparty, purpose) in [
        ("Ingenieurbüro Schmidt", "Rechnung 4711 netto 500,00 zzgl. MwSt."),
        ("Ferienhaus Möwe", "Urlaub Nordsee Anzahlung"),
    ] {
        assert_eq!(
            categorise(&database, &payment(counterparty, purpose, -50_000)).source,
            AssignmentSource::Uncategorised,
            "{purpose}"
        );
    }
    for (counterparty, purpose) in
        [("NETTO Marken-Discount", ""), ("Netto Filiale 4711", ""), ("", "NETTO MARKEN-DISC")]
    {
        let tx = payment(counterparty, purpose, -2_000);
        assert_eq!(categorise(&database, &tx).category_id, Some(key(&database, BuiltinCategory::Supermarket)));
    }
}

#[test]
fn ambiguous_merchant_names_need_the_counterparty_or_a_direction() {
    let database = database();
    let category = |counterparty: &str, purpose: &str, minor: i64| {
        categorise(&database, &payment(counterparty, purpose, minor)).category_id
    };
    let some = |builtin| Some(key(&database, builtin));

    // Initials and flat numbers aren't H&M or 1&1.
    assert_eq!(category("H&M", "Kartenzahlung", -2_999), some(BuiltinCategory::Clothing));
    assert_eq!(category("H & M", "", -2_999), some(BuiltinCategory::Clothing));
    assert_eq!(category("H&M Hennes & Mauritz B.V. & Co. KG", "", -2_999), some(BuiltinCategory::Clothing));
    assert_eq!(category("H. M. Schmidt", "Miete", 50_000), None);
    assert_eq!(category("Schmidt", "Danke, H. M.", -2_000), None);
    assert_eq!(category("1&1", "Rechnung", -3_999), some(BuiltinCategory::InternetPhone));
    assert_eq!(category("1&1 Telecom GmbH", "", -3_999), some(BuiltinCategory::InternetPhone));
    assert_eq!(category("Garage 1/1 Meyer", "Stellplatz", -5_000), None);
    assert_eq!(category("Meyer", "Nebenkosten Whg. 1/1", -10_000), some(BuiltinCategory::EnergyUtilities));

    // Hotels and restaurants as employers or tenants.
    assert_eq!(category("Hotel Adler", "Rechnung", -18_000), some(BuiltinCategory::Travel));
    assert_eq!(category("Restaurant Bella", "", -4_500), some(BuiltinCategory::EatingOut));
    assert_eq!(category("Hotel Adler GmbH", "Lohn 05/2026", 180_000), some(BuiltinCategory::Salary));
    assert_eq!(category("Restaurant Bella", "Abrechnung Aushilfe", 45_000), None);

    // Names in a purpose or of a person.
    assert_eq!(category("Rossmann Filiale 123", "", -1_200), some(BuiltinCategory::Drugstore));
    assert_eq!(category("Peter Schulz", "Miete Fam. Rossmann", 80_000), None);
    assert_eq!(category("NORMA", "", -3_000), some(BuiltinCategory::Supermarket));
    assert_eq!(category("NORMA Filiale 4711", "", -3_000), some(BuiltinCategory::Supermarket));
    assert_eq!(category("Norma Schulz", "Geburtstag", -5_000), None);
    assert_eq!(category("BAUHAUS GmbH & Co KG", "", -8_900), some(BuiltinCategory::Household));
    assert_eq!(category("Bauhaus-Universität Weimar", "Gebühren", -9_000), some(BuiltinCategory::Education));
    assert_eq!(category("Stiftung Bauhaus Dessau", "Eintritt", -1_200), some(BuiltinCategory::CultureEvents));
    assert_eq!(category("Kunstverein", "Fahrt zum Bauhaus", -1_200), None);
    assert_eq!(category("Condor Flugdienst GmbH", "Buchung", -45_000), some(BuiltinCategory::Travel));
    assert_eq!(category("Condor Allgemeine Versicherungs-AG", "Beitrag", -9_000), some(BuiltinCategory::Insurance));
    assert_eq!(category("Condor Lebensversicherung", "Beitrag", -9_000), some(BuiltinCategory::Insurance));
    assert_eq!(category("Vogelpark", "Patenschaft Condor", -3_000), None);
}

#[test]
fn structural_builtin_rules_need_their_direction() {
    let database = database();
    let salary = Transaction { transaction_code: Some("153".to_string()), ..payment("ACME", "", 300_000) };
    assert_eq!(categorise(&database, &salary).source, AssignmentSource::Builtin("salary-gvc-153"));
    let reversed = Transaction { amount: eur(-300_000), ..salary };
    assert_eq!(categorise(&database, &reversed).source, AssignmentSource::Uncategorised);
    let pension = Transaction { purpose_code: Some("pens".to_string()), ..payment("DRV", "", 120_000) };
    assert_eq!(categorise(&database, &pension).source, AssignmentSource::Builtin("salary-pens"));
}

#[test]
fn every_user_condition_must_hold() {
    let mut database = database();
    let category = key(&database, BuiltinCategory::Other);
    let base = Transaction {
        counterparty_iban: Some("de70 5001 0517 0000 0000 02".to_string()),
        creditor_id: Some("de98 zzz0 9999 9999 99".to_string()),
        mandate_reference: Some("mndt-1".to_string()),
        transaction_code: Some("105".to_string()),
        booking_text: Some("Lastschrift Einzug".to_string()),
        ..payment("Coffee Shop GmbH", "Card payment 4711", -1_500)
    };
    let cases: Vec<(RuleCondition, Transaction)> = vec![
        (
            RuleCondition::CounterpartyIban(LANDLORD_IBAN.to_string()),
            Transaction { counterparty_iban: None, ..base.clone() },
        ),
        (
            RuleCondition::CreditorId("DE98ZZZ09999999999".to_string()),
            Transaction { creditor_id: Some(PAYPAL_CREDITOR.to_string()), ..base.clone() },
        ),
        (
            RuleCondition::MandateReference("MNDT-1".to_string()),
            Transaction { mandate_reference: None, ..base.clone() },
        ),
        (
            RuleCondition::TransactionCode("105".to_string()),
            Transaction { transaction_code: Some("005".to_string()), ..base.clone() },
        ),
        (
            RuleCondition::CounterpartyIs("coffee shop gmbh".to_string()),
            Transaction { counterparty: "Coffee Shop".to_string(), ..base.clone() },
        ),
        (
            RuleCondition::CounterpartyContains("Coffee".to_string()),
            Transaction { counterparty: "Tea House".to_string(), ..base.clone() },
        ),
        (
            RuleCondition::PurposeContains("card payment".to_string()),
            Transaction { purpose: "Payment".to_string(), ..base.clone() },
        ),
        (RuleCondition::TextContains("Einzug".to_string()), Transaction { booking_text: None, ..base.clone() }),
    ];
    for (condition, mismatch) in cases {
        let id = database
            .add_rule(rule(category, vec![condition.clone(), RuleCondition::Direction(Direction::Out)]))
            .unwrap();
        assert_eq!(categorise(&database, &base).source, AssignmentSource::Rule(id), "{condition:?}");
        assert_eq!(categorise(&database, &mismatch).source, AssignmentSource::Uncategorised, "{condition:?}");
        let incoming = Transaction { amount: eur(1_500), ..base.clone() };
        assert_eq!(categorise(&database, &incoming).source, AssignmentSource::Uncategorised, "{condition:?} in");
        assert!(database.remove_rule(id));
    }
}

#[test]
fn amount_and_account_conditions_narrow_a_rule() {
    let mut database = database();
    let category = key(&database, BuiltinCategory::Other);
    let id = database
        .add_rule(rule(
            category,
            vec![
                RuleCondition::CounterpartyContains("Kiosk".to_string()),
                RuleCondition::AmountBetween { min: eur(100), max: eur(1_000) },
                RuleCondition::Account(1),
            ],
        ))
        .unwrap();
    let kiosk = |minor, account_id| Transaction { account_id, ..payment("Kiosk", "", minor) };
    assert_eq!(categorise(&database, &kiosk(-100, 1)).source, AssignmentSource::Rule(id));
    assert_eq!(categorise(&database, &kiosk(1_000, 1)).source, AssignmentSource::Rule(id), "magnitude, inclusive");
    assert_eq!(categorise(&database, &kiosk(-1_001, 1)).source, AssignmentSource::Uncategorised);
    assert_eq!(categorise(&database, &kiosk(-99, 1)).source, AssignmentSource::Uncategorised);
    assert_eq!(categorise(&database, &kiosk(-500, 2)).source, AssignmentSource::Uncategorised);
    let dollars = Transaction { amount: Money::from_minor(-500, Currency::new("USD").unwrap()), ..kiosk(0, 1) };
    assert_eq!(categorise(&database, &dollars).source, AssignmentSource::Uncategorised);
}

#[test]
fn more_specific_rules_win_then_newer_ones() {
    let mut database = database();
    let (rent, other, eating) = (
        key(&database, BuiltinCategory::RentMortgage),
        key(&database, BuiltinCategory::Other),
        key(&database, BuiltinCategory::EatingOut),
    );
    let by_text =
        database.add_rule(rule(other, vec![RuleCondition::CounterpartyContains("Schmidt".to_string())])).unwrap();
    let by_iban =
        database.add_rule(rule(rent, vec![RuleCondition::CounterpartyIban(LANDLORD_IBAN.to_string())])).unwrap();
    let tx = Transaction { counterparty_iban: Some(LANDLORD_IBAN.to_string()), ..payment("Schmidt", "", -95_000) };
    assert_eq!(categorise(&database, &tx).source, AssignmentSource::Rule(by_iban), "IBAN beats contains");

    let newer_text =
        database.add_rule(rule(eating, vec![RuleCondition::CounterpartyContains("Schmidt".to_string())])).unwrap();
    let without_iban = payment("Schmidt", "", -1_000);
    assert_eq!(categorise(&database, &without_iban).source, AssignmentSource::Rule(newer_text), "newer wins a tie");
    assert!(by_text < newer_text);
}

#[test]
fn user_rules_beat_builtin_rules_and_the_choice_of_the_user_beats_all() {
    let mut database = database();
    let other = key(&database, BuiltinCategory::Other);
    let tx = payment("REWE Markt", "", -2_000);
    assert_eq!(categorise(&database, &tx).source, AssignmentSource::Builtin("supermarket-rewe"));

    let id = database.add_rule(rule(other, vec![RuleCondition::CounterpartyContains("Markt".to_string())])).unwrap();
    assert_eq!(
        categorise(&database, &tx),
        Assignment { category_id: Some(other), source: AssignmentSource::Rule(id), transfer: None }
    );

    let travel = key(&database, BuiltinCategory::Travel);
    let manual = Transaction { category_id: Some(travel), ..tx.clone() };
    assert_eq!(
        categorise(&database, &manual),
        Assignment {
            category_id: Some(travel),
            source: AssignmentSource::Manual { automatic: Some(other) },
            transfer: None
        }
    );

    // A choice whose category is gone counts as none.
    let dangling = Transaction { category_id: Some(999_999), ..tx };
    assert_eq!(categorise(&database, &dangling).source, AssignmentSource::Rule(id));
}

#[test]
fn disabled_rules_and_rules_into_deleted_categories_dont_apply() {
    let mut database = database();
    let tx = payment("REWE", "", -2_000);
    database.set_builtin_rule_enabled("supermarket-rewe", false).unwrap();
    assert_eq!(categorise(&database, &tx).source, AssignmentSource::Uncategorised);
    database.set_builtin_rule_enabled("supermarket-rewe", true).unwrap();
    assert_eq!(categorise(&database, &tx).source, AssignmentSource::Builtin("supermarket-rewe"));

    database.delete_category(key(&database, BuiltinCategory::Groceries), None).unwrap();
    assert_eq!(categorise(&database, &tx).source, AssignmentSource::Uncategorised);

    let other = key(&database, BuiltinCategory::Other);
    let id = database.add_rule(rule(other, vec![RuleCondition::CounterpartyIs("REWE".to_string())])).unwrap();
    let mut switched_off = database.category_rules()[0].clone();
    switched_off.enabled = false;
    database.update_rule(switched_off).unwrap();
    assert_eq!(categorise(&database, &tx).source, AssignmentSource::Uncategorised);
    assert_eq!(database.category_rules()[0].id, id);
}

#[test]
fn paypal_payments_are_told_apart_by_their_mandate() {
    let mut database = database();
    let (streaming, shop) = (key(&database, BuiltinCategory::Subscriptions), key(&database, BuiltinCategory::Clothing));
    let paypal = |mandate: &str| Transaction {
        creditor_id: Some(PAYPAL_CREDITOR.to_string()),
        mandate_reference: Some(mandate.to_string()),
        ..payment("PayPal Europe S.a.r.l.", "PP.1234.PP", -999)
    };
    let suggested = suggest_rule(&paypal("5GJJ224TKVBDS"), streaming).unwrap();
    assert_eq!(
        suggested.conditions,
        [
            RuleCondition::CreditorId(PAYPAL_CREDITOR.to_string()),
            RuleCondition::MandateReference("5GJJ224TKVBDS".to_string())
        ]
    );
    let streaming_rule = database.add_rule(suggested).unwrap();
    database.add_rule(suggest_rule(&paypal("7XKQ1100ZZ"), shop).unwrap()).unwrap();

    assert_eq!(categorise(&database, &paypal("5GJJ224TKVBDS")).source, AssignmentSource::Rule(streaming_rule));
    assert_eq!(categorise(&database, &paypal("7XKQ1100ZZ")).category_id, Some(shop));
    assert_eq!(categorise(&database, &paypal("OTHER")).source, AssignmentSource::Uncategorised);
}

#[test]
fn transfers_between_own_accounts_are_recognised_however_the_iban_is_written() {
    let mut database = database();
    database.account_links.push(AccountLink {
        source_start: None,
        extras: Default::default(),
        account_id: 2,
        connection_id: 1,
        backend_ref: None,
        iban: Some(SAVINGS_IBAN.to_string()),
        account_number: None,
        sub_account_id: None,
        last_sync: None,
        synced_through: None,
        services: None,
        depot_synced_through: None,
        backfill_due: false,
        statement_fetch: Default::default(),
    });
    let own_accounts = key(&database, BuiltinCategory::OwnAccounts);
    // Booked on the other account each time.
    for (iban, counterpart) in [("de89 3704 0044 0532 0130 00", 1), ("DE97500105170000000001", 2)] {
        let tx = Transaction {
            account_id: 3 - counterpart,
            counterparty_iban: Some(iban.to_string()),
            ..payment("Me", "Sparen REWE", -20_000)
        };
        assert_eq!(
            categorise(&database, &tx),
            Assignment {
                category_id: Some(own_accounts),
                source: AssignmentSource::OwnTransfer,
                transfer: Some(Transfer {
                    counterpart: TransferCounterpart::Account(counterpart),
                    found: TransferFound::Iban
                }),
            }
        );
    }
    // Still an own transfer once its category is deleted.
    database.delete_category(own_accounts, None).unwrap();
    let tx = Transaction { account_id: 2, counterparty_iban: Some(GIRO_IBAN.to_string()), ..payment("Me", "", -1) };
    assert_eq!(
        categorise(&database, &tx),
        Assignment {
            category_id: None,
            source: AssignmentSource::OwnTransfer,
            transfer: Some(Transfer { counterpart: TransferCounterpart::Account(1), found: TransferFound::Iban }),
        }
    );
}

#[test]
fn only_another_own_account_makes_an_own_transfer() {
    let mut database = database();
    // An IBAN differing in one digit, or with more after it, is someone else's.
    for iban in ["DE89370400440532013001", "DE8937040044053201300012"] {
        let tx = Transaction { account_id: 2, counterparty_iban: Some(iban.to_string()), ..payment("X", "", -1) };
        assert_eq!(categorise(&database, &tx).source, AssignmentSource::Uncategorised, "{iban}");
    }
    // The account's own IBAN (as some banks name it on fees) is no transfer.
    let fee = Transaction { counterparty_iban: Some(GIRO_IBAN.to_string()), ..payment("Bank", "Entgelt", -500) };
    assert_eq!(categorise(&database, &fee).source, AssignmentSource::Uncategorised);
    assert_eq!(database.matching_count(&rule(1, vec![RuleCondition::PurposeContains("Entgelt".into())])), 0);

    // Sub-accounts sharing an IBAN: the counterpart is the other one.
    database.account_mut(2).unwrap().iban = Some(GIRO_IBAN.to_string());
    for (account, counterpart) in [(1, 2), (2, 1)] {
        let tx = Transaction { account_id: account, ..fee.clone() };
        assert_eq!(
            categorise(&database, &tx).transfer.map(|t| t.counterpart),
            Some(TransferCounterpart::Account(counterpart)),
            "booked on {account}"
        );
    }
}

#[test]
fn card_statements_count_only_with_a_credit_card_account() {
    let mut database = database();
    let tx = payment("Demo Bank", "Kreditkartenabrechnung 05/2026", -43_210);
    assert_eq!(categorise(&database, &tx).source, AssignmentSource::Uncategorised);

    database.add_account("Cards", "Visa".to_string(), AccountType::CreditCard, eur(0));
    assert_eq!(categorise(&database, &tx).source, AssignmentSource::Builtin("card-kreditkartenabrechnung"));
}

#[test]
fn suggestions_take_the_strongest_key() {
    let creditor_only = Transaction {
        creditor_id: Some(PAYPAL_CREDITOR.to_string()),
        counterparty_iban: Some(LANDLORD_IBAN.to_string()),
        ..payment("Landlord", "", -1)
    };
    assert_eq!(
        suggest_rule(&creditor_only, 7).unwrap().conditions,
        [RuleCondition::CounterpartyIban(LANDLORD_IBAN.to_string())],
        "a creditor id without a mandate isn't enough"
    );
    let invalid_iban =
        Transaction { counterparty_iban: Some("DE00123".to_string()), ..payment(" Kiosk am Eck ", "", -1) };
    assert_eq!(
        suggest_rule(&invalid_iban, 7).unwrap(),
        CategoryRule {
            id: 0,
            category_id: 7,
            conditions: vec![RuleCondition::CounterpartyIs("Kiosk am Eck".to_string())],
            enabled: true
        }
    );
    assert_eq!(suggest_rule(&payment("-", "Bargeld", -1), 7), None);
    assert_eq!(suggest_rule(&payment(&"x".repeat(101), "", -1), 7), None);
}

#[test]
fn every_suggestion_can_be_saved() {
    let mut database = database();
    let other = key(&database, BuiltinCategory::Other);
    let transactions = [
        Transaction {
            creditor_id: Some(PAYPAL_CREDITOR.to_string()),
            mandate_reference: Some("abc 123".to_string()),
            ..payment("PayPal", "", -1)
        },
        Transaction { counterparty_iban: Some("de70 5001 0517 0000 0000 02".to_string()), ..payment("X", "", -1) },
        payment("Kiosk", "", -1),
    ];
    for tx in transactions {
        let suggestion = suggest_rule(&tx, other).unwrap();
        let id = database.add_rule(suggestion).unwrap();
        assert_eq!(categorise(&database, &tx).source, AssignmentSource::Rule(id));
        database.remove_rule(id);
    }
}

#[test]
fn matching_count_previews_a_rule_without_counting_choices_and_own_transfers() {
    let mut database = database();
    let other = key(&database, BuiltinCategory::Other);
    for (id, tx) in [
        payment("Kiosk", "", -100),
        payment("Kiosk am Eck", "", -200),
        Transaction { category_id: Some(other), ..payment("Kiosk", "", -300) },
        Transaction { account_id: 2, counterparty_iban: Some(GIRO_IBAN.to_string()), ..payment("Kiosk", "", -400) },
        payment("Bäcker", "", -500),
    ]
    .into_iter()
    .enumerate()
    {
        database.transactions.push(Transaction { id: id as u64 + 1, ..tx });
    }
    let preview = rule(other, vec![RuleCondition::CounterpartyContains("kiosk".to_string())]);
    assert_eq!(database.matching_count(&preview), 2);
    assert_eq!(database.matching_count(&rule(other, vec![RuleCondition::CounterpartyIs("Kiosk".to_string())])), 1);
    assert_eq!(database.matching_count(&rule(other, vec![RuleCondition::Direction(Direction::Out)])), 0);
}

#[test]
fn rules_from_a_file_that_break_the_limits_never_apply() {
    let mut database = database();
    let other = key(&database, BuiltinCategory::Other);
    database.category_rules.push(CategoryRule {
        id: 1,
        category_id: other,
        conditions: vec![RuleCondition::CounterpartyContains("x".to_string())],
        enabled: true,
    });
    database.category_rules.push(CategoryRule { id: 2, category_id: 999, conditions: vec![], enabled: true });
    assert_eq!(categorise(&database, &payment("x", "", -1)).source, AssignmentSource::Uncategorised);
}

#[test]
fn categories_added_by_the_user_can_be_rule_targets() {
    let mut database = database();
    let hobby = database
        .add_category(CategoryPlacement::TopLevel(CategoryRole::Spending), "Garden", CategoryColor::Green)
        .unwrap();
    let id = database.add_rule(rule(hobby, vec![RuleCondition::TextContains("Pflanzen".to_string())])).unwrap();
    let tx = Transaction { booking_text: Some("Pflanzen Kölle".to_string()), ..payment("Gartencenter", "", -2_000) };
    assert_eq!(
        categorise(&database, &tx),
        Assignment { category_id: Some(hobby), source: AssignmentSource::Rule(id), transfer: None }
    );
}

/// The engine on a large synthetic history: 100,000 transactions, 500
/// user rules and every built-in rule. Release builds categorise this in
/// a few tens of milliseconds; the bound leaves room for unoptimised
/// builds and busy machines while still catching an accidental
/// O(transactions × rules) design.
#[test]
fn categorising_a_large_history_is_fast() {
    let mut database = database();
    let other = key(&database, BuiltinCategory::Other);
    for i in 0..500 {
        let condition = match i % 3 {
            0 => RuleCondition::CounterpartyContains(format!("payee{i}")),
            1 => RuleCondition::CounterpartyIban(format!("DE{:02}500105170000{:06}", 0, i)),
            _ => RuleCondition::PurposeContains(format!("contract {i}")),
        };
        // Some IBANs fail validation: store them directly, like a file could.
        database.category_rules.push(CategoryRule {
            id: i + 1,
            category_id: other,
            conditions: vec![condition, RuleCondition::Direction(Direction::Out)],
            enabled: true,
        });
    }
    let merchants = ["REWE Markt GmbH", "payee42 GmbH", "Stadtwerke", "Some Person", "PayPal Europe"];
    database.transactions = (0..100_000u64)
        .map(|i| Transaction {
            id: i + 1,
            counterparty_iban: (i % 7 == 0).then(|| format!("DE00500105170000{:06}", i % 600)),
            booking_text: Some("Kartenzahlung girocard".to_string()),
            ..payment(
                merchants[i as usize % merchants.len()],
                &format!("Kartenzahlung {i} contract {} Musterstadt Filiale 0815 Datum 04.05.2026", i % 900),
                -(i as i64 % 10_000) - 1,
            )
        })
        .collect();

    let started = std::time::Instant::now();
    let categoriser = Categoriser::new(&database);
    let categorised =
        database.transactions.iter().filter(|tx| categoriser.categorise(tx).category_id.is_some()).count();
    let elapsed = started.elapsed();

    assert!(categorised > 50_000, "{categorised}");
    let limit = if cfg!(debug_assertions) { 10 } else { 1 };
    assert!(elapsed.as_secs() < limit, "took {elapsed:?}");
}
