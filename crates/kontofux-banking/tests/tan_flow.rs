/* tan_flow.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Every kind of TAN challenge end to end, the way the app sees it: a fake
//! backend asks for strong authentication through the `Operation`, the
//! service sends the prompt over a pipe, the app's `ClientSession`
//! receives it, the "user" reads the challenge (flicker code, image, …) and
//! answers or cancels, and the backend gets the answer back. A decoupled
//! approval stays open while the backend checks with the bank, until the
//! backend closes it.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kontofux_banking::client::{ClientEvent, ClientSession};
use kontofux_banking::framing;
use kontofux_banking::hhd::FlickerCode;
use kontofux_banking::image::TanImage;
use kontofux_banking::protocol::{ClientMessage, ServiceMessage};
use kontofux_banking::service::{serve, ServiceConfig};
use kontofux_banking::testing::duplex_pipe;
use kontofux_banking::{
    Answer, BankBackend, BankError, BankErrorKind, Capabilities, ClientInfo, ConnectionProtocol, ConnectionRef,
    DecoupledPrompt, Event, Operation, Prompt, Request, Response, Secret, SetupRequest, SetupResponse,
    SupportedOperations, SupportedTanKinds, TanChallenge, TanPrompt, WaitEnd,
};
use kontofux_model::{BackendId, ConnectionKind, FinTsPinTan};

const TAN: &str = "123456";
/// A chipTAN payload (the encoded flicker code).
const FLICKER: &str = "1784011049063F059876543210041234567844312C303019";

fn backend_id() -> BackendId {
    BackendId::new("faketan").unwrap()
}

fn image() -> TanImage {
    TanImage::new(120, 120, vec![0x80; 120 * 120 * 4]).unwrap()
}

/// How the fake bank wants this login to authenticate.
#[derive(Debug, Clone)]
enum Sca {
    Tan(TanChallenge),
    /// Approval in the app: the bank has it at the `approved_at`-th status
    /// request; the backend asks every `wait` by itself.
    Decoupled {
        approved_at: usize,
        wait: Duration,
    },
}

/// What the fake bank saw.
#[derive(Default)]
struct Bank {
    tans: Vec<String>,
    status_requests: usize,
}

struct FakeBackend {
    sca: Sca,
    bank: Arc<Mutex<Bank>>,
}

impl FakeBackend {
    fn authenticate(&self, op: &Operation) -> Result<(), BankError> {
        match &self.sca {
            Sca::Tan(challenge) => {
                let prompt = TanPrompt {
                    text: "Please enter the TAN.".into(),
                    challenge: challenge.clone(),
                    medium: Some("Mein Handy".into()),
                    payee_check: None,
                    min_len: 6,
                    max_len: 6,
                    numeric: true,
                    skippable: false,
                };
                let tan = op.ask_tan(prompt)?;
                self.bank.lock().unwrap().tans.push(tan.expose().to_owned());
                if tan.expose() == TAN {
                    Ok(())
                } else {
                    Err(BankError::new(BankErrorKind::Rejected, "result 9941"))
                }
            }
            Sca::Decoupled { approved_at, wait } => {
                // Like a backend on the library's challenges: keep the
                // approval open and ask the bank every `wait`, or when the
                // user says so; after such a check that comes too early, ask
                // the user again.
                let mut retry = false;
                loop {
                    let prompt = DecoupledPrompt {
                        text: "Bitte in der App freigeben.".into(),
                        polls_left: None,
                        automatic: true,
                        retry,
                        payee_check: None,
                        skippable: false,
                    };
                    let mut approval = op.await_approval(prompt)?;
                    loop {
                        let end = approval.wait(*wait)?;
                        let mut bank = self.bank.lock().unwrap();
                        bank.status_requests += 1;
                        if bank.status_requests >= *approved_at {
                            op.emit(Event::BankMessage { subject: "Hinweis".into(), text: "Freigegeben.".into() });
                            return Ok(());
                        }
                        if end == WaitEnd::CheckNow {
                            break;
                        }
                    }
                    retry = true;
                }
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
            backend_name: "Fake TAN bank".into(),
            components: vec![],
            protocols: vec![ConnectionProtocol::FinTsPinTan],
            verification_of_payee: false,
            operations: SupportedOperations { setup: true, ..SupportedOperations::default() },
            tan_kinds: SupportedTanKinds {
                text: true,
                chiptan_manual: true,
                chiptan_flicker: true,
                image: true,
                decoupled: true,
            },
        })
    }

    fn setup(&mut self, op: &Operation, request: &SetupRequest) -> Result<SetupResponse, BankError> {
        match request {
            SetupRequest::RefreshAccounts { .. } => {
                self.authenticate(op)?;
                Ok(SetupResponse::Accounts(Vec::new()))
            }
            _ => Err(BankError::unsupported("this setup step")),
        }
    }
}

/// The outcome of one run, every prompt the app received and every event.
struct Run {
    outcome: Result<Response, BankError>,
    prompts: Vec<Prompt>,
    /// Prompts the service closed while they were open.
    closed: usize,
    events: Vec<Event>,
}

/// What the user does about a prompt.
enum Act {
    Answer(Answer),
    /// Nothing: the prompt stays open.
    Wait,
    /// Cancels the whole operation.
    CancelAll,
}

/// Runs `request` against a backend demanding `sca`, acting on prompts as
/// `reply` says.
fn run(sca: Sca, request: Request, mut reply: impl FnMut(&Prompt) -> Act) -> (Run, Arc<Mutex<Bank>>) {
    let bank = Arc::new(Mutex::new(Bank::default()));
    let backend = FakeBackend { sca, bank: Arc::clone(&bank) };
    let (mut client, service) = duplex_pipe().unwrap();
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
    assert!(matches!(session.receive(ready).unwrap(), ClientEvent::Ready(_)));
    let start = session.start(request, None, vec![], ClientInfo::default()).unwrap();
    framing::write_message(&mut client, &start).unwrap();

    let (mut prompts, mut closed, mut events) = (Vec::new(), 0, Vec::new());
    let outcome = loop {
        let message: ServiceMessage = framing::read_message(&mut client).unwrap();
        match session.receive(message).unwrap() {
            ClientEvent::Prompt { id, prompt } => {
                let message = match reply(&prompt) {
                    Act::Answer(answer) => session.answer(id, answer),
                    Act::Wait => None,
                    Act::CancelAll => session.cancel(),
                };
                prompts.push(prompt);
                if let Some(message) = message {
                    framing::write_message(&mut client, &message).unwrap();
                }
            }
            ClientEvent::PromptClosed(id) => {
                assert!(!session.is_prompt_open(id));
                closed += 1;
            }
            ClientEvent::Event(event) => events.push(event),
            ClientEvent::Finished { outcome, .. } => break outcome,
            ClientEvent::Checkpoint { .. } => panic!("no checkpoint while reading"),
            ClientEvent::Received | ClientEvent::Ready(_) => {}
        }
    };
    framing::write_message(&mut client, &ClientMessage::Shutdown).unwrap();
    thread.join().unwrap().unwrap();
    (Run { outcome, prompts, closed, events }, bank)
}

fn refresh() -> Request {
    Request::Setup(SetupRequest::RefreshAccounts {
        connection: ConnectionRef {
            kind: ConnectionKind::FinTsPinTan(FinTsPinTan {
                bank_code: "12030000".into(),
                bic: None,
                server_url: "https://fints.example.com/".into(),
                user_id: "login".into(),
                customer_id: None,
                tan_method: None,
                tan_medium: None,
            }),
            backend_ref: Some("1".into()),
        },
    })
}

fn tan(text: &str) -> Act {
    Act::Answer(Answer::Secret(Secret::new(text.into())))
}

fn the_challenge(run: &Run) -> &TanChallenge {
    match &run.prompts[..] {
        [Prompt::Tan(prompt)] => &prompt.challenge,
        other => panic!("{other:?}"),
    }
}

fn succeeded(run: &Run) -> bool {
    matches!(run.outcome, Ok(Response::Setup(SetupResponse::Accounts(_))))
}

fn cancelled(run: &Run) -> bool {
    matches!(&run.outcome, Err(error) if error.kind == BankErrorKind::Cancelled)
}

/// Every TAN kind, each answered and each cancelled at the prompt.
fn tan_kinds() -> Vec<TanChallenge> {
    vec![
        TanChallenge::Text,
        TanChallenge::ChipTanManual { code: None },
        TanChallenge::ChipTanManual { code: Some(FLICKER.into()) },
        TanChallenge::Flicker { code: FLICKER.into() },
        TanChallenge::Image(image()),
        TanChallenge::Unsupported,
    ]
}

#[test]
fn every_tan_kind_reaches_the_app_intact_and_its_tan_the_bank() {
    for challenge in tan_kinds() {
        let (run, bank) = run(Sca::Tan(challenge.clone()), refresh(), |_| tan(TAN));
        assert!(succeeded(&run), "{challenge:?}: {:?}", run.outcome);
        assert_eq!(the_challenge(&run), &challenge);
        assert!(matches!(&run.prompts[0], Prompt::Tan(TanPrompt { medium: Some(m), .. }) if m == "Mein Handy"));
        assert_eq!(bank.lock().unwrap().tans, [TAN]);
    }
}

#[test]
fn cancelling_any_tan_prompt_cancels_the_operation() {
    for challenge in tan_kinds() {
        // Declining the prompt, and cancelling the whole operation.
        for cancel_all in [false, true] {
            let (run, bank) = run(Sca::Tan(challenge.clone()), refresh(), |_| declining(cancel_all));
            assert!(cancelled(&run), "{challenge:?}: {:?}", run.outcome);
            assert!(bank.lock().unwrap().tans.is_empty());
        }
    }
}

#[test]
fn the_app_can_render_and_explain_a_flicker_code() {
    let (run, _) = run(Sca::Tan(TanChallenge::Flicker { code: FLICKER.into() }), refresh(), |prompt| {
        let Prompt::Tan(TanPrompt { challenge: TanChallenge::Flicker { code }, .. }) = prompt else { panic!() };
        // What the UI does with it: frames to flash, parts for manual entry.
        let code = FlickerCode::from_payload(code).unwrap();
        assert!(!code.frames().is_empty());
        assert_eq!(code.start_code(), "1049063");
        tan(TAN)
    });
    assert!(succeeded(&run));
}

#[test]
fn the_app_receives_decoded_pixels() {
    let (run, _) = run(Sca::Tan(TanChallenge::Image(image())), refresh(), |prompt| {
        let Prompt::Tan(TanPrompt { challenge: TanChallenge::Image(image), .. }) = prompt else { panic!() };
        assert_eq!((image.width(), image.height(), image.rgba().len()), (120, 120, 120 * 120 * 4));
        tan(TAN)
    });
    assert!(succeeded(&run));
}

#[test]
fn a_wrong_tan_is_rejected_by_the_bank() {
    let (run, _) = run(Sca::Tan(TanChallenge::Flicker { code: FLICKER.into() }), refresh(), |_| tan("000000"));
    assert!(matches!(&run.outcome, Err(error) if error.kind == BankErrorKind::Rejected));
}

#[test]
fn a_malformed_challenge_never_reaches_the_app() {
    // A backend bug: a flicker code with a wrong checksum, an image that
    // isn't one. The operation fails cleanly instead of asking.
    let bad = [
        TanChallenge::Flicker { code: "1784011049063F059876543210041234567844312C303018".into() },
        TanChallenge::ChipTanManual { code: Some("not a code".into()) },
        TanChallenge::Image(
            postcard::from_bytes(&postcard::to_stdvec(&(120u32, 120u32, vec![0u8; 7])).unwrap()).unwrap(),
        ),
    ];
    for challenge in bad {
        let (run, bank) = run(Sca::Tan(challenge.clone()), refresh(), |prompt| panic!("asked {prompt:?}"));
        assert!(run.prompts.is_empty());
        assert!(cancelled(&run), "{challenge:?}: {:?}", run.outcome);
        assert!(bank.lock().unwrap().tans.is_empty());
    }
}

/// Declining a prompt, or cancelling the whole operation.
fn declining(cancel_all: bool) -> Act {
    if cancel_all {
        Act::CancelAll
    } else {
        Act::Answer(Answer::Cancel)
    }
}

fn decoupled(approved_at: usize, wait: Duration) -> Sca {
    Sca::Decoupled { approved_at, wait }
}

fn retries(run: &Run) -> Vec<bool> {
    run.prompts
        .iter()
        .map(|prompt| match prompt {
            Prompt::Decoupled(prompt) => prompt.retry,
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn an_approval_stays_open_while_the_backend_checks_until_the_bank_has_it() {
    let (run, bank) = run(decoupled(3, Duration::from_millis(10)), refresh(), |_| Act::Wait);
    assert!(succeeded(&run), "{:?}", run.outcome);
    assert_eq!(retries(&run), [false], "one prompt for every check");
    assert_eq!(run.closed, 1, "closed by the backend once the bank had the approval");
    assert_eq!(bank.lock().unwrap().status_requests, 3);
    assert!(run.events.contains(&Event::BankMessage { subject: "Hinweis".into(), text: "Freigegeben.".into() }));
}

#[test]
fn checking_now_too_early_asks_again() {
    // The backend would wait far longer than the test: every check is the
    // user's.
    let (run, bank) = run(decoupled(3, Duration::from_secs(60)), refresh(), |_| Act::Answer(Answer::CheckNow));
    assert!(succeeded(&run), "{:?}", run.outcome);
    assert_eq!(retries(&run), [false, true, true]);
    assert_eq!(run.closed, 0, "each prompt was answered");
    assert_eq!(bank.lock().unwrap().status_requests, 3);
}

#[test]
fn cancelling_the_approval_cancels_the_operation() {
    for cancel_all in [false, true] {
        let (run, bank) = run(decoupled(1, Duration::from_secs(60)), refresh(), |_| declining(cancel_all));
        assert!(cancelled(&run), "{:?}", run.outcome);
        assert_eq!(bank.lock().unwrap().status_requests, 0);
    }
}

#[test]
fn the_supported_tan_kinds_are_reported() {
    let (run, _) = run(Sca::Tan(TanChallenge::Text), Request::Capabilities, |prompt| panic!("asked {prompt:?}"));
    let Ok(Response::Capabilities(capabilities)) = run.outcome else { panic!("{:?}", run.outcome) };
    assert!(capabilities.tan_kinds.chiptan_flicker && capabilities.tan_kinds.decoupled);
}
