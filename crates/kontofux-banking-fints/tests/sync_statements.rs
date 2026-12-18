/* sync_statements.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Electronic statements fetched along with a sync, against the library's
//! mock bank: in the sync's own dialog, after all account data, and never
//! asking the user for a TAN. Whatever goes wrong with them, the account
//! data arrive.

mod support;

use kontofux_banking::types::{
    AccountData, AccountFetch, AccountRef, AccountStatements, DateRange, FetchRequest, FetchedData,
    UnattendedStatements,
};
use kontofux_banking::{BankBackend, BankError, BankErrorKind, Interrupted, Prompt, Validate};
use kontofux_fints_banking::transport::Delivery;
use kontofux_fints_testkit::bank::{
    At, Fault, MockAccount, MockBalance, MockElectronicStatement, MockTanMethod, Sca, Scenario, Transaction,
};
use kontofux_fints_testkit::fixtures;
use kontofux_model::Date;

use crate::support::app::{answers, connection, App};

const PDF: Transaction = Transaction::ElectronicStatementPdf;

fn statement(iban: &str, number: u32) -> MockElectronicStatement {
    MockElectronicStatement::new(fixtures::iban(iban), number, fixtures::pdf_document(number))
}

/// A bank with two accounts, each with a balance and a new statement (number
/// 1 and 2), that wants fetched statements acknowledged.
fn bank() -> Scenario {
    let account = |iban| MockAccount::new(fixtures::iban(iban), fixtures::HOLDER);
    let balance = |iban| MockBalance::new(fixtures::iban(iban), fixtures::euros(100), fixtures::date(11, 2));
    Scenario::new()
        .accounts(vec![account(fixtures::IBAN), account(fixtures::SECOND_IBAN)])
        .balance(balance(fixtures::IBAN))
        .balance(balance(fixtures::SECOND_IBAN))
        .electronic_statement(statement(fixtures::IBAN, 1))
        .electronic_statement(statement(fixtures::SECOND_IBAN, 2))
        .statement_receipts(true)
}

fn account(iban: &str) -> AccountRef {
    AccountRef { iban: Some(iban.into()), ..AccountRef::default() }
}

/// A sync of both accounts with their statements.
fn request() -> FetchRequest {
    let ibans = [fixtures::IBAN, fixtures::SECOND_IBAN];
    let range = DateRange { from: Date::new(2026, 11, 1).unwrap(), to: None };
    let fetch = |iban| AccountFetch {
        account: account(iban),
        balances: true,
        transactions: Some(range),
        holdings: false,
        depot_movements: None,
    };
    FetchRequest {
        accounts: ibans.map(fetch).into(),
        statements: ibans.map(account).into(),
        movements_without_tan: true,
    }
}

impl App {
    /// Runs the sync `request` with the PIN; `script` scripts the rest.
    fn sync(
        &mut self,
        request: &FetchRequest,
        script: impl FnOnce(&kontofux_banking::testing::ScriptedInteraction),
    ) -> Result<FetchedData, BankError> {
        let result = self.run(
            |interaction| {
                answers(interaction, &[fixtures::PIN]);
                script(interaction);
            },
            |backend, op| backend.fetch_account_data(op, &connection(), request),
        );
        if let Ok(data) = &result {
            assert!(data.answers(request), "{data:?}");
            assert_eq!(data.validate(), Ok(()));
        }
        result
    }

    /// Which statements the app stored, with their account in the request.
    fn stored(&self) -> Vec<(u32, Option<u32>)> {
        let stored = self.script.stored_statements();
        stored.iter().map(|(account, statement)| (*account, statement.number)).collect()
    }

    /// Asserts that the user was asked for the PIN and nothing else.
    fn assert_only_the_pin_was_asked(&self) {
        let prompts = self.script.prompts();
        assert!(matches!(&prompts[..], [Prompt::Secret(_)]), "{prompts:?}");
    }
}

fn outcomes(data: &FetchedData) -> Vec<UnattendedStatements> {
    data.statements.iter().map(|result| result.outcome.clone()).collect()
}

fn failed_kind(outcome: &UnattendedStatements) -> BankErrorKind {
    let UnattendedStatements::Failed(error) = outcome else { panic!("not failed: {outcome:?}") };
    error.kind
}

/// Asserts that both accounts' data arrived.
fn assert_account_data_arrived(data: &FetchedData) {
    let accounts: Vec<&AccountData> =
        data.accounts.iter().map(|result| result.outcome.as_ref().expect("account data")).collect();
    assert_eq!(accounts.len(), 2);
    assert!(accounts.iter().all(|data| data.booked_balance.is_some() && data.transactions.is_some()));
}

fn fetched() -> UnattendedStatements {
    UnattendedStatements::Fetched(AccountStatements::default())
}

#[test]
fn account_data_and_statements_come_in_one_dialog_with_one_pin() {
    let mut app = App::new(bank());
    let before = app.mock.ledger().dialogs_opened();

    let data = app.sync(&request(), |_| {}).unwrap();

    assert_account_data_arrived(&data);
    assert_eq!(outcomes(&data), [fetched(), fetched()]);
    assert_eq!(app.stored(), [(0, Some(1)), (1, Some(2))], "named by their place among the statements' accounts");
    app.assert_only_the_pin_was_asked();
    let ledger = app.mock.ledger();
    assert_eq!(ledger.dialogs_opened() - before, 1);
    assert_eq!(ledger.services().acknowledged().len(), 2, "acknowledged once stored");
    let messages = ledger.messages();
    let last_data = messages.iter().rposition(|m| m.contains("HKSAL") || m.contains("HKCAZ") || m.contains("HKKAZ"));
    let first_statement = messages.iter().position(|m| m.contains("HKEKP"));
    assert!(last_data < first_statement, "the statements come last");
    // The next sync finds nothing new.
    let again = app.sync(&request(), |_| {}).unwrap();
    assert_eq!(outcomes(&again), [fetched(), fetched()]);
    assert!(app.stored().is_empty());
}

#[test]
fn a_sync_may_bring_statements_alone() {
    let mut app = App::new(bank());
    let request = FetchRequest { accounts: vec![], ..request() };

    let data = app.sync(&request, |_| {}).unwrap();

    assert_eq!((data.accounts.len(), outcomes(&data)), (0, vec![fetched(), fetched()]));
    assert_eq!(app.stored().len(), 2);
}

/// A TAN for the login is the user's to enter when they synchronize
/// accounts; nobody is asked for it when only statements are due.
#[test]
fn a_tan_for_the_login_is_asked_only_where_the_sync_is_about_accounts() {
    let mut app = App::new(bank().login_sca(Sca::Required));
    let alone = FetchRequest { accounts: vec![], ..request() };

    let data = app.sync(&alone, |script| answers(script, &[fixtures::TAN])).unwrap();

    assert_eq!(outcomes(&data), [UnattendedStatements::NeedsTan, UnattendedStatements::NeedsTan]);
    app.assert_only_the_pin_was_asked();

    let data = app.sync(&request(), |script| answers(script, &[fixtures::TAN])).unwrap();
    assert_account_data_arrived(&data);
    assert_eq!(outcomes(&data), [fetched(), fetched()]);
    assert_eq!(app.script.prompts().len(), 2, "the PIN and the TAN");
}

/// A bank that demands a TAN its parameters don't announce, entered or
/// approved on another device.
#[test]
fn a_tan_nobody_expected_is_declined_without_asking_and_the_account_data_arrive() {
    let decoupled = MockTanMethod::decoupled(fixtures::decoupled_method(), "pushTAN 2.0");
    let entered = MockTanMethod::two_step(fixtures::tan_method(), "chipTAN optisch");
    for method in [entered, decoupled] {
        let id = method.id();
        let scenario = bank().tan_methods(vec![method]).hipins_without_tan(PDF).sca(PDF, Sca::Required);
        let mut app = App::with_method(scenario, id);

        let data = app.sync(&request(), |script| answers(script, &[fixtures::TAN])).unwrap();

        assert_account_data_arrived(&data);
        assert_eq!(outcomes(&data), [UnattendedStatements::NeedsTan, UnattendedStatements::NeedsTan]);
        app.assert_only_the_pin_was_asked();
        assert!(app.stored().is_empty());
        let ledger = app.mock.ledger();
        assert_eq!(ledger.status_requests(), 0, "no approval is waited for");
        // Refused without a TAN segment, then with one; the second account
        // isn't asked for.
        assert_eq!(ledger.submissions(PDF), 2);
        drop(ledger);
        let services = app.report.as_ref().expect("a login report").accounts[0].services;
        assert!(!services.statements_tan_required, "the bank didn't say so");

        // The declined challenge leaves nothing behind for the next sync.
        let alone = FetchRequest { statements: vec![], ..request() };
        assert_account_data_arrived(&app.sync(&alone, |_| {}).unwrap());
        app.assert_only_the_pin_was_asked();
    }
}

/// A challenge at the second account: the account before it keeps its
/// own result (here: one the bank doesn't know), only those from the
/// challenge on need a TAN.
#[test]
fn a_tan_at_a_later_account_leaves_the_results_before_it_alone() {
    let method = MockTanMethod::two_step(fixtures::tan_method(), "chipTAN optisch");
    let id = method.id();
    let scenario = bank().tan_methods(vec![method]).hipins_without_tan(PDF).sca(PDF, Sca::Required);
    let mut app = App::with_method(scenario, id);
    let unknown = "DE02120300000000202051";
    let fetch = FetchRequest { statements: vec![account(unknown), account(fixtures::SECOND_IBAN)], ..request() };

    let data = app.sync(&fetch, |_| {}).unwrap();

    assert_account_data_arrived(&data);
    let outcomes = outcomes(&data);
    assert!(matches!(outcomes[0], UnattendedStatements::Failed(_)), "{outcomes:?}");
    assert_eq!(outcomes[1], UnattendedStatements::NeedsTan);
    app.assert_only_the_pin_was_asked();
}

/// Asking anyway would send the user an approval to their phone.
#[test]
fn a_bank_that_always_wants_a_tan_is_not_asked_and_reported() {
    let mut app = App::new(bank().sca(PDF, Sca::Required));

    let data = app.sync(&request(), |_| {}).unwrap();

    assert_account_data_arrived(&data);
    assert_eq!(outcomes(&data), [UnattendedStatements::NeedsTan, UnattendedStatements::NeedsTan]);
    assert_eq!(app.mock.ledger().submissions(PDF), 0);
    let report = app.report.as_ref().expect("a login report");
    assert!(report.accounts.iter().all(|account| account.services.statements_tan_required));
}

#[test]
fn a_bank_s_need_for_a_tan_is_read_of_the_statements_it_has() {
    let required = |scenario: Scenario| {
        let mut app = App::new(scenario);
        app.sync(&FetchRequest { statements: vec![], ..request() }, |_| {}).unwrap();
        let services = app.report.as_ref().expect("a login report").accounts[0].services;
        services.statements_tan_required
    };
    assert!(!required(bank().sca(PDF, Sca::NotRequired)));
    let other = Transaction::ElectronicStatement;
    let without_pdf = || bank().not_offered(PDF);
    assert!(required(without_pdf().sca(other, Sca::Required)));
    assert!(!required(without_pdf().sca(other, Sca::NotRequired)));
    assert!(!required(bank().sca(PDF, Sca::NotRequired).sca(other, Sca::Required)), "the library fetches PDFs");
}

#[test]
fn an_error_of_the_bank_is_that_account_s_result_only() {
    let code = kontofux_fints_banking::ReturnCode::new(9010).unwrap();
    let mut app = App::new(bank().reject(PDF, code, "Auftrag abgelehnt"));

    let data = app.sync(&request(), |_| {}).unwrap();

    assert_account_data_arrived(&data);
    for outcome in outcomes(&data) {
        assert_eq!(failed_kind(&outcome), BankErrorKind::Rejected, "both were tried");
    }
    let UnattendedStatements::Failed(error) = &data.statements[0].outcome else { panic!() };
    assert!(error.bank_message.as_ref().is_some_and(|text| text.contains("Auftrag abgelehnt")));
}

#[test]
fn a_connection_lost_during_the_statements_keeps_the_account_data() {
    for (fault, kind) in [
        (Fault::ConnectionLost(Delivery::Unknown), BankErrorKind::Network),
        (Fault::Cancelled(Delivery::Unknown), BankErrorKind::Cancelled),
    ] {
        let mut app = App::new(bank().fault(At::Transaction(PDF), fault));

        let data = app.sync(&request(), |_| {}).unwrap();

        assert_account_data_arrived(&data);
        let outcomes = outcomes(&data);
        assert_eq!(failed_kind(&outcomes[0]), kind);
        assert_eq!(outcomes[1], UnattendedStatements::NotTried);
        assert_eq!(app.mock.ledger().submissions(PDF), 1);
    }
}

#[test]
fn a_connection_lost_before_the_statements_leaves_them_untried() {
    let lost = Fault::ConnectionLost(Delivery::NotSent);
    let mut app = App::new(bank().fault(At::Transaction(Transaction::Balance), lost));

    let data = app.sync(&request(), |_| {}).unwrap();

    assert!(data.accounts.iter().all(|result| result.outcome.is_err()));
    assert_eq!(outcomes(&data), [UnattendedStatements::NotTried, UnattendedStatements::NotTried]);
}

#[test]
fn a_document_the_app_cannot_store_is_not_acknowledged_and_comes_again() {
    for refuse in [true, false] {
        let mut app = App::new(bank());

        let data = app
            .sync(&request(), |script| match refuse {
                true => script.refuse_checkpoint(),
                false => script.fail_checkpoint(Interrupted::Cancelled),
            })
            .unwrap();

        assert_account_data_arrived(&data);
        let expected = if refuse { BankErrorKind::NotSaved } else { BankErrorKind::Cancelled };
        assert_eq!(failed_kind(&data.statements[0].outcome), expected);
        assert_eq!(data.statements[1].outcome, UnattendedStatements::NotTried);
        assert!(app.stored().is_empty());
        assert!(app.mock.ledger().services().acknowledged().is_empty());

        app.sync(&request(), |_| {}).unwrap();
        assert_eq!(app.stored(), [(0, Some(1)), (1, Some(2))]);
    }
}

#[test]
fn a_refused_login_fails_as_without_statements() {
    let mut app = App::new(bank());
    let result = app.run(
        |script| answers(script, &["99999"]),
        |backend, op| backend.fetch_account_data(op, &connection(), &request()),
    );
    assert_eq!(result.unwrap_err().kind, BankErrorKind::BadCredentials);
}
