/* setup_and_sync.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Setting up a login and syncing its accounts through the backend, the
//! way the app runs it: one operation per request, the login's state kept
//! by the app in between, against the library's mock bank (never the
//! network, never a real bank).

mod support;

use kontofux_banking::testing::ScriptedInteraction;
use kontofux_banking::types::{
    AccountData, AccountFetch, AccountRef, DateRange, FetchRequest, LoginInfo, LoginReport, LoginStatus, RemoteAccount,
    RemoteTransaction, TanMediumInfo,
};
use kontofux_banking::{
    Answer, BankBackend, BankError, BankErrorKind, Event, Operation, Prompt, Secret, SetupRequest, SetupResponse,
    Validate,
};
use kontofux_banking_fints::FintsBackend;
use kontofux_fints_banking::transport::Delivery;
use kontofux_fints_banking::{AccountLimitKind, ReturnCode, SegmentId};
use kontofux_fints_testkit::bank::{
    At, Fault, MockAccount, MockBalance, MockBank, MockStatement, MockTanMedium, MockTanMethod, Reshape, Sca, Scenario,
    Target, Transaction,
};
use kontofux_fints_testkit::fixtures;
use kontofux_model::extras::{keys, ExactAmount, Moment, TimeOfDay};
use kontofux_model::{AccountServices, Availability, BackendState, BankExtras, ConnectionKind, Currency, Date, Money};

use kontofux_banking_fints::store::Checkpoints;

use crate::support::{client, settings, MockConnector, UnregisteredConnector};

/// The app's side of the login: its state, kept from one operation to the
/// next, and what the last operation reported.
struct App {
    backend: FintsBackend<MockConnector>,
    state: Option<BackendState>,
    report: Option<LoginReport>,
    /// The prompts of the last operation.
    prompts: Vec<Prompt>,
    events: Vec<Event>,
}

/// An operation's outcome, the way the app gets it.
type Outcome<T> = Result<T, BankError>;

impl App {
    fn new(mock: &MockBank) -> Self {
        let backend = FintsBackend::new(MockConnector(mock.clone()));
        Self { backend, state: None, report: None, prompts: Vec::new(), events: Vec::new() }
    }

    /// Runs one operation with `answers` for its prompts.
    fn run<T>(&mut self, answers: &[&str], call: impl FnOnce(&mut FintsBackend<MockConnector>, &Operation) -> T) -> T {
        let script = ScriptedInteraction::new();
        for answer in answers {
            script.answer(Answer::Secret(Secret::new((*answer).into())));
        }
        let op = Operation::for_client(self.backend.id(), Box::new(script.clone()), self.state.clone(), client());
        let result = call(&mut self.backend, &op);
        if let Some(state) = op.backend_state() {
            self.state = Some(state);
        }
        self.report = op.login_report();
        self.prompts = script.prompts();
        self.events = script.events();
        result
    }

    fn setup(&mut self, answers: &[&str], request: SetupRequest) -> Outcome<SetupResponse> {
        self.run(answers, |backend, op| backend.setup(op, &request))
    }

    fn login(&mut self, answers: &[&str], request: SetupRequest) -> Outcome<LoginInfo> {
        match self.setup(answers, request)? {
            SetupResponse::Login(login) => Ok(login),
            other => panic!("not a login: {other:?}"),
        }
    }

    fn create(&mut self) -> LoginInfo {
        let request = SetupRequest::CreateLogin {
            name: "Bank".into(),
            kind: ConnectionKind::FinTsPinTan(settings()),
            login: None,
        };
        self.login(&[], request).unwrap()
    }

    fn accounts(&mut self, connection: &kontofux_banking::ConnectionRef) -> Outcome<Vec<RemoteAccount>> {
        match self.setup(&[fixtures::PIN], SetupRequest::RefreshAccounts { connection: connection.clone() })? {
            SetupResponse::Accounts(accounts) => Ok(accounts),
            other => panic!("not accounts: {other:?}"),
        }
    }

    fn fetch(
        &mut self,
        connection: &kontofux_banking::ConnectionRef,
        fetch: Vec<AccountFetch>,
    ) -> Vec<Outcome<AccountData>> {
        let request = FetchRequest {
            held_orders: vec![],
            instant_orders: vec![],
            accounts: fetch,
            movements_without_tan: false,
            statements: vec![],
        };
        let results = self
            .run(&[fixtures::PIN, fixtures::TAN], |backend, op| backend.fetch_account_data(op, connection, &request));
        results.unwrap().accounts.into_iter().map(|result| result.outcome).collect()
    }

    fn secret_prompts(&self) -> usize {
        self.prompts.iter().filter(|prompt| matches!(prompt, Prompt::Secret(_))).count()
    }

    fn tan_prompts(&self) -> usize {
        self.prompts.iter().filter(|prompt| matches!(prompt, Prompt::Tan(_))).count()
    }
}

fn connection(login: &LoginInfo) -> kontofux_banking::ConnectionRef {
    kontofux_banking::ConnectionRef { kind: login.kind.clone(), backend_ref: Some(login.backend_ref.clone()) }
}

fn select(login: &LoginInfo, medium: Option<&str>) -> SetupRequest {
    SetupRequest::SelectTanMethod {
        connection: connection(login),
        method: u32::from(fixtures::TAN_METHOD),
        medium: medium.map(str::to_owned),
    }
}

fn day(month: u32, day: u32) -> Date {
    Date::new(2026, month, day).unwrap()
}

fn eur(cents: i64) -> Money {
    Money::from_minor(cents, Currency::EUR)
}

/// A whole fetch of `account` from `from` on.
fn fetch_of(account: &AccountRef, from: Date) -> AccountFetch {
    AccountFetch {
        account: account.clone(),
        balances: true,
        transactions: Some(DateRange { from, to: None }),
        holdings: false,
        pending_list: true,
        depot_movements: None,
    }
}

/// The transactions of `account` from `from` on.
fn transactions_of(account: &AccountRef, from: Date) -> AccountFetch {
    AccountFetch { balances: false, ..fetch_of(account, from) }
}

/// Sets up the mock bank's login the way the assistant does; returns it
/// and its account.
fn set_up(app: &mut App) -> (LoginInfo, RemoteAccount) {
    let created = app.create();
    let activated = app
        .login(&[fixtures::PIN, fixtures::TAN], SetupRequest::ActivateLogin { connection: connection(&created) })
        .unwrap();
    let login = match activated.status {
        LoginStatus::ChooseTanMethod => app.login(&[], select(&activated, None)).unwrap(),
        _ => activated,
    };
    assert_eq!(login.status, LoginStatus::Ready);
    let accounts = app.accounts(&connection(&login)).unwrap();
    let account = accounts.into_iter().next().expect("the mock bank's account");
    (login, account)
}

fn camt_statement() -> MockStatement {
    let document = include_bytes!("fixtures/statement.camt.xml").to_vec();
    MockStatement::camt(fixtures::iban(fixtures::IBAN), fixtures::camt_052(), vec![document])
}

fn bank() -> Scenario {
    let balance = MockBalance::new(fixtures::iban(fixtures::IBAN), fixtures::euros(12_345), fixtures::date(1, 5))
        .available(fixtures::euros(50_000));
    Scenario::new().balance(balance).statement(camt_statement())
}

// -- Setup -------------------------------------------------------------------

#[test]
fn a_whole_setup_leads_to_the_accounts_and_two_syncs() {
    let mock = MockBank::new(bank());
    let mut app = App::new(&mock);

    let created = app.create();
    assert_eq!((created.status, created.tan_methods.len()), (LoginStatus::Synchronize, 0));
    assert!(app.state.is_some(), "the new login's record");
    assert!(app.prompts.is_empty() && mock.ledger().messages().is_empty(), "offline");

    let (login, account) = set_up(&mut app);
    let chosen = login.kind.fints().unwrap();
    assert_eq!(chosen.tan_method.as_ref().map(|method| method.function), Some(u32::from(fixtures::TAN_METHOD)));
    assert_eq!(account.reference.iban.as_deref(), Some(fixtures::IBAN));
    assert_eq!(account.owner.as_deref(), Some(fixtures::HOLDER));
    let report = app.report.clone().expect("a report on the login's accounts");
    assert_eq!(report.accounts[0].account.iban.as_deref(), Some(fixtures::IBAN));
    assert_eq!(report.accounts[0].services.balance, Availability::Offered);

    let first = app.fetch(&connection(&login), vec![fetch_of(&account.reference, day(1, 1))]);
    let data = first[0].as_ref().unwrap();
    assert_eq!(data.booked_balance.map(|balance| balance.amount), Some(eur(12_345)));
    assert_eq!(data.available_balance.map(|balance| balance.amount), Some(eur(50_000)));
    assert_eq!(data.transactions.as_ref().map(Vec::len), Some(4), "one debit, two batch parts, one pending");
    assert!(!data.incomplete);
    assert!(data.read_range.is_some_and(|read| read.from >= day(1, 1)));

    let second = app.fetch(&connection(&login), vec![fetch_of(&account.reference, day(1, 1))]);
    assert!(second[0].is_ok());
    assert_eq!((app.secret_prompts(), app.tan_prompts()), (1, 0), "the PIN once, no TAN");
}

/// What else a bank says with the balance, and the limits it names in its
/// parameters.
#[test]
fn a_balance_comes_with_all_the_bank_says_about_the_account() {
    let exact = |value: &str| Some(ExactAmount { value: value.parse().unwrap(), currency: Currency::EUR });
    let time = |hour, minute| kontofux_fints_banking::Time::new(hour, minute, 0).unwrap();
    let at = |day, seconds| Some(Moment { date: day, time: TimeOfDay::new(seconds, None).ok() });
    let balance = MockBalance::new(fixtures::iban(fixtures::IBAN), fixtures::euros(12_345), fixtures::date(1, 5))
        .time(time(8, 15))
        .pending(fixtures::euros(-4_500))
        .credit_line(fixtures::euros(200_000))
        .available(fixtures::euros(0))
        .used(fixtures::euros(10_000))
        .overdraft(fixtures::euros(2_500))
        .booked_at(fixtures::date(1, 4), Some(time(23, 30)))
        .due_date(fixtures::date(2, 1))
        .seizable(fixtures::euros(150_000));
    let account = MockAccount::new(fixtures::iban(fixtures::IBAN), fixtures::HOLDER)
        .product_name("Girokonto Komfort")
        .transaction_limit(Transaction::CreditTransfer, AccountLimitKind::Day, fixtures::euros(500_000));
    let mock = MockBank::new(Scenario::new().accounts(vec![account]).balance(balance).statement(camt_statement()));
    let mut app = App::new(&mock);
    let (login, account) = set_up(&mut app);

    let fetched = app.fetch(&connection(&login), vec![fetch_of(&account.reference, day(1, 1))]);

    let details = &fetched[0].as_ref().unwrap().balance_details;
    assert_eq!(details.get(keys::BALANCE_AT), at(day(1, 5), 29_700));
    assert_eq!(details.get(keys::PENDING_BALANCE), exact("-45"));
    assert_eq!(details.get(keys::PENDING_AT), at(day(1, 5), 29_700));
    assert_eq!(details.get(keys::CREDIT_LINE), exact("2000"));
    assert_eq!(details.get(keys::USED_AMOUNT), exact("100"));
    assert_eq!(details.get(keys::OVERDRAFT), exact("25"));
    assert_eq!(details.get(keys::BOOKED_AT), at(day(1, 4), 84_600));
    assert_eq!(details.get(keys::DUE_DATE), Some(day(2, 1)));
    assert!(details.text(keys::PRODUCT_NAME).is_some());
    let [limit] = details.records(keys::ACCOUNT_LIMITS) else { panic!("{details:?}") };
    assert_eq!((limit.get(keys::LIMIT_KIND), limit.get(keys::LIMITED_ORDERS)), (Some(2), Some(1)));
    assert_eq!(limit.get(keys::AMOUNT), exact("5000"));
}

/// Zeros, and the booked balance sent again as the pending one, say nothing.
#[test]
fn what_says_nothing_about_the_account_is_left_out() {
    let balance = MockBalance::new(fixtures::iban(fixtures::IBAN), fixtures::euros(12_345), fixtures::date(1, 5))
        .pending(fixtures::euros(12_345))
        .credit_line(fixtures::euros(0))
        .used(fixtures::euros(0));
    let mock = MockBank::new(Scenario::new().balance(balance).statement(camt_statement()));
    let mut app = App::new(&mock);
    let (login, account) = set_up(&mut app);
    let fetched = app.fetch(&connection(&login), vec![fetch_of(&account.reference, day(1, 1))]);
    let mut details = fetched[0].as_ref().unwrap().balance_details.edit();
    details.remove(keys::PRODUCT_NAME.number());
    details.remove(keys::BOOKED_AT.number());
    let mut expected = BankExtras::builder();
    expected.put(keys::BALANCE_AT, Moment { date: day(1, 5), time: None });
    assert_eq!(details.build(), expected.build());
}

#[test]
fn a_bank_that_wants_a_tan_method_first_is_synchronised_again_after_the_choice() {
    // Sparkassen: 9075 until a method is chosen, 3920 names them
    // [PINTAN B.4.3.1].
    let methods = vec![
        MockTanMethod::two_step(fixtures::tan_method(), "chipTAN optisch"),
        MockTanMethod::decoupled(fixtures::decoupled_method(), "pushTAN 2.0"),
    ];
    let mock = MockBank::new(bank().tan_methods(methods).login_sca(Sca::Required));
    let mut app = App::new(&mock);
    let created = app.create();

    let activated =
        app.login(&[fixtures::PIN], SetupRequest::ActivateLogin { connection: connection(&created) }).unwrap();
    assert_eq!(activated.status, LoginStatus::ChooseTanMethod, "a status, not an error");
    assert_eq!(activated.tan_methods.len(), 2);
    let chosen = app.login(&[], select(&activated, None)).unwrap();
    assert_eq!(chosen.status, LoginStatus::Ready);
    let issued = mock.ledger().system_ids_issued();

    let accounts = app.setup(
        &[fixtures::PIN, fixtures::TAN, fixtures::TAN],
        SetupRequest::RefreshAccounts { connection: connection(&chosen) },
    );

    assert!(matches!(accounts, Ok(SetupResponse::Accounts(ref listed)) if !listed.is_empty()), "{accounts:?}");
    assert_eq!(mock.ledger().system_ids_issued(), issued + 1, "synchronised first");
    assert_eq!(app.secret_prompts(), 1, "one PIN for the synchronisation and the login");
}

#[test]
fn a_method_that_needs_a_medium_lists_the_media_to_choose_from() {
    let method = MockTanMethod::two_step(fixtures::tan_method(), "pushTAN").medium_required();
    let media = vec![MockTanMedium::inactive(fixtures::tan_medium()), MockTanMedium::active(fixtures::tan_medium())];
    let mock = MockBank::new(bank().tan_method(method).tan_media(media).login_sca(Sca::Required));
    let mut app = App::new(&mock);
    let created = app.create();

    let activated =
        app.login(&[fixtures::PIN], SetupRequest::ActivateLogin { connection: connection(&created) }).unwrap();
    assert_eq!(activated.status, LoginStatus::ChooseTanMedium, "the only method is chosen, its medium isn't");
    assert!(activated.tan_methods[0].medium_required);

    let listed = app.setup(&[fixtures::PIN], SetupRequest::ListTanMedia { connection: connection(&activated) });
    let Ok(SetupResponse::TanMedia(media)) = listed else { panic!("{listed:?}") };
    assert!(media.contains(&TanMediumInfo { name: fixtures::TAN_MEDIUM.into(), active: true }), "{media:?}");

    let chosen = app.login(&[], select(&activated, Some(fixtures::TAN_MEDIUM))).unwrap();
    assert_eq!(chosen.status, LoginStatus::Ready);
    let settings = chosen.kind.fints().unwrap();
    assert_eq!(settings.tan_medium.as_deref(), Some(fixtures::TAN_MEDIUM));
    let accounts = app.setup(
        &[fixtures::PIN, fixtures::TAN, fixtures::TAN],
        SetupRequest::RefreshAccounts { connection: connection(&chosen) },
    );
    assert!(matches!(accounts, Ok(SetupResponse::Accounts(_))), "{accounts:?}");
    assert!(mock.ledger().tan_media_named().contains(&fixtures::tan_medium()), "the medium is named to the bank");
}

#[test]
fn a_refused_system_id_is_replaced_once_and_the_sync_goes_on() {
    // Sparkassen: 9391 "Neue Kundensystem-ID holen".
    let hkidn = Target::Segment(SegmentId::from_static("HKIDN"));
    let refusal =
        [Reshape::MessageCode(ReturnCode::DIALOG_ABORTED), Reshape::add(hkidn, ReturnCode::NEW_SYSTEM_ID_REQUIRED)];
    let mock = MockBank::new(bank().reshape(At::Login, refusal));
    let mut app = App::new(&mock);

    // The first login (listing the accounts) is refused.
    let (login, account) = set_up(&mut app);
    assert_eq!(mock.ledger().system_ids_issued(), 2, "the setup's and one replacement");
    let results = app.fetch(&connection(&login), vec![fetch_of(&account.reference, day(1, 1))]);

    assert!(results[0].is_ok(), "{results:?}");
    assert_eq!(mock.ledger().system_ids_issued(), 2, "kept since");
}

#[test]
fn without_a_product_registration_nothing_is_created_and_nothing_sent() {
    let mock = MockBank::new(bank());
    let mut backend = FintsBackend::new(UnregisteredConnector(mock.clone()));
    let create =
        SetupRequest::CreateLogin { name: "Bank".into(), kind: ConnectionKind::FinTsPinTan(settings()), login: None };
    let op = Operation::for_client(backend.id(), Box::new(ScriptedInteraction::new()), None, client());

    let refused = backend.setup(&op, &create).unwrap_err();

    assert_eq!(refused.kind, BankErrorKind::ProductNotRegistered);
    assert!(op.backend_state().is_none(), "no login's record");
    assert!(mock.ledger().messages().is_empty());
}

#[test]
fn without_a_product_registration_an_existing_login_contacts_no_bank() {
    let mock = MockBank::new(bank());
    let mut app = App::new(&mock);
    let (login, _) = set_up(&mut app);
    let sent = mock.ledger().messages().len();
    let mut unregistered = FintsBackend::new(UnregisteredConnector(mock.clone()));
    let script = ScriptedInteraction::new();
    script.answer(Answer::Secret(Secret::new(fixtures::PIN.into())));
    let op = Operation::for_client(unregistered.id(), Box::new(script), app.state.clone(), client());

    let refused = unregistered.setup(&op, &SetupRequest::ActivateLogin { connection: connection(&login) }).unwrap_err();

    assert_eq!(refused.kind, BankErrorKind::ProductNotRegistered);
    assert_eq!(mock.ledger().messages().len(), sent);
}

#[test]
fn reading_a_login_needs_no_bank() {
    let mock = MockBank::new(bank());
    let mut app = App::new(&mock);
    let (login, _) = set_up(&mut app);
    let sent = mock.ledger().messages().len();

    let read = app.login(&[], SetupRequest::ReadLogin { connection: connection(&login) }).unwrap();

    assert_eq!((read.status, read.tan_methods.len()), (LoginStatus::Ready, 1));
    assert_eq!(mock.ledger().messages().len(), sent);
    assert!(app.prompts.is_empty());
}

// -- PIN -----------------------------------------------------------------------

#[test]
fn a_wrong_pin_fails_the_sync_and_is_reported_refused() {
    let mock = MockBank::new(bank());
    let mut app = App::new(&mock);
    let (login, account) = set_up(&mut app);
    let request = FetchRequest {
        held_orders: vec![],
        instant_orders: vec![],
        accounts: vec![fetch_of(&account.reference, day(1, 1))],
        movements_without_tan: false,
        statements: vec![],
    };

    let result = app.run(&["99999"], |backend, op| backend.fetch_account_data(op, &connection(&login), &request));

    assert_eq!(result.unwrap_err().kind, BankErrorKind::BadCredentials);
    let verdicts: Vec<bool> = app
        .events
        .iter()
        .filter_map(|event| if let Event::PinChecked { accepted, .. } = event { Some(*accepted) } else { None })
        .collect();
    assert_eq!(verdicts, [false], "so the app forgets a remembered PIN");
}

// -- Reading -------------------------------------------------------------------

fn transaction<'a>(data: &'a AccountData, purpose: &str) -> &'a RemoteTransaction {
    let transactions = data.transactions.as_deref().unwrap_or_default();
    transactions
        .iter()
        .find(|transaction| transaction.purpose.contains(purpose))
        .unwrap_or_else(|| panic!("{purpose}: {transactions:#?}"))
}

#[test]
fn camt_bookings_become_the_apps_transactions_field_by_field() {
    let mock = MockBank::new(bank());
    let mut app = App::new(&mock);
    let (login, account) = set_up(&mut app);

    let results = app.fetch(&connection(&login), vec![fetch_of(&account.reference, day(1, 1))]);

    let data = results[0].as_ref().unwrap();
    let debit = transaction(data, "Strom Januar");
    assert_eq!(debit.purpose, "Strom Januar\nKunde 4711");
    assert_eq!((debit.amount, debit.status.is_booked()), (eur(-4_200), true));
    assert_eq!((debit.booking_date, debit.value_date), (day(1, 2), Some(day(1, 3))));
    assert_eq!(debit.counterparty_name.as_deref(), Some("Stadtwerke Musterstadt"));
    assert_eq!(debit.counterparty_iban.as_deref(), Some(fixtures::PAYEE_IBAN));
    assert_eq!(debit.counterparty_bic.as_deref(), Some("BYLADEM1001"));
    assert_eq!(debit.end_to_end_reference.as_deref(), Some("E2E-1"));
    assert_eq!(debit.mandate_reference.as_deref(), Some("MANDATE-1"));
    assert_eq!(debit.purpose_code.as_deref(), Some("GDDS"));
    assert_eq!(debit.booking_key.as_deref(), Some("NDDT"));
    assert_eq!(debit.transaction_code.as_deref(), Some("105"));
    assert_eq!(debit.booking_text.as_deref(), Some("SEPA-LASTSCHRIFT"));
    assert_eq!(debit.bank_ref.as_deref(), Some("BANKREF-1"));

    let parts = [transaction(data, "Teil 1"), transaction(data, "Teil 2")];
    let amounts: Vec<_> = parts.iter().map(|part| part.amount).collect();
    assert_eq!(amounts, [eur(1_000), eur(2_000)], "an itemised batch, part by part");
    let refs: Vec<_> = parts.iter().map(|part| part.bank_ref.as_deref()).collect();
    assert_eq!(refs, [Some("BATCH-1#0"), Some("BATCH-1#1")]);
    assert_eq!(parts[0].counterparty_name.as_deref(), Some("Anna"));
    assert_eq!(parts[0].batch_reference.as_deref(), Some("PMTINF-1"));

    let pending: Vec<_> =
        data.transactions.iter().flatten().filter(|transaction| !transaction.status.is_booked()).collect();
    assert_eq!(pending.len(), 1, "information entries are no transactions");
    assert_eq!((pending[0].amount, pending[0].booking_date), (eur(-500), day(1, 5)), "dated by its value date");
}

/// An MT940 statement with a structured `:86:` field.
const MT940: &[u8] = b":20:STARTUMSE\r\n:25:00000000/0532013000\r\n:28C:1/1\r\n:60F:C260101EUR100,00\r\n\
:61:2601020102D12,50NDDTKREF1//BANKREF-9\r\n\
:86:105?00SEPA-LASTSCHRIFT?109310?20EREF+E2E-9?21SVWZ+Rechnung 9?30BYLADEM1001\r\n\
?31DE84000000009876543210?32Stadtwerke?34997\r\n\
:62F:C260102EUR87,50\r\n-";

#[test]
fn mt940_bookings_become_the_apps_transactions_too() {
    let statement = MockStatement::mt940(fixtures::iban(fixtures::IBAN), vec![MT940.to_vec()]);
    let mock = MockBank::new(Scenario::new().not_offered(Transaction::StatementCamt).statement(statement));
    let mut app = App::new(&mock);
    let (login, account) = set_up(&mut app);

    let results = app.fetch(&connection(&login), vec![transactions_of(&account.reference, day(1, 1))]);

    let data = results[0].as_ref().unwrap();
    let debit = transaction(data, "Rechnung 9");
    assert_eq!((debit.amount, debit.booking_date), (eur(-1_250), day(1, 2)));
    assert_eq!(debit.counterparty_name.as_deref(), Some("Stadtwerke"));
    assert_eq!(debit.counterparty_iban.as_deref(), Some(fixtures::PAYEE_IBAN));
    assert_eq!(debit.end_to_end_reference.as_deref(), Some("E2E-9"));
    assert_eq!(debit.customer_reference.as_deref(), Some("KREF1"));
    assert_eq!((debit.transaction_code.as_deref(), debit.primanota_number.as_deref()), (Some("105"), Some("9310")));
    assert_eq!(debit.text_key_extension.as_deref(), Some("997"));
    assert_eq!(debit.bank_ref.as_deref(), Some("BANKREF-9"));
}

/// One mapping for sync and file import (docs/architecture.md, "File import"): the
/// same bookings give the app the same transactions, and so the same
/// fingerprints, whichever way they arrive.
#[test]
fn a_file_and_a_sync_of_the_same_bookings_give_the_same_transactions() {
    let camt = include_bytes!("fixtures/statement.camt.xml").to_vec();
    let bank_data = include_bytes!("fixtures/bank-data.camt.xml").to_vec();
    let iban = || fixtures::iban(fixtures::IBAN);
    let mt940 = MockStatement::mt940(iban(), vec![MT940.to_vec()]);
    let more = MockStatement::camt(iban(), fixtures::camt_052(), vec![bank_data.clone()]);
    for (scenario, document) in [
        (bank(), camt),
        (Scenario::new().statement(more), bank_data),
        (Scenario::new().not_offered(Transaction::StatementCamt).statement(mt940), MT940.to_vec()),
    ] {
        let mock = MockBank::new(scenario);
        let mut app = App::new(&mock);
        let (login, account) = set_up(&mut app);
        let results = app.fetch(&connection(&login), vec![transactions_of(&account.reference, day(1, 1))]);
        let synced = results[0].as_ref().unwrap();
        assert_eq!(synced.validate(), Ok(()));

        let file = kontofux_banking::ImportFileRequest::statement(None, document);
        let imported = kontofux_banking_fints::import::read_file(&file).unwrap().accounts.remove(0);

        assert!(!synced.transactions.as_ref().unwrap().is_empty());
        assert_eq!(imported.data.transactions, synced.transactions, "what is said beyond the fields included");
        assert_eq!(imported.data.statements, synced.statements);
    }
}

#[test]
fn an_incomplete_statement_is_reported_with_what_was_read() {
    // An amount that is no amount (FMT-2).
    let document = b":20:STARTUMSE\r\n:25:00000000/0532013000\r\n:28C:1\r\n:60F:C260101EUR1,00\r\n\
        :61:2601020102D0,50NTRFNONREF\r\n:61:2601020102DX,YZNTRFNONREF\r\n:62F:C260102EUR0,50\r\n-";
    let statement = MockStatement::mt940(fixtures::iban(fixtures::IBAN), vec![document.to_vec()]);
    let mock = MockBank::new(Scenario::new().not_offered(Transaction::StatementCamt).statement(statement));
    let mut app = App::new(&mock);
    let (login, account) = set_up(&mut app);

    let results = app.fetch(&connection(&login), vec![transactions_of(&account.reference, day(1, 1))]);

    let data = results[0].as_ref().unwrap();
    assert!(data.incomplete, "never passed off as complete");
    assert_eq!(data.transactions.as_ref().map(Vec::len), Some(1), "the entry read");
    assert_eq!(data.skipped_entries, 1, "the entry that couldn't be");
}

#[test]
fn the_banks_retention_shortens_an_old_range_visibly() {
    let mock = MockBank::new(bank());
    let mut app = App::new(&mock);
    let (login, account) = set_up(&mut app);
    let old = Date::new(2000, 1, 1).unwrap();

    let results = app.fetch(&connection(&login), vec![fetch_of(&account.reference, old)]);

    let read = results[0].as_ref().unwrap().read_range.unwrap();
    assert!(read.from > old, "{read:?}");
    assert_eq!(read.to, None, "the bank's today");
}

#[test]
fn what_the_bank_doesnt_offer_is_not_asked_for() {
    let mock = MockBank::new(bank().not_offered(Transaction::Balance));
    let mut app = App::new(&mock);
    let (login, account) = set_up(&mut app);

    let results = app.fetch(&connection(&login), vec![fetch_of(&account.reference, day(1, 1))]);

    let data = results[0].as_ref().unwrap();
    assert_eq!(data.booked_balance, None);
    assert!(data.transactions.is_some(), "the rest is read");
    assert_eq!(mock.ledger().messages().iter().filter(|message| message.contains("HKSAL")).count(), 0);
    let services: AccountServices = app.report.unwrap().accounts[0].services;
    assert_eq!(services.balance, Availability::NotOffered);
}

#[test]
fn an_unknown_account_fails_alone() {
    let mock = MockBank::new(bank());
    let mut app = App::new(&mock);
    let (login, account) = set_up(&mut app);
    let stranger = AccountRef { iban: Some("DE02120300000000202051".into()), ..AccountRef::default() };

    let results =
        app.fetch(&connection(&login), vec![fetch_of(&stranger, day(1, 1)), fetch_of(&account.reference, day(1, 1))]);

    assert_eq!(results[0].as_ref().unwrap_err().kind, BankErrorKind::NotFound);
    assert!(results[1].is_ok());
}

#[test]
fn a_lost_connection_ends_the_sync_for_the_accounts_not_read_yet() {
    let mock = MockBank::new(
        bank().fault(At::Transaction(Transaction::StatementCamt), Fault::ConnectionLost(Delivery::NotSent)),
    );
    let mut app = App::new(&mock);
    let (login, account) = set_up(&mut app);
    let twice = vec![fetch_of(&account.reference, day(1, 1)), fetch_of(&account.reference, day(1, 1))];

    let results = app.fetch(&connection(&login), twice);

    assert_eq!(results[0].as_ref().unwrap_err().kind, BankErrorKind::Network);
    assert_eq!(results[1].as_ref().unwrap_err().kind, BankErrorKind::Network, "not tried in a dialog that's gone");
}

/// A refused TAN is one account's result only, unless the bank closes the
/// dialog with it.
#[test]
fn a_refused_tan_that_closes_the_dialog_ends_the_sync_for_the_accounts_not_read_yet() {
    let refused = Fault::Refused(ReturnCode::new(9941).unwrap());
    let mock = MockBank::new(bank().sca(Transaction::StatementCamt, Sca::Required).fault(At::Authorisation, refused));
    let mut app = App::new(&mock);
    let (login, account) = set_up(&mut app);
    let twice = vec![fetch_of(&account.reference, day(1, 1)), fetch_of(&account.reference, day(1, 1))];

    let results = app.fetch(&connection(&login), twice);

    let error = results[0].as_ref().unwrap_err();
    assert_eq!(error.kind, BankErrorKind::TanRefused);
    assert_eq!(results[1].as_ref().unwrap_err(), error, "not tried in a dialog that's gone");
    assert_eq!(app.tan_prompts(), 1);
}

#[test]
fn a_challenge_an_earlier_operation_left_is_discarded_first() {
    let mock = MockBank::new(bank().sca(Transaction::Balance, Sca::Required));
    let mut app = App::new(&mock);
    let (login, account) = set_up(&mut app);
    // An operation that stopped at a challenge without answering it (the
    // helper was killed): the challenge stays in the record.
    let mut stopped = support::run(&mock, app.state.clone(), Checkpoints::Unavailable);
    let step = stopped.bank.login(&fixtures::credentials()).unwrap();
    support::finish(&mut stopped.bank, step);
    let known = stopped.bank.known_accounts()[0].clone();
    let challenge = stopped.bank.balance(&fixtures::credentials(), &known).unwrap();
    assert!(matches!(challenge, kontofux_fints_banking::Step::Challenge(_)));
    app.state = stopped.op.backend_state();
    assert!(support::run(&mock, app.state.clone(), Checkpoints::Unavailable).bank.pending_challenge().is_some());

    let results = app.fetch(&connection(&login), vec![fetch_of(&account.reference, day(1, 1))]);

    assert!(results[0].is_ok(), "{results:?}");
    let after = support::run(&mock, app.state.clone(), Checkpoints::Unavailable);
    assert!(after.bank.pending_challenge().is_none(), "discarded, and the record says so");
}
