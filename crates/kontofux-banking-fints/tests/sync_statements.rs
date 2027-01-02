/* sync_statements.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Electronic statements fetched along with a sync, against the library's
//! mock bank: in the sync's own dialog, after all account data. A TAN or
//! approval the bank wants for them is asked like any other, and the user
//! may skip it. Whatever goes wrong with them, the account data arrive.

mod support;

use kontofux_banking::types::{
    AccountData, AccountFetch, AccountRef, AccountStatements, DateRange, FetchRequest, FetchedData, SyncStatements,
};
use kontofux_banking::{
    Answer, BankBackend, BankError, BankErrorKind, DecoupledPrompt, Event, Interrupted, Progress, Prompt, TanPrompt,
    Validate,
};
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
        pending_list: true,
        depot_movements: None,
    };
    FetchRequest {
        held_orders: vec![],
        instant_orders: vec![],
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

    /// The TAN prompts shown, in order.
    fn tan_prompts(&self) -> Vec<TanPrompt> {
        let prompts = self.script.prompts().into_iter();
        prompts.filter_map(|prompt| if let Prompt::Tan(tan) = prompt { Some(tan) } else { None }).collect()
    }

    /// The approval prompts shown, in order.
    fn approval_prompts(&self) -> Vec<DecoupledPrompt> {
        let prompts = self.script.prompts().into_iter();
        prompts
            .filter_map(|prompt| if let Prompt::Decoupled(approval) = prompt { Some(approval) } else { None })
            .collect()
    }

    /// The steps the backend reported, in order.
    fn steps(&self) -> Vec<Progress> {
        let events = self.script.events().into_iter();
        events.filter_map(|event| if let Event::Progress(step) = event { Some(step) } else { None }).collect()
    }
}

/// A two-step TAN method and a decoupled one (an approval in an app).
fn tan_methods() -> [MockTanMethod; 2] {
    [
        MockTanMethod::two_step(fixtures::tan_method(), "chipTAN optisch"),
        MockTanMethod::decoupled(fixtures::decoupled_method(), "pushTAN 2.0"),
    ]
}

/// A login of `scenario`'s bank with `method`, whose statements need a TAN
/// the bank's parameters don't announce (`announced` false) or do.
fn asking_for_a_tan(method: &MockTanMethod, announced: bool) -> App {
    let mut scenario = bank().tan_methods(vec![method.clone()]).sca(PDF, Sca::Required);
    if !announced {
        scenario = scenario.hipins_without_tan(PDF);
    }
    App::with_method(scenario, method.id())
}

/// The user enters the TAN, or approves on the other device (the prompt
/// stays open while the bank is asked), for `accounts` accounts.
fn authorise(script: &kontofux_banking::testing::ScriptedInteraction, decoupled: bool, accounts: usize) {
    for _ in 0..accounts {
        if decoupled {
            script.answer(Answer::CheckNow);
        } else {
            answers(script, &[fixtures::TAN]);
        }
    }
}

fn outcomes(data: &FetchedData) -> Vec<SyncStatements> {
    data.statements.iter().map(|result| result.outcome.clone()).collect()
}

fn failed_kind(outcome: &SyncStatements) -> BankErrorKind {
    let SyncStatements::Failed(error) = outcome else { panic!("not failed: {outcome:?}") };
    error.kind
}

/// Asserts that both accounts' data arrived.
fn assert_account_data_arrived(data: &FetchedData) {
    let accounts: Vec<&AccountData> =
        data.accounts.iter().map(|result| result.outcome.as_ref().expect("account data")).collect();
    assert_eq!(accounts.len(), 2);
    assert!(accounts.iter().all(|data| data.booked_balance.is_some() && data.transactions.is_some()));
}

fn fetched() -> SyncStatements {
    SyncStatements::Fetched(AccountStatements::default())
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

/// The app names what the sync is doing, also when a TAN is asked for:
/// every account's turn is reported, the statements' last.
#[test]
fn every_account_s_turn_is_reported_the_statements_last() {
    let mut app = App::new(bank());

    app.sync(&request(), |_| {}).unwrap();

    let steps = [
        Progress::LoggingIn,
        Progress::AccountData { account: 0 },
        Progress::AccountData { account: 1 },
        Progress::Statements { account: 0 },
        Progress::Statements { account: 1 },
    ];
    assert_eq!(app.steps(), steps);
}

/// A TAN for the login of a sync that came only for statements is asked
/// too, and may be skipped, which skips them all. With accounts to
/// synchronize it is theirs: it can't be skipped.
#[test]
fn a_tan_for_the_login_of_statements_alone_may_be_skipped() {
    let alone = FetchRequest { accounts: vec![], ..request() };
    let mut app = App::new(bank().login_sca(Sca::Required));

    let data = app.sync(&alone, |script| answers(script, &[fixtures::TAN])).unwrap();
    assert_eq!(outcomes(&data), [fetched(), fetched()]);
    assert!(app.tan_prompts()[0].skippable);
    assert_eq!(app.steps()[0], Progress::LoggingIn, "reported before the login");

    let data = app.sync(&alone, |script| script.answer(Answer::Skip)).unwrap();
    assert_eq!(outcomes(&data), [SyncStatements::Skipped, SyncStatements::Skipped]);

    let data = app.sync(&request(), |script| answers(script, &[fixtures::TAN])).unwrap();
    assert_account_data_arrived(&data);
    assert!(!app.tan_prompts()[0].skippable);
}

/// A bank that demands a TAN for statements, whether its parameters
/// announce it or not, entered or approved on another device: the user is
/// asked like for any TAN, and the documents arrive once given.
#[test]
fn a_tan_for_statements_is_asked_and_the_documents_arrive_once_given() {
    for method in tan_methods() {
        for announced in [false, true] {
            let decoupled = method.id() == fixtures::decoupled_method();
            let mut app = asking_for_a_tan(&method, announced);

            let data = app.sync(&request(), |script| authorise(script, decoupled, 2)).unwrap();

            assert_account_data_arrived(&data);
            assert_eq!(outcomes(&data), [fetched(), fetched()], "{method:?}, announced: {announced}");
            assert_eq!(app.stored(), [(0, Some(1)), (1, Some(2))]);
            assert_eq!(app.mock.ledger().services().acknowledged().len(), 2);
            let skippable: Vec<bool> = match decoupled {
                false => app.tan_prompts().iter().map(|prompt| prompt.skippable).collect(),
                true => app.approval_prompts().iter().map(|prompt| prompt.skippable).collect(),
            };
            assert_eq!(skippable, [true, true], "one per account, each may be skipped");
            let services = app.report.as_ref().expect("a login report").accounts[0].services;
            assert_eq!(services.statements_tan_required, announced);
        }
    }
}

/// Skipping cancels the challenge, which sends nothing: the account's
/// statements are skipped and stay new at the bank, and the next account
/// has its turn in the same dialog. The next sync brings what was skipped.
#[test]
fn a_skipped_tan_skips_its_account_and_the_next_one_goes_on_in_the_same_dialog() {
    for method in tan_methods() {
        let decoupled = method.id() == fixtures::decoupled_method();
        let mut app = asking_for_a_tan(&method, false);
        let dialogs = app.mock.ledger().dialogs_opened();

        let data = app
            .sync(&request(), |script| {
                script.answer(Answer::Skip);
                authorise(script, decoupled, 1);
            })
            .unwrap();

        assert_account_data_arrived(&data);
        assert_eq!(outcomes(&data), [SyncStatements::Skipped, fetched()], "{method:?}");
        assert_eq!(app.stored(), [(1, Some(2))]);
        let ledger = app.mock.ledger();
        assert_eq!(ledger.dialogs_opened() - dialogs, 1, "one dialog");
        assert_eq!(ledger.services().acknowledged().len(), 1, "only what was stored");
        drop(ledger);

        // The bank asks for each account's statements again.
        let data = app.sync(&request(), |script| authorise(script, decoupled, 2)).unwrap();
        assert_eq!(outcomes(&data), [fetched(), fetched()]);
        assert_eq!(app.stored(), [(0, Some(1))], "the skipped one, once");
    }
}

/// A wrong TAN for one account's statements is the last one asked for: the
/// next account waits for another sync.
#[test]
fn a_wrong_tan_leaves_the_next_account_untried() {
    let mut app = asking_for_a_tan(&tan_methods()[0], false);

    let data = app.sync(&request(), |script| answers(script, &["000000"])).unwrap();

    assert_account_data_arrived(&data);
    assert_eq!(failed_kind(&outcomes(&data)[0]), BankErrorKind::TanRefused);
    assert_eq!(outcomes(&data)[1], SyncStatements::NotTried);
    assert_eq!(app.tan_prompts().len(), 1);
}

/// Skipping every one leaves nothing behind for the next sync, and an
/// approval skipped is never asked about at the bank.
#[test]
fn skipped_tans_leave_the_account_data_and_nothing_behind() {
    for method in tan_methods() {
        let mut app = asking_for_a_tan(&method, false);

        let data = app
            .sync(&request(), |script| {
                script.answer(Answer::Skip);
                script.answer(Answer::Skip);
            })
            .unwrap();

        assert_account_data_arrived(&data);
        assert_eq!(outcomes(&data), [SyncStatements::Skipped, SyncStatements::Skipped], "{method:?}");
        assert!(app.stored().is_empty());
        assert_eq!(app.mock.ledger().status_requests(), 0, "no approval is waited for");

        let alone = FetchRequest { statements: vec![], ..request() };
        assert_account_data_arrived(&app.sync(&alone, |_| {}).unwrap());
        app.assert_only_the_pin_was_asked();
    }
}

/// An approval the bank allows no further check of, or a prompt nobody
/// answered in time, is no Cancel: the statements are skipped as by the
/// user, and the account data arrive.
#[test]
fn an_approval_without_checks_left_or_an_unanswered_tan_skips_the_statements() {
    let method =
        MockTanMethod::decoupled(fixtures::decoupled_method(), "pushTAN 2.0").approve_after_polls(5).max_polls(Some(1));
    let mut app = asking_for_a_tan(&method, false);

    let data = app
        .sync(&request(), |script| {
            for _ in 0..4 {
                script.elapse();
            }
        })
        .unwrap();

    assert_account_data_arrived(&data);
    assert_eq!(outcomes(&data), [SyncStatements::Skipped, SyncStatements::Skipped]);
    assert!(app.stored().is_empty());

    let mut app = asking_for_a_tan(&tan_methods()[0], false);
    let data = app.sync(&request(), |script| script.fail(Interrupted::TimedOut)).unwrap();
    assert_account_data_arrived(&data);
    assert_eq!(outcomes(&data), [SyncStatements::Skipped, SyncStatements::NotTried], "the operation ended");
}

/// Cancel is not Skip: it ends the operation, and keeps the account data.
#[test]
fn cancelling_at_a_statements_tan_keeps_the_account_data() {
    let mut app = asking_for_a_tan(&tan_methods()[0], false);

    let data = app.sync(&request(), |script| script.answer(Answer::Cancel)).unwrap();

    assert_account_data_arrived(&data);
    let outcomes = outcomes(&data);
    assert_eq!(failed_kind(&outcomes[0]), BankErrorKind::Cancelled);
    assert_eq!(outcomes[1], SyncStatements::NotTried);
    assert!(app.mock.ledger().services().acknowledged().is_empty());
}

/// A challenge at the second account: the account before it keeps its
/// own result (here: one the bank doesn't know).
#[test]
fn a_tan_at_a_later_account_leaves_the_results_before_it_alone() {
    let mut app = asking_for_a_tan(&tan_methods()[0], false);
    let unknown = "DE02120300000000202051";
    let fetch = FetchRequest { statements: vec![account(unknown), account(fixtures::SECOND_IBAN)], ..request() };

    let data = app.sync(&fetch, |script| script.answer(Answer::Skip)).unwrap();

    assert_account_data_arrived(&data);
    let outcomes = outcomes(&data);
    assert!(matches!(outcomes[0], SyncStatements::Failed(_)), "{outcomes:?}");
    assert_eq!(outcomes[1], SyncStatements::Skipped);
    assert_eq!(app.tan_prompts().len(), 1);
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
    let SyncStatements::Failed(error) = &data.statements[0].outcome else { panic!() };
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
        assert_eq!(outcomes[1], SyncStatements::NotTried);
        assert_eq!(app.mock.ledger().submissions(PDF), 1);
    }
}

#[test]
fn a_connection_lost_before_the_statements_leaves_them_untried() {
    let lost = Fault::ConnectionLost(Delivery::NotSent);
    let mut app = App::new(bank().fault(At::Transaction(Transaction::Balance), lost));

    let data = app.sync(&request(), |_| {}).unwrap();

    assert!(data.accounts.iter().all(|result| result.outcome.is_err()));
    assert_eq!(outcomes(&data), [SyncStatements::NotTried, SyncStatements::NotTried]);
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
        assert_eq!(data.statements[1].outcome, SyncStatements::NotTried);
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
