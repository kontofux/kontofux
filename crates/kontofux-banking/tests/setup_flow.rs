/* setup_flow.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The whole FinTS PIN/TAN setup, the way the app runs it: one service
//! session per request, driven through `ClientSession` over a pair of pipes,
//! against a fake backend that keeps each login in its own backend state and
//! asks for PIN and TAN like a bank would. Then the reported accounts are
//! linked in the database.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kontofux_banking::client::{ClientEvent, ClientSession};
use kontofux_banking::framing;
use kontofux_banking::protocol::ServiceMessage;
use kontofux_banking::service::{serve, ServiceConfig};
use kontofux_banking::testing::duplex_pipe;
use kontofux_banking::{
    AccountRef, Answer, BankBackend, BankDirectoryEntry, BankError, BankErrorKind, Capabilities, ClientInfo,
    ConnectionProtocol, ConnectionRef, LoginInfo, LoginStatus, Operation, Prompt, RemoteAccount, Request, Response,
    Secret, SecretPrompt, SetupRequest, SetupResponse, StateLogin, SupportedOperations, TanChallenge, TanMediumInfo,
    TanMethodInfo, TanPrompt,
};
use kontofux_core::{
    AccountType, BackendId, BackendState, ConnectionKind, Currency, Database, FinTsPinTan, FinTsTanMethod,
    LinkDecision, LinkProposal,
};

const BANK_CODE: &str = "12030000";
const PIN: &str = "12345";
const TAN: &str = "987654";

fn backend_id() -> BackendId {
    BackendId::new("fakefints").unwrap()
}

/// How the fake bank answers the next bank contact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BankBehaviour {
    Normal,
    Unreachable,
    BadCertificate,
    Blocked,
    RefusesEverything,
}

/// The fake bank and what the test observed of it.
struct Bank {
    behaviour: BankBehaviour,
    contacts: usize,
}

/// A FinTS-like backend. The state of a login is one line:
/// `ref;bank_code;user_id;activated;tan_method;medium`.
struct FakeBackend {
    bank: Arc<Mutex<Bank>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StoredLogin {
    backend_ref: String,
    settings: FinTsPinTan,
    activated: bool,
}

fn decode(state: Option<BackendState>) -> Option<StoredLogin> {
    let state = state?;
    let line = String::from_utf8(state.data).unwrap();
    let fields: Vec<&str> = line.split(';').collect();
    assert_eq!(fields[0], state.login, "a state holds its own login");
    Some(StoredLogin {
        backend_ref: fields[0].into(),
        settings: FinTsPinTan {
            bank_code: fields[1].into(),
            bic: None,
            server_url: "https://fints.example.com/".into(),
            user_id: fields[2].into(),
            customer_id: None,
            tan_method: fields[4].parse().ok().map(method),
            tan_medium: (!fields[5].is_empty()).then(|| fields[5].to_owned()),
        },
        activated: fields[3] == "1",
    })
}

fn encode(op: &Operation, login: &StoredLogin) {
    let line = format!(
        "{};{};{};{};{};{}",
        login.backend_ref,
        login.settings.bank_code,
        login.settings.user_id,
        u8::from(login.activated),
        login.settings.tan_method.as_ref().map(|m| m.function.to_string()).unwrap_or_default(),
        login.settings.tan_medium.clone().unwrap_or_default(),
    );
    op.store_state(&login.backend_ref, 1, line.into_bytes());
}

/// The bank's TAN methods by security function.
fn method(function: u32) -> FinTsTanMethod {
    let name = match function {
        942 => Some("pushTAN 2.0".into()),
        912 => Some("chipTAN optisch".into()),
        _ => None,
    };
    FinTsTanMethod { function, name }
}

/// Whether the bank's TAN method `function` needs a TAN medium: chipTAN
/// here, to name the generator.
fn needs_medium(function: u32) -> bool {
    function == 912
}

fn info(login: &StoredLogin) -> LoginInfo {
    let tan_methods = if login.activated {
        [942, 912]
            .map(|function| TanMethodInfo {
                function,
                name: method(function).name,
                medium_required: needs_medium(function),
            })
            .to_vec()
    } else {
        Vec::new()
    };
    let status = match (&login.settings.tan_method, &login.settings.tan_medium) {
        _ if !login.activated => LoginStatus::Synchronize,
        (None, _) => LoginStatus::ChooseTanMethod,
        (Some(method), None) if needs_medium(method.function) => LoginStatus::ChooseTanMedium,
        (Some(_), _) => LoginStatus::Ready,
    };
    LoginInfo {
        backend_ref: login.backend_ref.clone(),
        kind: ConnectionKind::FinTsPinTan(login.settings.clone()),
        tan_methods,
        status,
    }
}

/// The login of `connection`, from the request's state.
fn find(login: Option<StoredLogin>, connection: &ConnectionRef) -> Result<StoredLogin, BankError> {
    login
        .filter(|login| Some(&login.backend_ref) == connection.backend_ref.as_ref())
        .ok_or_else(|| BankError::new(BankErrorKind::NotFound, "no such login"))
}

impl FakeBackend {
    /// One dialog with the bank: PIN, then (for strong authentication) a
    /// TAN, the way a FinTS backend asks through the operation.
    fn contact_bank(&self, op: &Operation) -> Result<(), BankError> {
        let behaviour = {
            let mut bank = self.bank.lock().unwrap();
            bank.contacts += 1;
            bank.behaviour
        };
        match behaviour {
            BankBehaviour::Unreachable => return Err(BankError::new(BankErrorKind::Network, "connection refused")),
            BankBehaviour::BadCertificate => {
                return Err(BankError::new(BankErrorKind::Security, "certificate rejected"))
            }
            _ => {}
        }
        let pin_prompt =
            SecretPrompt { text: "Enter the PIN".into(), min_len: 5, max_len: 20, numeric: false, login: None };
        let pin = op.ask_secret(pin_prompt).map_err(BankError::from)?;
        if behaviour == BankBehaviour::Blocked {
            return Err(
                BankError::new(BankErrorKind::AccessBlocked, "result 9931").with_bank_message("9931 Zugang gesperrt")
            );
        }
        if pin.expose() != PIN {
            return Err(
                BankError::new(BankErrorKind::BadCredentials, "result 9942").with_bank_message("9942 PIN falsch")
            );
        }
        if behaviour == BankBehaviour::RefusesEverything {
            return Err(BankError::new(BankErrorKind::Rejected, "result 9050")
                .with_bank_message("9050 Die Nachricht enthält Fehler"));
        }
        let tan_prompt = TanPrompt {
            text: "Enter the TAN from your app".into(),
            challenge: TanChallenge::Text,
            medium: None,
            payee_check: None,
            min_len: 6,
            max_len: 6,
            numeric: true,
            skippable: false,
        };
        let tan = op.ask_tan(tan_prompt).map_err(BankError::from)?;
        if tan.expose() != TAN {
            return Err(BankError::new(BankErrorKind::Rejected, "result 9941").with_bank_message("9941 TAN falsch"));
        }
        Ok(())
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
        let stored = decode(op.backend_state());
        match request {
            SetupRequest::LookupBank { bank_code, .. } => {
                Ok(SetupResponse::Bank((bank_code == BANK_CODE).then(|| BankDirectoryEntry {
                    name: Some("Example Bank".into()),
                    bic: Some("EXAMDEXXXXX".into()),
                    location: Some("Berlin".into()),
                    server_url: Some("https://fints.example.com/".into()),
                })))
            }
            SetupRequest::ReadLogin { connection } => Ok(SetupResponse::Login(info(&find(stored, connection)?))),
            SetupRequest::ListTanMedia { connection } => {
                find(stored, connection)?;
                self.contact_bank(op)?;
                let medium = |name: &str, active| TanMediumInfo { name: name.into(), active };
                Ok(SetupResponse::TanMedia(vec![medium("Alle Geräte", true), medium("Alte Karte", false)]))
            }
            SetupRequest::CreateLogin { kind: ConnectionKind::FinTsPinTan(settings), .. } => {
                let backend_ref = format!("{}:{}", settings.bank_code, settings.user_id);
                let login = StoredLogin { backend_ref, settings: settings.clone(), activated: false };
                encode(op, &login);
                Ok(SetupResponse::Login(info(&login)))
            }
            SetupRequest::CreateLogin { kind: ConnectionKind::Plugin(_), .. } => {
                Err(BankError::new(BankErrorKind::InvalidRequest, "no FinTS login"))
            }
            SetupRequest::ActivateLogin { connection } => {
                let mut login = find(stored, connection)?;
                // The bank registers the system before asking for the TAN:
                // the state changes even if the TAN step fails.
                login.activated = true;
                encode(op, &login);
                self.contact_bank(op)?;
                Ok(SetupResponse::Login(info(&login)))
            }
            SetupRequest::SelectTanMethod { connection, method, medium } => {
                let mut login = find(stored, connection)?;
                if !info(&login).tan_methods.iter().any(|m| m.function == *method) {
                    return Err(BankError::new(BankErrorKind::InvalidRequest, "TAN method not offered"));
                }
                login.settings.tan_method = Some(self::method(*method));
                login.settings.tan_medium = medium.clone();
                encode(op, &login);
                Ok(SetupResponse::Login(info(&login)))
            }
            SetupRequest::RefreshAccounts { connection } => {
                find(stored, connection)?;
                self.contact_bank(op)?;
                let account = |backend_ref: &str, iban: &str, number: &str, name: &str, account_type| RemoteAccount {
                    reference: AccountRef {
                        backend_ref: Some(backend_ref.into()),
                        iban: Some(iban.into()),
                        account_number: Some(number.into()),
                        sub_account_id: None,
                        bank_code: Some(BANK_CODE.into()),
                    },
                    name: Some(name.into()),
                    owner: Some("Erika Mustermann".into()),
                    bic: Some("EXAMDEXXXXX".into()),
                    currency: Some(Currency::EUR),
                    account_type: Some(account_type),
                };
                Ok(SetupResponse::Accounts(vec![
                    account("11", "DE02120300000000202051", "202051", "Girokonto", AccountType::Checking),
                    account("12", "DE02120300000000202052", "202052", "Tagesgeld", AccountType::Savings),
                ]))
            }
        }
    }
}

/// What the "user" does when asked.
enum Reply {
    Answer(Answer),
    /// Cancels the whole operation instead of answering.
    CancelOperation,
}

/// The outcome of one request, as the app sees it.
struct Run {
    outcome: Result<Response, BankError>,
    state: Option<BackendState>,
    prompts: Vec<Prompt>,
}

/// The app's side: stores the backend states (one per login) and answers
/// prompts.
struct App {
    bank: Arc<Mutex<Bank>>,
    states: Database,
}

impl App {
    fn new() -> Self {
        let bank = Arc::new(Mutex::new(Bank { behaviour: BankBehaviour::Normal, contacts: 0 }));
        Self { bank, states: Database::default() }
    }

    /// The state the app sends with `request`: its login's.
    fn state_for(&self, request: &Request) -> Option<BackendState> {
        match request.state_login() {
            StateLogin::Existing(login) => self.states.backend_state(&backend_id(), login).cloned(),
            StateLogin::None | StateLogin::New => None,
        }
    }

    /// The stored state of the login of `connection`.
    fn state_of(&self, connection: &ConnectionRef) -> Option<BackendState> {
        self.states.backend_state(&backend_id(), connection.backend_ref.as_deref()?).cloned()
    }

    fn set_bank(&self, behaviour: BankBehaviour) {
        self.bank.lock().unwrap().behaviour = behaviour;
    }

    fn contacts(&self) -> usize {
        self.bank.lock().unwrap().contacts
    }

    /// Runs `request` in a fresh service session (like a helper process)
    /// and stores the returned state like the app does.
    fn run(&mut self, request: SetupRequest, mut reply: impl FnMut(&Prompt) -> Reply) -> Run {
        let (mut client, service) = duplex_pipe().unwrap();
        let backend = FakeBackend { bank: Arc::clone(&self.bank) };
        let config = ServiceConfig {
            handshake_timeout: Duration::from_secs(5),
            prompt_timeout: Duration::from_secs(5),
            ..ServiceConfig::default()
        };
        let thread = thread::spawn(move || {
            let (input, output) = service.into_split();
            serve(backend, input, output, config)
        });

        let mut session = ClientSession::new();
        framing::write_frame(&mut client, &framing::frame_bytes(&ClientSession::handshake()).unwrap()).unwrap();
        session.receive_handshake(&framing::read_frame(&mut client).unwrap()).unwrap();
        let ready: ServiceMessage = framing::read_message(&mut client).unwrap();
        assert!(matches!(session.receive(ready).unwrap(), ClientEvent::Ready(id) if id == backend_id()));

        let client_info = ClientInfo { product_version: Some("0.0.1".into()) };
        let request = Request::Setup(request);
        let state = self.state_for(&request);
        let start = session.start(request, state, vec![], client_info).unwrap();
        framing::write_message(&mut client, &start).unwrap();

        let mut prompts = Vec::new();
        let run = loop {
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
                ClientEvent::Finished { outcome, state, .. } => {
                    if let Some(state) = &state {
                        self.states.set_backend_state(state.clone());
                    }
                    break Run { outcome, state, prompts };
                }
                ClientEvent::Checkpoint { .. } => panic!("setup never checkpoints"),
                ClientEvent::Event(_) | ClientEvent::PromptClosed(_) | ClientEvent::Received => {}
                ClientEvent::Ready(_) => panic!("second ready"),
            }
        };
        framing::write_message(&mut client, &kontofux_banking::protocol::ClientMessage::Shutdown).unwrap();
        thread.join().unwrap().unwrap();
        run
    }
}

/// Answers PIN prompts with `pin` and TAN prompts with `tan`.
fn user(pin: &'static str, tan: &'static str) -> impl FnMut(&Prompt) -> Reply {
    move |prompt| match prompt {
        Prompt::Secret(_) => Reply::Answer(Answer::Secret(Secret::new(pin.into()))),
        Prompt::Tan(_) => Reply::Answer(Answer::Secret(Secret::new(tan.into()))),
        other => panic!("unexpected prompt {other:?}"),
    }
}

fn never_asked(prompt: &Prompt) -> Reply {
    panic!("an offline step asked {prompt:?}")
}

fn new_login() -> SetupRequest {
    SetupRequest::CreateLogin {
        name: "Example Bank".into(),
        kind: ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: BANK_CODE.into(),
            bic: Some("EXAMDEXXXXX".into()),
            server_url: "https://fints.example.com/".into(),
            user_id: "login".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        }),
        login: None,
    }
}

fn login_of(run: &Run) -> LoginInfo {
    match &run.outcome {
        Ok(Response::Setup(SetupResponse::Login(login))) => login.clone(),
        other => panic!("expected a login, got {other:?}"),
    }
}

fn connection(login: &LoginInfo) -> ConnectionRef {
    ConnectionRef { kind: login.kind.clone(), backend_ref: Some(login.backend_ref.clone()) }
}

/// Creates a login and returns its connection reference.
fn created(app: &mut App) -> ConnectionRef {
    connection(&login_of(&app.run(new_login(), never_asked)))
}

#[test]
fn the_whole_setup_ends_with_linked_accounts() {
    let mut app = App::new();

    // 1. Look up the bank.
    let lookup = app.run(SetupRequest::LookupBank { country: "de".into(), bank_code: BANK_CODE.into() }, never_asked);
    let Ok(Response::Setup(SetupResponse::Bank(Some(bank)))) = lookup.outcome else { panic!("{:?}", lookup.outcome) };
    assert_eq!(bank.server_url.as_deref(), Some("https://fints.example.com/"));
    assert_eq!(lookup.state, None, "a lookup stores nothing");

    // 2. Create the login (offline).
    let created = app.run(new_login(), never_asked);
    let login = login_of(&created);
    assert!(created.state.is_some());
    assert!(login.tan_methods.is_empty());
    assert_eq!(login.status, LoginStatus::Synchronize);

    // 3. Activate it: PIN and TAN.
    let activated = app.run(SetupRequest::ActivateLogin { connection: connection(&login) }, user(PIN, TAN));
    let login = login_of(&activated);
    assert!(matches!(activated.prompts.as_slice(), [Prompt::Secret(_), Prompt::Tan(_)]));
    assert_eq!(login.tan_methods.iter().map(|m| m.function).collect::<Vec<_>>(), [942, 912]);
    assert_eq!(login.status, LoginStatus::ChooseTanMethod);

    // 4. Choose the TAN method (offline).
    let select = SetupRequest::SelectTanMethod { connection: connection(&login), method: 942, medium: None };
    let login = login_of(&app.run(select, never_asked));
    let settings = login.kind.fints().unwrap();
    let chosen = settings.tan_method.as_ref().map(|m| (m.function, m.name.as_deref()));
    assert_eq!(chosen, Some((942, Some("pushTAN 2.0"))), "stored with its name");
    assert_eq!(login.status, LoginStatus::Ready);
    let read = app.run(SetupRequest::ReadLogin { connection: connection(&login) }, never_asked);
    assert_eq!(login_of(&read), login, "the state keeps the choice");

    // 5. Fetch the accounts: a new session asks for the PIN again.
    let refreshed = app.run(SetupRequest::RefreshAccounts { connection: connection(&login) }, user(PIN, TAN));
    let Ok(Response::Setup(SetupResponse::Accounts(accounts))) = refreshed.outcome else { panic!() };
    assert_eq!(accounts.len(), 2);
    assert_eq!(app.contacts(), 2);

    // 6. Store the connection and link the accounts.
    let mut db = Database::default();
    let giro = db.add_account(
        "Bank",
        "My Giro".into(),
        AccountType::Checking,
        kontofux_core::Money::from_minor(0, Currency::EUR),
    );
    db.account_mut(giro).unwrap().iban = Some("DE02 1203 0000 0000 2020 51".into());
    db.set_backend_state(app.state_of(&connection(&login)).unwrap());
    let connection_id =
        db.add_bank_connection("Example Bank".into(), login.kind.clone(), backend_id(), Some(login.backend_ref));
    let bank_accounts: Vec<_> = accounts.iter().map(RemoteAccount::to_bank_account).collect();
    let proposals = db.propose_account_links(Some(connection_id), &bank_accounts);
    assert_eq!(proposals, [LinkProposal::Match(giro), LinkProposal::New]);
    let decisions = vec![
        (bank_accounts[0].clone(), LinkDecision::Link(giro)),
        (bank_accounts[1].clone(), LinkDecision::Create { group: "Example Bank".into(), name: "Tagesgeld".into() }),
    ];
    let linked = db.link_bank_accounts(connection_id, &decisions).unwrap();
    assert_eq!(linked[0], Some(giro));
    assert_eq!(db.account_links_of(connection_id).count(), 2);
    assert_eq!(db.bank_connection(connection_id).unwrap().last_sync, None);
    assert_eq!(
        db.propose_account_links(Some(connection_id), &bank_accounts),
        [LinkProposal::Linked(giro), LinkProposal::Linked(linked[1].unwrap())]
    );
}

#[test]
fn a_wrong_pin_is_reported_with_the_banks_message_and_the_state_kept() {
    let mut app = App::new();
    let connection = created(&mut app);
    let before = app.state_of(&connection);

    let run = app.run(SetupRequest::ActivateLogin { connection: connection.clone() }, user("00000", TAN));

    let error = run.outcome.unwrap_err();
    assert_eq!(error.kind, BankErrorKind::BadCredentials);
    assert_eq!(error.bank_message.as_deref(), Some("9942 PIN falsch"));
    assert!(run.state.is_some(), "what the bank registered before the failure is kept");
    assert_ne!(app.state_of(&connection), before);
}

#[test]
fn every_bank_failure_has_its_own_kind() {
    for (behaviour, kind, prompts) in [
        (BankBehaviour::Unreachable, BankErrorKind::Network, 0),
        (BankBehaviour::BadCertificate, BankErrorKind::Security, 0),
        (BankBehaviour::Blocked, BankErrorKind::AccessBlocked, 1),
        (BankBehaviour::RefusesEverything, BankErrorKind::Rejected, 1),
    ] {
        let mut app = App::new();
        let connection = created(&mut app);
        app.set_bank(behaviour);

        let run = app.run(SetupRequest::ActivateLogin { connection }, user(PIN, TAN));

        assert_eq!(run.outcome.unwrap_err().kind, kind, "{behaviour:?}");
        assert_eq!(run.prompts.len(), prompts, "{behaviour:?}");
    }
}

#[test]
fn a_wrong_tan_is_rejected() {
    let mut app = App::new();
    let connection = created(&mut app);
    let run = app.run(SetupRequest::ActivateLogin { connection }, user(PIN, "000000"));
    let error = run.outcome.unwrap_err();
    assert_eq!((error.kind, error.bank_message.as_deref()), (BankErrorKind::Rejected, Some("9941 TAN falsch")));
}

#[test]
fn cancelling_at_the_pin_or_tan_prompt_cancels_the_step() {
    for cancel_at_tan in [false, true] {
        let mut app = App::new();
        let connection = created(&mut app);
        let mut reply = user(PIN, TAN);
        let run = app.run(SetupRequest::ActivateLogin { connection }, |prompt| match prompt {
            Prompt::Tan(_) if cancel_at_tan => Reply::CancelOperation,
            Prompt::Secret(_) if !cancel_at_tan => Reply::CancelOperation,
            other => reply(other),
        });
        assert_eq!(run.outcome.unwrap_err().kind, BankErrorKind::Cancelled);
        assert_eq!(run.prompts.len(), if cancel_at_tan { 2 } else { 1 });
    }
}

#[test]
fn declining_a_prompt_cancels_too() {
    let mut app = App::new();
    let connection = created(&mut app);
    let run = app.run(SetupRequest::RefreshAccounts { connection }, |_| Reply::Answer(Answer::Cancel));
    assert_eq!(run.outcome.unwrap_err().kind, BankErrorKind::Cancelled);
}

#[test]
fn a_tan_method_with_a_medium_is_chosen_in_two_steps() {
    let mut app = App::new();
    let connection = created(&mut app);
    let login = login_of(&app.run(SetupRequest::ActivateLogin { connection }, user(PIN, TAN)));
    let select = |medium: Option<&str>| SetupRequest::SelectTanMethod {
        connection: self::connection(&login),
        method: 912,
        medium: medium.map(str::to_owned),
    };

    let without = login_of(&app.run(select(None), never_asked));
    assert_eq!(without.status, LoginStatus::ChooseTanMedium);
    let listed = app.run(SetupRequest::ListTanMedia { connection: self::connection(&without) }, user(PIN, TAN));
    let Ok(Response::Setup(SetupResponse::TanMedia(media))) = listed.outcome else { panic!("{:?}", listed.outcome) };
    assert_eq!(media.first().map(|medium| (medium.name.as_str(), medium.active)), Some(("Alle Geräte", true)));
    let chosen = login_of(&app.run(select(Some("Alle Geräte")), never_asked));

    assert_eq!(chosen.status, LoginStatus::Ready);
    let settings = chosen.kind.fints().unwrap();
    assert_eq!(settings.tan_medium.as_deref(), Some("Alle Geräte"));
}

#[test]
fn a_tan_method_the_bank_does_not_offer_is_refused() {
    let mut app = App::new();
    let connection = created(&mut app);
    let select = SetupRequest::SelectTanMethod { connection, method: 942, medium: None };
    assert_eq!(app.run(select, never_asked).outcome.unwrap_err().kind, BankErrorKind::InvalidRequest);
}
