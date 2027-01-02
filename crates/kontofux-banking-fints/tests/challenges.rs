/* challenges.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The bank's challenges and the login's PIN against the library's mock
//! bank (never the network, never a real bank): every kind of challenge
//! reaches the app as the prompt it shows, the user's answers reach the
//! bank, and a refused PIN is never sent twice.

mod support;

use std::time::Duration;

use kontofux_banking::{
    Answer, BankError, BankErrorKind, Event, Interrupted, PayeeCheck, Prompt, Secret, TanChallenge, TanPrompt,
};
use kontofux_banking_fints::challenge::{Asking, Failure, PayeeNote, Session};
use kontofux_banking_fints::credentials::Pins;
use kontofux_banking_fints::store::Checkpoints;
use kontofux_fints_banking::{Speed, Transfer};
use kontofux_fints_testkit::bank::{
    MockBalance, MockBank, MockTanMedium, MockTanMethod, PayeeOutcome, Sca, Scenario, Transaction,
};
use kontofux_fints_testkit::fixtures;
use kontofux_model::PayeeVerification;

use crate::support::{login, run, set_up, set_up_with, Run};

/// A raw HHD 1.4 chipTAN challenge and the flicker payload the app gets.
const RAW_CHIPTAN: &[u8] = b"039870110490631098765432100812345678041,00";
const FLICKER: &str = "1784011049063F059876543210041234567844312C303019";

fn pin(text: &str) -> Answer {
    Answer::Secret(Secret::new(text.into()))
}

/// A bank whose balance needs strong authentication with `method`.
fn bank_with(method: MockTanMethod) -> Scenario {
    let balance = MockBalance::new(fixtures::iban(fixtures::IBAN), fixtures::euros(100), fixtures::date(1, 2));
    Scenario::new().tan_methods(vec![method]).balance(balance).sca(Transaction::Balance, Sca::Required)
}

fn two_step() -> MockTanMethod {
    MockTanMethod::two_step(fixtures::tan_method(), "chipTAN optisch")
}

fn decoupled() -> MockTanMethod {
    MockTanMethod::decoupled(fixtures::decoupled_method(), "pushTAN 2.0")
}

/// An operation on the mock bank set up with `method`, its record kept.
fn operation(mock: &MockBank, method: &MockTanMethod) -> Run {
    let state = set_up_with(mock, method.id());
    run(mock, Some(state), Checkpoints::Available)
}

/// Logs in and reads the balance, answering challenges through the
/// operation's prompts.
fn read_balance(run: &mut Run) -> Result<(), Failure> {
    let mut pins = Pins::new(&run.op, &login());
    let mut payee = PayeeNote::default();
    let mut asking = Asking::Required;
    let mut session = Session::new(&mut run.bank, &mut pins, &run.op, &mut payee, &mut asking);
    session.run(|bank, credentials| bank.login(credentials))?;
    let account = session.bank.known_accounts()[0].clone();
    session.run(|bank, credentials| bank.balance(credentials, &account)).map(drop)
}

fn kind(failure: Failure) -> BankErrorKind {
    BankError::from(failure).kind
}

fn tan_prompt(run: &Run) -> TanPrompt {
    let prompts = run.script.prompts();
    let [Prompt::Secret(_), Prompt::Tan(prompt)] = prompts.as_slice() else { panic!("{prompts:?}") };
    prompt.clone()
}

fn pin_verdicts(run: &Run) -> Vec<bool> {
    let events = run.script.events();
    events
        .iter()
        .filter_map(|event| if let Event::PinChecked { accepted, .. } = event { Some(*accepted) } else { None })
        .collect()
}

// -- PIN ---------------------------------------------------------------------

#[test]
fn the_pin_is_asked_once_for_the_login_and_its_acceptance_reported() {
    let mock = MockBank::new(bank_with(two_step()));
    let mut run = operation(&mock, &two_step());
    run.script.answer(pin(fixtures::PIN));
    run.script.answer(pin(fixtures::TAN));

    read_balance(&mut run).unwrap();

    let prompts = run.script.prompts();
    let Prompt::Secret(secret) = &prompts[0] else { panic!("{prompts:?}") };
    assert_eq!(secret.login.as_deref(), Some(login().as_str()));
    assert_eq!(prompts.iter().filter(|prompt| matches!(prompt, Prompt::Secret(_))).count(), 1, "asked once");
    assert_eq!(pin_verdicts(&run), [true]);
}

#[test]
fn a_wrong_pin_fails_the_operation_and_is_never_sent_again() {
    let mock = MockBank::new(bank_with(two_step()));
    let mut run = operation(&mock, &two_step());
    run.script.answer(pin("99999"));
    let mut pins = Pins::new(&run.op, &login());
    let mut payee = PayeeNote::default();
    let mut asking = Asking::Required;
    let mut session = Session::new(&mut run.bank, &mut pins, &run.op, &mut payee, &mut asking);

    let failure = BankError::from(session.run(|bank, credentials| bank.login(credentials)).unwrap_err());

    assert_eq!(failure.kind, BankErrorKind::BadCredentials);
    assert_eq!(failure.bank_message.as_deref(), Some("9942 PIN ungültig."));
    assert_eq!(mock.ledger().refused_pins(), 1);
    // The operation can't send it again, nor ask for another.
    let sent = mock.ledger().messages().len();
    let again = session.run(|bank, credentials| bank.login(credentials)).unwrap_err();
    assert_eq!(kind(again), BankErrorKind::BadCredentials);
    assert_eq!(mock.ledger().messages().len(), sent, "nothing sent");
    assert_eq!(run.script.prompts().len(), 1, "nobody asked");
    assert_eq!(pin_verdicts(&run), [false]);
}

/// Regression: the log detail carried the bank's text, which can name
/// accounts, payees or amounts, into the journal.
#[test]
fn the_banks_text_goes_to_the_user_never_into_the_logged_detail() {
    let mock = MockBank::new(bank_with(two_step()));
    let mut run = operation(&mock, &two_step());
    run.script.answer(pin("99999"));

    let failure = BankError::from(read_balance(&mut run).unwrap_err());

    assert_eq!(failure.bank_message.as_deref(), Some("9942 PIN ungültig."));
    assert!(failure.detail.contains("9942"), "the codes are logged: {}", failure.detail);
    assert!(!failure.detail.contains("ungültig"), "{}", failure.detail);
}

#[test]
fn a_locked_access_is_reported_as_such_and_refuses_the_pin() {
    // Set up before the bank locked the access.
    let state = set_up(&MockBank::new(bank_with(two_step())));
    let mock = MockBank::new(bank_with(two_step()).pin_locked());
    let mut run = run(&mock, Some(state), Checkpoints::Available);
    run.script.answer(pin(fixtures::PIN));

    assert_eq!(kind(read_balance(&mut run).unwrap_err()), BankErrorKind::AccessBlocked);
    assert_eq!(pin_verdicts(&run), [false]);
}

#[test]
fn declining_the_pin_sends_nothing() {
    let mock = MockBank::new(bank_with(two_step()));
    let mut run = operation(&mock, &two_step());
    let sent = mock.ledger().messages().len();
    run.script.answer(Answer::Cancel);

    assert_eq!(kind(read_balance(&mut run).unwrap_err()), BankErrorKind::Cancelled);
    assert_eq!(mock.ledger().messages().len(), sent);
    assert!(pin_verdicts(&run).is_empty());
}

// -- TAN ---------------------------------------------------------------------

#[test]
fn a_text_challenge_shows_the_banks_text_and_its_tan_reaches_the_bank() {
    let method = MockTanMethod::two_step(fixtures::tan_method(), "smsTAN").challenge_text("TAN an Handy gesendet");
    let mock = MockBank::new(bank_with(method.clone()));
    let mut run = operation(&mock, &method);
    run.script.answer(pin(fixtures::PIN));
    run.script.answer(pin(fixtures::TAN));

    read_balance(&mut run).unwrap();

    let prompt = tan_prompt(&run);
    assert_eq!((prompt.challenge, prompt.text.as_str()), (TanChallenge::Text, "TAN an Handy gesendet"));
}

#[test]
fn chiptan_data_becomes_a_flicker_code() {
    let method = two_step().hhd_uc(RAW_CHIPTAN);
    let mock = MockBank::new(bank_with(method.clone()));
    let mut run = operation(&mock, &method);
    run.script.answer(pin(fixtures::PIN));
    run.script.answer(pin(fixtures::TAN));

    read_balance(&mut run).unwrap();

    assert_eq!(tan_prompt(&run).challenge, TanChallenge::Flicker { code: FLICKER.into() });
}

#[test]
fn a_phototan_image_arrives_decoded() {
    let png = include_bytes!("../../kontofux-banking/tests/fixtures/tan-4x3.png");
    let method = MockTanMethod::two_step(fixtures::tan_method(), "photoTAN").image("image/png", png);
    let mock = MockBank::new(bank_with(method.clone()));
    let mut run = operation(&mock, &method);
    run.script.answer(pin(fixtures::PIN));
    run.script.answer(pin(fixtures::TAN));

    read_balance(&mut run).unwrap();

    let TanChallenge::Image(image) = tan_prompt(&run).challenge else { panic!("not an image") };
    assert_eq!((image.width(), image.height()), (4, 3));
}

#[test]
fn the_tan_medium_is_named() {
    let method = two_step().medium_required();
    let scenario = bank_with(method.clone()).tan_media(vec![MockTanMedium::active(fixtures::tan_medium())]);
    let mock = MockBank::new(scenario);
    let state = {
        let mut setup = run(&mock, None, Checkpoints::Unavailable);
        let step = setup.bank.synchronize(&fixtures::credentials()).unwrap();
        support::finish(&mut setup.bank, step);
        setup.bank.select_tan_method(method.id()).unwrap();
        setup.bank.select_tan_medium(fixtures::tan_medium()).unwrap();
        let step = setup.bank.login(&fixtures::credentials()).unwrap();
        support::finish(&mut setup.bank, step);
        setup.bank.logout(&fixtures::credentials()).unwrap();
        setup.op.backend_state().unwrap()
    };
    let mut run = run(&mock, Some(state), Checkpoints::Available);
    run.script.answer(pin(fixtures::PIN));
    run.script.answer(pin(fixtures::TAN));

    read_balance(&mut run).unwrap();

    assert_eq!(tan_prompt(&run).medium.as_deref(), Some(fixtures::TAN_MEDIUM));
}

#[test]
fn a_wrong_tan_is_the_banks_refusal_and_the_pin_was_accepted() {
    let mock = MockBank::new(bank_with(two_step()));
    let mut run = operation(&mock, &two_step());
    run.script.answer(pin(fixtures::PIN));
    run.script.answer(pin("000000"));

    assert_eq!(kind(read_balance(&mut run).unwrap_err()), BankErrorKind::TanRefused);
    assert_eq!(pin_verdicts(&run), [true]);
}

#[test]
fn declining_the_tan_cancels_the_call_and_sends_nothing() {
    let messages = |tan: Answer| {
        let mock = MockBank::new(bank_with(two_step()));
        let mut run = operation(&mock, &two_step());
        let before = mock.ledger().messages().len();
        run.script.answer(pin(fixtures::PIN));
        run.script.answer(tan);
        let result = read_balance(&mut run).map_err(kind);
        (result, mock.ledger().messages().len() - before)
    };

    let (declined, sent) = messages(Answer::Cancel);
    let (answered, sent_with_tan) = messages(pin(fixtures::TAN));

    assert_eq!((declined, answered), (Err(BankErrorKind::Cancelled), Ok(())));
    assert_eq!(sent + 1, sent_with_tan, "only the answer to the challenge is missing");
}

// -- Decoupled ----------------------------------------------------------------

fn approval_prompts(run: &Run) -> Vec<kontofux_banking::DecoupledPrompt> {
    run.script
        .prompts()
        .into_iter()
        .filter_map(|prompt| if let Prompt::Decoupled(prompt) = prompt { Some(prompt) } else { None })
        .collect()
}

#[test]
fn an_approval_is_checked_automatically_while_its_prompt_stays_open() {
    let method = decoupled().approve_after_polls(2);
    let mock = MockBank::new(bank_with(method.clone()));
    let mut run = operation(&mock, &method);
    run.script.answer(pin(fixtures::PIN));
    for _ in 0..3 {
        run.script.elapse();
    }

    read_balance(&mut run).unwrap();

    let prompts = approval_prompts(&run);
    let [prompt] = prompts.as_slice() else { panic!("{prompts:?}") };
    assert!(prompt.automatic && !prompt.retry);
    assert_eq!(prompt.text, "Bitte geben Sie den Auftrag in Ihrer App frei.");
    assert_eq!(mock.ledger().status_requests(), 3);
    assert_eq!(run.script.closed_prompts(), 1, "closed once the bank had the approval");
}

#[test]
fn checking_now_too_early_asks_the_user_again_and_respects_the_banks_wait() {
    let method = decoupled().approve_after_polls(1).wait(Duration::from_secs(2));
    let mock = MockBank::new(bank_with(method.clone()));
    let mut run = operation(&mock, &method);
    run.script.answer(pin(fixtures::PIN));
    run.script.answer(Answer::CheckNow);
    run.script.answer(Answer::CheckNow);

    read_balance(&mut run).unwrap();

    let retries: Vec<bool> = approval_prompts(&run).iter().map(|prompt| prompt.retry).collect();
    assert_eq!(retries, [false, true]);
    assert_eq!(mock.ledger().status_requests(), 2);
    let pauses = run.script.pauses();
    assert_eq!(pauses.len(), 2, "never sooner than the bank's wait: {pauses:?}");
    assert!(pauses.iter().all(|pause| *pause <= Duration::from_secs(2)));
}

#[test]
fn without_automatic_checks_only_the_user_asks_the_bank() {
    let method = decoupled().automatic_polling(false).wait(Duration::ZERO);
    let mock = MockBank::new(bank_with(method.clone()));
    let mut run = operation(&mock, &method);
    run.script.answer(pin(fixtures::PIN));
    run.script.elapse();
    run.script.elapse();
    run.script.answer(Answer::CheckNow);

    read_balance(&mut run).unwrap();

    assert!(!approval_prompts(&run)[0].automatic);
    assert_eq!(mock.ledger().status_requests(), 1);
}

#[test]
fn no_check_beyond_what_the_bank_allows() {
    let method = decoupled().approve_after_polls(5).max_polls(Some(2));
    let mock = MockBank::new(bank_with(method.clone()));
    let mut run = operation(&mock, &method);
    run.script.answer(pin(fixtures::PIN));
    for _ in 0..5 {
        run.script.elapse();
    }

    assert_eq!(kind(read_balance(&mut run).unwrap_err()), BankErrorKind::Cancelled);
    assert_eq!(approval_prompts(&run)[0].polls_left, Some(2));
    assert_eq!(mock.ledger().status_requests(), 2);
}

#[test]
fn giving_up_an_approval_cancels_the_call_without_another_check() {
    for give_up in [Ok(Answer::Cancel), Err(Interrupted::TimedOut)] {
        let mock = MockBank::new(bank_with(decoupled()));
        let mut run = operation(&mock, &decoupled());
        run.script.answer(pin(fixtures::PIN));
        match give_up {
            Ok(answer) => run.script.answer(answer),
            Err(reason) => run.script.fail(reason),
        }

        let failure = read_balance(&mut run).unwrap_err();

        assert_eq!(kind(failure), BankErrorKind::Cancelled);
        assert_eq!(mock.ledger().status_requests(), 0);
    }
}

// -- Cancel and bank messages --------------------------------------------------

#[test]
fn cancelling_the_operation_stops_the_library_before_it_sends() {
    let mock = MockBank::new(bank_with(two_step()));
    let mut run = operation(&mock, &two_step());
    run.script.answer(pin(fixtures::PIN));
    let mut pins = Pins::new(&run.op, &login());
    let mut payee = PayeeNote::default();
    let mut asking = Asking::Required;
    let mut session = Session::new(&mut run.bank, &mut pins, &run.op, &mut payee, &mut asking);
    session.run(|bank, credentials| bank.login(credentials)).unwrap();
    let account = session.bank.known_accounts()[0].clone();
    let sent = mock.ledger().messages().len();

    run.script.cancel();
    let failure = session.run(|bank, credentials| bank.balance(credentials, &account)).unwrap_err();

    assert_eq!(kind(failure), BankErrorKind::Cancelled);
    assert_eq!(mock.ledger().messages().len(), sent, "the cancel token stopped the request");
}

#[test]
fn the_banks_messages_reach_the_app() {
    let scenario =
        bank_with(two_step()).bank_message("Wartungsarbeiten", "Am Sonntag ist Online-Banking nicht erreichbar.");
    let mock = MockBank::new(scenario);
    let mut run = operation(&mock, &two_step());
    run.script.answer(pin(fixtures::PIN));
    run.script.answer(pin(fixtures::TAN));

    read_balance(&mut run).unwrap();

    let message = Event::BankMessage {
        subject: "Wartungsarbeiten".into(),
        text: "Am Sonntag ist Online-Banking nicht erreichbar.".into(),
    };
    assert!(run.script.events().contains(&message), "{:?}", run.script.events());
}

// -- Verification of Payee -----------------------------------------------------

/// Sends a transfer to the mock bank's payee, answering prompts as
/// scripted; returns how many orders the bank executed.
fn transfer(mock: &MockBank, script: impl FnOnce(&Run)) -> (Run, Result<(), Failure>) {
    let mut run = run(mock, Some(set_up(mock)), Checkpoints::Available);
    script(&run);
    let result = {
        let mut pins = Pins::new(&run.op, &login());
        let mut payee = PayeeNote::default();
        let mut asking = Asking::Required;
        let mut session = Session::new(&mut run.bank, &mut pins, &run.op, &mut payee, &mut asking);
        session.run(|bank, credentials| bank.login(credentials)).and_then(|_| {
            let account = session.bank.known_accounts()[0].clone();
            let transfer = Transfer::new(fixtures::PAYEE, fixtures::iban(fixtures::PAYEE_IBAN), fixtures::euros(1250))
                .reference(fixtures::order_ref(1));
            let order = session.bank.prepare_transfer(&account, &transfer, Speed::Standard).map_err(Failure::Bank)?;
            session.run(|bank, credentials| bank.submit(credentials, order)).map(drop)
        })
    };
    (run, result)
}

fn payee_prompt(run: &Run) -> kontofux_banking::PayeeVerificationPrompt {
    let prompts = run.script.prompts();
    prompts
        .into_iter()
        .find_map(|prompt| if let Prompt::PayeeVerification(prompt) = prompt { Some(prompt) } else { None })
        .expect("a payee prompt")
}

#[test]
fn a_payee_mismatch_is_the_users_to_confirm_with_the_banks_notice() {
    let scenario = Scenario::new().payee_check(PayeeOutcome::NoMatch).payee_notice("Der Name passt nicht.");
    let mock = MockBank::new(scenario);
    let (run, result) = transfer(&mock, |run| {
        run.script.answer(pin(fixtures::PIN));
        run.script.answer(Answer::Approved);
        run.script.answer(pin(fixtures::TAN));
    });

    result.unwrap();
    let prompt = payee_prompt(&run);
    assert_eq!(prompt.check, PayeeCheck { result: Some(PayeeVerification::NoMatch), detail: String::new() });
    assert_eq!(prompt.bank_message, "Der Name passt nicht.");
    assert_eq!(mock.ledger().executed().len(), 1);
}

#[test]
fn cancelling_at_the_payee_check_sends_no_order() {
    let mock = MockBank::new(Scenario::new().payee_check(PayeeOutcome::NoMatch));
    let (_, result) = transfer(&mock, |run| {
        run.script.answer(pin(fixtures::PIN));
        run.script.answer(Answer::Cancel);
    });

    assert_eq!(kind(result.unwrap_err()), BankErrorKind::Cancelled);
    assert!(mock.ledger().executed().is_empty());
}

#[test]
fn every_payee_result_reaches_the_app() {
    let outcomes = [
        (
            PayeeOutcome::CloseMatch { actual_name: "Max Mustermann-Weber".into() },
            PayeeCheck {
                result: Some(PayeeVerification::CloseMatch { suggested_name: Some("Max Mustermann-Weber".into()) }),
                detail: String::new(),
            },
        ),
        (
            PayeeOutcome::NotApplicable { reason: Some("Empfängerbank nicht erreichbar".into()) },
            PayeeCheck {
                result: Some(PayeeVerification::NotPossible),
                detail: "Empfängerbank nicht erreichbar".into(),
            },
        ),
    ];
    for (outcome, expected) in outcomes {
        let mock = MockBank::new(Scenario::new().payee_check(outcome));
        let (run, _) = transfer(&mock, |run| {
            run.script.answer(pin(fixtures::PIN));
            run.script.answer(Answer::Cancel);
        });
        assert_eq!(payee_prompt(&run).check, expected);
    }
}

#[test]
fn a_result_still_being_computed_is_asked_for_again_without_the_user() {
    let mock = MockBank::new(Scenario::new().payee_check(PayeeOutcome::pending(2, PayeeOutcome::NoMatch)));
    let (run, _) = transfer(&mock, |run| {
        run.script.answer(pin(fixtures::PIN));
        run.script.answer(Answer::Cancel);
    });

    assert_eq!(payee_prompt(&run).check.result, Some(PayeeVerification::NoMatch));
    assert_eq!(run.script.pauses(), [Duration::from_secs(1); 2]);
    assert_eq!(mock.ledger().payee_checks(), 3);
}

#[test]
fn a_match_that_needs_no_confirmation_is_shown_with_the_tan() {
    let mock = MockBank::new(Scenario::new().payee_check(PayeeOutcome::Match));
    let (run, result) = transfer(&mock, |run| {
        run.script.answer(pin(fixtures::PIN));
        run.script.answer(pin(fixtures::TAN));
    });

    result.unwrap();
    let prompts = run.script.prompts();
    let [Prompt::Secret(_), Prompt::Tan(tan)] = prompts.as_slice() else { panic!("{prompts:?}") };
    assert_eq!(tan.payee_check.as_ref().and_then(|check| check.result.clone()), Some(PayeeVerification::Match));
}

#[test]
fn a_structured_notice_arrives_as_plain_text() {
    let scenario = Scenario::new()
        .payee_check(PayeeOutcome::NoMatch)
        .payee_notice("<p>Name weicht ab.</p><p>Freigabe auf <b>eigenes</b> Risiko.</p>")
        .payee_notice_structured(true);
    let mock = MockBank::new(scenario);
    let (run, _) = transfer(&mock, |run| {
        run.script.answer(pin(fixtures::PIN));
        run.script.answer(Answer::Cancel);
    });

    assert_eq!(payee_prompt(&run).bank_message, "Name weicht ab.\n\nFreigabe auf eigenes Risiko.");
}
