/* service/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The service with a fake backend over in-process pipes.

use std::io::Write;
use std::thread::JoinHandle;

use kontofux_model::{BackendId, InstantStatus, Timestamp};

use super::*;
use crate::prompt::{LeftOut, SecretPrompt, Severity};
use crate::protocol::{SetupRequest, SetupResponse};
use crate::secret::Secret;
use crate::testing::{duplex_pipe, DuplexPipe};
use crate::types::{Capabilities, SupportedOperations};

type Handler = Box<dyn FnMut(&Operation) -> Result<SetupResponse, BankError> + Send>;

/// A backend whose setup operation runs a test-provided closure.
struct FakeBackend {
    handler: Handler,
}

fn fake_id() -> BackendId {
    BackendId::new("fake").unwrap()
}

impl BankBackend for FakeBackend {
    fn id(&self) -> BackendId {
        fake_id()
    }

    fn capabilities(&mut self) -> Result<Capabilities, BankError> {
        Ok(Capabilities {
            backend: fake_id(),
            backend_name: "Fake".into(),
            components: vec![],
            protocols: vec![],
            verification_of_payee: false,
            operations: SupportedOperations { setup: true, ..SupportedOperations::default() },
            tan_kinds: crate::SupportedTanKinds::default(),
        })
    }

    fn setup(&mut self, op: &Operation, _request: &SetupRequest) -> Result<SetupResponse, BankError> {
        (self.handler)(op)
    }

    /// Runs the handler in a request that may checkpoint.
    fn fetch_statements(
        &mut self,
        op: &Operation,
        _connection: &crate::types::ConnectionRef,
        request: &crate::types::StatementsRequest,
    ) -> Result<Vec<crate::types::AccountStatementsResult>, BankError> {
        (self.handler)(op)?;
        let result = |account: &crate::types::AccountRef| crate::types::AccountStatementsResult {
            account: account.clone(),
            outcome: Ok(crate::types::AccountStatements::default()),
        };
        Ok(request.accounts.iter().map(result).collect())
    }
}

fn config() -> ServiceConfig {
    ServiceConfig {
        handshake_timeout: Duration::from_secs(5),
        prompt_timeout: Duration::from_secs(5),
        ..ServiceConfig::default()
    }
}

/// The client end of a service running on its own thread.
struct Client {
    stream: DuplexPipe,
    service: Option<JoinHandle<Result<(), ServiceError>>>,
    next_request: u64,
}

impl Client {
    fn start(handler: impl FnMut(&Operation) -> Result<SetupResponse, BankError> + Send + 'static) -> Self {
        Self::start_with(config(), handler)
    }

    fn start_with(
        config: ServiceConfig,
        handler: impl FnMut(&Operation) -> Result<SetupResponse, BankError> + Send + 'static,
    ) -> Self {
        let (client, service) = duplex_pipe().unwrap();
        let handler: Handler = Box::new(handler);
        let thread = thread::spawn(move || {
            let (input, output) = service.into_split();
            serve(FakeBackend { handler }, input, output, config)
        });
        Self { stream: client, service: Some(thread), next_request: 1 }
    }

    /// Starts and completes the handshake.
    fn connected(handler: impl FnMut(&Operation) -> Result<SetupResponse, BankError> + Send + 'static) -> Self {
        let mut client = Self::start(handler);
        client.handshake(PROTOCOL_VERSION);
        assert_eq!(
            client.recv(),
            ServiceMessage::Ready { backend: fake_id(), sandbox: config().sandbox, plugin: None }
        );
        client
    }

    fn handshake(&mut self, version: u32) -> HandshakeReply {
        let frame = framing::frame_bytes(&Handshake { version }.encode()).unwrap();
        self.stream.write_all(&frame).unwrap();
        HandshakeReply::decode(&framing::read_frame(&mut self.stream).unwrap()).unwrap()
    }

    fn send(&mut self, message: &ClientMessage) {
        framing::write_message(&mut self.stream, message).unwrap();
    }

    fn send_raw(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).unwrap();
    }

    fn recv(&mut self) -> ServiceMessage {
        framing::read_message(&mut self.stream).unwrap()
    }

    /// Starts a setup request that may ask the user.
    fn request(&mut self, state: Option<BackendState>) -> RequestId {
        self.request_of(state, Request::Setup(SetupRequest::ActivateLogin { connection: connection() }))
    }

    fn request_of(&mut self, state: Option<BackendState>, request: Request) -> RequestId {
        let id = RequestId(self.next_request);
        self.next_request += 1;
        self.send(&ClientMessage::Request { id, state, settled: vec![], client: ClientInfo::default(), request });
        id
    }

    /// Starts a request that may checkpoint.
    fn checkpointing_request(&mut self, state: Option<BackendState>) -> RequestId {
        let account = crate::types::AccountRef { backend_ref: Some("a".into()), ..Default::default() };
        let request = crate::types::StatementsRequest { accounts: vec![account] };
        self.request_of(state, Request::FetchStatements { connection: connection(), request })
    }

    /// Reads until the response, skipping prompts and events in between;
    /// returns it with the latest state that arrived ahead of it.
    fn response(&mut self) -> (Result<Response, BankError>, Option<BackendState>) {
        let mut received = None;
        loop {
            match self.recv() {
                ServiceMessage::State { state, .. } => received = Some(state),
                ServiceMessage::Response { outcome, .. } => return (outcome, received),
                ServiceMessage::Checkpoint { .. } => panic!("an unexpected checkpoint"),
                _ => {}
            }
        }
    }

    /// Reads the state (if any) and the checkpoint that follows it.
    fn expect_checkpoint(&mut self) -> (CheckpointId, Option<BackendState>) {
        let mut state = None;
        loop {
            match self.recv() {
                ServiceMessage::State { state: sent, .. } => state = Some(sent),
                ServiceMessage::Checkpoint { id, .. } => return (id, state),
                other => panic!("expected a checkpoint, got {other:?}"),
            }
        }
    }

    /// The statement documents ahead of the next checkpoint, and its id.
    fn expect_documents(&mut self) -> (CheckpointId, Vec<(u32, Statement)>) {
        let mut documents = Vec::new();
        loop {
            match self.recv() {
                ServiceMessage::Statement { account, statement, .. } => documents.push((account, statement)),
                ServiceMessage::Checkpoint { id, .. } => return (id, documents),
                other => panic!("expected documents and a checkpoint, got {other:?}"),
            }
        }
    }

    fn expect_prompt(&mut self) -> (PromptId, Prompt) {
        match self.recv() {
            ServiceMessage::Prompt { prompt, body, .. } => (prompt, body),
            other => panic!("expected a prompt, got {other:?}"),
        }
    }

    fn finish(mut self) -> Result<(), ServiceError> {
        self.service.take().unwrap().join().unwrap()
    }

    fn shutdown(mut self) -> Result<(), ServiceError> {
        self.send(&ClientMessage::Shutdown);
        self.finish()
    }

    /// Closes the connection for writing only (the service reads end of
    /// file, what it still sends can be read) and waits for the service to
    /// end.
    fn close_and_finish(self) -> Result<(), ServiceError> {
        let Client { stream, service, .. } = self;
        let (_still_reading, writer) = stream.into_split();
        drop(writer);
        service.unwrap().join().unwrap()
    }
}

fn pin_prompt() -> SecretPrompt {
    SecretPrompt { text: "Enter your PIN".into(), min_len: 4, max_len: 8, numeric: true, login: None }
}

fn connection() -> crate::types::ConnectionRef {
    crate::types::ConnectionRef {
        kind: kontofux_model::ConnectionKind::FinTsPinTan(kontofux_model::FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.example.com/".into(),
            user_id: "login".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        }),
        backend_ref: Some("1".into()),
    }
}

fn secret(text: &str) -> Answer {
    Answer::Secret(Secret::new(text.into()))
}

/// A state of the login of [`connection`].
fn state(data: &[u8]) -> BackendState {
    BackendState { backend: fake_id(), login: "1".into(), format: 1, data: data.to_vec(), captured_at: Timestamp(0) }
}

fn done() -> Result<SetupResponse, BankError> {
    Ok(SetupResponse::TanMedia(vec![]))
}

/// An offline request without a login.
fn lookup() -> Request {
    Request::Setup(SetupRequest::LookupBank { country: "de".into(), bank_code: "12345678".into() })
}

#[test]
fn capabilities_after_the_handshake() {
    let mut client = Client::connected(|_| done());
    client.send(&ClientMessage::Request {
        id: RequestId(1),
        state: None,
        settled: vec![],
        client: ClientInfo::default(),
        request: Request::Capabilities,
    });
    let (outcome, state) = client.response();
    assert!(matches!(outcome, Ok(Response::Capabilities(caps)) if caps.backend_name == "Fake"));
    assert_eq!(state, None);
    assert_eq!(client.shutdown(), Ok(()));
}

#[test]
fn a_version_mismatch_is_refused_and_ends_the_service() {
    let mut client = Client::start(|_| done());
    let reply = client.handshake(PROTOCOL_VERSION + 1);
    assert_eq!(reply, HandshakeReply { version: PROTOCOL_VERSION, accepted: false });
    assert_eq!(
        client.finish(),
        Err(ServiceError::Handshake(HandshakeFailure::VersionMismatch { client: PROTOCOL_VERSION + 1 }))
    );
}

#[test]
fn garbage_instead_of_a_handshake_is_refused() {
    let mut client = Client::start(|_| done());
    client.send_raw(b"\x05\0\0\0hello");
    assert_eq!(client.finish(), Err(ServiceError::Handshake(HandshakeFailure::Malformed)));
}

#[test]
fn the_handshake_times_out() {
    let config = ServiceConfig { handshake_timeout: Duration::from_millis(50), ..config() };
    let client = Client::start_with(config, |_| done());
    assert_eq!(client.finish(), Err(ServiceError::Handshake(HandshakeFailure::TimedOut)));
}

#[test]
fn garbage_after_the_handshake_ends_the_session() {
    let mut client = Client::connected(|_| done());
    client.send_raw(b"\x03\0\0\0\xff\xff\xff");
    assert!(matches!(client.finish(), Err(ServiceError::Protocol(_))));
}

#[test]
fn oversized_frames_end_the_session_without_allocating() {
    let mut client = Client::connected(|_| done());
    client.send_raw(&u32::MAX.to_le_bytes());
    assert!(matches!(client.finish(), Err(ServiceError::Protocol(_))));
}

#[test]
fn a_closed_connection_ends_the_service_quietly() {
    let client = Client::connected(|_| done());
    assert_eq!(client.close_and_finish(), Ok(()));
}

#[test]
fn prompts_round_trip_and_secrets_are_asked_every_time() {
    let mut client = Client::connected(|op| {
        let first = op.ask_secret(pin_prompt())?;
        let second = op.ask_secret(pin_prompt())?;
        assert_eq!((first.expose(), second.expose()), ("1234", "5678"));
        done()
    });
    client.request(None);
    for pin in ["1234", "5678"] {
        let (prompt, body) = client.expect_prompt();
        assert_eq!(body, Prompt::Secret(pin_prompt()));
        client.send(&ClientMessage::Answer { prompt, answer: secret(pin) });
    }
    assert_eq!(client.response().0, Ok(Response::Setup(SetupResponse::TanMedia(vec![]))));
    assert_eq!(client.shutdown(), Ok(()));
}

fn approval_prompt() -> crate::prompt::DecoupledPrompt {
    crate::prompt::DecoupledPrompt {
        text: "In your app".into(),
        polls_left: None,
        automatic: true,
        retry: false,
        payee_check: None,
        skippable: false,
    }
}

#[test]
fn an_open_approval_is_closed_by_the_backend_once_it_is_done() {
    let mut client = Client::connected(|op| {
        let mut approval = op.await_approval(approval_prompt())?;
        for _ in 0..2 {
            assert_eq!(approval.wait(Duration::from_millis(10))?, crate::WaitEnd::Elapsed);
        }
        drop(approval);
        done()
    });
    client.request(None);
    let (prompt, body) = client.expect_prompt();
    assert_eq!(body, Prompt::Decoupled(approval_prompt()));
    assert!(matches!(client.recv(), ServiceMessage::PromptClosed { prompt: closed, .. } if closed == prompt));
    assert_eq!(client.response().0, Ok(Response::Setup(SetupResponse::TanMedia(vec![]))));
    // An answer that crossed the closing is ignored.
    client.send(&ClientMessage::Answer { prompt, answer: Answer::CheckNow });
    assert_eq!(client.shutdown(), Ok(()));
}

#[test]
fn check_now_ends_the_wait_at_once() {
    let mut client = Client::connected(|op| {
        let started = Instant::now();
        let end = op.await_approval(approval_prompt())?.wait(Duration::from_secs(60))?;
        assert_eq!(end, crate::WaitEnd::CheckNow);
        assert!(started.elapsed() < Duration::from_secs(30));
        done()
    });
    client.request(None);
    let (prompt, _) = client.expect_prompt();
    client.send(&ClientMessage::Answer { prompt, answer: Answer::CheckNow });
    assert_eq!(client.response().0, Ok(Response::Setup(SetupResponse::TanMedia(vec![]))));
}

#[test]
fn an_approval_nobody_answers_expires() {
    let config = ServiceConfig { prompt_timeout: Duration::from_millis(50), ..config() };
    let mut client = Client::start_with(config, |op| {
        let mut approval = op.await_approval(approval_prompt())?;
        loop {
            approval.wait(Duration::from_millis(10))?;
        }
    });
    client.handshake(PROTOCOL_VERSION);
    client.recv();
    client.request(None);
    let (prompt, _) = client.expect_prompt();
    assert!(matches!(client.recv(), ServiceMessage::PromptClosed { prompt: expired, .. } if expired == prompt));
    assert_eq!(client.response().0.unwrap_err().kind, BankErrorKind::TimedOut);
}

#[test]
fn cancel_ends_a_pause_and_reaches_the_operations_hooks() {
    let notified = Arc::new(AtomicBool::new(false));
    let hook = Arc::clone(&notified);
    let mut client = Client::connected(move |op| {
        let hook = Arc::clone(&hook);
        op.on_cancel(move || hook.store(true, Ordering::SeqCst));
        op.emit(Event::Log { severity: Severity::Info, text: "waiting".into() });
        op.pause(Duration::from_secs(60))?;
        done()
    });
    let id = client.request(None);
    assert!(matches!(client.recv(), ServiceMessage::Event { .. }));
    client.send(&ClientMessage::Cancel { request: id });
    assert_eq!(client.response().0.unwrap_err().kind, BankErrorKind::Cancelled);
    assert!(notified.load(Ordering::SeqCst), "the hook ran when the cancellation arrived");
}

#[test]
fn a_pause_ends_by_itself() {
    let mut client = Client::connected(|op| {
        op.pause(Duration::from_millis(10))?;
        done()
    });
    client.request(None);
    assert_eq!(client.response().0, Ok(Response::Setup(SetupResponse::TanMedia(vec![]))));
}

#[test]
fn declining_a_prompt_cancels_the_operation() {
    let mut client = Client::connected(|op| {
        op.ask_secret(pin_prompt())?;
        done()
    });
    client.request(None);
    let (prompt, _) = client.expect_prompt();
    client.send(&ClientMessage::Answer { prompt, answer: Answer::Cancel });
    assert_eq!(client.response().0.unwrap_err().kind, BankErrorKind::Cancelled);
}

#[test]
fn cancel_reaches_an_operation_waiting_for_an_answer() {
    let mut client = Client::connected(|op| {
        op.ask_secret(pin_prompt())?;
        done()
    });
    let id = client.request(None);
    client.expect_prompt();
    client.send(&ClientMessage::Cancel { request: id });
    assert_eq!(client.response().0.unwrap_err().kind, BankErrorKind::Cancelled);
    assert_eq!(client.shutdown(), Ok(()));
}

#[test]
fn cancel_reaches_a_busy_operation_through_its_progress_checks() {
    let mut client = Client::connected(|op| {
        op.emit(Event::Log { severity: Severity::Info, text: "working".into() });
        // A long-running library call that polls for cancellation.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if op.is_cancelled() {
                return Err(BankError::new(BankErrorKind::Backend, "library reported 'aborted'"));
            }
            thread::sleep(Duration::from_millis(5));
        }
        done()
    });
    let id = client.request(None);
    assert!(matches!(client.recv(), ServiceMessage::Event { event: Event::Log { .. }, .. }));
    client.send(&ClientMessage::Cancel { request: id });
    // The backend's own error is replaced: the user cancelled.
    assert_eq!(client.response().0.unwrap_err().kind, BankErrorKind::Cancelled);
}

#[test]
fn unanswered_prompts_expire() {
    let config = ServiceConfig { prompt_timeout: Duration::from_millis(50), ..config() };
    let mut client = Client::start_with(config, |op| {
        op.ask_secret(pin_prompt())?;
        done()
    });
    client.handshake(PROTOCOL_VERSION);
    client.recv();
    client.request(None);
    let (prompt, _) = client.expect_prompt();
    assert!(matches!(client.recv(), ServiceMessage::PromptClosed { prompt: expired, .. } if expired == prompt));
    assert_eq!(client.response().0.unwrap_err().kind, BankErrorKind::TimedOut);
    // A late answer to the expired prompt is ignored.
    client.send(&ClientMessage::Answer { prompt, answer: secret("1234") });
    assert_eq!(client.shutdown(), Ok(()));
}

#[test]
fn answers_that_dont_fit_the_prompt_end_the_session() {
    let mut client = Client::connected(|op| {
        op.ask_secret(pin_prompt())?;
        done()
    });
    client.request(None);
    let (prompt, _) = client.expect_prompt();
    client.send(&ClientMessage::Answer { prompt, answer: Answer::CheckNow });
    assert_eq!(client.response().0.unwrap_err().kind, BankErrorKind::Protocol);
    assert!(matches!(client.finish(), Err(ServiceError::Protocol(_))));
}

#[test]
fn a_too_short_pin_is_a_protocol_violation() {
    let mut client = Client::connected(|op| {
        op.ask_secret(pin_prompt())?;
        done()
    });
    client.request(None);
    let (prompt, _) = client.expect_prompt();
    client.send(&ClientMessage::Answer { prompt, answer: secret("12") });
    assert_eq!(client.response().0.unwrap_err().kind, BankErrorKind::Protocol);
}

#[test]
fn answers_to_unknown_prompts_end_the_session() {
    let mut client = Client::connected(|_| done());
    client.send(&ClientMessage::Answer { prompt: PromptId(99), answer: Answer::Cancel });
    assert!(matches!(client.finish(), Err(ServiceError::Protocol(_))));
}

#[test]
fn a_second_request_during_an_operation_is_busy() {
    let mut client = Client::connected(|op| {
        op.ask_secret(pin_prompt())?;
        done()
    });
    let first = client.request(None);
    let (prompt, _) = client.expect_prompt();
    let second = client.request(None);
    match client.recv() {
        ServiceMessage::Response { request, outcome: Err(error), .. } => {
            assert_eq!(request, second);
            assert_eq!(error.kind, BankErrorKind::Busy);
        }
        other => panic!("expected a busy response, got {other:?}"),
    }
    client.send(&ClientMessage::Answer { prompt, answer: secret("1234") });
    match client.recv() {
        ServiceMessage::Response { request, outcome, .. } => {
            assert_eq!(request, first);
            assert!(outcome.is_ok());
        }
        other => panic!("expected the first response, got {other:?}"),
    }
}

#[test]
fn request_ids_must_increase() {
    let mut client = Client::connected(|_| done());
    let request = lookup();
    client.send(&ClientMessage::Request {
        id: RequestId(5),
        state: None,
        settled: vec![],
        client: ClientInfo::default(),
        request: request.clone(),
    });
    let _ = client.response();
    client.send(&ClientMessage::Request {
        id: RequestId(5),
        state: None,
        settled: vec![],
        client: ClientInfo::default(),
        request,
    });
    assert!(matches!(client.finish(), Err(ServiceError::Protocol(_))));
}

#[test]
fn the_client_info_reaches_the_operation() {
    let mut client = Client::connected(|op| {
        assert_eq!(op.client().product_version.as_deref(), Some("1.2"));
        done()
    });
    let info = ClientInfo { product_version: Some("1.2".into()) };
    client.send(&ClientMessage::Request {
        id: RequestId(1),
        state: None,
        settled: vec![],
        client: info,
        request: lookup(),
    });
    assert_eq!(client.response().0, Ok(Response::Setup(SetupResponse::TanMedia(vec![]))));
    client.shutdown().unwrap();
}

#[test]
fn backend_state_is_passed_in_and_the_updated_state_returned() {
    let mut client = Client::connected(|op| {
        let mut data = op.backend_state().map(|s| s.data).unwrap_or_default();
        data.push(b'+');
        op.store_state("1", 1, data);
        done()
    });
    client.request(Some(state(b"v1")));
    let (outcome, updated) = client.response();
    assert!(outcome.is_ok());
    let updated = updated.expect("changed state is returned");
    assert_eq!((updated.backend, updated.data), (fake_id(), b"v1+".to_vec()));
}

/// The messages up to the response, without events.
fn until_response(client: &mut Client) -> Vec<ServiceMessage> {
    let mut received = Vec::new();
    loop {
        match client.recv() {
            ServiceMessage::Event { .. } => {}
            message @ ServiceMessage::Response { .. } => {
                received.push(message);
                return received;
            }
            message => received.push(message),
        }
    }
}

#[test]
fn the_login_report_goes_just_before_the_response() {
    let report = crate::types::LoginReport::default();
    let sent = report.clone();
    let mut client = Client::connected(move |op| {
        op.report_login(crate::types::LoginReport::default());
        op.report_login(sent.clone());
        done()
    });
    let id = client.request(Some(state(b"v1")));

    let received = until_response(&mut client);

    let [ServiceMessage::LoginReport { request, report: got }, ServiceMessage::Response { .. }] = received.as_slice()
    else {
        panic!("{received:?}")
    };
    assert_eq!((*request, got), (id, &report), "once, the latest");
}

#[test]
fn the_settled_orders_reach_the_operation() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = std::sync::Arc::clone(&seen);
    let mut client = Client::connected(move |op| {
        record.lock().unwrap().push(op.settled_orders());
        done()
    });
    let request = Request::Setup(SetupRequest::ActivateLogin { connection: connection() });
    client.send(&ClientMessage::Request {
        id: RequestId(1),
        state: Some(state(b"v1")),
        settled: vec!["3".into(), "4".into()],
        client: ClientInfo::default(),
        request,
    });

    until_response(&mut client);

    assert_eq!(*seen.lock().unwrap(), [vec!["3".to_owned(), "4".to_owned()]]);
}

#[test]
fn a_login_report_without_a_login_is_not_sent() {
    let mut client = Client::connected(|op| {
        op.report_login(crate::types::LoginReport::default());
        done()
    });
    client.request_of(None, lookup());

    let received = until_response(&mut client);

    assert!(matches!(received.as_slice(), [ServiceMessage::Response { outcome: Ok(_), .. }]), "{received:?}");
}

#[test]
fn the_updated_state_is_returned_when_the_operation_fails() {
    let mut client = Client::connected(|op| {
        op.store_state("1", 1, b"registered".to_vec());
        Err(BankError::new(BankErrorKind::Network, "connection reset"))
    });
    client.request(None);
    let (outcome, updated) = client.response();
    assert_eq!(outcome.unwrap_err().kind, BankErrorKind::Network);
    assert_eq!(updated.unwrap().data, b"registered");
}

#[test]
fn unchanged_state_is_not_sent_back() {
    let mut client = Client::connected(|op| {
        let data = op.backend_state().unwrap().data;
        op.store_state("1", 1, data);
        done()
    });
    client.request(Some(state(b"same")));
    assert_eq!(client.response().1, None);
}

#[test]
fn a_state_of_another_login_is_never_sent() {
    let mut client = Client::connected(|op| {
        op.store_state("2", 1, b"foreign".to_vec());
        done()
    });
    client.request(Some(state(b"v1")));
    let (outcome, updated) = client.response();
    assert!(outcome.is_ok());
    assert_eq!(updated, None);
    client.shutdown().unwrap();
}

#[test]
fn a_checkpoint_sends_the_state_and_waits_until_it_is_stored() {
    let (tx, rx) = mpsc::channel();
    let mut client = Client::connected(move |op| {
        op.store_state("1", 1, b"intent".to_vec());
        tx.send(op.checkpoint().map_err(|e| e.kind)).unwrap();
        op.store_state("1", 1, b"accepted".to_vec());
        done()
    });
    let id = client.checkpointing_request(Some(state(b"v1")));

    let (checkpoint, sent) = client.expect_checkpoint();
    assert_eq!((checkpoint, sent.map(|s| s.data)), (CheckpointId(1), Some(b"intent".to_vec())));
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "the backend waits for the answer");
    client.send(&ClientMessage::CheckpointDone { request: id, id: checkpoint, stored: true });

    let (outcome, updated) = client.response();
    assert_eq!(rx.recv().unwrap(), Ok(()));
    assert!(outcome.is_ok());
    assert_eq!(updated.unwrap().data, b"accepted", "the later state follows with the response");
    client.shutdown().unwrap();
}

/// The status requests of an approval need no checkpoint (the backend's
/// record holds the approval): one while a prompt is open is a backend bug,
/// which the client would end the session over.
#[test]
fn an_open_approval_never_checkpoints() {
    let (tx, rx) = mpsc::channel();
    let mut client = Client::connected(move |op| {
        let approval = op.await_approval(approval_prompt())?;
        tx.send(op.checkpoint().map_err(|e| e.kind)).unwrap();
        drop(approval);
        done()
    });
    client.checkpointing_request(None);
    client.expect_prompt();

    let ServiceMessage::PromptClosed { .. } = client.recv() else { panic!("no checkpoint, the prompt closes") };
    assert!(matches!(client.recv(), ServiceMessage::Response { .. }), "and no checkpoint after it");
    assert_eq!(rx.recv().unwrap(), Err(BankErrorKind::Backend));
    client.shutdown().unwrap();
}

#[test]
fn a_checkpoint_the_client_could_not_store_fails() {
    let (tx, rx) = mpsc::channel();
    let mut client = Client::connected(move |op| {
        tx.send(op.checkpoint().map_err(|e| e.kind)).unwrap();
        done()
    });
    let id = client.checkpointing_request(None);
    let (checkpoint, _) = client.expect_checkpoint();
    client.send(&ClientMessage::CheckpointDone { request: id, id: checkpoint, stored: false });
    assert!(client.response().0.is_ok(), "the backend goes on after the checkpoint");
    assert_eq!(rx.recv().unwrap(), Err(BankErrorKind::NotSaved));
    client.shutdown().unwrap();
}

#[test]
fn an_unanswered_checkpoint_counts_as_not_stored() {
    let (tx, rx) = mpsc::channel();
    let config = ServiceConfig { checkpoint_timeout: Duration::from_millis(50), ..config() };
    let mut client = Client::start_with(config, move |op| {
        tx.send(op.checkpoint().map_err(|e| e.kind)).unwrap();
        done()
    });
    client.handshake(PROTOCOL_VERSION);
    client.recv();
    let id = client.checkpointing_request(None);
    let (checkpoint, _) = client.expect_checkpoint();
    assert!(client.response().0.is_ok(), "the backend goes on after the checkpoint");
    assert_eq!(rx.recv().unwrap(), Err(BankErrorKind::NotSaved));
    // A late answer is harmless.
    client.send(&ClientMessage::CheckpointDone { request: id, id: checkpoint, stored: true });
    assert_eq!(client.shutdown(), Ok(()));
}

#[test]
fn requests_that_never_checkpoint_cannot() {
    let (tx, rx) = mpsc::channel();
    let mut client = Client::connected(move |op| {
        tx.send(op.checkpoint().map_err(|e| e.kind)).unwrap();
        done()
    });
    client.request(None);
    assert!(client.response().0.is_ok(), "the backend goes on after the checkpoint");
    assert_eq!(rx.recv().unwrap(), Err(BankErrorKind::Backend));
    client.shutdown().unwrap();
}

#[test]
fn an_answer_to_a_checkpoint_never_asked_ends_the_session() {
    let mut client = Client::connected(|_| done());
    let id = client.request(None);
    assert!(client.response().0.is_ok(), "the backend goes on after the checkpoint");
    client.send(&ClientMessage::CheckpointDone { request: id, id: CheckpointId(1), stored: true });
    assert!(matches!(client.finish(), Err(ServiceError::Protocol(_))));
}

#[test]
fn state_of_another_backend_is_refused() {
    let mut client = Client::connected(|_| panic!("must not run"));
    let foreign = BackendState { backend: BackendId::new("other").unwrap(), ..state(b"x") };
    client.request(Some(foreign));
    assert_eq!(client.response().0.unwrap_err().kind, BankErrorKind::InvalidRequest);
}

#[test]
fn a_panicking_backend_fails_the_operation_but_not_the_service() {
    let mut calls = 0;
    let mut client = Client::connected(move |_| {
        calls += 1;
        if calls == 1 {
            panic!("backend bug");
        }
        done()
    });
    client.request(None);
    assert_eq!(client.response().0.unwrap_err().kind, BankErrorKind::Backend);
    client.request(None);
    assert!(client.response().0.is_ok());
    assert_eq!(client.shutdown(), Ok(()));
}

#[test]
fn invalid_backend_responses_are_not_sent() {
    let mut client = Client::connected(|_| {
        Ok(SetupResponse::Login(crate::types::LoginInfo {
            backend_ref: "x".repeat(crate::validate::MAX_SHORT_TEXT + 1),
            kind: kontofux_model::ConnectionKind::FinTsPinTan(kontofux_model::FinTsPinTan {
                bank_code: "12345678".into(),
                bic: None,
                server_url: "https://fints.invalid/".into(),
                user_id: "user".into(),
                customer_id: None,
                tan_method: None,
                tan_medium: None,
            }),
            tan_methods: vec![],
            status: crate::types::LoginStatus::Ready,
        }))
    });
    client.request(None);
    assert_eq!(client.response().0.unwrap_err().kind, BankErrorKind::Backend);
}

#[test]
fn shutdown_during_a_prompt_cancels_and_ends() {
    let mut client = Client::connected(|op| {
        op.ask_secret(pin_prompt())?;
        done()
    });
    client.request(None);
    client.expect_prompt();
    client.send(&ClientMessage::Shutdown);
    assert_eq!(client.response().0.unwrap_err().kind, BankErrorKind::Cancelled);
    assert_eq!(client.finish(), Ok(()));
}

#[test]
fn events_reach_the_client_in_order() {
    let mut client = Client::connected(|op| {
        op.emit(Event::Log { severity: Severity::Info, text: "Fetching".into() });
        op.emit(Event::LeftOut(LeftOut::Accounts));
        op.emit(Event::AnswerNotDelivered);
        done()
    });
    let id = client.request(None);
    let mut events = Vec::new();
    loop {
        match client.recv() {
            ServiceMessage::Event { request, event } => {
                assert_eq!(request, id);
                events.push(event);
            }
            ServiceMessage::Response { .. } => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(events.len(), 3);
    assert_eq!(events[2], Event::AnswerNotDelivered);
}

/// The client refuses prompts during offline requests; an honest service
/// never sends one, but fails the request instead.
#[test]
fn offline_requests_never_prompt() {
    let mut client = Client::connected(|op| {
        let error = op.ask_secret(pin_prompt()).map(|_| ()).unwrap_err();
        assert_eq!(error, Interrupted::NotAllowed);
        Err(error.into())
    });
    client.request_of(None, lookup());
    let (outcome, _) = client.response();
    assert_eq!(outcome.unwrap_err().kind, BankErrorKind::Backend);
    client.shutdown().unwrap();
}

/// What a backend puts in its prompts and events is made displayable before
/// it is sent, so an honest helper never breaks the client's rules.
#[test]
fn prompt_and_event_text_is_sent_displayable() {
    let mut client = Client::connected(|op| {
        op.emit(Event::BankMessage { subject: "a\nb".into(), text: "c\u{202E}".into() });
        let prompt = SecretPrompt { text: "PIN\r\nfor \u{200B}x".into(), ..pin_prompt() };
        op.ask_secret(prompt).map_err(BankError::from)?;
        done()
    });
    client.request(None);
    let ServiceMessage::Event { event, .. } = client.recv() else { panic!("no event") };
    assert_eq!(event, Event::BankMessage { subject: "a b".into(), text: "c".into() });
    let (id, Prompt::Secret(prompt)) = client.expect_prompt() else { panic!("not a PIN prompt") };
    assert_eq!(prompt.text, "PIN\nfor x");
    client.send(&ClientMessage::Answer { prompt: id, answer: secret("1234") });
    assert!(client.response().0.is_ok());
    client.shutdown().unwrap();
}

/// A transaction with realistically long texts (about 400 bytes encoded).
fn busy_account_transaction(n: usize) -> crate::types::RemoteTransaction {
    use kontofux_model::BookingStatus;
    use kontofux_model::{Currency, Date, Money};
    const DAY: Date = Date::new(2026, 5, 4).unwrap();
    crate::types::RemoteTransaction {
        booking_date: DAY,
        value_date: Some(DAY),
        amount: Money::from_minor(-(n as i64) - 1, Currency::EUR),
        status: BookingStatus::Booked,
        counterparty_name: Some("Großhandel Mustermann GmbH & Co. KG".into()),
        counterparty_iban: Some("DE02120300000000202051".into()),
        counterparty_bic: Some("BYLADEM1001".into()),
        purpose: format!(
            "Rechnung RE-2026-{n:06} Kundennummer 4711 Lieferung vom 04.05.2026 Danke für Ihren Einkauf {}",
            "x".repeat(60)
        ),
        end_to_end_reference: Some(format!("E2E-{n:031}")),
        customer_reference: Some("NOTPROVIDED".into()),
        mandate_reference: Some(format!("MANDAT-{n:028}")),
        creditor_id: Some("DE98ZZZ09999999999".into()),
        purpose_code: Some("GDDS".into()),
        transaction_code: Some("105".into()),
        booking_key: Some("NDDT".into()),
        booking_text: Some("FOLGELASTSCHRIFT".into()),
        text_key_extension: Some("000".into()),
        primanota_number: Some("9310".into()),
        batch_reference: None,
        return_reason: None,
        bank_ref: Some(format!("{n:016}")),
        external_id: None,
        extras: kontofux_model::BankExtras::default(),
    }
}

/// Regression (BK-10): an account data response was one frame, limited to
/// `MAX_MESSAGE_LEN`, so the first sync of a busy account (some 25 000
/// transactions or more) failed as "too large". Its transactions now travel
/// in batches that each fit, and the client puts them back in order.
#[test]
fn a_sync_larger_than_one_frame_arrives_complete() {
    use crate::client::{ClientEvent, ClientSession};
    use crate::types::{AccountData, AccountFetch, AccountFetchResult, AccountRef, FetchRequest};

    let data = |range: std::ops::Range<usize>| AccountData {
        booked_balance: None,
        available_balance: None,
        transactions: Some(range.map(busy_account_transaction).collect()),
        read_range: None,
        incomplete: false,
        pending: kontofux_model::PendingReport::WithBooked,
        pending_list_failure: None,
        skipped_entries: 0,
        holdings: None,
        depot_movements: None,
        balance_details: kontofux_model::BankExtras::default(),
        statements: Vec::new(),
        movements_need_tan: false,
    };
    let account = |iban: &str| AccountRef { iban: Some(iban.into()), ..AccountRef::default() };
    let results = vec![
        AccountFetchResult { account: account("DE1"), outcome: Ok(data(0..60_000)) },
        AccountFetchResult { account: account("DE2"), outcome: Err(BankError::cancelled()) },
        AccountFetchResult { account: account("DE3"), outcome: Ok(AccountData { transactions: None, ..data(0..0) }) },
        AccountFetchResult { account: account("DE4"), outcome: Ok(data(60_000..60_500)) },
    ];
    let original = Ok(Response::AccountData(results.into()));
    let whole = ServiceMessage::Response { request: RequestId(1), outcome: original.clone() };
    assert!(
        matches!(framing::encode_message(&whole), Err(FrameError::Encode)),
        "the test must need more than one frame"
    );

    let mut session = ClientSession::new();
    let reply = HandshakeReply { version: PROTOCOL_VERSION, accepted: true }.encode();
    session.receive_handshake(&reply).unwrap();
    session
        .receive(ServiceMessage::Ready { backend: fake_id(), sandbox: SandboxReport::TurnedOff, plugin: None })
        .unwrap();
    let fetch = AccountFetch {
        account: account("DE1"),
        balances: true,
        transactions: None,
        holdings: false,
        pending_list: true,
        depot_movements: None,
    };
    let request = Request::FetchAccountData {
        connection: connection(),
        fetch: FetchRequest {
            held_orders: vec![],
            instant_orders: vec![],
            accounts: vec![fetch],
            movements_without_tan: false,
            statements: vec![],
        },
    };
    let ClientMessage::Request { id, .. } = session.start(request, None, vec![], ClientInfo::default()).unwrap() else {
        panic!("not a request")
    };

    let mut outcome = original.clone();
    let batches = take_ahead(&mut outcome).transactions;
    assert!(batches.len() > 2);
    assert!(batches.iter().all(|(account, _)| [0, 3].contains(account)), "result indexes, not counts");
    for (account, transactions) in batches {
        let frame = framing::encode_message(&ServiceMessage::Transactions { request: id, account, transactions });
        let message = framing::decode_message(&frame.unwrap()[framing::HEADER_LEN..]).unwrap();
        assert_eq!(session.receive(message), Ok(ClientEvent::Received));
    }
    let frame = framing::encode_message(&ServiceMessage::Response { request: id, outcome }).unwrap();
    let message = framing::decode_message(&frame[framing::HEADER_LEN..]).unwrap();
    let Ok(ClientEvent::Finished { outcome, .. }) = session.receive(message) else { panic!("not finished") };
    assert_eq!(outcome, original);
}

/// A depot movement with the longest narrative, the `n`th.
fn long_movement(n: usize) -> crate::types::RemoteSecurityMovement {
    let mut narrative = format!("{n:016} ");
    narrative.push_str(&"Wertpapierkauf ".repeat(validate::MAX_NARRATIVE_LEN));
    narrative.truncate(validate::MAX_NARRATIVE_LEN);
    crate::types::RemoteSecurityMovement {
        security: crate::types::RemoteSecurity {
            isin: Some(kontofux_model::Isin::new("DE0005140008").unwrap()),
            wkn: Some(kontofux_model::Wkn::new("514000").unwrap()),
            name: "N".repeat(validate::MAX_SECURITY_NAME_LEN),
            type_code: Some("1".repeat(validate::MAX_SECURITY_TYPE_CODE_LEN)),
            extras: kontofux_model::BankExtras::default(),
        },
        direction: crate::types::MovementDirection::Delivery,
        indicator: crate::types::MovementIndicator::Settlement,
        quantity: kontofux_model::Quantity {
            kind: kontofux_model::QuantityKind::Units,
            value: kontofux_model::Decimal::new(i64::MAX, 18).unwrap(),
        },
        settlement: Some(kontofux_model::Money::from_minor(i64::MIN + 1, kontofux_model::Currency::EUR)),
        price: Some(kontofux_model::SecurityPrice {
            value: kontofux_model::Decimal::new(i64::MAX, 18).unwrap(),
            unit: kontofux_model::PriceUnit::PerUnit(kontofux_model::Currency::EUR),
        }),
        trade_date: Some(kontofux_model::Date::new(2026, 5, 4).unwrap()),
        settlement_date: Some(kontofux_model::Date::new(2026, 5, 6).unwrap()),
        reversal: false,
        narrative,
        extras: kontofux_model::BankExtras::default(),
    }
}

/// Depot movements as large as the protocol allows, more than one frame
/// holds: they travel in batches that each fit, and arrive complete and in
/// order.
#[test]
fn depot_movements_larger_than_one_frame_arrive_complete() {
    use crate::client::{ClientEvent, ClientSession};
    use crate::types::{AccountData, AccountFetch, AccountFetchResult, AccountRef, DateRange, FetchRequest};

    let read_range = DateRange { from: kontofux_model::Date::new(2026, 1, 1).unwrap(), to: None };
    let movements = (0..8_000).map(long_movement).collect();
    let data = AccountData {
        depot_movements: Some(crate::types::RemoteDepotMovements {
            read_range,
            entries: movements,
            incomplete: false,
            skipped: 0,
            statements: Vec::new(),
        }),
        ..AccountData::default()
    };
    let account = AccountRef { account_number: Some("9900000001".into()), ..AccountRef::default() };
    let original =
        Ok(Response::AccountData(vec![AccountFetchResult { account: account.clone(), outcome: Ok(data) }].into()));
    assert!(original.as_ref().unwrap().validate().is_ok());
    let whole = ServiceMessage::Response { request: RequestId(1), outcome: original.clone() };
    assert!(matches!(framing::encode_message(&whole), Err(FrameError::Encode)), "more than one frame");

    let mut session = ClientSession::new();
    let reply = HandshakeReply { version: PROTOCOL_VERSION, accepted: true }.encode();
    session.receive_handshake(&reply).unwrap();
    session
        .receive(ServiceMessage::Ready { backend: fake_id(), sandbox: SandboxReport::TurnedOff, plugin: None })
        .unwrap();
    let fetch = AccountFetch {
        account,
        balances: false,
        transactions: None,
        holdings: false,
        pending_list: true,
        depot_movements: Some(read_range),
    };
    let request = Request::FetchAccountData {
        connection: connection(),
        fetch: FetchRequest {
            held_orders: vec![],
            instant_orders: vec![],
            accounts: vec![fetch],
            movements_without_tan: false,
            statements: vec![],
        },
    };
    let ClientMessage::Request { id, .. } = session.start(request, None, vec![], ClientInfo::default()).unwrap() else {
        panic!("not a request")
    };

    let mut outcome = original.clone();
    let ahead = take_ahead(&mut outcome);
    assert!(ahead.transactions.is_empty());
    assert!(ahead.movements.len() > 2);
    for (account, movements) in ahead.movements {
        assert!(movements.len() <= validate::MAX_MOVEMENTS_PER_FRAME);
        let frame = framing::encode_message(&ServiceMessage::DepotMovements { request: id, account, movements });
        let message = framing::decode_message(&frame.unwrap()[framing::HEADER_LEN..]).unwrap();
        assert_eq!(session.receive(message), Ok(ClientEvent::Received));
    }
    let frame = framing::encode_message(&ServiceMessage::Response { request: id, outcome }).unwrap();
    let message = framing::decode_message(&frame[framing::HEADER_LEN..]).unwrap();
    let Ok(ClientEvent::Finished { outcome, .. }) = session.receive(message) else { panic!("not finished") };
    assert_eq!(outcome, original);
}

/// A depot's holdings with the positions `range`, each as large as the
/// protocol allows.
fn largest_holdings(range: std::ops::Range<usize>) -> crate::types::RemoteHoldings {
    use crate::types::{RemoteHoldings, RemotePosition};

    let euros = |minor| kontofux_model::Money::from_minor(minor, kontofux_model::Currency::EUR);
    let largest = kontofux_model::Decimal::new(i64::MIN + 1, 18).unwrap();
    let position = |n: usize| RemotePosition {
        security: crate::types::RemoteSecurity {
            name: format!("{n:016}{}", "N".repeat(validate::MAX_SECURITY_NAME_LEN - 16)),
            ..long_movement(n).security
        },
        quantity: kontofux_model::Quantity {
            kind: kontofux_model::QuantityKind::FaceAmount(kontofux_model::Currency::EUR),
            value: largest,
        },
        price: Some(kontofux_model::SecurityPrice { value: largest, unit: kontofux_model::PriceUnit::PercentOfFace }),
        price_date: Some(kontofux_model::Date::MAX),
        market_values: vec![euros(i64::MIN + 1); validate::MAX_MARKET_VALUES],
        cost_price: Some(kontofux_model::SecurityPrice {
            value: largest,
            unit: kontofux_model::PriceUnit::PerUnit(kontofux_model::Currency::EUR),
        }),
        purchase_date: Some(kontofux_model::Date::MAX),
        extras: kontofux_model::BankExtras::default(),
    };
    RemoteHoldings {
        as_of: Some(kontofux_model::Date::MAX),
        as_of_minutes: Some(1439),
        total_value: Some(euros(i64::MIN + 1)),
        positions: range.map(position).collect(),
        incomplete: true,
        skipped: u32::MAX,
        extras: kontofux_model::BankExtras::default(),
    }
}

/// The most positions a response may carry, each as large as the protocol
/// allows, fit in the response's frame.
#[test]
fn the_most_positions_fit_one_response() {
    use crate::types::{AccountData, AccountFetchResult, AccountRef};

    let per_depot = validate::MAX_DEPOT_POSITIONS;
    let results: Vec<_> = (0..validate::MAX_POSITIONS_TOTAL / per_depot)
        .map(|depot_index| AccountFetchResult {
            account: AccountRef { account_number: Some(format!("99{depot_index:08}")), ..AccountRef::default() },
            outcome: Ok(AccountData {
                holdings: Some(largest_holdings(depot_index * per_depot..(depot_index + 1) * per_depot)),
                ..AccountData::default()
            }),
        })
        .collect();
    let response = Response::AccountData(results.into());
    assert!(response.validate().is_ok());

    let frame = framing::encode_message(&ServiceMessage::Response { request: RequestId(1), outcome: Ok(response) });
    let len = frame.unwrap().len();
    assert!(
        len + validate::MAX_EXTRAS_IN_RESPONSE < framing::MAX_MESSAGE_LEN,
        "{len}: leaves room for the extras and the rest of the response"
    );
}

#[test]
fn transaction_batches_keep_their_order_and_limits() {
    let batch_transactions = |items| batch(items, validate::MAX_TRANSACTIONS_PER_FRAME);
    let batches = batch_transactions((0..25_000).map(busy_account_transaction).collect());
    let flat: Vec<_> = batches.iter().flatten().cloned().collect();
    assert_eq!(flat, (0..25_000).map(busy_account_transaction).collect::<Vec<_>>());
    for batch in &batches {
        assert!(!batch.is_empty() && batch.len() <= validate::MAX_TRANSACTIONS_PER_FRAME);
        let len = postcard::to_stdvec(batch).unwrap().len();
        assert!(len <= TRANSACTION_BATCH_LEN, "{len}");
    }
    // Small transactions: limited by count.
    let small = crate::types::RemoteTransaction { purpose: String::new(), ..busy_account_transaction(0) };
    let batches = batch_transactions(vec![small; validate::MAX_TRANSACTIONS_PER_FRAME + 1]);
    assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), [validate::MAX_TRANSACTIONS_PER_FRAME, 1]);
    assert!(batch_transactions(Vec::new()).is_empty());
}

fn document(data: Vec<u8>) -> Statement {
    Statement {
        backend_ref: None,
        media_type: "application/pdf".into(),
        data,
        year: None,
        number: None,
        period_start: None,
        period_end: None,
        extras: kontofux_model::BankExtras::default(),
    }
}

#[test]
fn statement_documents_go_ahead_of_the_checkpoint_that_stores_them() {
    let (tx, rx) = mpsc::channel();
    let mut client = Client::connected(move |op| {
        tx.send(op.store_statements(0, vec![document(vec![1]), document(vec![2])]).map_err(|e| e.kind)).unwrap();
        done()
    });
    let id = client.checkpointing_request(None);

    let (checkpoint, documents) = client.expect_documents();
    assert_eq!(documents, [(0, document(vec![1])), (0, document(vec![2]))]);
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "the backend waits until they are stored");
    client.send(&ClientMessage::CheckpointDone { request: id, id: checkpoint, stored: true });

    assert!(client.response().0.is_ok());
    assert_eq!(rx.recv().unwrap(), Ok(()));
    client.shutdown().unwrap();
}

#[test]
fn statement_documents_the_client_would_refuse_are_never_sent_and_not_stored() {
    let (tx, rx) = mpsc::channel();
    let mut client = Client::connected(move |op| {
        // The request names one account; an empty document is no document.
        for (account, data) in [(1, vec![1]), (0, Vec::new()), (0, vec![0; validate::MAX_DOCUMENT_LEN + 1])] {
            tx.send(op.store_statements(account, vec![document(data)]).map_err(|e| e.kind)).unwrap();
        }
        done()
    });
    client.checkpointing_request(None);
    assert!(client.response().0.is_ok(), "nothing but the response arrives");
    for _ in 0..3 {
        assert_eq!(rx.recv().unwrap(), Err(BankErrorKind::NotSaved));
    }
    client.shutdown().unwrap();
}

#[test]
fn only_statement_requests_hand_over_documents() {
    let accounts = 1;
    assert!(admit_statements(&[(0, document(vec![1]))], accounts).is_ok());
    assert!(admit_statements(&[(0, document(vec![1]))], 0).is_err(), "no statements request");
    let many = vec![(0, document(vec![1])); validate::MAX_STATEMENTS_PER_CHECKPOINT + 1];
    assert!(admit_statements(&many, accounts).is_err());
    let big = document(vec![0; validate::MAX_DOCUMENT_LEN]);
    let fits = validate::MAX_STATEMENT_BYTES_PER_CHECKPOINT / validate::MAX_DOCUMENT_LEN;
    assert!(admit_statements(&vec![(0, big.clone()); fits], accounts).is_ok());
    assert!(admit_statements(&vec![(0, big); fits + 1], accounts).is_err(), "too large in total");

    // What the bank says about them counts too.
    use kontofux_model::extras::keys;
    let mut said = kontofux_model::BankExtras::builder();
    for key in [keys::CLOSING_INFORMATION, keys::TERMS, keys::ADVERTISEMENT] {
        said.text(key, &*"x".repeat(128 << 10));
    }
    let wordy = Statement { extras: said.build(), ..document(vec![1]) };
    let fits = validate::MAX_STATEMENT_BYTES_PER_CHECKPOINT / wordy.stored_len();
    assert!(admit_statements(&vec![(0, wordy.clone()); fits], accounts).is_ok());
    assert!(admit_statements(&vec![(0, wordy); fits + 1], accounts).is_err());
}

/// A table of the widest rows (every cell as long as allowed) needs many
/// frames: its rows travel ahead of the response in batches that each fit,
/// and the client puts them back in order.
#[test]
fn a_table_larger_than_one_frame_arrives_complete() {
    use crate::client::{ClientEvent, ClientSession};
    use crate::import::{Dialect, EncodingSource, FileContent, TableRead, TableRow};
    use kontofux_model::import_profile::{Delimiter, TextEncoding};

    let cell = "€".repeat(validate::MAX_TABLE_CELL_LEN / 3);
    let row = |n: usize| {
        let mut cells = vec![format!("{n:08}")];
        cells.extend(std::iter::repeat_n(cell.clone(), validate::MAX_TABLE_COLUMNS - 1));
        TableRow::from_cells(cells)
    };
    // As much text as a table may hold.
    let count = validate::MAX_TABLE_TEXT / row(0).text_len();
    let dialect = Dialect { delimiter: Delimiter::Semicolon, quoted: true };
    let table = TableRead {
        encoding: TextEncoding::Utf8,
        encoding_source: EncodingSource::ValidUtf8,
        dialect,
        delimiter_requested: false,
        candidates: vec![],
        rows: (0..count).map(row).collect(),
    };
    let original = Ok(Response::Imported(FileContent::Table(table)));
    assert_eq!(original.as_ref().unwrap().validate(), Ok(()));

    let mut session = ClientSession::new();
    let reply = HandshakeReply { version: PROTOCOL_VERSION, accepted: true }.encode();
    session.receive_handshake(&reply).unwrap();
    session
        .receive(ServiceMessage::Ready { backend: fake_id(), sandbox: SandboxReport::TurnedOff, plugin: None })
        .unwrap();
    let request = Request::ImportFile(crate::ImportFileRequest::statement(None, b"a;b".to_vec()));
    let ClientMessage::Request { id, .. } = session.start(request, None, vec![], ClientInfo::default()).unwrap() else {
        panic!("not a request")
    };

    let mut outcome = original.clone();
    let batches = take_ahead(&mut outcome).rows;
    assert!(batches.len() > 4, "{} batches", batches.len());
    for rows in batches {
        let frame = framing::encode_message(&ServiceMessage::TableRows { request: id, rows }).expect("a batch fits");
        let message = framing::decode_message(&frame[framing::HEADER_LEN..]).unwrap();
        assert_eq!(session.receive(message), Ok(ClientEvent::Received));
    }
    let frame = framing::encode_message(&ServiceMessage::Response { request: id, outcome }).unwrap();
    let message = framing::decode_message(&frame[framing::HEADER_LEN..]).unwrap();
    let Ok(ClientEvent::Finished { outcome, .. }) = session.receive(message) else { panic!("not finished") };
    assert_eq!(outcome, original);
}

/// A plugin to send a plugin host, with `len` bytes of code.
fn plugin_code(len: usize) -> crate::plugin::PluginCode {
    crate::plugin::PluginCode {
        plugin: kontofux_model::PluginId::new("demo").unwrap(),
        signer: kontofux_model::SignerId::from_bytes([1; 32]),
        version: kontofux_model::PluginVersion { major: 1, minor: 0, patch: 0 },
        api: crate::plugin::PLUGIN_API,
        grant: crate::plugin::PluginGrant {
            kind: kontofux_model::PluginKind::Aggregator,
            hosts: vec!["api.example.com".into()],
            credentials: kontofux_model::PluginCredentials::None,
            logins: vec![],
            links: vec![],
        },
        code: vec![7; len],
    }
}

/// A plugin host's service on its own thread whose loader records the code
/// it got and fails if `fail` is set.
fn plugin_service(fail: bool) -> (Client, std::sync::mpsc::Receiver<usize>) {
    let (client, service) = duplex_pipe().unwrap();
    let (loaded_tx, loaded_rx) = mpsc::channel();
    let thread = thread::spawn(move || {
        let (input, output) = service.into_split();
        let load = move |code: crate::plugin::PluginCode| {
            loaded_tx.send(code.code.len()).unwrap();
            if fail {
                return Err("not a component".to_owned());
            }
            Ok(FakeBackend { handler: Box::new(|_| Err(BankError::cancelled())) })
        };
        serve_plugin(load, input, output, config())
    });
    (Client { stream: client, service: Some(thread), next_request: 1 }, loaded_rx)
}

/// The plugin comes first, even a large one, and `Ready` names it.
#[test]
fn a_plugin_host_loads_its_plugin_before_it_is_ready() {
    let (mut client, loaded) = plugin_service(false);
    client.handshake(PROTOCOL_VERSION);
    let large = crate::validate::MAX_MESSAGE_LEN + 1;
    let code = plugin_code(large);
    let expected = code.loaded();
    client.send(&ClientMessage::LoadPlugin(code));
    assert_eq!(loaded.recv().unwrap(), large);
    let ServiceMessage::Ready { plugin, .. } = client.recv() else { panic!("not ready") };
    assert_eq!(plugin, Some(expected));
    // A second plugin ends the session.
    client.send(&ClientMessage::LoadPlugin(plugin_code(1)));
    assert!(matches!(client.service.take().unwrap().join().unwrap(), Err(ServiceError::Protocol(_))));
}

#[test]
fn a_plugin_host_without_its_plugin_never_gets_ready() {
    let (mut client, loaded) = plugin_service(false);
    client.handshake(PROTOCOL_VERSION);
    client.request_of(None, Request::Capabilities);
    assert!(matches!(client.service.take().unwrap().join().unwrap(), Err(ServiceError::Protocol(_))));
    assert!(loaded.try_recv().is_err(), "nothing was loaded");

    let (mut client, _loaded) = plugin_service(true);
    client.handshake(PROTOCOL_VERSION);
    client.send(&ClientMessage::LoadPlugin(plugin_code(1)));
    // It stopped before `Ready` (whose sending is what follows the load).
    assert_eq!(client.service.take().unwrap().join().unwrap(), Err(ServiceError::Load("not a component".into())));
}

/// The bank helper's service runs no plugin.
#[test]
fn the_bank_helper_refuses_a_plugin() {
    let mut client = Client::connected(|_| Err(BankError::cancelled()));
    client.send(&ClientMessage::LoadPlugin(plugin_code(1)));
    assert!(matches!(client.service.take().unwrap().join().unwrap(), Err(ServiceError::Protocol(_))));
}

/// A backend whose sync and list of standing orders are given.
struct HeldBackend {
    sync: crate::types::FetchedData,
    listing: HeldListing<kontofux_model::ListedStandingOrder>,
}

impl BankBackend for HeldBackend {
    fn id(&self) -> BackendId {
        fake_id()
    }

    fn capabilities(&mut self) -> Result<Capabilities, BankError> {
        Err(BankError::unsupported("capabilities"))
    }

    fn fetch_account_data(
        &mut self,
        _op: &Operation,
        _connection: &crate::types::ConnectionRef,
        _fetch: &crate::types::FetchRequest,
    ) -> Result<crate::types::FetchedData, BankError> {
        Ok(self.sync.clone())
    }

    fn list_standing_orders(
        &mut self,
        _op: &Operation,
        _connection: &crate::types::ConnectionRef,
        _account: &crate::types::AccountRef,
    ) -> Result<HeldListing<kontofux_model::ListedStandingOrder>, BankError> {
        Ok(self.listing.clone())
    }
}

/// Runs `request` on `backend` through the service and the app's session,
/// over a pipe; its response and in how many frames held orders came.
fn run_through(backend: HeldBackend, request: Request) -> (Result<Response, BankError>, usize) {
    use crate::client::{ClientEvent, ClientSession};

    let (mut client, service) = duplex_pipe().unwrap();
    let serving = thread::spawn(move || {
        let (input, output) = service.into_split();
        serve(backend, input, output, config())
    });
    let mut session = ClientSession::new();
    client.write_all(&framing::frame_bytes(&ClientSession::handshake()).unwrap()).unwrap();
    session.receive_handshake(&framing::read_frame(&mut client).unwrap()).unwrap();
    session.receive(framing::read_message(&mut client).unwrap()).unwrap();
    let message = session.start(request, None, vec![], ClientInfo::default()).unwrap();
    framing::write_message(&mut client, &message).unwrap();
    let mut frames = 0;
    let outcome = loop {
        let message = framing::read_message(&mut client).unwrap();
        frames += usize::from(matches!(message, ServiceMessage::HeldOrders { .. }));
        if let ClientEvent::Finished { outcome, .. } = session.receive(message).unwrap() {
            break outcome;
        }
    };
    framing::write_message(&mut client, &ClientMessage::Shutdown).unwrap();
    serving.join().unwrap().unwrap();
    (outcome, frames)
}

/// A listed standing order as large as the protocol allows, the `n`th.
fn largest_order(n: usize, reference: Option<String>) -> kontofux_model::ListedStandingOrder {
    let text = || format!("{n:06}{}", "x".repeat(validate::MAX_SHORT_TEXT - 6));
    let largest = kontofux_model::Money::from_minor(i64::MAX, kontofux_model::Currency::EUR);
    kontofux_model::ListedStandingOrder {
        payment: kontofux_model::HeldPayment {
            payee_name: text(),
            payee_iban: text(),
            payee_bic: Some(text()),
            amount: largest,
            purpose: text(),
            end_to_end_reference: Some(text()),
        },
        schedule: kontofux_model::StandingOrderSchedule {
            period: kontofux_model::StandingOrderPeriod::Monthly,
            cycle: 99,
            execution_day: 99,
            first_execution: Some(kontofux_model::Date::MAX),
            last_execution: Some(kontofux_model::Date::MAX),
        },
        suspension: Some(kontofux_model::ListedSuspension {
            yearly: true,
            from: Some(kontofux_model::Date::MAX),
            end: Some(kontofux_model::StandingOrderSuspension::Until(kontofux_model::Date::MAX)),
            amount: Some(largest),
        }),
        change: kontofux_model::Availability::BankDecides,
        suspend: kontofux_model::Availability::BankDecides,
        delete: kontofux_model::Availability::BankDecides,
        backend_ref: reference,
        extras: kontofux_model::BankExtras::default(),
    }
}

/// The largest list the user can ask for, each order with the longest
/// reference: far more than a frame holds.
#[test]
fn a_full_list_of_held_orders_with_references_arrives_complete() {
    let reference = |n| Some(format!("{n:06}{}", "r".repeat(validate::MAX_HELD_REF_LEN - 6)));
    let orders = (0..validate::MAX_HELD_ORDERS).map(|n| largest_order(n, reference(n))).collect();
    let listing = HeldListing { orders, cut_short: true, left_out: u32::MAX };
    let whole =
        ServiceMessage::Response { request: RequestId(1), outcome: Ok(Response::StandingOrders(listing.clone())) };
    assert!(matches!(framing::encode_message(&whole), Err(FrameError::Encode)), "more than one frame");

    let backend = HeldBackend { sync: crate::types::FetchedData::default(), listing: listing.clone() };
    let request = Request::ListStandingOrders { connection: connection(), account: Default::default() };
    let (outcome, frames) = run_through(backend, request);

    assert!(outcome == Ok(Response::StandingOrders(listing)), "changed on the way");
    assert!(frames > 1);
}

/// A sync with as many lists of held orders and as large a depot as it may
/// carry still brings all of it: the lists never cost the account data their
/// frame. (The statements have no texts of the bank here.)
#[test]
fn a_sync_with_everything_at_its_maximum_arrives_complete() {
    use crate::held::{AccountHeldOrders, HeldOrdersFetch};
    use crate::instant::{InstantAnswer, InstantOrder, InstantOutcome};
    use crate::types::{
        AccountData, AccountFetch, AccountFetchResult, AccountRef, FetchRequest, FetchedData, SyncStatements,
        SyncStatementsResult,
    };

    let accounts = 0..validate::MAX_CHOICES;
    // As long as the backend's references are in practice.
    let account = |n: usize| AccountRef {
        backend_ref: Some(format!("a1.{n:0125}")),
        iban: Some(format!("DE{n:020}")),
        account_number: Some(format!("{n:010}")),
        sub_account_id: None,
        bank_code: Some("12030000".into()),
    };
    let per_depot = validate::MAX_DEPOT_POSITIONS;
    let depots = validate::MAX_POSITIONS_TOTAL / per_depot;
    let refused = || {
        let error = BankError::new(BankErrorKind::Rejected, "d".repeat(validate::MAX_SHORT_TEXT));
        error.with_bank_message(&"m".repeat(crate::display::MAX_MESSAGE))
    };
    let full = validate::MAX_HELD_ORDERS_TOTAL / validate::MAX_HELD_ORDERS;
    let data = |n: usize| AccountData {
        holdings: (n < depots).then(|| largest_holdings(n * per_depot..(n + 1) * per_depot)),
        ..AccountData::default()
    };
    let sync = FetchedData {
        accounts: accounts.clone().map(|n| AccountFetchResult { account: account(n), outcome: Ok(data(n)) }).collect(),
        held_orders: accounts
            .clone()
            .map(|n| AccountHeldOrders {
                account: account(n),
                standing_orders: Some(if n < full {
                    let orders = (0..validate::MAX_HELD_ORDERS).map(|order| largest_order(order, None)).collect();
                    SyncHeldOrders::Read(HeldListing { orders, cut_short: true, left_out: u32::MAX })
                } else {
                    SyncHeldOrders::failed(refused())
                }),
                scheduled_transfers: Some(SyncHeldOrders::failed(refused())),
            })
            .collect(),
        instant_orders: (0..validate::MAX_INSTANT_ORDERS as u64)
            .map(|n| InstantAnswer {
                order_ref: u64::MAX - n,
                outcome: InstantOutcome::Reported { status: InstantStatus::InProcess, code: Some(u8::MAX) },
            })
            .collect(),
        statements: accounts
            .clone()
            .map(|n| SyncStatementsResult { account: account(n), outcome: SyncStatements::Skipped })
            .collect(),
    };
    let fetch = FetchRequest {
        accounts: accounts
            .clone()
            .map(|n| AccountFetch {
                account: account(n),
                balances: true,
                transactions: None,
                pending_list: false,
                holdings: true,
                depot_movements: None,
            })
            .collect(),
        held_orders: accounts
            .clone()
            .map(|n| HeldOrdersFetch {
                account: account(n),
                standing_orders: true,
                scheduled_transfers: true,
                ask_for_tan: true,
            })
            .collect(),
        instant_orders: (0..validate::MAX_INSTANT_ORDERS)
            .map(|n| InstantOrder {
                order_ref: u64::MAX - n as u64,
                account: account(n),
                order_id: "i".repeat(validate::MAX_SHORT_TEXT),
            })
            .collect(),
        statements: accounts.map(account).collect(),
        movements_without_tan: false,
    };
    let mut outcome = Ok(Response::AccountData(sync.clone()));
    assert_eq!(
        take_ahead(&mut outcome).held_orders.iter().map(|(_, orders)| orders.len()).sum::<usize>(),
        full * 1_000
    );
    let frame = framing::encode_message(&ServiceMessage::Response { request: RequestId(1), outcome }).unwrap();
    assert!(frame.len() + validate::MAX_EXTRAS_IN_RESPONSE < framing::MAX_MESSAGE_LEN, "{}", frame.len());

    let backend = HeldBackend { sync: sync.clone(), listing: HeldListing::all(vec![]) };
    let (outcome, frames) = run_through(backend, Request::FetchAccountData { connection: connection(), fetch });

    assert!(outcome == Ok(Response::AccountData(sync)), "changed on the way");
    assert!(frames > full);
}
