/* remembered_pin_flow.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A remembered login PIN the way the app handles it: one service session
//! per request over a pair of pipes, driven through `ClientSession`, with a
//! `PinKeeper` deciding which PIN prompts are answered from the stored PIN
//! and what changes in the database. The fake bank checks PINs per login,
//! reports its verdict like the kontofux-fints backend does (once per
//! operation; a wrong PIN ends the operation), and records every PIN it
//! gets, so the tests can tell that a rejected PIN is never sent again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kontofux_banking::client::{ClientEvent, ClientSession};
use kontofux_banking::framing;
use kontofux_banking::protocol::{ClientMessage, ServiceMessage};
use kontofux_banking::service::{serve, ServiceConfig};
use kontofux_banking::testing::duplex_pipe;
use kontofux_banking::{
    Answer, BankBackend, BankError, BankErrorKind, Capabilities, ClientInfo, ConnectionProtocol, ConnectionRef, Event,
    LoginInfo, LoginStatus, Operation, Prompt, Request, Response, Secret, SecretPrompt, SetupRequest, SetupResponse,
    SupportedOperations,
};
use kontofux_banking_app::remembered_pin::{login_outcome, PinKeeper, PinPrompt};
use kontofux_core::{BackendId, ConnectionKind, Database, FinTsPinTan, LoginSecret, PinChange, PinStorage};

fn backend_id() -> BackendId {
    BackendId::new("fakefints").unwrap()
}

/// What the fake bank does after a wrong PIN.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WrongPin {
    /// Reports it and ends the operation.
    Fail,
    /// Says nothing about it and fails as "access blocked".
    Blocked,
}

/// The fake bank: the right PIN per login, and every PIN it received.
struct Bank {
    pins: HashMap<String, String>,
    wrong_pin: WrongPin,
    /// The login whose PIN the next operation asks for, if not the one the
    /// request is about (a backend asking for another login's PIN).
    ask_for: Option<String>,
    /// The shortest PIN the bank's prompt allows.
    min_len: u32,
    received: Vec<(String, String)>,
}

struct FakeBackend {
    bank: Arc<Mutex<Bank>>,
}

impl FakeBackend {
    /// Asks for the PIN of the request's login (or the one the bank is set
    /// to ask for) the way the kontofux-fints adapter does: once per
    /// operation, the login named in the prompt, the verdict reported, a
    /// wrong PIN never tried again.
    fn log_in(&self, op: &Operation, connection: &ConnectionRef) -> Result<(), BankError> {
        let (login, wrong_pin, min_len) = {
            let bank = self.bank.lock().unwrap();
            let login = bank.ask_for.clone().or_else(|| connection.backend_ref.clone()).unwrap();
            (login, bank.wrong_pin, bank.min_len)
        };
        let prompt = SecretPrompt {
            text: format!("Enter the PIN of login {login}"),
            min_len,
            max_len: 20,
            numeric: false,
            login: Some(login.clone()),
        };
        let pin = op.ask_secret(prompt).map_err(BankError::from)?;
        let right = {
            let mut bank = self.bank.lock().unwrap();
            bank.received.push((login.clone(), pin.expose().to_owned()));
            bank.pins.get(&login).map(String::as_str) == Some(pin.expose())
        };
        if right {
            op.emit(Event::PinChecked { login, accepted: true });
            return Ok(());
        }
        match wrong_pin {
            WrongPin::Fail => {
                op.emit(Event::PinChecked { login, accepted: false });
                Err(BankError::new(BankErrorKind::BadCredentials, "9931").with_bank_message("PIN falsch"))
            }
            WrongPin::Blocked => {
                Err(BankError::new(BankErrorKind::AccessBlocked, "3938").with_bank_message("gesperrt"))
            }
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
            operations: SupportedOperations { setup: true, ..SupportedOperations::default() },
            tan_kinds: kontofux_banking::SupportedTanKinds::default(),
        })
    }

    fn setup(&mut self, op: &Operation, request: &SetupRequest) -> Result<SetupResponse, BankError> {
        match request {
            SetupRequest::ActivateLogin { connection } => {
                self.log_in(op, connection)?;
                Ok(SetupResponse::Login(LoginInfo {
                    backend_ref: connection.backend_ref.clone().unwrap(),
                    kind: connection.kind.clone(),
                    tan_methods: vec![],
                    status: LoginStatus::Ready,
                }))
            }
            SetupRequest::RefreshAccounts { connection } => {
                self.log_in(op, connection)?;
                Ok(SetupResponse::Accounts(vec![]))
            }
            _ => Err(BankError::unsupported("this setup step")),
        }
    }
}

fn kind(user: &str) -> ConnectionKind {
    ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: user.into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    })
}

fn connection_ref(login: &str) -> ConnectionRef {
    ConnectionRef { kind: kind(&format!("user{login}")), backend_ref: Some(login.into()) }
}

fn fetch(login: &str) -> Request {
    Request::Setup(SetupRequest::RefreshAccounts { connection: connection_ref(login) })
}

fn secret(text: &str) -> LoginSecret {
    LoginSecret::new(text.into()).unwrap()
}

/// What the user does when asked: the answer and the "Remember PIN" box.
struct Reply {
    answer: Answer,
    remember: bool,
}

fn types(pin: &str, remember: bool) -> Reply {
    Reply { answer: Answer::Secret(Secret::new(pin.into())), remember }
}

/// How the app handled a PIN prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Offered {
    /// Answered from the stored PIN, nobody asked.
    Answered,
    /// Asked with "Remember PIN".
    Ask { remember: bool, stored_rejected: bool },
    /// Asked as an unrelated prompt.
    NotThisLogin,
}

/// One prompt of the operation and how the app handled it.
#[derive(Debug)]
struct Asked {
    prompt: Prompt,
    offered: Offered,
}

struct Run {
    outcome: Result<Response, BankError>,
    asked: Vec<Asked>,
    /// The keeper after the operation (for a login without a connection).
    keeper: Option<PinKeeper>,
    /// The user would be told after the operation that the stored PIN was
    /// rejected.
    told_afterwards: bool,
}

/// The app: a database, the fake bank, and the operation loop of
/// `bank_service` with its PIN handling.
struct App {
    db: Database,
    bank: Arc<Mutex<Bank>>,
}

impl App {
    fn new(pins: &[(&str, &str)]) -> Self {
        let bank = Bank {
            pins: pins.iter().map(|(login, pin)| ((*login).into(), (*pin).into())).collect(),
            wrong_pin: WrongPin::Fail,
            ask_for: None,
            min_len: 4,
            received: Vec::new(),
        };
        Self { db: Database::default(), bank: Arc::new(Mutex::new(bank)) }
    }

    /// Adds a connection for `login` with `pin` remembered (or not).
    fn connection(&mut self, login: &str, pin: Option<&str>) -> u64 {
        let id = self.db.add_bank_connection(
            format!("Bank {login}"),
            connection_ref(login).kind,
            backend_id(),
            Some(login.into()),
        );
        if let Some(pin) = pin {
            self.db.change_pin_storage(id, PinChange::Remember);
            self.db.change_pin_storage(id, PinChange::Accepted(secret(pin)));
        }
        id
    }

    fn pin_of(&self, id: u64) -> PinStorage {
        self.db.bank_connection(id).unwrap().pin.clone()
    }

    fn received(&self) -> Vec<(String, String)> {
        self.bank.lock().unwrap().received.clone()
    }

    fn set_bank(&self, f: impl FnOnce(&mut Bank)) {
        f(&mut self.bank.lock().unwrap());
    }

    /// Runs `request` like the app: the keeper of its connection (from the
    /// database), or `setup_keeper` for a login without a connection.
    fn run(
        &mut self,
        request: Request,
        setup_keeper: Option<PinKeeper>,
        mut user: impl FnMut(&Prompt) -> Reply,
    ) -> Run {
        let found = PinKeeper::for_request(&self.db, &backend_id(), &request);
        let (connection_id, mut keeper) = match found {
            Some((id, keeper)) => (Some(id), Some(keeper)),
            None => (None, setup_keeper),
        };

        let (mut client, service) = duplex_pipe().unwrap();
        let config = ServiceConfig {
            handshake_timeout: Duration::from_secs(5),
            prompt_timeout: Duration::from_secs(5),
            ..ServiceConfig::default()
        };
        let backend = FakeBackend { bank: Arc::clone(&self.bank) };
        let thread = thread::spawn(move || {
            let (input, output) = service.into_split();
            serve(backend, input, output, config)
        });
        let mut session = ClientSession::new();
        framing::write_frame(&mut client, &framing::frame_bytes(&ClientSession::handshake()).unwrap()).unwrap();
        session.receive_handshake(&framing::read_frame(&mut client).unwrap()).unwrap();
        let ready: ServiceMessage = framing::read_message(&mut client).unwrap();
        assert!(matches!(session.receive(ready).unwrap(), ClientEvent::Ready(_)));
        let start = session.start(request, None, vec![], ClientInfo::default()).unwrap();
        framing::write_message(&mut client, &start).unwrap();

        let db = &mut self.db;
        let mut apply = |keeper: &mut PinKeeper| {
            if let Some(id) = connection_id {
                keeper.apply_changes(db, id);
            }
        };
        let mut asked = Vec::new();
        let outcome = loop {
            let message: ServiceMessage = framing::read_message(&mut client).unwrap();
            let event = match session.receive(message) {
                Ok(event) => event,
                // The app stops the helper.
                Err(e) => break Err(BankError::new(BankErrorKind::Protocol, e.to_string())),
            };
            match event {
                ClientEvent::Prompt { id, prompt } => {
                    let action = keeper.as_mut().map_or(PinPrompt::NotThisLogin, |k| k.on_prompt(&prompt));
                    let (answer, offered) = match action {
                        PinPrompt::Answer(answer) => (answer, Offered::Answered),
                        PinPrompt::NotThisLogin => (user(&prompt).answer, Offered::NotThisLogin),
                        PinPrompt::Ask { remember, stored_rejected } => {
                            let reply = user(&prompt);
                            if let Some(keeper) = keeper.as_mut() {
                                keeper.on_answer(&prompt, &reply.answer, reply.remember);
                            }
                            (reply.answer, Offered::Ask { remember, stored_rejected })
                        }
                    };
                    if let Some(keeper) = keeper.as_mut() {
                        apply(keeper);
                    }
                    asked.push(Asked { prompt, offered });
                    if let Some(message) = session.answer(id, answer) {
                        framing::write_message(&mut client, &message).unwrap();
                    }
                }
                ClientEvent::Event(event) => {
                    if let Some(keeper) = keeper.as_mut() {
                        keeper.on_event(&event);
                        apply(keeper);
                    }
                }
                // The app stores what it got and answers.
                ClientEvent::Checkpoint { id, .. } => {
                    if let Some(message) = session.checkpoint_done(id, true) {
                        framing::write_message(&mut client, &message).unwrap();
                    }
                }
                ClientEvent::Finished { outcome, .. } => {
                    if let Some(keeper) = keeper.as_mut() {
                        keeper.finish(login_outcome(&outcome));
                        apply(keeper);
                    }
                    break outcome;
                }
                ClientEvent::PromptClosed(_) | ClientEvent::Received => {}
                ClientEvent::Ready(_) => panic!("second ready"),
            }
        };
        if outcome.as_ref().is_err_and(|e| e.kind == BankErrorKind::Protocol) {
            drop(client);
            let _ = thread.join().unwrap();
        } else {
            framing::write_message(&mut client, &ClientMessage::Shutdown).unwrap();
            thread.join().unwrap().unwrap();
        }
        let told_afterwards = keeper.as_ref().is_some_and(PinKeeper::rejection_untold);
        Run { outcome, asked, keeper: if connection_id.is_some() { None } else { keeper }, told_afterwards }
    }
}

fn nobody(prompt: &Prompt) -> Reply {
    panic!("nobody should be asked, but got {prompt:?}")
}

fn received(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(login, pin)| ((*login).into(), (*pin).into())).collect()
}

#[test]
fn a_remembered_pin_answers_the_prompt_without_asking() {
    let mut app = App::new(&[("1", "1111")]);
    let id = app.connection("1", Some("1111"));

    let run = app.run(fetch("1"), None, nobody);

    assert!(run.outcome.is_ok(), "{:?}", run.outcome);
    let [Asked { prompt: Prompt::Secret(prompt), offered: Offered::Answered }] = run.asked.as_slice() else {
        panic!("{:?}", run.asked)
    };
    assert_eq!(prompt.login.as_deref(), Some("1"));
    assert_eq!(app.received(), received(&[("1", "1111")]));
    assert_eq!(app.pin_of(id).stored(), Some(&secret("1111")));
    assert!(!run.told_afterwards);
}

#[test]
fn without_a_remembered_pin_the_user_is_asked_and_nothing_is_stored() {
    let mut app = App::new(&[("1", "1111")]);
    let id = app.connection("1", None);

    let run = app.run(fetch("1"), None, |_| types("1111", false));

    assert!(run.outcome.is_ok());
    assert!(matches!(
        run.asked.as_slice(),
        [Asked { offered: Offered::Ask { remember: false, stored_rejected: false }, .. }]
    ));
    assert_eq!(app.pin_of(id), PinStorage::Off);
}

#[test]
fn a_pin_the_user_asks_to_remember_is_stored_after_the_bank_accepted_it() {
    let mut app = App::new(&[("1", "1111")]);
    let id = app.connection("1", None);
    // First a wrong PIN: the bank refuses it, the operation ends, nothing
    // is stored.
    let run = app.run(fetch("1"), None, |_| types("0000", true));
    assert_eq!(run.outcome.unwrap_err().kind, BankErrorKind::BadCredentials);
    assert_eq!(app.pin_of(id).stored(), None);

    let run = app.run(fetch("1"), None, |_| types("1111", true));
    assert!(run.outcome.is_ok());
    assert_eq!(app.pin_of(id).stored(), Some(&secret("1111")));

    // The next operation needs nobody.
    app.run(fetch("1"), None, nobody).outcome.unwrap();
    assert_eq!(app.received(), received(&[("1", "0000"), ("1", "1111"), ("1", "1111")]));
}

#[test]
fn a_stored_pin_rejected_with_an_error_is_deleted_and_the_next_operation_asks() {
    for behaviour in [WrongPin::Fail, WrongPin::Blocked] {
        let mut app = App::new(&[("1", "2222")]);
        app.set_bank(|bank| bank.wrong_pin = behaviour);
        let id = app.connection("1", Some("1111"));

        let run = app.run(fetch("1"), None, nobody);

        let error = run.outcome.unwrap_err();
        assert!(matches!(error.kind, BankErrorKind::BadCredentials | BankErrorKind::AccessBlocked));
        assert!(run.told_afterwards, "{behaviour:?}: the user must be told");
        assert_eq!(app.pin_of(id), PinStorage::Pending, "{behaviour:?}");

        // Next time the user is asked; the rejected PIN is not sent again.
        let run = app.run(fetch("1"), None, |_| types("2222", true));
        assert!(run.outcome.is_ok());
        assert_eq!(app.received(), received(&[("1", "1111"), ("1", "2222")]), "{behaviour:?}");
        assert_eq!(app.pin_of(id).stored(), Some(&secret("2222")));
    }
}

#[test]
fn a_stored_pin_that_no_longer_fits_the_banks_rules_is_never_sent() {
    // The bank now requires five characters; the stored PIN has four.
    let mut app = App::new(&[("1", "11111")]);
    app.set_bank(|bank| bank.min_len = 5);
    let id = app.connection("1", Some("1111"));

    let run = app.run(fetch("1"), None, |_| types("11111", true));

    assert!(run.outcome.is_ok(), "{:?}", run.outcome);
    let [Asked { offered, .. }] = run.asked.as_slice() else { panic!("{:?}", run.asked) };
    assert_eq!(*offered, Offered::Ask { remember: true, stored_rejected: true });
    assert_eq!(app.received(), received(&[("1", "11111")]), "the unfit PIN never reached the bank");
    assert_eq!(app.pin_of(id).stored(), Some(&secret("11111")));
}

#[test]
fn unchecking_remember_forgets_the_pin() {
    let mut app = App::new(&[("1", "2222")]);
    let id = app.connection("1", None);
    app.db.change_pin_storage(id, PinChange::Remember);

    let run = app.run(fetch("1"), None, |_| types("2222", false));

    assert!(run.outcome.is_ok());
    assert_eq!(app.pin_of(id), PinStorage::Off);
    let run = app.run(fetch("1"), None, |_| types("2222", false));
    assert!(matches!(run.asked.as_slice(), [Asked { offered: Offered::Ask { remember: false, .. }, .. }]));
}

#[test]
fn a_forgotten_pin_is_not_used_again() {
    let mut app = App::new(&[("1", "1111")]);
    let id = app.connection("1", Some("1111"));
    // "Forget PIN" in the connection's details.
    app.db.change_pin_storage(id, PinChange::Forget);

    let run = app.run(fetch("1"), None, |_| types("1111", false));

    assert!(matches!(run.asked.as_slice(), [Asked { offered: Offered::Ask { remember: false, .. }, .. }]));
    assert_eq!(app.pin_of(id), PinStorage::Off);
}

#[test]
fn another_connections_pin_is_never_used() {
    let mut app = App::new(&[("1", "1111"), ("2", "2222")]);
    app.connection("1", Some("1111"));
    let second = app.connection("2", Some("2222"));
    // An operation of connection 1 in which the backend asks for login 2's
    // PIN: a protocol violation, nobody is asked and no PIN is sent.
    app.set_bank(|bank| bank.ask_for = Some("2".into()));

    let run = app.run(fetch("1"), None, nobody);

    assert_eq!(run.outcome.unwrap_err().kind, BankErrorKind::Protocol);
    assert!(run.asked.is_empty());
    assert_eq!(app.received(), received(&[]));
    // And nothing about connection 2 changed through connection 1's run.
    assert_eq!(app.pin_of(second).stored(), Some(&secret("2222")));
}

#[test]
fn setup_stores_the_pin_only_after_a_successful_activation() {
    let mut app = App::new(&[("5", "5555")]);
    let activate = || Request::Setup(SetupRequest::ActivateLogin { connection: connection_ref("5") });
    app.set_bank(|bank| bank.wrong_pin = WrongPin::Fail);

    // A wrong PIN with "Remember PIN": activation fails, nothing stored.
    let keeper = PinKeeper::new("5".into(), PinStorage::Off);
    let run = app.run(activate(), Some(keeper), |_| types("0000", true));
    assert!(run.outcome.is_err());
    let keeper = run.keeper.unwrap();
    assert_eq!(keeper.storage(), &PinStorage::Pending);

    // The right one: stored once the bank accepted it.
    let run = app.run(activate(), Some(keeper), |prompt| {
        assert!(matches!(prompt, Prompt::Secret(SecretPrompt { login: Some(login), .. }) if login == "5"));
        types("5555", true)
    });
    assert!(matches!(run.outcome, Ok(Response::Setup(SetupResponse::Login(_)))));
    let keeper = run.keeper.unwrap();
    assert_eq!(keeper.storage().stored(), Some(&secret("5555")));

    // The account list needs no second entry.
    let refresh = Request::Setup(SetupRequest::RefreshAccounts { connection: connection_ref("5") });
    let run = app.run(refresh, Some(PinKeeper::new("5".into(), keeper.storage().clone())), nobody);
    assert!(run.outcome.is_ok());

    // The assistant records the connection with the PIN storage it ended
    // with; the next operation uses it.
    let id = app.connection("5", None);
    app.db.bank_connection_mut(id).unwrap().pin = run.keeper.unwrap().storage().clone();
    app.run(fetch("5"), None, nobody).outcome.unwrap();
    assert_eq!(app.received(), received(&[("5", "0000"), ("5", "5555"), ("5", "5555"), ("5", "5555")]));
}

#[test]
fn setup_without_remember_keeps_nothing() {
    let mut app = App::new(&[("5", "5555")]);
    let activate = Request::Setup(SetupRequest::ActivateLogin { connection: connection_ref("5") });
    let run = app.run(activate, Some(PinKeeper::new("5".into(), PinStorage::Off)), |_| types("5555", false));
    assert!(run.outcome.is_ok());
    assert_eq!(run.keeper.unwrap().storage(), &PinStorage::Off);
}
