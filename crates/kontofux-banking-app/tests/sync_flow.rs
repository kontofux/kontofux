/* sync_flow.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Balance and transaction sync the way the app runs it: plan from the
//! database, one service session per connection driven through
//! `ClientSession` over a pair of pipes, a fake FinTS-like backend that asks
//! for PIN (and TAN for old transactions), then the results applied to the
//! database account by account. A depot's holdings and movements take the
//! same way.

use std::thread;
use std::time::Duration;

use kontofux_banking::client::{ClientEvent, ClientSession};
use kontofux_banking::framing;
use kontofux_banking::protocol::{ClientMessage, ServiceMessage};
use kontofux_banking::service::{serve, ServiceConfig};
use kontofux_banking::testing::duplex_pipe;
use kontofux_banking::types::{
    MovementDirection, MovementIndicator, RemoteDepotMovements, RemoteHoldings, RemotePosition, RemoteSecurity,
    RemoteSecurityMovement,
};
use kontofux_banking::{
    AccountData, AccountFetchResult, Answer, Balance, BankBackend, BankError, BankErrorKind, Capabilities, ClientInfo,
    ConnectionProtocol, ConnectionRef, FetchRequest, Operation, Prompt, RemoteTransaction, Request, Response, Secret,
    SecretPrompt, SupportedOperations, TanChallenge, TanPrompt,
};
use kontofux_banking_app::sync::{self, AccountFailure, ConnectionPlan, SyncOptions, SyncScope};
use kontofux_core::depot::merge::HoldingsUpdate;
use kontofux_core::{
    AccountType, BackendId, BankAccount, BankExtras, BookingStatus, ConnectionKind, Currency, Database, Date, Decimal,
    FinTsPinTan, FinTsTanMethod, Isin, LinkDecision, Money, PriceUnit, Quantity, QuantityKind, SecurityPrice,
    Timestamp,
};

const PIN: &str = "12345";
const TAN: &str = "987654";
const TODAY: Date = Date::new(2026, 5, 20).unwrap();

fn backend_id() -> BackendId {
    BackendId::new("fakefints").unwrap()
}

fn operations() -> SupportedOperations {
    SupportedOperations {
        balances: true,
        transactions: true,
        holdings: true,
        depot_movements: true,
        ..SupportedOperations::default()
    }
}

/// How many movements the fake depot reports: with their texts more than
/// one frame of them, so they arrive in several.
const DEPOT_MOVEMENTS: usize = 4_500;

fn eur(minor: i64) -> Money {
    Money::from_minor(minor, Currency::EUR)
}

fn day(day: u32) -> Date {
    Date::new(2026, 5, day).unwrap()
}

/// What the bank says about the transaction with `name` beyond its fields.
fn said_about(name: &str) -> BankExtras {
    let mut extras = BankExtras::builder();
    extras.text(kontofux_core::extras::keys::ULTIMATE_PARTY, name);
    extras.build()
}

/// A FinTS-like bank: account "11" works, "12" is refused by the bank, and
/// "13" needs a TAN before its data is sent. Transactions older than 90
/// days need a TAN too. Account "15" is a depot.
struct FakeBackend;

impl FakeBackend {
    fn pin(op: &Operation) -> Result<(), BankError> {
        let prompt =
            SecretPrompt { text: "Enter the PIN".into(), min_len: 5, max_len: 20, numeric: false, login: None };
        let pin = op.ask_secret(prompt).map_err(BankError::from)?;
        if pin.expose() != PIN {
            return Err(BankError::new(BankErrorKind::BadCredentials, "9942").with_bank_message("9942 PIN falsch"));
        }
        Ok(())
    }

    fn tan(op: &Operation, why: &str) -> Result<(), BankError> {
        let prompt = TanPrompt {
            text: why.into(),
            challenge: TanChallenge::Text,
            medium: None,
            payee_check: None,
            min_len: 6,
            max_len: 6,
            numeric: true,
            skippable: false,
        };
        let tan = op.ask_tan(prompt).map_err(BankError::from)?;
        if tan.expose() != TAN {
            return Err(BankError::new(BankErrorKind::Rejected, "9941").with_bank_message("9941 TAN falsch"));
        }
        Ok(())
    }

    fn statement() -> Vec<RemoteTransaction> {
        let entry = |name: &str, minor, status, bank_ref: Option<&str>, date| RemoteTransaction {
            booking_date: date,
            value_date: None,
            amount: eur(minor),
            status,
            counterparty_name: Some(name.into()),
            counterparty_iban: None,
            counterparty_bic: None,
            purpose: format!("{name} purpose"),
            end_to_end_reference: None,
            customer_reference: None,
            mandate_reference: None,
            creditor_id: None,
            purpose_code: None,
            transaction_code: None,
            booking_key: None,
            booking_text: None,
            text_key_extension: None,
            primanota_number: None,
            batch_reference: None,
            return_reason: None,
            bank_ref: bank_ref.map(Into::into),
            external_id: None,
            extras: said_about(name),
        };
        vec![
            entry("Employer", 300_000, BookingStatus::Booked, Some("B1"), day(15)),
            entry("Rent", -90_000, BookingStatus::Booked, None, day(16)),
            entry("Cafe", -420, BookingStatus::Pending, None, day(19)),
        ]
    }

    /// The depot's data: one position, [`DEPOT_MOVEMENTS`] purchases of it.
    fn depot(holdings: bool, movements: Option<kontofux_banking::DateRange>) -> AccountData {
        let security = RemoteSecurity {
            isin: Some(Isin::new("DE0005140008").unwrap()),
            wkn: None,
            name: "Beispiel AG".into(),
            type_code: None,
            extras: kontofux_core::BankExtras::default(),
        };
        let quantity = |units| Quantity { kind: QuantityKind::Units, value: Decimal::new(units, 0).unwrap() };
        let price = SecurityPrice { value: Decimal::new(10, 0).unwrap(), unit: PriceUnit::PerUnit(Currency::EUR) };
        let count = i64::try_from(DEPOT_MOVEMENTS).unwrap();
        let purchase = |n: usize| RemoteSecurityMovement {
            security: security.clone(),
            direction: MovementDirection::Receipt,
            indicator: MovementIndicator::Settlement,
            quantity: quantity(1),
            settlement: Some(eur(-1_000)),
            price: Some(price),
            trade_date: Some(day(1).add_days(-i64::try_from(n % 80).unwrap())),
            settlement_date: None,
            reversal: false,
            narrative: format!("Sparplan {n:05} {}", "x".repeat(1_000)),
            extras: kontofux_core::BankExtras::default(),
        };
        AccountData {
            holdings: holdings.then(|| RemoteHoldings {
                as_of: Some(day(19)),
                as_of_minutes: None,
                total_value: Some(eur(count * 1_000)),
                positions: vec![RemotePosition {
                    security: security.clone(),
                    quantity: quantity(count),
                    price: Some(price),
                    price_date: Some(day(19)),
                    market_values: vec![eur(count * 1_000)],
                    cost_price: None,
                    purchase_date: None,
                    extras: kontofux_core::BankExtras::default(),
                }],
                incomplete: false,
                skipped: 0,
                extras: kontofux_core::BankExtras::default(),
            }),
            depot_movements: movements.map(|read_range| RemoteDepotMovements {
                read_range,
                entries: (0..DEPOT_MOVEMENTS).map(purchase).collect(),
                incomplete: false,
                skipped: 0,
                statements: Vec::new(),
            }),
            ..AccountData::default()
        }
    }
}

impl BankBackend for FakeBackend {
    fn id(&self) -> BackendId {
        backend_id()
    }

    fn capabilities(&mut self) -> Result<Capabilities, BankError> {
        Ok(Capabilities {
            backend: backend_id(),
            backend_name: "Fake FinTS".into(),
            components: vec![],
            protocols: vec![ConnectionProtocol::FinTsPinTan],
            verification_of_payee: false,
            operations: operations(),
            tan_kinds: kontofux_banking::SupportedTanKinds::default(),
        })
    }

    fn fetch_account_data(
        &mut self,
        op: &Operation,
        _connection: &ConnectionRef,
        fetch: &FetchRequest,
    ) -> Result<kontofux_banking::FetchedData, BankError> {
        Self::pin(op)?;
        let oldest_without_tan = TODAY.add_days(-89);
        if fetch.accounts.iter().filter_map(|a| a.transactions).any(|range| range.from < oldest_without_tan) {
            Self::tan(op, "Transactions older than 90 days need a TAN")?;
        }
        let mut results = Vec::new();
        let mut interrupted: Option<BankError> = None;
        for account in &fetch.accounts {
            let outcome = if let Some(error) = &interrupted {
                Err(error.clone())
            } else {
                match account.account.backend_ref.as_deref() {
                    Some("12") => Err(BankError::new(BankErrorKind::Rejected, "job rejected")
                        .with_bank_message("9010 Auftrag abgelehnt")),
                    Some("15") => Ok(Self::depot(account.holdings, account.depot_movements)),
                    Some("13") => match Self::tan(op, "Confirm access to the savings account") {
                        Ok(()) => Ok(AccountData::default()),
                        Err(error) => {
                            // Nothing more is sent after a cancelled TAN;
                            // what was fetched so far is still reported.
                            interrupted = Some(error.clone());
                            Err(error)
                        }
                    },
                    _ => Ok(AccountData {
                        booked_balance: Some(Balance { amount: eur(210_000), date: Some(day(19)) }),
                        available_balance: Some(Balance { amount: eur(209_580), date: None }),
                        transactions: account.transactions.map(|_| Self::statement()),
                        read_range: account.transactions,
                        incomplete: false,
                        pending: kontofux_core::PendingReport::WithBooked,
                        pending_list_failure: None,
                        skipped_entries: 0,
                        holdings: None,
                        depot_movements: None,
                        balance_details: kontofux_core::BankExtras::default(),
                        statements: Vec::new(),
                        movements_need_tan: false,
                    }),
                }
            };
            results.push(AccountFetchResult { account: account.account.clone(), outcome });
        }
        Ok(results.into())
    }
}

/// What the "user" does when asked.
enum Reply {
    Answer(Answer),
    CancelOperation,
}

fn user(pin: &'static str, tan: &'static str) -> impl FnMut(&Prompt) -> Reply {
    move |prompt| match prompt {
        Prompt::Secret(_) => Reply::Answer(Answer::Secret(Secret::new(pin.into()))),
        Prompt::Tan(_) => Reply::Answer(Answer::Secret(Secret::new(tan.into()))),
        other => panic!("unexpected prompt {other:?}"),
    }
}

/// Runs `request` in a fresh service session and returns the outcome and
/// the prompts shown.
fn run(request: Request, mut reply: impl FnMut(&Prompt) -> Reply) -> (Result<Response, BankError>, Vec<Prompt>) {
    let (mut client, service) = duplex_pipe().unwrap();
    let config = ServiceConfig {
        handshake_timeout: Duration::from_secs(5),
        prompt_timeout: Duration::from_secs(5),
        ..ServiceConfig::default()
    };
    let thread = thread::spawn(move || {
        let (input, output) = service.into_split();
        serve(FakeBackend, input, output, config)
    });
    let mut session = ClientSession::new();
    framing::write_frame(&mut client, &framing::frame_bytes(&ClientSession::handshake()).unwrap()).unwrap();
    session.receive_handshake(&framing::read_frame(&mut client).unwrap()).unwrap();
    let ready: ServiceMessage = framing::read_message(&mut client).unwrap();
    assert!(matches!(session.receive(ready).unwrap(), ClientEvent::Ready(_)));
    let start = session.start(request, None, vec![], ClientInfo::default()).unwrap();
    framing::write_message(&mut client, &start).unwrap();

    let mut prompts = Vec::new();
    let outcome = loop {
        let message: ServiceMessage = framing::read_message(&mut client).unwrap();
        match session.receive(message).unwrap() {
            ClientEvent::Prompt { id, prompt } => {
                let message = match reply(&prompt) {
                    Reply::Answer(answer) => session.answer(id, answer),
                    Reply::CancelOperation => session.cancel(),
                };
                prompts.push(prompt);
                if let Some(message) = message {
                    framing::write_message(&mut client, &message).unwrap();
                }
            }
            // The app stores what it got and answers.
            ClientEvent::Checkpoint { id, .. } => {
                if let Some(message) = session.checkpoint_done(id, true) {
                    framing::write_message(&mut client, &message).unwrap();
                }
            }
            ClientEvent::Finished { outcome, .. } => break outcome,
            ClientEvent::Event(_) | ClientEvent::PromptClosed(_) | ClientEvent::Received => {}
            ClientEvent::Ready(_) => panic!("second ready"),
        }
    };
    framing::write_message(&mut client, &ClientMessage::Shutdown).unwrap();
    thread.join().unwrap().unwrap();
    (outcome, prompts)
}

/// A database with one connection and accounts linked to the bank's
/// accounts with the given references.
fn database(refs: &[&str]) -> (Database, Vec<u64>) {
    let mut db = Database::default();
    let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: "login".into(),
        customer_id: None,
        tan_method: Some(FinTsTanMethod { function: 942, name: Some("pushTAN 2.0".into()) }),
        tan_medium: None,
    });
    let connection = db.add_bank_connection("Example Bank".into(), kind, backend_id(), Some("1".into()));
    let mut decisions = Vec::new();
    let mut ids = Vec::new();
    for backend_ref in refs {
        let id = db.add_account("Example Bank", format!("Account {backend_ref}"), AccountType::Checking, eur(0));
        let remote = BankAccount {
            backend_ref: Some((*backend_ref).into()),
            currency: Some(Currency::EUR),
            ..BankAccount::default()
        };
        decisions.push((remote, LinkDecision::Link(id)));
        ids.push(id);
    }
    db.link_bank_accounts(connection, &decisions).unwrap();
    (db, ids)
}

fn the_plan(db: &Database, options: SyncOptions) -> ConnectionPlan {
    let mut plans = sync::plan(db, SyncScope::All, options, operations());
    assert_eq!(plans.len(), 1);
    plans.remove(0)
}

fn results(outcome: Result<Response, BankError>) -> Vec<AccountFetchResult> {
    match outcome {
        Ok(Response::AccountData(data)) => data.accounts,
        other => panic!("expected account data, got {other:?}"),
    }
}

/// Syncs everything and applies the results.
fn sync_all(db: &mut Database, options: SyncOptions, reply: impl FnMut(&Prompt) -> Reply) -> Vec<sync::AccountReport> {
    let plan = the_plan(db, options);
    let (outcome, _) = run(plan.request(), reply);
    let outcomes = sync::batches(&plan, results(outcome), Timestamp(1_000), TODAY).unwrap();
    sync::apply(db, outcomes)
}

fn today() -> SyncOptions {
    SyncOptions { today: TODAY, history_from: None }
}

#[test]
fn a_sync_updates_the_working_accounts_and_reports_the_failed_one() {
    let (mut db, ids) = database(&["11", "12"]);

    let reports = sync_all(&mut db, today(), user(PIN, TAN));

    let summary = reports[0].result.as_ref().unwrap();
    assert_eq!(summary.new_transactions, 3);
    for transaction in db.transactions.iter() {
        assert_eq!(transaction.extras, said_about(&transaction.counterparty), "what the bank says is stored with it");
    }
    assert_eq!(db.account(ids[0]).unwrap().balance, eur(210_000));
    assert_eq!(db.account(ids[0]).unwrap().available_balance, Some(eur(209_580)));
    let Err(AccountFailure::Bank(error)) = &reports[1].result else {
        panic!("the refused account must fail");
    };
    assert_eq!(error.kind, BankErrorKind::Rejected);
    assert_eq!(error.bank_message.as_deref(), Some("9010 Auftrag abgelehnt"));
    assert_eq!(db.account_link(ids[1]).unwrap().last_sync, None);

    // Syncing again (the bank sends the same) adds nothing.
    let again = sync_all(&mut db, today(), user(PIN, TAN));
    let summary = again[0].result.as_ref().unwrap();
    assert_eq!((summary.new_transactions, summary.duplicates, summary.updated_pending), (0, 2, 1));
    assert_eq!(db.transactions.len(), 3);
}

#[test]
fn the_first_sync_needs_only_the_pin_but_older_history_needs_a_tan() {
    let (mut db, _) = database(&["11"]);
    let plan = the_plan(&db, today());
    let (outcome, prompts) = run(plan.request(), user(PIN, TAN));
    assert!(outcome.is_ok());
    assert!(matches!(prompts.as_slice(), [Prompt::Secret(_)]), "{prompts:?}");

    let older = SyncOptions { history_from: Some(Date::new(2025, 11, 1).unwrap()), ..today() };
    let plan = the_plan(&db, older);
    let (outcome, prompts) = run(plan.request(), user(PIN, TAN));
    assert!(matches!(prompts.as_slice(), [Prompt::Secret(_), Prompt::Tan(_)]), "{prompts:?}");
    let outcomes = sync::batches(&plan, results(outcome), Timestamp(1), TODAY).unwrap();
    let reports = sync::apply(&mut db, outcomes);
    assert!(reports[0].result.is_ok());
}

#[test]
fn a_wrong_pin_or_tan_changes_nothing() {
    let (db, _) = database(&["11"]);
    let plan = the_plan(&db, today());
    let (outcome, _) = run(plan.request(), user("00000", TAN));
    let error = outcome.unwrap_err();
    assert_eq!(error.kind, BankErrorKind::BadCredentials);
    assert_eq!(error.bank_message.as_deref(), Some("9942 PIN falsch"));

    let older = SyncOptions { history_from: Some(Date::new(2025, 1, 1).unwrap()), ..today() };
    let (outcome, _) = run(the_plan(&db, older).request(), user(PIN, "000000"));
    assert_eq!(outcome.unwrap_err().kind, BankErrorKind::Rejected);
}

#[test]
fn cancelling_at_the_pin_cancels_the_whole_sync() {
    let (db, _) = database(&["11", "12"]);
    let (outcome, prompts) = run(the_plan(&db, today()).request(), |_| Reply::CancelOperation);
    assert_eq!(outcome.unwrap_err().kind, BankErrorKind::Cancelled);
    assert_eq!(prompts.len(), 1);
}

#[test]
fn cancelling_mid_sync_keeps_what_was_already_fetched() {
    let (mut db, ids) = database(&["11", "13", "14"]);
    let mut answered_pin = false;
    let reply = move |prompt: &Prompt| match prompt {
        Prompt::Secret(_) if !answered_pin => {
            answered_pin = true;
            Reply::Answer(Answer::Secret(Secret::new(PIN.into())))
        }
        _ => Reply::CancelOperation,
    };

    let reports = sync_all(&mut db, today(), reply);

    assert!(reports[0].result.is_ok(), "the first account was fetched before the cancel");
    assert_eq!(db.account(ids[0]).unwrap().balance, eur(210_000));
    for report in &reports[1..] {
        assert!(
            matches!(&report.result, Err(AccountFailure::Bank(e)) if e.kind == BankErrorKind::Cancelled),
            "{report:?}"
        );
    }
    assert_eq!(db.account_link(ids[2]).unwrap().last_sync, None);
}

#[test]
fn a_depot_syncs_its_holdings_and_movements_through_the_helper_protocol() {
    let (mut db, ids) = database(&["11", "15"]);
    assert!(db.convert_to_depot(ids[1]));

    let reports = sync_all(&mut db, today(), user(PIN, TAN));

    assert!(reports[0].result.is_ok());
    let summary = reports[1].result.as_ref().unwrap();
    assert_eq!(summary.holdings, HoldingsUpdate::Recorded);
    assert_eq!(summary.new_security_entries, DEPOT_MOVEMENTS, "every movement arrived");
    assert_eq!(db.account(ids[1]).unwrap().balance, eur(i64::try_from(DEPOT_MOVEMENTS).unwrap() * 1_000));
    assert_eq!(db.account_link(ids[1]).unwrap().depot_synced_through, Some(TODAY));
    assert!(db.transactions.iter().all(|transaction| transaction.account_id != ids[1]), "no cash in a depot");

    let again = sync_all(&mut db, today(), user(PIN, TAN));
    assert_eq!(again[1].result.as_ref().unwrap().new_security_entries, 0, "nothing twice");
}
