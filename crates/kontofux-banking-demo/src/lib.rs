/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The offline demo backend: dev mode's bank that answers like one and
//! sends nothing.
//!
//! The bank helper runs it instead of the kontofux-fints backend when the
//! app starts it with `--demo-offline`, which the app does only in dev mode
//! and only for the demo database's connection "Demo Bank (offline)"
//! ([`kontofux_model::offline_demo`]); the helper then has no network at
//! all. It lets transfers, standing orders and their dialogs be tried
//! without a bank:
//!
//! - every request that would talk to the bank asks for the PIN (any PIN
//!   is accepted);
//! - balances and transactions: nothing new; electronic statements: none;
//! - orders are prepared like a bank would check them (the account is the
//!   login's, dates within the SEPA limits) and, when sent, go through
//!   Verification of Payee ([`payee`]: a built-in table of the demo data's
//!   holders), then a TAN (any six digits, `000000` refused) or, from
//!   [`orders::APPROVAL_FROM`] on, an approval on "another device" that
//!   arrives by itself after a short pause;
//! - the main account lists one standing order (the demo data's rent),
//!   so changing, suspending and deleting one can be tried;
//! - it also lists direct debits, so returning one can be tried;
//! - the login trusts two payees, so adding, changing and removing one can be
//!   tried. The list needs a TAN of its own, also where it is read again before
//!   a change or removal.
//!
//! Nothing is stored (no backend state, no record of orders) and nothing
//! leaves the process: an accepted order changes nothing, anywhere. The
//! backend serves only the demo connection ([`serves`]): a real connection
//! that reached it by mistake gets an error, never a made-up result.

#![forbid(unsafe_code)]

pub mod orders;
pub mod payee;

use kontofux_banking::types::{
    AccountFetchResult, AccountRef, AccountServicesReport, AccountStatements, AccountStatementsResult, Capabilities,
    ConnectionProtocol, ConnectionRef, FetchRequest, FetchedData, LoginReport, StatementsRequest, SupportedOperations,
    SupportedTanKinds, SyncStatements, SyncStatementsResult,
};
use kontofux_banking::{
    AccountData, AccountHeldOrders, BankBackend, BankError, BankErrorKind, Event, HeldListing, HeldOrdersFetch,
    InstantAnswer, InstantOutcome, LoginInfo, LoginStatus, Operation, OrderRequest, OrderResult, PreparedOrder,
    Progress, RemoteAccount, SecretPrompt, SetupRequest, SetupResponse, SyncHeldOrders, TanMethodInfo, TrustedPayees,
};
use kontofux_model::offline_demo::{self, DemoAccount};
use kontofux_model::{
    AccountServices, Availability, BackendId, BankExtras, BankService, Currency, Date, InstantStatus,
    ListedExemptionOrder, ListedStandingOrder, ListedTransfer, MoreServices, ReturnableDebit, TrustedPayeeParts,
};

/// What the capabilities call the backend.
pub const BACKEND_NAME: &str = "Demo bank (offline, sends nothing)";

/// The offline demo backend (see the crate documentation).
pub struct DemoBackend {
    today: Date,
}

impl DemoBackend {
    /// The backend with today's date, which it checks execution dates
    /// against: the local one, as in the app's forms.
    pub fn on(today: Date) -> Self {
        Self { today }
    }
}

/// Whether the backend serves `connection`: only the demo connection's
/// login. Anything else fails before anything is asked or answered.
pub fn serves(connection: &ConnectionRef) -> Result<(), BankError> {
    if offline_demo::is_demo_connection(&connection.kind)
        && connection.backend_ref.as_deref() == Some(offline_demo::LOGIN)
    {
        Ok(())
    } else {
        Err(BankError::new(BankErrorKind::NotFound, "the offline demo backend serves only the demo connection"))
    }
}

/// The demo login's account `account` names (by its IBAN).
fn demo_account(account: &AccountRef) -> Result<&'static DemoAccount, BankError> {
    account
        .iban
        .as_deref()
        .and_then(offline_demo::account)
        .ok_or_else(|| BankError::new(BankErrorKind::NotFound, "not an account of the demo login"))
}

/// Asks for the demo login's PIN, as a bank does once per dialog; any PIN
/// is accepted (and said to be, so "Remember PIN" can be tried).
fn log_in(op: &Operation) -> Result<(), BankError> {
    op.ask_secret(SecretPrompt {
        text: "Demo bank (offline): any PIN is accepted.".into(),
        min_len: 1,
        max_len: 20,
        numeric: false,
        login: Some(offline_demo::LOGIN.into()),
    })?;
    op.emit(Event::PinChecked { login: offline_demo::LOGIN.into(), accepted: true });
    Ok(())
}

/// The demo login as the setup sees it: set up, with the demo TAN method.
fn login_info(connection: &ConnectionRef) -> LoginInfo {
    LoginInfo {
        backend_ref: offline_demo::LOGIN.into(),
        kind: connection.kind.clone(),
        tan_methods: vec![TanMethodInfo {
            function: offline_demo::TAN_METHOD,
            name: Some(offline_demo::TAN_METHOD_NAME.into()),
            medium_required: false,
        }],
        status: LoginStatus::Ready,
    }
}

/// The demo login's accounts as the bank lists them.
fn remote_accounts() -> Vec<RemoteAccount> {
    offline_demo::ACCOUNTS
        .iter()
        .map(|account| RemoteAccount {
            reference: AccountRef {
                iban: Some(account.iban.into()),
                bank_code: Some(offline_demo::BANK_CODE.into()),
                ..AccountRef::default()
            },
            name: Some(account.product.into()),
            owner: Some(account.owner.into()),
            bic: Some(offline_demo::BIC.into()),
            currency: Some(Currency::EUR),
            account_type: Some(account.account_type),
        })
        .collect()
}

/// The backend's reference of the standing order it lists.
pub(crate) const RENT_ORDER: &str = "rent";

/// The standing orders the bank holds for `account`: the main account's
/// rent (as the demo data books it), executed next on the 3rd after
/// `today`.
pub(crate) fn standing_orders(account: &DemoAccount, today: Date) -> Vec<ListedStandingOrder> {
    if account.iban != offline_demo::ACCOUNTS[0].iban {
        return Vec::new();
    }
    let (payment, schedule) = offline_demo::rent_order(today);
    vec![ListedStandingOrder {
        payment,
        schedule,
        suspension: None,
        change: Availability::Offered,
        suspend: Availability::Offered,
        delete: Availability::Offered,
        backend_ref: Some(RENT_ORDER.into()),
        extras: BankExtras::default(),
    }]
}

/// The direct debits the bank lists for `account`: the main account's.
pub(crate) fn returnable_debits(account: &DemoAccount, today: Date) -> Vec<ReturnableDebit> {
    if account.iban == offline_demo::ACCOUNTS[0].iban {
        offline_demo::returnable_debits(today)
    } else {
        Vec::new()
    }
}

/// The lists of the orders the bank holds that a sync asks for: the standing
/// orders without the references a request of the user brings, and no
/// transfers on a later date.
fn held_orders(op: &Operation, index: u32, asked: &HeldOrdersFetch, today: Date) -> AccountHeldOrders {
    let account = demo_account(&asked.account);
    AccountHeldOrders {
        account: asked.account.clone(),
        standing_orders: asked.standing_orders.then(|| {
            op.emit(Event::Progress(Progress::StandingOrders { account: index }));
            match &account {
                Ok(account) => {
                    let unnamed = |order| ListedStandingOrder { backend_ref: None, ..order };
                    let orders = standing_orders(account, today).into_iter().map(unnamed).collect();
                    SyncHeldOrders::Read(HeldListing::all(orders))
                }
                Err(error) => SyncHeldOrders::failed(error.clone()),
            }
        }),
        scheduled_transfers: asked.scheduled_transfers.then(|| {
            op.emit(Event::Progress(Progress::ScheduledTransfers { account: index }));
            match &account {
                Ok(_) => SyncHeldOrders::Read(HeldListing::all(Vec::new())),
                Err(error) => SyncHeldOrders::failed(error.clone()),
            }
        }),
    }
}

impl BankBackend for DemoBackend {
    fn id(&self) -> BackendId {
        // A constant that follows the rules of a backend id (tested).
        BackendId::new(offline_demo::BACKEND_ID).unwrap_or_else(|_| unreachable!("a valid backend id"))
    }

    fn capabilities(&mut self) -> Result<Capabilities, BankError> {
        Ok(Capabilities {
            backend: self.id(),
            backend_name: BACKEND_NAME.into(),
            components: Vec::new(),
            protocols: vec![ConnectionProtocol::FinTsPinTan],
            verification_of_payee: true,
            operations: SupportedOperations {
                setup: true,
                balances: true,
                transactions: true,
                statements: true,
                holdings: false,
                depot_movements: false,
                import_files: false,
                transfers: true,
                instant_transfers: true,
                dated_transfers: true,
                standing_orders: true,
                standing_order_changes: true,
                debit_returns: true,
                trusted_payees: true,
                exemption_orders: true,
            },
            tan_kinds: SupportedTanKinds { text: true, decoupled: true, ..SupportedTanKinds::default() },
        })
    }

    fn setup(&mut self, op: &Operation, request: &SetupRequest) -> Result<SetupResponse, BankError> {
        match request {
            SetupRequest::LookupBank { .. } | SetupRequest::CreateLogin { .. } => {
                Err(BankError::unsupported("setting up a login with the offline demo bank"))
            }
            SetupRequest::ReadLogin { connection } => {
                serves(connection)?;
                Ok(SetupResponse::Login(login_info(connection)))
            }
            SetupRequest::SelectTanMethod { connection, method, medium } => {
                serves(connection)?;
                if *method != offline_demo::TAN_METHOD || medium.is_some() {
                    return Err(BankError::new(BankErrorKind::InvalidRequest, "not the demo login's TAN method"));
                }
                Ok(SetupResponse::Login(login_info(connection)))
            }
            SetupRequest::ActivateLogin { connection } => {
                serves(connection)?;
                log_in(op)?;
                Ok(SetupResponse::Login(login_info(connection)))
            }
            SetupRequest::ListTanMedia { connection } => {
                serves(connection)?;
                log_in(op)?;
                Ok(SetupResponse::TanMedia(Vec::new()))
            }
            SetupRequest::RefreshAccounts { connection } => {
                serves(connection)?;
                log_in(op)?;
                Ok(SetupResponse::Accounts(remote_accounts()))
            }
        }
    }

    /// Nothing new: no balances, and no transactions in the range asked
    /// for (booked entries are never removed by a sync, so the demo
    /// history stays).
    fn fetch_account_data(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        fetch: &FetchRequest,
    ) -> Result<FetchedData, BankError> {
        serves(connection)?;
        log_in(op)?;
        op.report_login(login_report());
        let accounts = (0..)
            .zip(&fetch.accounts)
            .map(|(index, asked)| {
                op.emit(Event::Progress(Progress::AccountData { account: index }));
                AccountFetchResult {
                    account: asked.account.clone(),
                    outcome: demo_account(&asked.account).map(|_| AccountData {
                        transactions: asked.transactions.map(|_| Vec::new()),
                        read_range: asked.transactions,
                        ..AccountData::default()
                    }),
                }
            })
            .collect();
        let held_orders =
            (0..).zip(&fetch.held_orders).map(|(index, asked)| held_orders(op, index, asked, self.today)).collect();
        let statements = (0..)
            .zip(&fetch.statements)
            .map(|(index, account)| {
                op.emit(Event::Progress(Progress::Statements { account: index }));
                SyncStatementsResult {
                    account: account.clone(),
                    outcome: match demo_account(account) {
                        Ok(_) => SyncStatements::Fetched(AccountStatements::default()),
                        Err(error) => SyncStatements::Failed(error),
                    },
                }
            })
            .collect();
        // Every transfer of the demo bank arrives.
        let instant_orders = fetch
            .instant_orders
            .iter()
            .map(|asked| InstantAnswer {
                order_ref: asked.order_ref,
                outcome: InstantOutcome::Reported { status: InstantStatus::Executed, code: Some(7) },
            })
            .collect();
        Ok(FetchedData { accounts, held_orders, instant_orders, statements })
    }

    fn fetch_statements(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        request: &StatementsRequest,
    ) -> Result<Vec<AccountStatementsResult>, BankError> {
        serves(connection)?;
        log_in(op)?;
        Ok((0..)
            .zip(&request.accounts)
            .map(|(index, account)| {
                op.emit(Event::Progress(Progress::Statements { account: index }));
                AccountStatementsResult {
                    account: account.clone(),
                    outcome: demo_account(account).map(|_| AccountStatements::default()),
                }
            })
            .collect())
    }

    fn prepare_order(
        &mut self,
        _op: &Operation,
        connection: &ConnectionRef,
        order: &OrderRequest,
    ) -> Result<PreparedOrder, BankError> {
        orders::prepare(self.today, connection, order)
    }

    fn submit_order(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        order: &OrderRequest,
        prepared: &PreparedOrder,
    ) -> Result<OrderResult, BankError> {
        Ok(orders::submit(self.today, op, connection, order, prepared))
    }

    fn list_standing_orders(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        account: &AccountRef,
    ) -> Result<HeldListing<ListedStandingOrder>, BankError> {
        serves(connection)?;
        let demo = demo_account(account)?;
        log_in(op)?;
        Ok(HeldListing::all(standing_orders(demo, self.today)))
    }

    fn list_scheduled_transfers(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        account: &AccountRef,
    ) -> Result<HeldListing<ListedTransfer>, BankError> {
        serves(connection)?;
        demo_account(account)?;
        log_in(op)?;
        Ok(HeldListing::all(Vec::new()))
    }

    fn list_returnable_debits(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
        account: &AccountRef,
    ) -> Result<HeldListing<ReturnableDebit>, BankError> {
        serves(connection)?;
        let demo = demo_account(account)?;
        log_in(op)?;
        Ok(HeldListing::all(returnable_debits(demo, self.today)))
    }

    fn list_trusted_payees(&mut self, op: &Operation, connection: &ConnectionRef) -> Result<TrustedPayees, BankError> {
        serves(connection)?;
        log_in(op)?;
        orders::authorize_list(op)?;
        Ok(TrustedPayees {
            listing: HeldListing::all(offline_demo::trusted_payees().into()),
            changeable: Some(CHANGEABLE_PARTS),
        })
    }

    fn list_exemption_orders(
        &mut self,
        op: &Operation,
        connection: &ConnectionRef,
    ) -> Result<HeldListing<ListedExemptionOrder>, BankError> {
        serves(connection)?;
        log_in(op)?;
        orders::authorize_list(op)?;
        Ok(HeldListing::all(offline_demo::exemption_orders(self.today)))
    }
}

/// What of a trusted payee the demo bank lets a change touch: not the account,
/// as some banks do.
pub(crate) const CHANGEABLE_PARTS: TrustedPayeeParts =
    TrustedPayeeParts { entry_name: true, name: true, account: false };

/// What the demo bank offers for its login and accounts, as a real one reports
/// it: what can be tried here, for every account alike.
fn login_report() -> LoginReport {
    use Availability::{NotOffered, Offered};
    let mut more = MoreServices::default();
    for service in [
        BankService::InternalTransfer,
        BankService::InstantTransferStatus,
        BankService::ScheduledTransferList,
        BankService::StandingOrderList,
        BankService::DirectDebitReturn,
        BankService::ReturnableDebits,
    ] {
        more.set(service, Offered, false);
    }
    let services = AccountServices {
        balance: Offered,
        transactions: Offered,
        statements: Offered,
        transfers: Offered,
        instant_transfers: Offered,
        scheduled_transfers: Offered,
        standing_orders: Offered,
        standing_order_changes: Offered,
        standing_order_change_rules: None,
        payee_verification: Offered,
        scheduled_transfer_lead_days: None,
        standing_order_lead_days: None,
        standing_order_dated_changes: None,
        standing_order_dated_deletions: None,
        retention_days: None,
        holdings: NotOffered,
        holdings_tan_required: false,
        depot_movements: NotOffered,
        statements_tan_required: false,
        more,
    };
    let account = |demo: &DemoAccount| AccountServicesReport {
        account: AccountRef { iban: Some(demo.iban.into()), ..AccountRef::default() },
        services,
    };
    let accounts = offline_demo::ACCOUNTS.iter().map(account).collect();
    let mut services = MoreServices::default();
    for service in [
        BankService::TrustedPayeeList,
        BankService::TrustedPayeeAddition,
        BankService::TrustedPayeeChange,
        BankService::TrustedPayeeRemoval,
        BankService::ExemptionOrderList,
        BankService::ExemptionOrderCreation,
        BankService::ExemptionOrderChange,
        BankService::ExemptionOrderRemoval,
    ] {
        services.set(service, Offered, true);
    }
    LoginReport { accounts, services, tracked_orders: Vec::new() }
}

#[cfg(test)]
pub(crate) mod tests {
    use kontofux_banking::testing::ScriptedInteraction;
    use kontofux_banking::{AccountFetch, Answer, DateRange, InstantOrder, Prompt, Secret, Validate};

    use super::*;

    pub(crate) fn today() -> Date {
        Date::new(2026, 12, 10).unwrap()
    }

    pub(crate) fn connection() -> ConnectionRef {
        ConnectionRef { kind: offline_demo::connection_kind(), backend_ref: Some(offline_demo::LOGIN.into()) }
    }

    pub(crate) fn account(index: usize) -> AccountRef {
        AccountRef {
            iban: Some(offline_demo::ACCOUNTS[index].iban.into()),
            bank_code: Some(offline_demo::BANK_CODE.into()),
            ..AccountRef::default()
        }
    }

    pub(crate) fn operation(script: &ScriptedInteraction) -> Operation {
        Operation::new(DemoBackend::on(today()).id(), Box::new(script.clone()), None)
    }

    pub(crate) fn pin() -> Answer {
        Answer::Secret(Secret::new("1234".into()))
    }

    #[test]
    fn it_names_itself_and_claims_what_it_answers() {
        let mut backend = DemoBackend::on(today());
        assert_eq!(backend.id().as_str(), "kontofux-demo");
        let capabilities = backend.capabilities().unwrap();
        assert_eq!(capabilities.backend_name, BACKEND_NAME);
        assert!(capabilities.verification_of_payee && capabilities.operations.transfers);
        assert!(capabilities.components.is_empty(), "no banking library behind it");
        assert!(!capabilities.operations.import_files, "statement files need the real backend");
    }

    #[test]
    fn only_the_demo_connection_is_served() {
        assert_eq!(serves(&connection()), Ok(()));
        let other_login = ConnectionRef { backend_ref: Some("1".into()), ..connection() };
        let mut real = offline_demo::connection_kind();
        real.fints_mut().unwrap().server_url = "https://fints.example.com/".into();
        let real_bank = ConnectionRef { kind: real, ..connection() };
        let mut backend = DemoBackend::on(today());
        for other in [other_login, real_bank] {
            assert_eq!(serves(&other).unwrap_err().kind, BankErrorKind::NotFound);
            let script = ScriptedInteraction::new();
            let fetch = FetchRequest {
                held_orders: vec![],
                instant_orders: vec![],
                accounts: vec![],
                movements_without_tan: false,
                statements: vec![],
            };
            let error = backend.fetch_account_data(&operation(&script), &other, &fetch).unwrap_err();
            assert_eq!(error.kind, BankErrorKind::NotFound);
            assert!(script.prompts().is_empty(), "refused before anything is asked");
        }
    }

    #[test]
    fn a_sync_asks_for_the_pin_and_finds_nothing_new() {
        let script = ScriptedInteraction::new();
        script.answer(pin());
        let range = DateRange { from: Date::new(2026, 11, 1).unwrap(), to: None };
        let asked = |account: AccountRef| AccountFetch {
            account,
            balances: true,
            transactions: Some(range),
            holdings: false,
            pending_list: true,
            depot_movements: None,
        };
        let stranger = AccountRef { iban: Some("DE53123456780000004300".into()), ..AccountRef::default() };
        let fetch = FetchRequest {
            held_orders: vec![],
            instant_orders: vec![],
            accounts: vec![asked(account(0)), asked(stranger)],
            movements_without_tan: false,
            statements: vec![],
        };

        let op = operation(&script);
        let results = DemoBackend::on(today()).fetch_account_data(&op, &connection(), &fetch).unwrap();

        assert!(results.answers(&fetch));
        let report = op.login_report().expect("what the bank offers");
        assert_eq!((report.accounts.len(), report.validate()), (offline_demo::ACCOUNTS.len(), Ok(())));
        let data = results.accounts[0].outcome.as_ref().unwrap();
        assert_eq!((data.transactions.as_deref(), data.read_range), (Some(&[][..]), Some(range)));
        assert_eq!(data.booked_balance, None);
        assert_eq!(results.accounts[1].outcome.as_ref().unwrap_err().kind, BankErrorKind::NotFound);
        let prompts = script.prompts();
        assert!(matches!(&prompts[..], [Prompt::Secret(p)] if p.login.as_deref() == Some("demo")), "{prompts:?}");
        let events = [
            Event::PinChecked { login: "demo".into(), accepted: true },
            Event::Progress(Progress::AccountData { account: 0 }),
            Event::Progress(Progress::AccountData { account: 1 }),
        ];
        assert_eq!(script.events(), events);
    }

    #[test]
    fn declining_the_pin_cancels() {
        let script = ScriptedInteraction::new();
        script.answer(Answer::Cancel);
        let request = StatementsRequest { accounts: vec![account(2)] };
        let error = DemoBackend::on(today()).fetch_statements(&operation(&script), &connection(), &request);
        assert_eq!(error.unwrap_err().kind, BankErrorKind::Cancelled);
    }

    #[test]
    fn the_setup_lists_the_demo_accounts_and_its_tan_method() {
        let mut backend = DemoBackend::on(today());
        let script = ScriptedInteraction::new();
        script.answer(pin());
        let refresh = SetupRequest::RefreshAccounts { connection: connection() };
        let Ok(SetupResponse::Accounts(accounts)) = backend.setup(&operation(&script), &refresh) else {
            panic!("no accounts")
        };
        let ibans: Vec<_> = accounts.iter().filter_map(|a| a.reference.iban.as_deref()).collect();
        assert_eq!(ibans, offline_demo::ACCOUNTS.map(|a| a.iban));

        let read = SetupRequest::ReadLogin { connection: connection() };
        let Ok(SetupResponse::Login(login)) = backend.setup(&operation(&ScriptedInteraction::new()), &read) else {
            panic!("no login")
        };
        assert_eq!((login.status, login.tan_methods[0].function), (LoginStatus::Ready, offline_demo::TAN_METHOD));
        let other = SetupRequest::SelectTanMethod { connection: connection(), method: 921, medium: None };
        assert!(backend.setup(&operation(&ScriptedInteraction::new()), &other).is_err());
        let create =
            SetupRequest::CreateLogin { name: "Demo".into(), kind: offline_demo::connection_kind(), login: None };
        let error = backend.setup(&operation(&ScriptedInteraction::new()), &create).unwrap_err();
        assert_eq!(error.kind, BankErrorKind::Unsupported);
    }

    #[test]
    fn a_sync_brings_the_lists_asked_for_after_the_account_data() {
        let script = ScriptedInteraction::new();
        script.answer(pin());
        let data = AccountFetch {
            account: account(0),
            balances: true,
            transactions: None,
            holdings: false,
            pending_list: false,
            depot_movements: None,
        };
        let stranger = AccountRef { iban: Some("DE53123456780000004300".into()), ..AccountRef::default() };
        let both =
            |account| HeldOrdersFetch { account, standing_orders: true, scheduled_transfers: true, ask_for_tan: false };
        let fetch = FetchRequest {
            accounts: vec![data],
            held_orders: vec![both(account(0)), both(stranger)],
            instant_orders: vec![InstantOrder { order_ref: 7, account: account(0), order_id: "DEMO-7".into() }],
            movements_without_tan: false,
            statements: vec![account(0)],
        };

        let fetched = DemoBackend::on(today()).fetch_account_data(&operation(&script), &connection(), &fetch).unwrap();

        assert!(fetched.answers(&fetch));
        assert_eq!(fetched.validate(), Ok(()), "no reference among them");
        let [own, other] = &fetched.held_orders[..] else { panic!("{fetched:?}") };
        let rent = own.standing_orders.as_ref().and_then(SyncHeldOrders::listing).unwrap();
        assert_eq!((rent.orders.len(), rent.cut_short), (1, false));
        assert_eq!(own.scheduled_transfers, Some(SyncHeldOrders::Read(HeldListing::all(vec![]))));
        assert!(matches!(other.standing_orders, Some(SyncHeldOrders::Failed(_))));
        let arrived = InstantOutcome::Reported { status: InstantStatus::Executed, code: Some(7) };
        assert_eq!(fetched.instant_orders, [InstantAnswer { order_ref: 7, outcome: arrived }]);
        let steps: Vec<_> = script.events().into_iter().filter(|event| matches!(event, Event::Progress(_))).collect();
        let step = |step| Event::Progress(step);
        assert_eq!(
            steps[..3],
            [
                step(Progress::AccountData { account: 0 }),
                step(Progress::StandingOrders { account: 0 }),
                step(Progress::ScheduledTransfers { account: 0 }),
            ]
        );
        assert_eq!(steps.last(), Some(&step(Progress::Statements { account: 0 })));
    }

    #[test]
    fn the_main_account_lists_direct_debits() {
        let mut backend = DemoBackend::on(today());
        let script = ScriptedInteraction::new();
        script.answer(pin());
        script.answer(pin());
        let main = backend.list_returnable_debits(&operation(&script), &connection(), &account(0)).unwrap().orders;
        assert!(main.iter().all(|debit| debit.validate().is_ok()));
        assert_eq!(main.iter().filter(|debit| debit.check_returnable().is_ok()).count(), 2);
        let savings = backend.list_returnable_debits(&operation(&script), &connection(), &account(3)).unwrap();
        assert_eq!(savings, HeldListing::all(vec![]));
        assert_eq!(script.prompts().len(), 2, "each asks for the PIN");
    }

    #[test]
    fn the_login_lists_trusted_payees_with_a_tan() {
        let script = ScriptedInteraction::new();
        script.answer(pin());
        script.answer(kontofux_banking::Answer::Secret(kontofux_banking::Secret::new("222222".into())));
        let payees = DemoBackend::on(today()).list_trusted_payees(&operation(&script), &connection()).unwrap();
        assert_eq!(payees.validate(), Ok(()));
        assert_eq!(payees.listing.orders, offline_demo::trusted_payees());
        assert_eq!(script.prompts().len(), 2);
    }

    #[test]
    fn the_login_lists_exemption_orders_with_a_tan() {
        for today in [today(), Date::new(2028, 2, 29).unwrap(), Date::new(2026, 1, 1).unwrap()] {
            let script = ScriptedInteraction::new();
            script.answer(pin());
            script.answer(Answer::Secret(Secret::new("222222".into())));
            let listing = DemoBackend::on(today).list_exemption_orders(&operation(&script), &connection()).unwrap();
            assert_eq!(listing.validate(), Ok(()));
            let [current, last_year, _] = listing.orders.as_slice() else { panic!("{listing:?}") };
            assert!(listing.orders.iter().all(|order| order.held().is_some()));
            assert!(current.is_latest_in(&listing.orders) && !last_year.is_latest_in(&listing.orders));
            assert_eq!(kontofux_model::listed_times(&listing.orders, &current.held().unwrap()), 2);
            assert_eq!(script.prompts().len(), 2);
        }
    }

    #[test]
    fn the_main_account_holds_the_rent_standing_order() {
        let mut backend = DemoBackend::on(today());
        let script = ScriptedInteraction::new();
        script.answer(pin());
        script.answer(pin());
        let main = backend.list_standing_orders(&operation(&script), &connection(), &account(0)).unwrap().orders;
        let savings = backend.list_standing_orders(&operation(&script), &connection(), &account(3)).unwrap();
        assert_eq!(main.len(), 1);
        assert_eq!(main[0].schedule.first_execution, Date::new(2027, 1, 3), "next on the 3rd");
        assert!(main[0].held().is_some());
        assert_eq!(savings, HeldListing::all(vec![]));
        let next = |today| standing_orders(&offline_demo::ACCOUNTS[0], today)[0].schedule.first_execution;
        assert_eq!(next(Date::new(2026, 1, 2).unwrap()), Date::new(2026, 1, 3));
        assert_eq!(next(Date::new(2026, 1, 31).unwrap()), Date::new(2026, 2, 3));
    }
}
