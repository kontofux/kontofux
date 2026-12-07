/* mock_bank.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The backend's foundation against the library's mock bank (never the
//! network, never a real bank): the login's record kept by the app across
//! operations, write-ahead before an order, and the references the app
//! stores for accounts.

mod support;

use kontofux_banking::types::AccountRef as NeutralAccount;
use kontofux_banking::BankErrorKind;
use kontofux_banking_fints::identity;
use kontofux_banking_fints::store::Checkpoints;
use kontofux_fints_banking::{Speed, Transfer};
use kontofux_fints_testkit::bank::{MockBank, Scenario};
use kontofux_fints_testkit::fixtures;

use crate::support::{finish, login, run, set_up};

#[test]
fn the_record_carries_the_login_from_one_operation_to_the_next() {
    let mock = MockBank::new(Scenario::new());
    let state = set_up(&mock);
    assert_eq!(state.login, login());

    let next = run(&mock, Some(state), Checkpoints::Unavailable);

    assert!(!next.bank.tan_methods().is_empty(), "the bank's parameters are kept");
    assert!(!next.bank.known_accounts().is_empty(), "the accounts are kept");
    assert!(next.bank.orders_in_doubt().is_empty() && next.bank.pending_challenge().is_none());
}

#[test]
fn an_order_is_not_sent_when_the_app_cannot_store_its_intent() {
    let mock = MockBank::new(Scenario::new());
    let state = set_up(&mock);
    let mut run = run(&mock, Some(state), Checkpoints::Available);
    let step = run.bank.login(&fixtures::credentials()).unwrap();
    finish(&mut run.bank, step);
    let account = run.bank.known_accounts()[0].clone();
    let transfer = Transfer::new(fixtures::PAYEE, fixtures::iban(fixtures::PAYEE_IBAN), fixtures::euros(1250))
        .reference(fixtures::order_ref(1));
    let order = run.bank.prepare_transfer(&account, &transfer, Speed::Standard).unwrap();
    let sent_before = mock.ledger().messages().len();

    run.script.refuse_checkpoint();
    let result = run.bank.submit(&fixtures::credentials(), order);

    assert!(matches!(result, Err(kontofux_fints_banking::Error::Store(_))), "{result:?}");
    assert!(mock.ledger().executed().is_empty(), "nothing executed");
    assert_eq!(mock.ledger().messages().len(), sent_before, "nothing sent");
    assert!(run.bank.orders_in_doubt().is_empty());
}

#[test]
fn an_order_is_sent_once_its_intent_is_stored() {
    let mock = MockBank::new(Scenario::new());
    let state = set_up(&mock);
    let mut run = run(&mock, Some(state), Checkpoints::Available);
    let step = run.bank.login(&fixtures::credentials()).unwrap();
    finish(&mut run.bank, step);
    let account = run.bank.known_accounts()[0].clone();
    let transfer = Transfer::new(fixtures::PAYEE, fixtures::iban(fixtures::PAYEE_IBAN), fixtures::euros(1250))
        .reference(fixtures::order_ref(1));
    let order = run.bank.prepare_transfer(&account, &transfer, Speed::Standard).unwrap();
    let checkpoints_before = run.script.checkpoints().len();

    let step = run.bank.submit(&fixtures::credentials(), order).unwrap();
    finish(&mut run.bank, step);

    assert_eq!(mock.ledger().executed().len(), 1);
    assert!(run.script.checkpoints().len() > checkpoints_before, "the intent was stored first");
    assert_eq!(run.bank.accepted_orders().len(), 1, "the record remembers the accepted order");
}

#[test]
fn account_references_resolve_to_the_banks_accounts() {
    let mock = MockBank::new(Scenario::new());
    let run = run(&mock, Some(set_up(&mock)), Checkpoints::Unavailable);
    let known = run.bank.known_accounts();

    for account in known {
        let reference = identity::account_ref(account);
        assert!(reference.backend_ref.as_deref().unwrap().starts_with(identity::REF_PREFIX));
        assert_eq!(identity::resolve_account(known, &reference).unwrap(), account);
        // Without the reference: by its IBAN, however it is written.
        let iban = reference.iban.clone().unwrap();
        let spaced: String =
            iban.chars().enumerate().flat_map(|(i, c)| [(i % 4 == 0).then_some(' '), Some(c)]).flatten().collect();
        let by_iban = NeutralAccount { iban: Some(spaced.to_lowercase()), ..NeutralAccount::default() };
        assert_eq!(identity::resolve_account(known, &by_iban).unwrap(), account);
    }
}

#[test]
fn account_references_fail_closed() {
    let mock = MockBank::new(Scenario::new());
    let run = run(&mock, Some(set_up(&mock)), Checkpoints::Unavailable);
    let known = run.bank.known_accounts();
    let reference = identity::account_ref(&known[0]);

    let refused = [
        NeutralAccount { backend_ref: Some("f1.AAAA".into()), ..reference.clone() },
        NeutralAccount { backend_ref: Some("42".into()), ..reference.clone() },
        NeutralAccount { iban: Some("DE02120300000000202051".into()), ..NeutralAccount::default() },
        NeutralAccount::default(),
    ];
    for wanted in refused {
        assert_eq!(identity::resolve_account(known, &wanted).unwrap_err().kind, BankErrorKind::NotFound, "{wanted:?}");
    }
}
