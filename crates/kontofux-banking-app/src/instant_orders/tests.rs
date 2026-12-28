/* instant_orders/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_banking::types::{AccountFetch, AccountRef};
use kontofux_core::extras::keys;
use kontofux_core::{
    AccountType, BankExtras, Currency, Money, PaymentDraft, PaymentOrder, PaymentOrderKind, PaymentOrderState,
    PaymentOutcome, PaymentRules,
};

use super::*;

const TODAY: Date = Date::new(2026, 12, 28).unwrap();
/// At noon (UTC) of [`TODAY`].
const AT: Timestamp = Timestamp(1_798_459_200);

fn database() -> (Database, [u64; 2]) {
    let mut db = Database::empty();
    let mut account =
        |name: &str| db.add_account("Bank", name.into(), AccountType::Checking, Money::zero(Currency::EUR));
    let accounts = [account("Giro"), account("Second")];
    (db, accounts)
}

fn sent(db: &mut Database, account: u64, bank_id: &str) -> u64 {
    sent_at(db, account, bank_id, AT)
}

/// An instant transfer sent from `account` at `at`, which the bank took as
/// `bank_id` and hadn't settled; its id.
pub(crate) fn sent_at(db: &mut Database, account: u64, bank_id: &str, at: Timestamp) -> u64 {
    let draft = PaymentDraft {
        account_id: account,
        kind: PaymentOrderKind::InstantTransfer,
        payee_name: "Erika Mustermann".into(),
        payee_iban: "DE53123456780000004300".into(),
        payee_bic: None,
        amount: Money::from_minor(4_200, Currency::EUR),
        purpose: "Pizza".into(),
        end_to_end_reference: None,
        requested_execution_date: None,
    };
    let today = Date::from_day_number(at.0.div_euclid(86_400));
    let rules = PaymentRules { today, instant_transfers: true, dated_transfers: false };
    let order = PaymentOrder::validate_draft(&draft, rules, || format!("KFX{bank_id}"), at).unwrap();
    let id = db.add_payment_order(order, at).unwrap();
    let mut extras = BankExtras::builder();
    extras.text(keys::ORDER_ID, bank_id);
    let outcome = PaymentOutcome {
        state: PaymentOrderState::Accepted,
        payee_verification: None,
        payee_warning_accepted: false,
        instant_status: Some(InstantStatus::InProcess),
        extras: extras.build(),
    };
    db.record_payment_outcome(id, outcome, at).unwrap();
    id
}

fn read(account_id: u64) -> PlannedAccount {
    PlannedAccount {
        account_id,
        fetch: AccountFetch {
            account: AccountRef { iban: Some(format!("DE{account_id}")), ..AccountRef::default() },
            balances: true,
            transactions: None,
            holdings: false,
            pending_list: false,
            depot_movements: None,
        },
    }
}

/// The transfers asked about on `day` with `accounts`.
fn asked(db: &Database, accounts: &[u64], day: Date) -> Vec<InstantOrder> {
    let accounts: Vec<PlannedAccount> = accounts.iter().map(|id| read(*id)).collect();
    planned(db, &accounts.iter().collect::<Vec<_>>(), day)
}

fn status(db: &Database, id: u64) -> Option<InstantStatus> {
    db.payment_order(id).unwrap().instant_status()
}

#[test]
fn the_open_transfers_of_the_accounts_read_are_asked_about_in_turn() {
    let (mut db, [giro, second]) = database();
    let first = sent(&mut db, giro, "IP-1");
    let elsewhere = sent(&mut db, second, "IP-2");
    let last = sent(&mut db, giro, "IP-3");

    let orders = asked(&db, &[giro], TODAY);
    let refs: Vec<_> = orders.iter().map(|order| (order.order_ref, order.order_id.as_str())).collect();
    assert_eq!(refs, [(first, "IP-1"), (last, "IP-3")]);
    assert_eq!(orders[0].account, read(giro).fetch.account);
    assert_eq!(asked(&db, &[second], TODAY)[0].order_ref, elsewhere);
    assert_eq!(asked(&db, &[giro, second], TODAY.add_days(15)), [], "given up after two weeks");

    for number in 4..20 {
        sent(&mut db, giro, &format!("IP-{number}"));
    }
    let orders = asked(&db, &[giro], TODAY);
    assert_eq!((orders.len(), orders[0].order_ref), (MAX_INSTANT_ORDERS, first));
    let answers =
        orders.iter().map(|order| InstantAnswer { order_ref: order.order_ref, outcome: InstantOutcome::NotAnswered });
    let answers = answers.collect();
    apply(&mut db, &orders, answers, TODAY, Timestamp(AT.0 + 60));
    let next = asked(&db, &[giro], TODAY);
    assert_eq!(next.len(), MAX_INSTANT_ORDERS);
    assert!(next[..8].iter().all(|order| !orders.contains(order)), "first those that had no turn");
    assert_eq!(next[8].order_ref, first, "then from the start again");
}

/// An id the request refuses would cost the whole sync: the longest one a
/// database holds is fine.
#[test]
fn every_id_a_database_holds_can_be_asked_by() {
    use kontofux_banking::Validate;
    let (mut db, [giro, _]) = database();
    // Kept cut to what a text of the extras may hold.
    sent(&mut db, giro, &"x".repeat(5_000));
    let orders = asked(&db, &[giro], TODAY);
    assert_eq!((orders.len(), orders[0].validate()), (1, Ok(())));
    assert_eq!(orders[0].order_id.len(), kontofux_banking::validate::MAX_SHORT_TEXT);
}

#[test]
fn answers_are_recorded_and_only_new_failures_are_told() {
    let (mut db, [giro, _]) = database();
    let ids = ["1", "2", "3", "4", "5"].map(|id| sent(&mut db, giro, id));
    let reported = |status| InstantOutcome::Reported { status, code: Some(6) };
    let outcomes = [
        reported(InstantStatus::Failed),
        reported(InstantStatus::Executed),
        reported(InstantStatus::InProcess),
        InstantOutcome::WantsTan,
        InstantOutcome::NotAnswered,
    ];
    let orders = asked(&db, &[giro], TODAY);
    let answers = || ids.iter().zip(outcomes).map(|(id, outcome)| InstantAnswer { order_ref: *id, outcome }).collect();
    let later = Timestamp(AT.0 + 60);

    assert_eq!(apply(&mut db, &orders, answers(), TODAY, later), [ids[0]]);

    use InstantStatus::{Executed, Failed, InProcess};
    assert_eq!(ids.map(|id| status(&db, id)), [Failed, Executed, InProcess, InProcess, InProcess].map(Some));
    let at = |id| db.payment_order(id).unwrap().instant_report().unwrap().at;
    assert_eq!(ids.map(at), [later, later, later, AT, AT].map(Some));
    let open: Vec<u64> = asked(&db, &[giro], TODAY).iter().map(|order| order.order_ref).collect();
    assert_eq!(open, [ids[2], ids[4]], "settled, or a TAN wanted");
    assert_eq!(apply(&mut db, &orders, answers(), TODAY, later), [], "told once");
}

#[test]
fn an_answer_for_another_transfer_changes_nothing() {
    let (mut db, [giro, _]) = database();
    let (first, second) = (sent(&mut db, giro, "1"), sent(&mut db, giro, "2"));
    let orders = asked(&db, &[giro], TODAY);
    let outcome = InstantOutcome::Reported { status: InstantStatus::Failed, code: None };
    let swapped = [second, first].map(|order_ref| InstantAnswer { order_ref, outcome }).into();
    assert_eq!(apply(&mut db, &orders, swapped, TODAY, AT), []);
    assert_eq!([first, second].map(|id| status(&db, id)), [Some(InstantStatus::InProcess); 2]);
}

/// A question that ends the dialog costs the statements that come after it:
/// once, not with every sync for two weeks.
#[test]
fn a_question_that_ended_the_dialog_pauses_all_and_the_banks_no_is_final() {
    for (by_bank, tomorrow) in [(true, vec![1, 3]), (false, vec![1, 2, 3])] {
        let (mut db, [giro, _]) = database();
        let ids = ["1", "2", "3"].map(|id| sent(&mut db, giro, id));
        assert_eq!(ids, [1, 2, 3]);
        let orders = asked(&db, &[giro], TODAY);
        let in_process = InstantOutcome::Reported { status: InstantStatus::InProcess, code: Some(3) };
        let outcomes = [in_process, InstantOutcome::EndedDialog { by_bank }, InstantOutcome::NotAnswered];
        let answers = ids.iter().zip(outcomes).map(|(id, outcome)| InstantAnswer { order_ref: *id, outcome });
        let answers = answers.collect();

        assert_eq!(apply(&mut db, &orders, answers, TODAY, AT), []);

        assert_eq!(asked(&db, &[giro], TODAY), [], "by_bank {by_bank}");
        let refs: Vec<u64> = asked(&db, &[giro], TODAY.add_days(1)).iter().map(|order| order.order_ref).collect();
        assert_eq!(refs, tomorrow, "by_bank {by_bank}");
    }
}

#[test]
fn a_breakdown_ends_the_questions() {
    let (mut db, [giro, _]) = database();
    let id = sent(&mut db, giro, "1");
    let orders = asked(&db, &[giro], TODAY);
    record_breakdown(&mut db, &orders);
    assert_eq!(asked(&db, &[giro], TODAY), []);
    assert_eq!(status(&db, id), Some(InstantStatus::InProcess), "as it stood");
}
