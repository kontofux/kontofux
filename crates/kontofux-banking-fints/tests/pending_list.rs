/* pending_list.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The bank's own list of pending transactions (`HKVMK`), read along with the
//! booked ones, against the library's mock bank: what the app gets to know of
//! it in each state, that the booked ones and the other accounts never suffer
//! from it, that nobody is asked for a TAN because of it, and what an account
//! holds in the end.

mod support;

use kontofux_banking::testing::ScriptedInteraction;
use kontofux_banking::types::{AccountData, AccountFetch, AccountRef, DateRange, FetchRequest, FetchedData};
use kontofux_banking::{
    BankBackend, BankError, BankErrorKind, Event, Operation, Prompt, SupportedOperations, Validate,
};
use kontofux_banking_app::sync::{self, ConnectionPlan, PlannedAccount, SyncOptions, SyncScope};
use kontofux_banking_fints::access::Connector;
use kontofux_banking_fints::FintsBackend;
use kontofux_core::extras::keys;
use kontofux_core::{
    AccountType, BackendId, BankAccount, Currency, Database, LinkDecision, Money, SyncSummary, Timestamp, Transaction,
};
use kontofux_fints_banking::blocking::Transport;
use kontofux_fints_banking::transport::{self, Delivery};
use kontofux_fints_banking::{ProductId, ReturnCode};
use kontofux_fints_testkit::bank::{
    At, Fault, MockAccount, MockBank, MockElectronicStatement, MockPendingItems, MockStatement, Sca, Scenario,
    Transaction as Request,
};
use kontofux_fints_testkit::fixtures;
use kontofux_model::{BookingStatus, ConnectionKind, Date, PendingListFailure, PendingReport};

use crate::support::app::{answers, connection, App};
use crate::support::settings;

const VMK: Request = Request::PendingTransactions;
const IBANS: [&str; 2] = [fixtures::IBAN, fixtures::SECOND_IBAN];

fn day(day: u32) -> Date {
    Date::new(2026, 1, day).unwrap()
}

/// A statement of `iban` with the bookings of the fixtures (three).
fn statement(iban: &str) -> MockStatement {
    MockStatement::mt940(fixtures::iban(iban), vec![fixtures::statement_document()])
}

/// The bank's own list of `iban` with the items of the fixtures: 35.00 out,
/// 20.00 in.
fn items(iban: &str) -> MockPendingItems {
    MockPendingItems::new(fixtures::iban(iban), vec![fixtures::pending_items_document()])
}

/// A bank with two accounts that names pending transactions only in its own
/// list.
fn bank() -> Scenario {
    let accounts = IBANS.map(|iban| MockAccount::new(fixtures::iban(iban), fixtures::HOLDER));
    let scenario = Scenario::new().accounts(accounts.into()).not_offered(Request::StatementCamt);
    IBANS.into_iter().fold(scenario, |scenario, iban| scenario.statement(statement(iban)).pending_items(items(iban)))
}

fn account(iban: &str) -> AccountRef {
    AccountRef { iban: Some(iban.into()), ..AccountRef::default() }
}

fn transactions_of(iban: &str) -> AccountFetch {
    let range = DateRange { from: day(1), to: None };
    AccountFetch {
        account: account(iban),
        balances: false,
        transactions: Some(range),
        holdings: false,
        pending_list: true,
        depot_movements: None,
    }
}

impl App {
    /// Synchronizes both accounts with the PIN and, where the bank wants one,
    /// TANs.
    fn sync(&mut self, statements: Vec<AccountRef>) -> Result<FetchedData, BankError> {
        let request = FetchRequest {
            held_orders: vec![],
            instant_orders: vec![],
            accounts: IBANS.map(transactions_of).into(),
            movements_without_tan: true,
            statements,
        };
        let result = self.run(
            |script| answers(script, &[fixtures::PIN, fixtures::TAN, fixtures::TAN]),
            |backend, op| backend.fetch_account_data(op, &connection(), &request),
        );
        if let Ok(data) = &result {
            assert!(data.answers(&request), "{data:?}");
            assert_eq!(data.validate(), Ok(()));
        }
        result
    }

    /// The outcomes of a sync of both accounts.
    fn synced(&mut self) -> [Result<AccountData, BankError>; 2] {
        let accounts = self.sync(Vec::new()).unwrap().accounts;
        accounts.into_iter().map(|account| account.outcome).collect::<Vec<_>>().try_into().unwrap()
    }

    fn asked_for_lists(&self) -> u32 {
        self.mock.ledger().submissions(VMK)
    }

    fn assert_no_tan_was_asked(&self) {
        let prompts = self.script.prompts();
        assert!(matches!(&prompts[..], [Prompt::Secret(_)]), "the PIN and nothing else: {prompts:?}");
    }

    fn pin_verdicts(&self) -> Vec<bool> {
        let events = self.script.events().into_iter();
        events
            .filter_map(|event| if let Event::PinChecked { accepted, .. } = event { Some(accepted) } else { None })
            .collect()
    }
}

/// How many booked and pending transactions `data` has.
fn counts(data: &AccountData) -> (usize, usize) {
    let entries = data.transactions.as_ref().unwrap();
    let booked = entries.iter().filter(|entry| entry.status.is_booked()).count();
    (booked, entries.len() - booked)
}

/// The states in which the bank has a list and it doesn't come, with the
/// dialog as it was; whether it was asked for it.
fn without_a_list() -> Vec<(&'static str, Scenario, PendingReport, bool)> {
    let accounts = IBANS.map(|iban| MockAccount::new(fixtures::iban(iban), fixtures::HOLDER).forbid(VMK));
    let refused = bank().reject(VMK, ReturnCode::new(9210).unwrap(), "Keine gueltige Kontoverbindung");
    let unreadable = MockPendingItems::new(fixtures::iban(fixtures::IBAN), vec![b"<html>Wartung</html>".to_vec()]);
    let unreadable = Scenario::new()
        .not_offered(Request::StatementCamt)
        .statement(statement(fixtures::IBAN))
        .pending_items(unreadable);
    vec![
        ("not for these accounts", bank().accounts(accounts.into()), PendingReport::Unknown, false),
        ("with a TAN", bank().sca(VMK, Sca::Required), PendingReport::NeedsTan, false),
        ("a TAN after all", bank().sca(VMK, Sca::Required).hipins_without_tan(VMK), PendingReport::NeedsTan, true),
        ("refused", refused, PendingReport::Unknown, true),
        ("unreadable", unreadable, PendingReport::Unknown, true),
    ]
}

#[test]
fn the_banks_own_list_brings_the_pending_transactions() {
    let mut app = App::new(bank());
    for data in app.synced() {
        let data = data.unwrap();
        assert_eq!((counts(&data), data.pending, data.incomplete), ((3, 2), PendingReport::Listed, false));
        let pending = data.transactions.as_ref().unwrap().iter().filter(|entry| !entry.status.is_booked());
        assert!(pending.clone().all(|entry| entry.status == BookingStatus::Pending && entry.booking_date == day(5)));
        let amounts: Vec<i64> = pending.map(|entry| entry.amount.minor()).collect();
        assert_eq!(amounts, [-3_500, 2_000]);
    }
    assert_eq!(app.asked_for_lists(), 2);
    app.assert_no_tan_was_asked();
}

/// Only a range that ends in the bank's past says nothing about what is pending
/// now. The app leaves the end open: its today can be the bank's yesterday.
#[test]
fn a_list_counts_where_the_range_reaches_the_banks_today() {
    // A day off either way, so that midnight changes nothing.
    let today = support::app::today();
    for (to, report) in [
        (None, PendingReport::Listed),
        (Some(today.add_days(1)), PendingReport::Listed),
        (Some(today.add_days(-1)), PendingReport::Unknown),
    ] {
        let mut app = App::new(bank());
        let range = DateRange { from: day(1), to };
        let wanted = AccountFetch { transactions: Some(range), ..transactions_of(fixtures::IBAN) };
        let request = FetchRequest {
            held_orders: vec![],
            instant_orders: vec![],
            accounts: vec![wanted],
            movements_without_tan: false,
            statements: Vec::new(),
        };
        let fetched = app.run(
            |script| answers(script, &[fixtures::PIN]),
            |backend, op| backend.fetch_account_data(op, &connection(), &request),
        );
        let fetched = fetched.unwrap();
        assert!(fetched.answers(&request));
        assert_eq!(fetched.accounts[0].outcome.as_ref().unwrap().pending, report, "{to:?}");
    }
}

#[test]
fn a_list_without_items_says_that_there_are_none() {
    let mut app = App::new(Scenario::new().not_offered(Request::StatementCamt).statement(statement(fixtures::IBAN)));
    let request = FetchRequest {
        held_orders: vec![],
        instant_orders: vec![],
        accounts: vec![transactions_of(fixtures::IBAN)],
        movements_without_tan: false,
        statements: Vec::new(),
    };
    let fetched = app.run(
        |script| answers(script, &[fixtures::PIN]),
        |backend, op| backend.fetch_account_data(op, &connection(), &request),
    );
    let data = fetched.unwrap().accounts.remove(0).outcome.unwrap();
    assert_eq!((counts(&data), data.pending), ((3, 0), PendingReport::Listed));
}

/// Nothing changes for them.
#[test]
fn a_bank_without_a_list_or_with_pending_ones_in_its_statement_is_not_asked() {
    let mut app = App::new(bank().not_offered(VMK));
    for data in app.synced() {
        let data = data.unwrap();
        assert_eq!((counts(&data), data.pending), ((3, 0), PendingReport::WithBooked));
    }
    assert_eq!(app.asked_for_lists(), 0);

    let accounts = IBANS.map(|iban| MockAccount::new(fixtures::iban(iban), fixtures::HOLDER));
    let scenario = Scenario::new().accounts(accounts.into()).not_offered(Request::StatementCamt);
    let mut app = App::new(IBANS.into_iter().fold(scenario, |scenario, iban| {
        let statement = statement(iban).pending(fixtures::pending_items_document());
        scenario.statement(statement).pending_items(items(iban))
    }));
    for data in app.synced() {
        let data = data.unwrap();
        assert_eq!((counts(&data), data.pending), ((3, 2), PendingReport::WithBooked), "never twice");
    }
    assert_eq!(app.asked_for_lists(), 0);
}

#[test]
fn whatever_keeps_the_list_away_the_transactions_are_there_and_nobody_is_asked() {
    for (what, scenario, report, asked) in without_a_list() {
        let mut app = App::new(scenario);
        let [first, _] = app.synced();
        let data = first.unwrap();
        assert_eq!((counts(&data), data.pending, data.incomplete), ((3, 0), report, false), "{what}");
        let failure = (asked && report == PendingReport::Unknown).then_some(PendingListFailure::Refused);
        assert_eq!(data.pending_list_failure, failure, "{what}");
        assert_eq!(app.asked_for_lists() > 0, asked, "{what}");
        app.assert_no_tan_was_asked();
        assert_eq!(app.pin_verdicts(), [true], "{what}");
    }
}

#[test]
fn a_list_with_an_unreadable_item_is_not_all() {
    let gap = b"\r\n:20:X\r\n:25:00000000/0532013000\r\n:28C:0\r\n:34F:EURD1,\r\n:13D:2601021000+0100\r\n\
        :61:260103D35,00NTRFNONREF\r\n:61:260103DX,YZNTRFNONREF\r\n-";
    let list = MockPendingItems::new(fixtures::iban(fixtures::IBAN), vec![gap.to_vec()]);
    let accounts = IBANS.map(|iban| MockAccount::new(fixtures::iban(iban), fixtures::HOLDER));
    let scenario = Scenario::new().accounts(accounts.into()).not_offered(Request::StatementCamt);
    let mut app = App::new(scenario.statement(statement(fixtures::IBAN)).pending_items(list));
    let [first, _] = app.synced();
    let data = first.unwrap();
    assert_eq!((counts(&data).0, data.pending, data.incomplete), (3, PendingReport::Unknown, false));
}

/// The first list costs the dialog: the other account is read in a new one,
/// without asking for its list, and so are the electronic statements.
#[test]
fn a_list_that_ends_the_dialog_costs_no_account_anything() {
    let aborted = ReturnCode::new(9800).unwrap();
    for (fault, failure) in [
        (Fault::Refused(aborted), PendingListFailure::DialogEnded),
        (Fault::ConnectionLost(Delivery::Unknown), PendingListFailure::ConnectionLost),
        (Fault::Garbage, PendingListFailure::DialogEnded),
    ] {
        let document = MockElectronicStatement::new(fixtures::iban(fixtures::IBAN), 1, fixtures::pdf_document(1));
        let mut app = App::new(bank().electronic_statement(document).fault(At::Transaction(VMK), fault));
        let dialogs = app.mock.ledger().dialogs_opened();

        let fetched = app.sync(vec![account(fixtures::IBAN)]).unwrap();

        for result in &fetched.accounts {
            let data = result.outcome.as_ref().unwrap();
            assert_eq!((counts(data), data.pending), ((3, 0), PendingReport::Unknown), "{fault:?}");
        }
        let failures = fetched.accounts.iter().map(|result| result.outcome.as_ref().unwrap().pending_list_failure);
        assert_eq!(failures.collect::<Vec<_>>(), [Some(failure), None], "{fault:?}");
        assert_eq!(app.script.stored_statements().len(), 1, "{fault:?}");
        assert_eq!(app.mock.ledger().sent("HKVMK").len(), 1, "not asked for again ({fault:?})");
        assert_eq!(app.mock.ledger().dialogs_opened() - dialogs, 2, "{fault:?}");
        app.assert_no_tan_was_asked();
    }
}

#[test]
fn the_last_accounts_list_opens_no_dialog_nobody_needs() {
    let last = Fault::ConnectionLost(Delivery::Unknown);
    let account = MockAccount::new(fixtures::iban(fixtures::IBAN), fixtures::HOLDER).forbid(VMK);
    let second = MockAccount::new(fixtures::iban(fixtures::SECOND_IBAN), fixtures::HOLDER);
    let mut app = App::new(bank().accounts(vec![account, second]).fault(At::Transaction(VMK), last));
    let dialogs = app.mock.ledger().dialogs_opened();
    assert!(app.synced().iter().all(Result::is_ok));
    assert_eq!(app.mock.ledger().dialogs_opened() - dialogs, 1);
}

#[test]
fn a_pin_refused_with_the_list_is_never_sent_again() {
    for (code, kind) in [(9942, BankErrorKind::BadCredentials), (9930, BankErrorKind::AccessBlocked)] {
        let refused = Fault::Refused(ReturnCode::new(code).unwrap());
        let mut app = App::new(bank().fault(At::Transaction(VMK), refused));
        let messages = app.messages();

        let [first, second] = app.synced();

        let first = first.unwrap();
        assert_eq!(counts(&first), (3, 0), "what was read stays ({code})");
        assert_eq!(first.pending_list_failure, Some(PendingListFailure::LoginRefused), "{code}");
        assert_eq!(second.unwrap_err().kind, kind, "{code}");
        assert_eq!(app.pin_verdicts(), [true, false], "so the app forgets a remembered PIN ({code})");
        let ledger = app.mock.ledger();
        let after = ledger.messages()[messages..].iter().skip_while(|message| !message.contains("HKVMK")).count();
        assert_eq!(after, 1, "nothing is sent after it, no end of the dialog either ({code})");
    }
}

/// Where the new dialog can't be opened, only the accounts not read yet
/// suffer.
#[test]
fn a_failed_second_login_leaves_what_was_read() {
    let lost = Fault::ConnectionLost(Delivery::Unknown);
    let setup = u32::try_from(App::new(bank()).messages()).unwrap();
    // Login, SEPA accounts, statement, list, then the second login.
    let second_login = At::Message(setup + 5);
    let mut app = App::new(bank().fault(At::Transaction(VMK), lost).fault(second_login, lost));

    let [first, second] = app.synced();

    let first = first.unwrap();
    assert_eq!((counts(&first), first.pending_list_failure), ((3, 0), Some(PendingListFailure::ConnectionLost)));
    assert_eq!(second.unwrap_err().kind, BankErrorKind::Network);

    // Refused by the bank it is a refused login, however the list ended the
    // dialog: also where only the statements needed it.
    let refused = Fault::Refused(ReturnCode::new(9942).unwrap());
    let aborted = Fault::Refused(ReturnCode::new(9800).unwrap());
    for (scenario, lost, statements) in [
        (bank(), lost, vec![]),
        (bank(), aborted, vec![]),
        (bank().accounts(vec![only(fixtures::IBAN)]), lost, vec![account(fixtures::IBAN)]),
    ] {
        let scenario = scenario.fault(second_login, refused);
        let document = MockElectronicStatement::new(fixtures::iban(fixtures::IBAN), 1, fixtures::pdf_document(1));
        let mut app = App::new(scenario.electronic_statement(document).fault(At::Transaction(VMK), lost));
        let fetched = app.sync(statements).unwrap();
        let first = fetched.accounts[0].outcome.as_ref().unwrap();
        assert_eq!(first.pending_list_failure, Some(PendingListFailure::LoginRefused));
        assert_eq!(app.pin_verdicts().last(), Some(&false));
    }
}

/// A new login that wants a TAN after the bank refused one is given up: the bank
/// refused no login, and the list isn't blamed for more than the lost dialog.
#[test]
fn a_second_login_given_up_after_a_refused_tan_was_not_refused() {
    for (lost, failure) in [
        (Fault::ConnectionLost(Delivery::Unknown), PendingListFailure::ConnectionLost),
        (Fault::Refused(ReturnCode::new(9800).unwrap()), PendingListFailure::DialogEnded),
    ] {
        let scenario = bank().login_sca(Sca::Required).sca(Request::Balance, Sca::Required);
        let mut app = App::new(scenario.fault(At::Transaction(VMK), lost));
        let balance = AccountFetch { balances: true, transactions: None, ..transactions_of(fixtures::IBAN) };
        let [first, second] = IBANS.map(transactions_of);
        let request = FetchRequest {
            held_orders: vec![],
            instant_orders: vec![],
            accounts: vec![balance, first, second],
            movements_without_tan: true,
            statements: Vec::new(),
        };
        let dialogs = app.mock.ledger().dialogs_opened();

        let fetched = app.run(
            |script| answers(script, &[fixtures::PIN, fixtures::TAN, "000000"]),
            |backend, op| backend.fetch_account_data(op, &connection(), &request),
        );

        let outcomes: Vec<_> = fetched.unwrap().accounts.into_iter().map(|account| account.outcome).collect();
        let [refused, read, unread] = &outcomes[..] else { panic!("{outcomes:?}") };
        assert_eq!(refused.as_ref().unwrap_err().kind, BankErrorKind::TanRefused);
        let read = read.as_ref().unwrap();
        assert_eq!((counts(read), read.pending_list_failure), ((3, 0), Some(failure)));
        assert_eq!(unread.as_ref().unwrap_err().kind, BankErrorKind::TanRefused);
        assert_eq!(app.script.prompts().len(), 3, "the PIN, the first login's TAN and the refused one");
        assert!(app.mock.ledger().dialogs_opened() > dialogs, "{failure:?}");
    }
}

fn only(iban: &str) -> MockAccount {
    MockAccount::new(fixtures::iban(iban), fixtures::HOLDER)
}

/// The mock bank, and a user who cancels while it is asked for its list.
struct CancelsAtTheList(MockBank, ScriptedInteraction);

impl Transport for CancelsAtTheList {
    fn round_trip(&mut self, request: &[u8]) -> Result<Vec<u8>, transport::Error> {
        if request.windows(5).any(|bytes| bytes == b"HKVMK") {
            self.1.cancel();
        }
        Transport::round_trip(&mut self.0, request)
    }
}

impl Connector for CancelsAtTheList {
    type Transport = Self;

    fn connect(&self, _: &str) -> Result<Self, BankError> {
        Ok(Self(self.0.clone(), self.1.clone()))
    }

    fn is_demo(&self) -> bool {
        false
    }

    fn registration(&self) -> Option<ProductId> {
        Some(fixtures::product().id().clone())
    }
}

/// That is no failure of the bank's.
#[test]
fn a_sync_cancelled_at_the_list_does_not_count_against_it() {
    let app = App::new(bank().fault(At::Transaction(VMK), Fault::Cancelled(Delivery::Unknown)));
    let script = ScriptedInteraction::new();
    answers(&script, &[fixtures::PIN]);
    let mut backend = FintsBackend::new(CancelsAtTheList(app.mock.clone(), script.clone()));
    let op = Operation::new(backend.id(), Box::new(script), app.state.clone());
    let request = FetchRequest {
        held_orders: vec![],
        instant_orders: vec![],
        accounts: IBANS.map(transactions_of).into(),
        movements_without_tan: true,
        statements: Vec::new(),
    };

    let fetched = backend.fetch_account_data(&op, &connection(), &request).unwrap();

    assert_eq!(app.mock.ledger().sent("HKVMK").len(), 1);
    let first = fetched.accounts[0].outcome.as_ref().unwrap();
    assert_eq!((counts(first), first.pending), ((3, 0), PendingReport::Unknown));
    assert_eq!(first.pending_list_failure, None);
    assert_eq!(fetched.accounts[1].outcome.as_ref().unwrap_err().kind, BankErrorKind::Cancelled);
}

/// The app didn't want it: the bank isn't asked, and nothing failed.
#[test]
fn a_list_the_app_does_not_want_is_not_asked_for() {
    let mut app = App::new(bank());
    let accounts = IBANS.map(|iban| AccountFetch { pending_list: false, ..transactions_of(iban) });
    let request = FetchRequest {
        held_orders: vec![],
        instant_orders: vec![],
        accounts: accounts.into(),
        movements_without_tan: true,
        statements: Vec::new(),
    };
    let fetched = app.run(
        |script| answers(script, &[fixtures::PIN]),
        |backend, op| backend.fetch_account_data(op, &connection(), &request),
    );
    let fetched = fetched.unwrap();
    assert!(fetched.answers(&request));
    for result in fetched.accounts {
        let data = result.outcome.unwrap();
        assert_eq!((counts(&data), data.pending), ((3, 0), PendingReport::Unknown));
        assert_eq!(data.pending_list_failure, None);
    }
    assert!(app.mock.ledger().sent("HKVMK").is_empty());
}

/// Beside an empty pending document the bank's "none" counts, but it did
/// refuse the list.
#[test]
fn a_refusal_beside_an_empty_document_is_remembered_too() {
    let none = b"\r\n:20:X\r\n:25:00000000/0532013000\r\n:28C:0\r\n:34F:EUR0,\r\n:13D:2601021000+0100\r\n-";
    let statement = statement(fixtures::IBAN).pending(none.to_vec());
    let scenario = Scenario::new().accounts(IBANS.map(only).into()).not_offered(Request::StatementCamt);
    let refused = ReturnCode::new(9210).unwrap();
    let mut app = App::new(scenario.statement(statement).reject(VMK, refused, "x"));
    let [first, _] = app.synced();
    let data = first.unwrap();
    assert_eq!(
        (data.pending, data.pending_list_failure),
        (PendingReport::WithBooked, Some(PendingListFailure::Refused))
    );
}

// -- What an account holds ------------------------------------------------------

/// A database with the first account, linked to the mock bank.
fn database() -> (Database, u64) {
    let mut db = Database::default();
    let backend = BackendId::new("fints").unwrap();
    let kind = ConnectionKind::FinTsPinTan(settings());
    let id = db.add_bank_connection("Bank".into(), kind, backend, connection().backend_ref);
    let account = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
    let iban = Some(fixtures::IBAN.to_owned());
    let remote = BankAccount { iban, currency: Some(Currency::EUR), ..BankAccount::default() };
    db.link_bank_accounts(id, &[(remote, LinkDecision::Link(account))]).unwrap();
    (db, account)
}

/// One sync of the account on `today` with a bank of `scenario`.
fn sync_into(db: &mut Database, account_id: u64, scenario: Scenario, today: Date) -> SyncSummary {
    let plan = ConnectionPlan {
        connection_id: db.account_link(account_id).unwrap().connection_id,
        connection: connection(),
        accounts: vec![PlannedAccount { account_id, fetch: transactions_of(fixtures::IBAN) }],
        held_orders: Vec::new(),
        instant_orders: Vec::new(),
        statements: Vec::new(),
        movements_without_tan: true,
    };
    let fetch = FetchRequest {
        held_orders: vec![],
        instant_orders: vec![],
        accounts: vec![transactions_of(fixtures::IBAN)],
        movements_without_tan: true,
        statements: Vec::new(),
    };
    let mut app = App::new(scenario);
    let fetched = app.run(
        |script| answers(script, &[fixtures::PIN]),
        |backend, op| backend.fetch_account_data(op, &connection(), &fetch),
    );
    let outcomes = sync::batches(&plan, fetched.unwrap().accounts, Timestamp(1), today).unwrap();
    sync::apply(db, outcomes).remove(0).result.unwrap()
}

fn pending(db: &Database) -> Vec<&Transaction> {
    db.transactions.iter().filter(|tx| !tx.status.is_booked()).collect()
}

#[test]
fn an_account_keeps_its_pending_transactions_until_the_bank_says_otherwise() {
    for (what, scenario, report, _) in without_a_list() {
        let (mut db, account) = database();
        let summary = sync_into(&mut db, account, bank(), day(6));
        assert_eq!((summary.new_transactions, pending(&db).len()), (5, 2));
        assert!(!summary.pending_list_needs_tan);

        let summary = sync_into(&mut db, account, scenario, day(6));
        assert_eq!((summary.new_transactions, summary.removed_pending, pending(&db).len()), (0, 0, 2), "{what}");
        assert_eq!(summary.pending_list_needs_tan, report == PendingReport::NeedsTan, "{what}");

        // The next list has none of them any more.
        let empty = Scenario::new().not_offered(Request::StatementCamt).statement(statement(fixtures::IBAN));
        sync_into(&mut db, account, empty, day(6));
        assert!(pending(&db).is_empty(), "{what}");
    }
}

/// A bank that ends the dialog over its list, whichever account it is for: one
/// second login, another on the next day, then none for a week each time, and
/// not the next account's instead.
#[test]
fn a_bank_that_ends_every_dialog_over_the_list_costs_one_more_login_a_week() {
    let (mut db, _) = database();
    let connection_id = db.bank_connections[0].id;
    let second = db.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
    let iban = Some(fixtures::SECOND_IBAN.to_owned());
    let remote = BankAccount { iban, currency: Some(Currency::EUR), ..BankAccount::default() };
    db.link_bank_accounts(connection_id, &[(remote, LinkDecision::Link(second))]).unwrap();
    let operations = SupportedOperations { transactions: true, ..SupportedOperations::default() };
    let mut logins = Vec::new();
    for today in (6..=20).map(day) {
        let options = SyncOptions { today, history_from: None };
        let plan = sync::plan(&db, SyncScope::All, options, operations).remove(0);
        let kontofux_banking::Request::FetchAccountData { fetch, .. } = plan.request() else { panic!("a fetch") };
        let ends = Fault::Refused(ReturnCode::new(9800).unwrap());
        let mut app = App::new(bank().fault(At::Transaction(VMK), ends));
        let before = app.mock.ledger().dialogs_opened();
        let fetched = app.run(
            |script| answers(script, &[fixtures::PIN]),
            |backend, op| backend.fetch_account_data(op, &connection(), &fetch),
        );
        let fetched = fetched.unwrap();
        assert!(fetched.answers(&fetch) && fetched.accounts.len() == 2);
        let outcomes = sync::batches(&plan, fetched.accounts, Timestamp(1), today).unwrap();
        assert!(sync::apply(&mut db, outcomes).iter().all(|report| report.result.is_ok()), "{today:?}");
        assert_eq!(app.pin_verdicts(), [true], "{today:?}");
        logins.push((app.mock.ledger().dialogs_opened() - before, app.mock.ledger().sent("HKVMK").len()));
    }
    let quiet = [(1, 0); 6];
    let expected = [&[(2, 1), (2, 1)][..], &quiet, &[(2, 1)], &quiet].concat();
    assert_eq!(logins, expected);
}

/// The list words an item as an MT942 does, the statement its booking as an
/// MT940 does.
#[test]
fn a_listed_item_becomes_its_booking_with_what_the_user_added() {
    let listed = b"\r\n:20:X\r\n:25:00000000/0532013000\r\n:28C:0\r\n:34F:EURD1,\r\n:13D:2601051000+0100\r\n\
        :61:260105D12,50NDDTNONREF\r\n:86:105?00VORGEMERKT?20EREF+E2E-9?21SVWZ+Rechnung 9?32Stadtwerke\r\n-";
    let list = || MockPendingItems::new(fixtures::iban(fixtures::IBAN), vec![listed.to_vec()]);
    let booked = b":20:STARTUMSE\r\n:25:00000000/0532013000\r\n:28C:1/1\r\n:60F:C260101EUR100,00\r\n\
        :61:2601070107D12,50NDDTKREF1//BANKREF-9\r\n\
        :86:105?00SEPA-LASTSCHRIFT?20EREF+E2E-9?21SVWZ+Rechnung 9 vom 5.1.?32Stadtwerke Musterstadt\r\n\
        :62F:C260107EUR87,50\r\n-";
    let base = || Scenario::new().not_offered(Request::StatementCamt);
    let booked = || MockStatement::mt940(fixtures::iban(fixtures::IBAN), vec![booked.to_vec()]);
    // The bank no longer lists it, still lists it, and refuses the list.
    let refused = base().statement(booked()).reject(VMK, ReturnCode::new(9210).unwrap(), "x");
    for scenario in [base().statement(booked()), base().statement(booked()).pending_items(list()), refused] {
        let (mut db, account) = database();
        sync_into(&mut db, account, base().pending_items(list()), day(6));
        let [item] = pending(&db)[..] else { panic!("one item") };
        assert!(item.extras.has(keys::FROM_PENDING_LIST));
        let id = item.id;
        db.transaction_mut(id).unwrap().comment = Some("mine".into());

        sync_into(&mut db, account, scenario, day(8));

        let stored: Vec<&Transaction> = db.transactions.iter().collect();
        let [booking] = stored[..] else { panic!("one booking, no double: {stored:?}") };
        assert!(booking.status.is_booked() && !booking.extras.has(keys::FROM_PENDING_LIST));
        assert_eq!((booking.comment.as_deref(), booking.booking_date), (Some("mine"), day(7)));
    }
}
