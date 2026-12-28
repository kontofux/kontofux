/* remembered_pin/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_core::plugin::{PluginCredentials, PluginKind};
use kontofux_core::{FinTsPinTan, FinTsTanMethod};

use super::*;
use kontofux_banking::prompt::TanPrompt;
use kontofux_banking::protocol::SetupRequest;
use kontofux_banking::types::{ConnectionRef, FetchRequest, StatementsRequest};

const LOGIN: &str = "7";

fn pin(text: &str) -> LoginSecret {
    LoginSecret::new(text.to_owned()).unwrap()
}

fn pin_prompt(login: Option<&str>) -> Prompt {
    Prompt::Secret(SecretPrompt {
        text: "Enter the PIN".into(),
        min_len: 4,
        max_len: 20,
        numeric: false,
        login: login.map(Into::into),
    })
}

fn ours() -> Prompt {
    pin_prompt(Some(LOGIN))
}

fn typed(text: &str) -> Answer {
    Answer::Secret(Secret::new(text.into()))
}

fn stored(text: &str) -> PinKeeper {
    PinKeeper::new(LOGIN.into(), PinStorage::Stored(pin(text)))
}

fn verdict(accepted: bool) -> Event {
    Event::PinChecked { login: LOGIN.into(), accepted }
}

fn answered_with(action: PinPrompt) -> String {
    match action {
        PinPrompt::Answer(Answer::Secret(secret)) => secret.expose().to_owned(),
        other => panic!("expected an automatic answer, got {other:?}"),
    }
}

#[test]
fn the_stored_pin_answers_this_logins_prompt_once() {
    let mut keeper = stored("12345");
    assert_eq!(answered_with(keeper.on_prompt(&ours())), "12345");
    keeper.on_event(&verdict(true));
    keeper.finish(Ok(()));
    assert!(keeper.take_changes().is_empty());
    assert_eq!(keeper.storage().stored(), Some(&pin("12345")));
    assert!(!keeper.rejection_untold());
}

#[test]
fn other_prompts_are_never_answered_from_the_stored_pin() {
    let mut keeper = stored("12345");
    let tan = Prompt::Tan(TanPrompt {
        text: "Enter the TAN".into(),
        challenge: kontofux_banking::prompt::TanChallenge::Text,
        medium: None,
        payee_check: None,
        min_len: 6,
        max_len: 6,
        numeric: true,
        skippable: false,
    });
    for prompt in [tan, pin_prompt(None), pin_prompt(Some("8")), pin_prompt(Some(""))] {
        assert_eq!(keeper.on_prompt(&prompt), PinPrompt::NotThisLogin, "{prompt:?}");
    }
    // Still unused: this login's prompt gets it.
    assert_eq!(answered_with(keeper.on_prompt(&ours())), "12345");
}

#[test]
fn a_rejected_stored_pin_is_deleted_reported_and_not_sent_again() {
    let mut keeper = stored("12345");
    answered_with(keeper.on_prompt(&ours()));
    keeper.on_event(&verdict(false));
    assert_eq!(keeper.take_changes(), [PinChange::StoredRejected]);
    assert_eq!(keeper.storage(), &PinStorage::Pending);
    assert!(keeper.rejection_untold());

    // The backend asks again: the user is asked (and told), remembering
    // stays checked.
    assert_eq!(keeper.on_prompt(&ours()), PinPrompt::Ask { remember: true, stored_rejected: true });
    assert!(!keeper.rejection_untold());
    // And once more: no repeated notice.
    assert_eq!(keeper.on_prompt(&ours()), PinPrompt::Ask { remember: true, stored_rejected: false });
}

#[test]
fn being_asked_again_after_the_stored_pin_counts_as_rejection() {
    let mut keeper = stored("12345");
    answered_with(keeper.on_prompt(&ours()));
    assert_eq!(keeper.on_prompt(&ours()), PinPrompt::Ask { remember: true, stored_rejected: true });
    assert_eq!(keeper.take_changes(), [PinChange::StoredRejected]);
}

#[test]
fn failing_for_a_wrong_or_blocked_login_deletes_the_stored_pin() {
    for kind in [BankErrorKind::BadCredentials, BankErrorKind::AccessBlocked] {
        let mut keeper = stored("12345");
        answered_with(keeper.on_prompt(&ours()));
        keeper.finish(Err(kind));
        assert_eq!(keeper.take_changes(), [PinChange::StoredRejected], "{kind:?}");
        assert!(keeper.rejection_untold());
    }
}

#[test]
fn a_blocked_login_deletes_even_an_accepted_pin_but_a_later_credentials_error_does_not() {
    let mut keeper = stored("12345");
    answered_with(keeper.on_prompt(&ours()));
    keeper.on_event(&verdict(true));
    keeper.finish(Err(BankErrorKind::BadCredentials));
    assert!(keeper.take_changes().is_empty());

    let mut keeper = stored("12345");
    answered_with(keeper.on_prompt(&ours()));
    keeper.on_event(&verdict(true));
    keeper.finish(Err(BankErrorKind::AccessBlocked));
    assert_eq!(keeper.take_changes(), [PinChange::StoredRejected]);
}

#[test]
fn other_failures_keep_the_stored_pin() {
    for kind in [BankErrorKind::Network, BankErrorKind::Cancelled, BankErrorKind::Rejected, BankErrorKind::TimedOut] {
        let mut keeper = stored("12345");
        answered_with(keeper.on_prompt(&ours()));
        keeper.finish(Err(kind));
        assert!(keeper.take_changes().is_empty(), "{kind:?}");
        assert_eq!(keeper.storage().stored(), Some(&pin("12345")));
    }
}

#[test]
fn an_unsent_stored_pin_is_not_blamed_for_a_failure() {
    let mut keeper = stored("12345");
    keeper.finish(Err(BankErrorKind::BadCredentials));
    keeper.on_event(&verdict(false));
    assert!(keeper.take_changes().is_empty());
}

#[test]
fn a_typed_pin_is_stored_once_the_bank_accepts_it() {
    let mut keeper = PinKeeper::new(LOGIN.into(), PinStorage::Off);
    assert_eq!(keeper.on_prompt(&ours()), PinPrompt::Ask { remember: false, stored_rejected: false });
    keeper.on_answer(&ours(), &typed("4711"), true);
    assert_eq!(keeper.take_changes(), [PinChange::Remember]);
    assert_eq!(keeper.storage(), &PinStorage::Pending);

    keeper.on_event(&verdict(true));
    assert_eq!(keeper.take_changes(), [PinChange::Accepted(pin("4711"))]);
    keeper.finish(Ok(()));
    assert!(keeper.take_changes().is_empty());
    assert_eq!(keeper.storage().stored(), Some(&pin("4711")));
}

#[test]
fn a_successful_operation_counts_as_acceptance() {
    let mut keeper = PinKeeper::new(LOGIN.into(), PinStorage::Pending);
    assert_eq!(keeper.on_prompt(&ours()), PinPrompt::Ask { remember: true, stored_rejected: false });
    keeper.on_answer(&ours(), &typed("4711"), true);
    assert!(keeper.take_changes().is_empty());
    keeper.finish(Ok(()));
    assert_eq!(keeper.take_changes(), [PinChange::Accepted(pin("4711"))]);
}

#[test]
fn a_typed_pin_the_bank_rejects_is_never_stored() {
    let mut keeper = PinKeeper::new(LOGIN.into(), PinStorage::Pending);
    keeper.on_prompt(&ours());
    keeper.on_answer(&ours(), &typed("0000"), true);
    keeper.on_event(&verdict(false));
    keeper.finish(Ok(()));
    assert!(keeper.take_changes().is_empty());
    assert_eq!(keeper.storage(), &PinStorage::Pending);

    for kind in [BankErrorKind::BadCredentials, BankErrorKind::Network, BankErrorKind::Cancelled] {
        let mut keeper = PinKeeper::new(LOGIN.into(), PinStorage::Pending);
        keeper.on_prompt(&ours());
        keeper.on_answer(&ours(), &typed("0000"), true);
        keeper.finish(Err(kind));
        assert!(keeper.take_changes().is_empty(), "{kind:?}");
    }
}

#[test]
fn a_typed_pin_stored_and_then_refused_in_the_same_operation_is_deleted() {
    // Accepted for the first message, then the bank refused or blocked the
    // login (e.g. 9931): like a stored PIN, it is never sent automatically.
    let mut keeper = PinKeeper::new(LOGIN.into(), PinStorage::Pending);
    keeper.on_prompt(&ours());
    keeper.on_answer(&ours(), &typed("4711"), true);
    keeper.on_event(&verdict(true));
    assert_eq!(keeper.take_changes(), [PinChange::Accepted(pin("4711"))]);
    keeper.on_event(&verdict(false));
    assert_eq!(keeper.take_changes(), [PinChange::StoredRejected]);
    assert_eq!(keeper.storage(), &PinStorage::Pending);

    // A later credentials error doesn't undo the bank's acceptance; a
    // blocked login does.
    for (kind, deleted) in [(BankErrorKind::BadCredentials, false), (BankErrorKind::AccessBlocked, true)] {
        let mut keeper = PinKeeper::new(LOGIN.into(), PinStorage::Pending);
        keeper.on_prompt(&ours());
        keeper.on_answer(&ours(), &typed("4711"), true);
        keeper.on_event(&verdict(true));
        keeper.take_changes();
        keeper.finish(Err(kind));
        assert_eq!(keeper.storage().stored().is_none(), deleted, "{kind:?}");
    }
}

#[test]
fn only_the_pin_typed_last_is_stored() {
    let mut keeper = PinKeeper::new(LOGIN.into(), PinStorage::Pending);
    keeper.on_prompt(&ours());
    keeper.on_answer(&ours(), &typed("0000"), true);
    // Asked again without a verdict: the first one is not stored.
    keeper.on_prompt(&ours());
    keeper.on_answer(&ours(), &typed("4711"), true);
    keeper.finish(Ok(()));
    assert_eq!(keeper.take_changes(), [PinChange::Accepted(pin("4711"))]);
}

#[test]
fn a_new_pin_replaces_a_rejected_stored_one() {
    let mut keeper = stored("12345");
    answered_with(keeper.on_prompt(&ours()));
    keeper.on_event(&verdict(false));
    keeper.on_prompt(&ours());
    keeper.on_answer(&ours(), &typed("54321"), true);
    keeper.on_event(&verdict(true));
    keeper.finish(Ok(()));
    assert_eq!(keeper.take_changes(), [PinChange::StoredRejected, PinChange::Accepted(pin("54321"))]);
}

#[test]
fn unchecking_remember_forgets_the_pin() {
    let mut keeper = PinKeeper::new(LOGIN.into(), PinStorage::Pending);
    keeper.on_prompt(&ours());
    keeper.on_answer(&ours(), &typed("4711"), false);
    keeper.on_event(&verdict(true));
    keeper.finish(Ok(()));
    assert_eq!(keeper.take_changes(), [PinChange::Forget]);
    assert_eq!(keeper.storage(), &PinStorage::Off);
}

#[test]
fn answers_to_other_prompts_and_cancellations_change_nothing() {
    let mut keeper = PinKeeper::new(LOGIN.into(), PinStorage::Pending);
    keeper.on_answer(&pin_prompt(Some("8")), &typed("4711"), true);
    keeper.on_answer(&ours(), &Answer::Cancel, false);
    keeper.finish(Ok(()));
    assert!(keeper.take_changes().is_empty());
    assert_eq!(keeper.storage(), &PinStorage::Pending);
}

#[test]
fn verdicts_on_other_logins_are_ignored() {
    let mut keeper = stored("12345");
    answered_with(keeper.on_prompt(&ours()));
    keeper.on_event(&Event::PinChecked { login: "8".into(), accepted: false });
    keeper
        .on_event(&Event::Log { severity: kontofux_banking::prompt::Severity::Error, text: "9942 PIN falsch".into() });
    assert!(keeper.take_changes().is_empty());
}

fn kind(user: &str, method: u32) -> ConnectionKind {
    ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://fints.example.com/".into(),
        user_id: user.into(),
        customer_id: None,
        tan_method: Some(FinTsTanMethod { function: method, name: None }),
        tan_medium: None,
    })
}

fn backend() -> BackendId {
    BackendId::new("fake").unwrap()
}

fn fetch(connection: ConnectionRef) -> Request {
    Request::FetchAccountData {
        connection,
        fetch: FetchRequest {
            held_orders: vec![],
            instant_orders: vec![],
            accounts: vec![],
            movements_without_tan: false,
            statements: vec![],
        },
    }
}

#[test]
fn requests_find_the_keeper_of_exactly_their_connection() {
    let mut db = Database::default();
    let first = db.add_bank_connection("A".into(), kind("alice", 921), backend(), Some("1".into()));
    let second = db.add_bank_connection("B".into(), kind("bob", 921), backend(), Some("2".into()));
    db.change_pin_storage(first, PinChange::Remember);
    db.change_pin_storage(first, PinChange::Accepted(pin("1111")));
    db.change_pin_storage(second, PinChange::Remember);
    db.change_pin_storage(second, PinChange::Accepted(pin("2222")));

    // The TAN method may differ (it's what some requests change).
    let request = fetch(ConnectionRef { kind: kind("bob", 942), backend_ref: Some("2".into()) });
    let (id, mut keeper) = PinKeeper::for_request(&db, &backend(), &request).unwrap();
    assert_eq!(id, second);
    // Only the backend's prompt for login "2" gets bob's PIN; login "1"'s
    // prompt in bob's operation is asked.
    assert_eq!(keeper.on_prompt(&pin_prompt(Some("1"))), PinPrompt::NotThisLogin);
    assert_eq!(answered_with(keeper.on_prompt(&pin_prompt(Some("2")))), "2222");

    let setup = Request::Setup(SetupRequest::RefreshAccounts {
        connection: ConnectionRef { kind: kind("alice", 921), backend_ref: Some("1".into()) },
    });
    assert_eq!(PinKeeper::for_request(&db, &backend(), &setup).unwrap().0, first);
}

#[test]
fn requests_without_a_matching_connection_get_no_keeper() {
    let mut db = Database::default();
    db.add_bank_connection("A".into(), kind("alice", 921), backend(), Some("1".into()));
    let other_backend = BackendId::new("other").unwrap();
    let statements = Request::FetchStatements {
        connection: ConnectionRef { kind: kind("alice", 921), backend_ref: Some("1".into()) },
        request: StatementsRequest { accounts: vec![] },
    };
    let cases = [
        // Another backend's login with the same reference.
        (other_backend.clone(), statements.clone()),
        // Same reference, different login (a stale reference).
        (backend(), fetch(ConnectionRef { kind: kind("mallory", 921), backend_ref: Some("1".into()) })),
        // No or an empty reference, or a login no connection has (setup).
        (backend(), fetch(ConnectionRef { kind: kind("alice", 921), backend_ref: None })),
        (backend(), fetch(ConnectionRef { kind: kind("alice", 921), backend_ref: Some(String::new()) })),
        (backend(), fetch(ConnectionRef { kind: kind("alice", 921), backend_ref: Some("9".into()) })),
        // Requests without a connection.
        (backend(), Request::Capabilities),
        (backend(), Request::Setup(SetupRequest::LookupBank { country: "de".into(), bank_code: "12030000".into() })),
    ];
    for (backend, request) in cases {
        assert!(PinKeeper::for_request(&db, &backend, &request).is_none(), "{request:?}");
    }
    assert!(PinKeeper::for_request(&db, &backend(), &statements).is_some());
}

fn plugin(signer: u8, user: &str) -> ConnectionKind {
    use kontofux_core::plugin::{PluginId, PluginLogin, PluginSetting, PluginSettings, SignerId};
    ConnectionKind::Plugin(PluginLogin {
        plugin: PluginId::new("demo").unwrap(),
        signer: SignerId::from_bytes([signer; 32]),
        settings: PluginSettings::new([PluginSetting { key: "user".into(), value: user.into() }]).unwrap(),
    })
}

/// A plugin login's secret answers only for the same plugin, signer and
/// settings, and never for a FinTS login with the same reference.
#[test]
fn a_plugin_logins_secret_is_found_only_for_exactly_that_login() {
    let mut db = Database::default();
    let backend = BackendId::new("plugin-demo").unwrap();
    let id = db.add_bank_connection("Card".into(), plugin(1, "erika"), backend.clone(), Some("p1.a".into()));
    let request = |kind| fetch(ConnectionRef { kind, backend_ref: Some("p1.a".into()) });
    assert_eq!(PinKeeper::for_request(&db, &backend, &request(plugin(1, "erika"))).map(|found| found.0), Some(id));
    for other in [plugin(2, "erika"), plugin(1, "max"), kind("erika", 921)] {
        assert!(PinKeeper::for_request(&db, &backend, &request(other.clone())).is_none(), "{other:?}");
    }
    let fints = db.add_bank_connection("Bank".into(), kind("alice", 921), backend.clone(), Some("p1.b".into()));
    let plugin_for_fints = fetch(ConnectionRef { kind: plugin(1, "erika"), backend_ref: Some("p1.b".into()) });
    assert!(PinKeeper::for_request(&db, &backend, &plugin_for_fints).is_none(), "connection {fints}");
}

#[test]
fn a_stored_pin_that_doesnt_fit_the_prompt_is_dropped_not_sent() {
    for prompt in [
        // Longer than allowed, shorter than required, not only digits.
        SecretPrompt { max_len: 4, ..secret(&ours()) },
        SecretPrompt { min_len: 6, ..secret(&ours()) },
        SecretPrompt { numeric: true, ..secret(&ours()) },
    ] {
        let mut keeper = stored("1234a");
        let action = keeper.on_prompt(&Prompt::Secret(prompt.clone()));
        assert_eq!(action, PinPrompt::Ask { remember: true, stored_rejected: true }, "{prompt:?}");
        assert_eq!(keeper.take_changes(), [PinChange::StoredRejected]);
        assert_eq!(keeper.storage().stored(), None);
        // Asked again (the typed PIN was wrong): nothing stored to send.
        assert_eq!(keeper.on_prompt(&ours()), PinPrompt::Ask { remember: true, stored_rejected: false });
    }
}

fn secret(prompt: &Prompt) -> SecretPrompt {
    let Prompt::Secret(prompt) = prompt else { panic!("{prompt:?}") };
    prompt.clone()
}

#[test]
fn a_payment_not_sent_for_a_refused_login_counts_as_a_failed_login() {
    let payment = |outcome| {
        Ok(Response::Order(kontofux_banking::OrderResult {
            order_ref: 1,
            outcome,
            payee_verification: None,
            payee_warning_accepted: false,
            instant_status: None,
            extras: kontofux_core::BankExtras::default(),
        }))
    };
    let refused = PaymentOutcome::NotSent(BankError::new(BankErrorKind::AccessBlocked, "9931"));
    assert_eq!(login_outcome(&payment(refused)), Err(BankErrorKind::AccessBlocked));
    assert_eq!(login_outcome(&payment(PaymentOutcome::Accepted)), Ok(()));
    assert_eq!(login_outcome(&payment(PaymentOutcome::Rejected { reason: None, over_tan: true })), Ok(()));
    assert!(login_outcome(&payment(PaymentOutcome::Unknown)).is_err(), "not a success");
    let wrong_pin = PaymentOutcome::NotSent(BankError::new(BankErrorKind::BadCredentials, "9942"));
    assert_eq!(login_outcome(&payment(wrong_pin)), Err(BankErrorKind::BadCredentials));
    assert_eq!(login_outcome(&Ok(Response::StandingOrders(kontofux_banking::HeldListing::all(vec![])))), Ok(()));
    assert_eq!(login_outcome(&Err(BankError::cancelled())), Err(BankErrorKind::Cancelled));

    // The stored PIN goes; a PIN typed with "Remember PIN" isn't stored.
    let mut keeper = stored("12345");
    answered_with(keeper.on_prompt(&ours()));
    keeper.finish(login_outcome(&payment(PaymentOutcome::NotSent(BankError::new(
        BankErrorKind::BadCredentials,
        "9942",
    )))));
    assert_eq!(keeper.take_changes(), [PinChange::StoredRejected]);
    let mut keeper = PinKeeper::new(LOGIN.into(), PinStorage::Pending);
    keeper.on_prompt(&ours());
    keeper.on_answer(&ours(), &typed("54321"), true);
    keeper.take_changes();
    keeper.finish(login_outcome(&payment(PaymentOutcome::Unknown)));
    assert!(keeper.take_changes().is_empty());
    assert_eq!(keeper.storage().stored(), None);
}

// ---------------------------------------------------------------------------
// A plugin login's secret
// ---------------------------------------------------------------------------

const PLUGIN_LOGIN: &str = "p1.AAECAwQFBgcICQoLDA0ODw";

fn permissions(kind: kontofux_core::plugin::PluginKind, credentials: PluginCredentials) -> PluginPermissions {
    PluginPermissions {
        kind,
        hosts: vec!["api.example.org".into()],
        login_hosts: vec![],
        logins: vec![],
        links: kontofux_core::PluginLinks::default(),
        account_types: vec![],
        credentials,
    }
}

fn aggregator(credentials: PluginCredentials) -> PluginPermissions {
    permissions(PluginKind::Aggregator, credentials)
}

fn bundle_prompt(login: &str) -> Prompt {
    Prompt::Credential(kontofux_banking::prompt::CredentialPrompt { message: String::new(), login: login.into() })
}

fn plugin_keeper(secret: &str, permissions: &PluginPermissions) -> PinKeeper {
    PinKeeper::for_plugin(PLUGIN_LOGIN.into(), PinStorage::Stored(pin(secret)), Some(permissions))
}

fn plugin_verdict(accepted: bool) -> Event {
    Event::PinChecked { login: PLUGIN_LOGIN.into(), accepted }
}

fn bundle_answered_with(action: PinPrompt) -> String {
    match action {
        PinPrompt::Answer(Answer::Credential(bundle)) => bundle.expose().to_owned(),
        other => panic!("expected the stored bundle, got {other:?}"),
    }
}

/// A credential bundle answers its own login's credential prompt, once,
/// and may be larger than any PIN.
#[test]
fn a_stored_bundle_answers_its_logins_credential_prompt_once() {
    let bundle = "k".repeat(kontofux_banking::validate::MAX_CREDENTIAL_LEN);
    let mut keeper = plugin_keeper(&bundle, &aggregator(PluginCredentials::CredentialBundle));
    assert_eq!(keeper.on_prompt(&bundle_prompt("p1.BBECAwQFBgcICQoLDA0ODw")), PinPrompt::NotThisLogin);
    assert_eq!(keeper.on_prompt(&pin_prompt(Some(PLUGIN_LOGIN))), PinPrompt::NotThisLogin, "not as a password");
    assert_eq!(bundle_answered_with(keeper.on_prompt(&bundle_prompt(PLUGIN_LOGIN))), bundle);

    // Asked again in the same operation: the user is asked, the bundle stays.
    assert_eq!(
        keeper.on_prompt(&bundle_prompt(PLUGIN_LOGIN)),
        PinPrompt::Ask { remember: true, stored_rejected: false }
    );
    keeper.finish(Err(BankErrorKind::BadCredentials));
    assert!(keeper.take_changes().is_empty());
    assert_eq!(keeper.storage().stored(), Some(&pin(&bundle)));
    assert!(!keeper.rejection_untold());
}

/// Only the plugin's explicit verdict deletes its stored secret: no second
/// ask, no failed operation, no blocked login.
#[test]
fn a_plugin_secret_is_deleted_only_when_the_plugin_rejects_it() {
    for failure in [BankErrorKind::BadCredentials, BankErrorKind::AccessBlocked, BankErrorKind::Network] {
        let mut keeper = plugin_keeper("api-key", &aggregator(PluginCredentials::CredentialBundle));
        bundle_answered_with(keeper.on_prompt(&bundle_prompt(PLUGIN_LOGIN)));
        keeper.finish(Err(failure));
        assert!(keeper.take_changes().is_empty(), "{failure:?}");
        assert!(keeper.storage().stored().is_some(), "{failure:?}");
    }

    let mut keeper = plugin_keeper("api-key", &aggregator(PluginCredentials::CredentialBundle));
    bundle_answered_with(keeper.on_prompt(&bundle_prompt(PLUGIN_LOGIN)));
    keeper.on_event(&plugin_verdict(false));
    assert_eq!(keeper.take_changes(), [PinChange::StoredRejected]);
    assert_eq!(keeper.storage().stored(), None);
    assert!(keeper.rejection_untold());

    // A verdict on another login, or before the stored one was sent, deletes nothing.
    let mut keeper = plugin_keeper("api-key", &aggregator(PluginCredentials::CredentialBundle));
    keeper.on_event(&Event::PinChecked { login: "p1.BBECAwQFBgcICQoLDA0ODw".into(), accepted: false });
    keeper.on_event(&plugin_verdict(false));
    assert!(keeper.take_changes().is_empty());
}

/// A plugin's password follows the same rules: sent once, a second ask
/// asks the user and keeps it, one that doesn't fit isn't sent nor dropped.
#[test]
fn a_plugin_password_is_kept_when_asked_again_or_not_fitting() {
    let password = |min_len, max_len| {
        Prompt::Secret(SecretPrompt {
            text: String::new(),
            min_len,
            max_len,
            numeric: false,
            login: Some(PLUGIN_LOGIN.into()),
        })
    };
    let mut keeper = plugin_keeper("hunter22", &aggregator(PluginCredentials::Password));
    assert_eq!(keeper.on_prompt(&bundle_prompt(PLUGIN_LOGIN)), PinPrompt::NotThisLogin, "not as a bundle");
    assert_eq!(answered_with(keeper.on_prompt(&password(0, 64))), "hunter22");
    assert_eq!(keeper.on_prompt(&password(0, 64)), PinPrompt::Ask { remember: true, stored_rejected: false });
    assert!(keeper.take_changes().is_empty());

    let mut keeper = plugin_keeper("hunter22", &aggregator(PluginCredentials::Password));
    assert_eq!(keeper.on_prompt(&password(0, 4)), PinPrompt::Ask { remember: true, stored_rejected: false });
    assert!(keeper.take_changes().is_empty());
    assert!(keeper.storage().stored().is_some());
}

/// A website plugin never gets its stored password (only the sign-in
/// window fills it in); a plugin without an approval, or one that declared
/// no secret, gets nothing either.
#[test]
fn a_plugin_gets_no_stored_secret_it_did_not_declare() {
    let website = permissions(PluginKind::Website, PluginCredentials::Password);
    let none = aggregator(PluginCredentials::None);
    for permissions in [Some(&website), Some(&none), None] {
        let mut keeper = PinKeeper::for_plugin(PLUGIN_LOGIN.into(), PinStorage::Stored(pin("hunter22")), permissions);
        for prompt in [pin_prompt(Some(PLUGIN_LOGIN)), bundle_prompt(PLUGIN_LOGIN)] {
            assert_eq!(keeper.on_prompt(&prompt), PinPrompt::NotThisLogin, "{permissions:?} {prompt:?}");
        }
    }
}

fn website_keeper(storage: PinStorage) -> PinKeeper {
    let website = permissions(PluginKind::Website, PluginCredentials::Password);
    PinKeeper::for_plugin(PLUGIN_LOGIN.into(), storage, Some(&website))
}

/// The sign-in window gets a website's stored password once per
/// operation; it is kept when the sign-in or the operation fails, and
/// deleted only by the plugin's verdict.
#[test]
fn the_sign_in_window_fills_in_the_stored_password_once() {
    let mut keeper = website_keeper(PinStorage::Stored(pin("hunter22")));
    match keeper.sign_in_password() {
        SignInPassword::Stored(password) => assert_eq!(password.expose(), "hunter22"),
        other => panic!("{other:?}"),
    }
    assert_eq!(keeper.sign_in_password(), SignInPassword::Ask { stored_rejected: false }, "once");
    keeper.finish(Err(BankErrorKind::BadCredentials));
    assert!(keeper.take_changes().is_empty());
    assert!(keeper.storage().stored().is_some());

    let mut keeper = website_keeper(PinStorage::Stored(pin("hunter22")));
    let _ = keeper.sign_in_password();
    keeper.on_event(&plugin_verdict(false));
    assert_eq!(keeper.take_changes(), [PinChange::StoredRejected]);
    assert!(keeper.rejection_untold());
}

/// With "Remember Password" on and nothing stored, the user types it in
/// Kontofux's dialog first, and it is stored once the sign-in worked; not
/// if it didn't, nor if the user unchecked the box.
#[test]
fn a_typed_website_password_is_stored_once_signed_in() {
    let mut keeper = website_keeper(PinStorage::Pending);
    assert_eq!(keeper.sign_in_password(), SignInPassword::Ask { stored_rejected: false });
    keeper.on_sign_in_typed(&Secret::new("new-password".into()), true);
    assert!(keeper.take_changes().is_empty(), "nothing before it worked");
    keeper.on_signed_in(true);
    assert_eq!(keeper.take_changes(), [PinChange::Accepted(pin("new-password"))]);

    let mut failed = website_keeper(PinStorage::Pending);
    let _ = failed.sign_in_password();
    failed.on_sign_in_typed(&Secret::new("new-password".into()), true);
    failed.finish(Err(BankErrorKind::Cancelled));
    assert!(failed.take_changes().is_empty());
    assert!(failed.storage().stored().is_none());

    let mut unchecked = website_keeper(PinStorage::Pending);
    let _ = unchecked.sign_in_password();
    unchecked.on_sign_in_typed(&Secret::new("new-password".into()), false);
    unchecked.on_signed_in(true);
    assert_eq!(unchecked.take_changes(), [PinChange::Forget]);
    assert!(!unchecked.storage().is_on());
}

/// A typed password is stored only if the sign-in worked with it: not if
/// the form page loaded again after the fill (the user fixed a typo on the
/// page), and never by an operation that succeeded without it.
#[test]
fn a_typed_website_password_that_didn_t_work_is_never_stored() {
    let mut retyped = website_keeper(PinStorage::Pending);
    let _ = retyped.sign_in_password();
    retyped.on_sign_in_typed(&Secret::new("typo-password".into()), true);
    retyped.on_signed_in(false);
    retyped.finish(Ok(()));
    assert!(!retyped.take_changes().iter().any(|change| matches!(change, PinChange::Accepted(_))));
    assert!(retyped.storage().is_on(), "remembering stays on");
    assert!(retyped.storage().stored().is_none());

    // The window ended unsigned (timed out, refused, page changed), yet the
    // plugin's operation succeeded.
    let mut unsigned = website_keeper(PinStorage::Pending);
    let _ = unsigned.sign_in_password();
    unsigned.on_sign_in_typed(&Secret::new("typed-password".into()), true);
    unsigned.finish(Ok(()));
    assert!(unsigned.storage().stored().is_none());
}

/// Remembering off: the sign-in window fills in no password, and nothing
/// is asked; only a website plugin's keeper fills anything in.
#[test]
fn without_remembering_nothing_is_filled_in() {
    assert_eq!(website_keeper(PinStorage::Off).sign_in_password(), SignInPassword::Nothing);
    let mut aggregator = plugin_keeper("hunter22", &aggregator(PluginCredentials::Password));
    assert_eq!(aggregator.sign_in_password(), SignInPassword::Nothing);
    aggregator.on_sign_in_typed(&Secret::new("x".into()), true);
    aggregator.on_signed_in(true);
    assert!(aggregator.take_changes().is_empty());
    assert_eq!(stored("12345").sign_in_password(), SignInPassword::Nothing);
    // A website plugin keeping no password gets nothing either.
    let none = permissions(PluginKind::Website, PluginCredentials::None);
    let mut keeper = PinKeeper::for_plugin(PLUGIN_LOGIN.into(), PinStorage::Stored(pin("hunter22")), Some(&none));
    assert_eq!(keeper.sign_in_password(), SignInPassword::Nothing);
}

/// A bank's PIN keeper never answers a credential prompt.
#[test]
fn a_fints_keeper_answers_no_credential_prompt() {
    let mut keeper = stored("12345");
    assert_eq!(keeper.on_prompt(&bundle_prompt(LOGIN)), PinPrompt::NotThisLogin);
    assert_eq!(answered_with(keeper.on_prompt(&ours())), "12345");
}

/// A bundle the user gives and wants remembered is stored once the plugin
/// accepted it, as a PIN is.
#[test]
fn a_typed_bundle_is_stored_once_accepted() {
    let mut keeper = PinKeeper::for_plugin(
        PLUGIN_LOGIN.into(),
        PinStorage::Pending,
        Some(&aggregator(PluginCredentials::CredentialBundle)),
    );
    assert_eq!(
        keeper.on_prompt(&bundle_prompt(PLUGIN_LOGIN)),
        PinPrompt::Ask { remember: true, stored_rejected: false }
    );
    keeper.on_answer(&bundle_prompt(PLUGIN_LOGIN), &Answer::Credential(Secret::new("new-key".into())), true);
    keeper.on_event(&plugin_verdict(true));
    assert_eq!(keeper.take_changes(), [PinChange::Accepted(pin("new-key"))]);
}

/// The keeper of a plugin connection follows what its approved plugin
/// declared, and nothing if the approval is another signer's.
#[test]
fn a_plugin_connections_keeper_follows_its_approval() {
    use kontofux_core::plugin::{PluginId, PluginVersion, SignerId};
    let mut db = Database::default();
    let backend = BackendId::new("plugin-demo").unwrap();
    let id = db.add_bank_connection("Card".into(), plugin(1, "erika"), backend.clone(), Some(PLUGIN_LOGIN.into()));
    db.change_pin_storage(id, PinChange::Remember);
    db.change_pin_storage(id, PinChange::Accepted(pin("api-key")));
    let request = fetch(ConnectionRef { kind: plugin(1, "erika"), backend_ref: Some(PLUGIN_LOGIN.into()) });
    let approve = |db: &mut Database, signer: u8| {
        db.forget_plugin(&PluginId::new("demo").unwrap());
        db.change_pin_storage(id, PinChange::Remember);
        db.change_pin_storage(id, PinChange::Accepted(pin("api-key")));
        db.record_plugin_approval(kontofux_core::PluginApproval {
            plugin: PluginId::new("demo").unwrap(),
            signer: SignerId::from_bytes([signer; 32]),
            enabled: true,
            bundle_hash: [0; 32],
            permissions: aggregator(PluginCredentials::CredentialBundle),
            highest_version: PluginVersion { major: 1, minor: 0, patch: 0 },
        })
        .unwrap();
    };

    let (_, mut keeper) = PinKeeper::for_request(&db, &backend, &request).unwrap();
    assert_eq!(keeper.on_prompt(&bundle_prompt(PLUGIN_LOGIN)), PinPrompt::NotThisLogin, "not approved");

    approve(&mut db, 1);
    let (_, mut keeper) = PinKeeper::for_request(&db, &backend, &request).unwrap();
    assert_eq!(bundle_answered_with(keeper.on_prompt(&bundle_prompt(PLUGIN_LOGIN))), "api-key");

    approve(&mut db, 2);
    let (_, mut keeper) = PinKeeper::for_request(&db, &backend, &request).unwrap();
    assert_eq!(keeper.on_prompt(&bundle_prompt(PLUGIN_LOGIN)), PinPrompt::NotThisLogin, "another signer's approval");
}

/// A setup step's keeper follows the request's own kind of login: a plugin
/// setup never gets a bank's rules.
#[test]
fn a_setups_keeper_follows_the_kind_of_its_login() {
    use kontofux_core::plugin::{PluginId, PluginVersion, SignerId};
    let mut db = Database::default();
    db.record_plugin_approval(kontofux_core::PluginApproval {
        plugin: PluginId::new("demo").unwrap(),
        signer: SignerId::from_bytes([1; 32]),
        enabled: true,
        bundle_hash: [0; 32],
        permissions: aggregator(PluginCredentials::CredentialBundle),
        highest_version: PluginVersion { major: 1, minor: 0, patch: 0 },
    })
    .unwrap();
    let create = Request::Setup(SetupRequest::CreateLogin {
        name: "Card".into(),
        kind: plugin(1, "erika"),
        login: Some(PLUGIN_LOGIN.into()),
    });
    let mut keeper = PinKeeper::for_setup(&db, &create, PinStorage::Stored(pin("api-key"))).unwrap();
    assert_eq!(keeper.login(), PLUGIN_LOGIN);
    assert_eq!(bundle_answered_with(keeper.on_prompt(&bundle_prompt(PLUGIN_LOGIN))), "api-key");
    // Asked again: kept (a bank's rules would delete it).
    assert_eq!(
        keeper.on_prompt(&bundle_prompt(PLUGIN_LOGIN)),
        PinPrompt::Ask { remember: true, stored_rejected: false }
    );
    assert!(keeper.take_changes().is_empty());

    let activate = Request::Setup(SetupRequest::ActivateLogin {
        connection: ConnectionRef { kind: kind("erika", 921), backend_ref: Some("7".into()) },
    });
    let mut bank = PinKeeper::for_setup(&db, &activate, PinStorage::Stored(pin("12345"))).unwrap();
    assert_eq!(answered_with(bank.on_prompt(&ours())), "12345");
    assert_eq!(bank.on_prompt(&ours()), PinPrompt::Ask { remember: true, stored_rejected: true }, "a bank's rules");

    let fints_create =
        Request::Setup(SetupRequest::CreateLogin { name: "Bank".into(), kind: kind("erika", 921), login: None });
    assert!(PinKeeper::for_setup(&db, &fints_create, PinStorage::Off).is_none(), "no login yet");
    assert!(PinKeeper::for_setup(&db, &Request::Capabilities, PinStorage::Off).is_none());
}
