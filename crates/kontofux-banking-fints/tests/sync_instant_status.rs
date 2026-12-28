/* sync_instant_status.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Asking along with a sync where instant transfers sent before stand,
//! against the library's mock bank: once each, in the sync's own dialog, after
//! all account data and before the statements. Nobody is ever asked for a TAN
//! for it, and whatever goes wrong, the account data arrive.

mod support;

use kontofux_banking::types::{AccountFetch, AccountRef, FetchRequest, FetchedData, SyncStatements};
use kontofux_banking::{
    BankBackend, InstantOrder, InstantOutcome, OrderRequest, PaymentKind, PaymentOutcome, PaymentRequest, Prompt,
    Validate,
};
use kontofux_fints_banking::transport::Delivery;
use kontofux_fints_banking::ReturnCode;
use kontofux_fints_testkit::bank::{
    At, Fault, InstantOutcome as MockOutcome, MockAccount, MockBalance, MockElectronicStatement, MockTanMethod,
    Reshape, Sca, Scenario, Target, Transaction,
};
use kontofux_fints_testkit::fixtures;
use kontofux_model::extras::keys;
use kontofux_model::{Currency, InstantStatus, Money};

use crate::support::app::{answers, connection, App};

const STATUS: Transaction = Transaction::InstantStatus;
/// How often the bank is asked right after sending.
const ASKED_WHEN_SENT: u32 = 10;

const EXECUTED: InstantOutcome = InstantOutcome::Reported { status: InstantStatus::Executed, code: Some(7) };
const IN_PROCESS: InstantOutcome = InstantOutcome::Reported { status: InstantStatus::InProcess, code: Some(3) };

/// A bank with one account, a new statement, and instant transfers that arrive
/// once their status was asked for `queries` times.
fn bank(queries: u32) -> Scenario {
    let iban = || fixtures::iban(fixtures::IBAN);
    Scenario::new()
        .accounts(vec![MockAccount::new(iban(), fixtures::HOLDER)])
        .balance(MockBalance::new(iban(), fixtures::euros(100_000), fixtures::date(11, 2)))
        .electronic_statement(MockElectronicStatement::new(iban(), 1, fixtures::pdf_document(1)))
        .instant_outcome(MockOutcome::Pending { queries })
}

fn account() -> AccountRef {
    AccountRef { iban: Some(fixtures::IBAN.into()), ..AccountRef::default() }
}

/// Sends an instant transfer that isn't final when the app stops asking; how
/// the app names it later.
fn send(app: &mut App, order_ref: u64) -> InstantOrder {
    let transfer = OrderRequest::Transfer(PaymentRequest {
        order_ref,
        account: account(),
        kind: PaymentKind::Instant,
        payee_name: fixtures::PAYEE.into(),
        payee_iban: fixtures::PAYEE_IBAN.into(),
        payee_bic: None,
        amount: Money::from_minor(4_200, Currency::EUR),
        purpose: "Pizza".into(),
        end_to_end_reference: format!("KFX-{order_ref}"),
    });
    let result = app.send(&transfer);
    assert_eq!(result.outcome, PaymentOutcome::Accepted);
    assert_eq!(result.instant_status, Some(InstantStatus::InProcess));
    let order_id = result.extras.text(keys::ORDER_ID).expect("the bank's id").to_owned();
    InstantOrder { order_ref, account: account(), order_id }
}

/// Runs a sync that asks about `instant_orders`, with the PIN and nothing
/// else: a prompt for anything more fails the test. What the bank said of each.
fn sync(app: &mut App, instant_orders: Vec<InstantOrder>) -> (FetchedData, Vec<InstantOutcome>) {
    let data = AccountFetch {
        account: account(),
        balances: true,
        transactions: None,
        holdings: false,
        pending_list: false,
        depot_movements: None,
    };
    let request = FetchRequest {
        accounts: vec![data],
        held_orders: vec![],
        instant_orders,
        statements: vec![account()],
        movements_without_tan: true,
    };
    let data = app
        .run(
            |script| answers(script, &[fixtures::PIN]),
            |backend, op| backend.fetch_account_data(op, &connection(), &request),
        )
        .unwrap();
    assert!(data.answers(&request), "{data:?}");
    assert_eq!(data.validate(), Ok(()));
    let prompts = app.script.prompts();
    assert!(matches!(&prompts[..], [Prompt::Secret(_)]), "only the PIN is asked for: {prompts:?}");
    assert!(data.accounts[0].outcome.as_ref().is_ok_and(|data| data.booked_balance.is_some()), "{data:?}");
    let outcomes = data.instant_orders.iter().map(|answer| answer.outcome).collect();
    (data, outcomes)
}

fn statements_fetched(data: &FetchedData) -> bool {
    matches!(data.statements[0].outcome, SyncStatements::Fetched(_))
}

#[test]
fn a_transfer_is_asked_about_once_in_the_sync_s_dialog() {
    let mut app = App::new(bank(ASKED_WHEN_SENT + 1));
    let order = send(&mut app, 1);
    let (asked, dialogs) = {
        let ledger = app.mock.ledger();
        (ledger.instant_status_queries(), ledger.dialogs_opened())
    };
    assert_eq!(asked, ASKED_WHEN_SENT);

    let (data, outcomes) = sync(&mut app, vec![order.clone()]);

    assert_eq!(outcomes, [IN_PROCESS]);
    assert!(statements_fetched(&data));
    let ledger = app.mock.ledger();
    assert_eq!((ledger.instant_status_queries() - asked, ledger.dialogs_opened() - dialogs), (1, 1));
    let messages = ledger.messages();
    let last = |segment: &str| messages.iter().rposition(|message| message.contains(segment)).expect(segment);
    assert!(last("HKSAL") < last("HKIPS") && last("HKIPS") < last("HKEKP"), "between account data and statements");
    drop(ledger);

    assert_eq!(sync(&mut app, vec![order]).1, [EXECUTED], "the next sync learns that it arrived");
}

/// The bank says nothing of a transfer it doesn't know, or refuses the
/// question: nothing is concluded from that, and the others have their turn.
#[test]
fn a_question_without_an_answer_is_only_its_own_result() {
    let mut app = App::new(bank(ASKED_WHEN_SENT));
    let known = send(&mut app, 1);
    let unknown = InstantOrder { order_ref: 2, order_id: "NEVER-SENT".into(), ..known.clone() };
    let elsewhere = AccountRef { iban: Some(fixtures::SECOND_IBAN.into()), ..AccountRef::default() };
    let no_account = InstantOrder { order_ref: 3, account: elsewhere, ..known.clone() };
    let no_id = InstantOrder { order_ref: 4, order_id: "x".repeat(200), ..known.clone() };
    let (data, outcomes) = sync(&mut app, vec![unknown, no_account, no_id, known]);
    let nothing = InstantOutcome::NotAnswered;
    assert_eq!(outcomes, [nothing, nothing, nothing, EXECUTED]);
    assert!(statements_fetched(&data));

    for scenario in [bank(0).not_offered(STATUS), bank(0).reject(STATUS, ReturnCode::new(9010).unwrap(), "Nein")] {
        let order = InstantOrder { order_ref: 1, account: account(), order_id: "IP-1".into() };
        let (data, outcomes) = sync(&mut App::new(scenario), vec![order]);
        assert_eq!(outcomes, [nothing]);
        assert!(statements_fetched(&data));
    }
}

/// Where the bank's parameters announce a TAN it isn't asked at all; one that
/// wants it unannounced is asked once, never with the segment that would start
/// an approval, and not about the other transfers.
#[test]
fn a_status_that_wants_a_tan_is_given_up() {
    let order = |order_ref| InstantOrder { order_ref, account: account(), order_id: format!("IP-{order_ref}") };
    let method = MockTanMethod::decoupled(fixtures::decoupled_method(), "pushTAN 2.0");
    let wants_tan = bank(0).tan_methods(vec![method.clone()]).sca(STATUS, Sca::Required);
    for (scenario, asked) in [(wants_tan.clone(), 0), (wants_tan.hipins_without_tan(STATUS), 1)] {
        let mut app = App::with_method(scenario, method.id());

        let (data, outcomes) = sync(&mut app, vec![order(1), order(2)]);

        assert_eq!(outcomes, [InstantOutcome::WantsTan; 2]);
        assert!(statements_fetched(&data), "after it, in the same dialog");
        let ledger = app.mock.ledger();
        assert_eq!(ledger.status_requests(), 0, "nobody waits for an approval");
        let questions: Vec<_> = ledger.messages().iter().filter(|message| message.contains("HKIPS")).collect();
        assert_eq!(questions.len(), asked);
        assert!(!questions.iter().any(|message| message.contains("HKTAN")), "nothing reaches the user's phone");
    }
}

#[test]
fn a_question_that_ends_the_dialog_costs_no_account_data() {
    let order = |order_ref| InstantOrder { order_ref, account: account(), order_id: format!("IP-{order_ref}") };
    let closed = Reshape::add(Target::Message, ReturnCode::new(9800).unwrap());
    let at = || At::Transaction(STATUS);
    let banks = [
        bank(0).fault(at(), Fault::ConnectionLost(Delivery::Unknown)),
        bank(0).fault(at(), Fault::Garbage),
        bank(0).reject(STATUS, ReturnCode::new(9010).unwrap(), "Nein").reshape(at(), [closed]),
    ];
    for scenario in banks {
        let (data, outcomes) = sync(&mut App::new(scenario), vec![order(1), order(2)]);

        assert_eq!(outcomes, [InstantOutcome::EndedDialog, InstantOutcome::NotAnswered]);
        assert_eq!(data.statements[0].outcome, SyncStatements::NotTried);
    }
}
