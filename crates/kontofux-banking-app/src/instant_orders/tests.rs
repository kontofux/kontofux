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

/// `outcomes` for `asked`, in order.
fn answered(asked: &[InstantOrder], outcomes: &[InstantOutcome]) -> Vec<InstantAnswer> {
    let answer = |(order, outcome): (&InstantOrder, &InstantOutcome)| InstantAnswer {
        order_ref: order.order_ref,
        outcome: *outcome,
    };
    asked.iter().zip(outcomes).map(answer).collect()
}

/// A question that ends the dialog costs the statements that come after it.
/// Once that may have been anything; the second time all go, so that several
/// transfers don't cost a sync each.
#[test]
fn questions_that_end_the_dialog_are_paused_first_and_then_given_up() {
    use InstantOutcome::{EndedDialog, NotAnswered};
    let (mut db, [giro, _]) = database();
    let ids = ["1", "2", "3"].map(|id| sent(&mut db, giro, id));
    let refs = |db: &Database, days| -> Vec<u64> {
        asked(db, &[giro], TODAY.add_days(days)).iter().map(|order| order.order_ref).collect()
    };
    for (day, outcomes, next) in
        [(0, [EndedDialog, NotAnswered, NotAnswered], ids.to_vec()), (1, [EndedDialog; 3], vec![])]
    {
        let orders = asked(&db, &[giro], TODAY.add_days(day));
        assert_eq!(orders.len(), 3);
        apply(&mut db, &orders, answered(&orders, &outcomes), TODAY.add_days(day), AT);
        assert_eq!(refs(&db, day), [], "not again on day {day}");
        assert_eq!(refs(&db, day + 1), next, "after day {day}");
    }
}

/// One the bank answered isn't given up over another.
#[test]
fn an_answer_starts_the_count_again() {
    let (mut db, [giro, _]) = database();
    let [good, bad] = ["1", "2"].map(|id| sent(&mut db, giro, id));
    let in_process = InstantOutcome::Reported { status: InstantStatus::InProcess, code: Some(3) };
    let refs = |orders: &[InstantOrder]| orders.iter().map(|order| order.order_ref).collect::<Vec<_>>();
    for (day, expected) in [(0, vec![good, bad]), (1, vec![good, bad]), (2, vec![good])] {
        let today = TODAY.add_days(day);
        let orders = asked(&db, &[giro], today);
        assert_eq!(refs(&orders), expected, "day {day}");
        apply(&mut db, &orders, answered(&orders, &[in_process, InstantOutcome::EndedDialog]), today, AT);
    }
}

/// The helper may have been lost over a question; an error it reported is
/// most likely a login's that failed before any.
#[test]
fn a_breakdown_pauses_the_questions_and_only_a_second_lost_helper_ends_them() {
    for (breakdown, days_asked) in [(Breakdown::HelperLost, 2), (Breakdown::Reported, 15)] {
        let (mut db, [giro, _]) = database();
        let id = sent(&mut db, giro, "1");
        let mut asked_on = 0;
        for day in 0..20 {
            let today = TODAY.add_days(day);
            let orders = asked(&db, &[giro], today);
            asked_on += orders.len();
            record_breakdown(&mut db, &orders, breakdown, today);
            assert_eq!(asked(&db, &[giro], today), [], "the next sync of the day gets its data");
        }
        assert_eq!(asked_on, days_asked, "{breakdown:?}");
        assert_eq!(status(&db, id), Some(InstantStatus::InProcess), "as it stood");
    }
}
