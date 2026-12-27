/* fake_host.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The fake host with a small plugin whose behaviour the setting
//! `scenario` picks: the plugin host's rules hold, replayed exchanges
//! answer, and the SDK's client keeps its session.

use kontofux_plugin_sdk::bindings::kontofux::plugin::host::LogLevel;
use kontofux_plugin_sdk::http::Method;
use kontofux_plugin_sdk::http::{Client, Request};
use kontofux_plugin_sdk::prelude::*;
use kontofux_plugin_sdk::prompt::{self, CodeChannel, Cookie, Link, LoginError, PromptError, SecretKind};
use kontofux_plugin_sdk::{host, log, state};
use kontofux_plugin_testkit::fixture::RecordedResponse;
use kontofux_plugin_testkit::{Answer, Asked, Credentials, Exchange, FakeHost, Grant, RecordedRequest};

struct Probe;

fn other(detail: impl Into<String>) -> PluginError {
    PluginError::Other(detail.into())
}

impl Plugin for Probe {
    fn describe() -> Capabilities {
        Capabilities {
            kind: PluginKind::Aggregator,
            account_types: vec![AccountType::Checking],
            pending: false,
            history_days: None,
        }
    }

    fn setup(login: &Login) -> Result<(), PluginError> {
        match login.required("scenario")? {
            "session" => {
                let mut client = Client::new().default_header("Accept", "application/json");
                let key = prompt::secret(SecretKind::CredentialBundle, Some("Your key"))
                    .map_err(|e| other(format!("{e:?}")))?;
                let response = client.send(Request::post("https://api.example.com/login").form(&[("value", &key)]))?;
                let response = response.check_status()?;
                if response.text()? != "welcome" {
                    return Err(other("not welcome"));
                }
                prompt::secret_checked(true);
                let accounts = client.get("https://api.example.com/accounts")?.check_status()?;
                state::store(&state::State::json(1, &accounts.text()?)?)
            }
            "state" => {
                let before = state::load().map(|s| s.read_json::<String>()).transpose()?;
                state::store(&state::State::json(2, &format!("after {before:?}"))?)
            }
            "undeclared" => client_get("https://evil.example.com/"),
            "tenant" => client_get("https://api.example.com/x?client_ref=t-9&page=1"),
            "header" => Request::get("https://api.example.com/x").header("Host", "evil.example.com").pipe_send(),
            "password" => prompt::secret(SecretKind::Password, None).map(drop).map_err(|e| other(format!("{e:?}"))),
            "codes" => {
                let answers: Vec<String> =
                    (0..6).map(|_| format!("{:?}", prompt::code(CodeChannel::Sms, None).map(|c| c.len()))).collect();
                Err(other(answers.join(",")))
            }
            "sign-in" => match prompt::interactive_login("main") {
                Err(LoginError::Refused) => Err(other("refused")),
                other_result => Err(other(format!("{other_result:?}"))),
            },
            "link" => {
                let renew = prompt::open_link(Link::Renew);
                let help = prompt::open_link(Link::Help);
                Err(other(format!("{renew:?} {help:?}")))
            }
            "leak" => {
                let key = prompt::secret(SecretKind::CredentialBundle, None).map_err(|e| other(format!("{e:?}")))?;
                log::debug(&format!("got {key}"));
                Ok(())
            }
            "long-message" => prompt::approval(Some(&"x".repeat(600))).map_err(|e| other(format!("{e:?}"))),
            "consent" => {
                host::consent_expires(host::today().add_days(14).unwrap());
                Ok(())
            }
            "cancelled" => Err(if host::cancelled() { PluginError::Cancelled } else { other("not cancelled") }),
            scenario => Err(other(format!("unknown {scenario}"))),
        }
    }

    fn refresh_accounts(login: &Login) -> Result<Vec<Account>, PluginError> {
        let account = |reference: &str| Account {
            reference: reference.into(),
            iban: None,
            bic: None,
            account_number: None,
            name: Some("Card".into()),
            owner: None,
            currency: Some("EUR".into()),
            account_type: Some(AccountType::CreditCard),
            extras: Vec::new(),
        };
        Ok(match login.setting("scenario") {
            Some("dup") => vec![account("a"), account("a")],
            _ => vec![account("a"), account("b")],
        })
    }

    fn fetch(_login: &Login, accounts: &[AccountRequest]) -> FetchResult {
        Ok(accounts
            .iter()
            .map(|_| {
                Ok(AccountData {
                    booked_balance: None,
                    available_balance: None,
                    transactions: Some(vec![]),
                    range_read: None,
                    incomplete: false,
                    extras: Vec::new(),
                })
            })
            .collect())
    }
}

trait PipeSend {
    fn pipe_send(self) -> Result<(), PluginError>;
}

impl PipeSend for Request {
    fn pipe_send(self) -> Result<(), PluginError> {
        kontofux_plugin_sdk::http::send(&self).map(drop).map_err(PluginError::from)
    }
}

fn client_get(url: &str) -> Result<(), PluginError> {
    Client::new().get(url).map(drop).map_err(PluginError::from)
}

fn grant() -> Grant {
    Grant::aggregator(&["api.example.com", "login.example.com"]).link(Link::Renew)
}

fn host(scenario: &str) -> FakeHost {
    FakeHost::new(grant()).setting("scenario", scenario)
}

fn exchange(
    method: Method,
    url: &str,
    body: Option<&str>,
    status: u16,
    headers: &[(&str, &str)],
    answer: &str,
) -> Exchange {
    Exchange {
        request: RecordedRequest {
            method,
            url: url.into(),
            headers: vec![],
            body: body.map(|b| b.as_bytes().to_vec()),
        },
        response: RecordedResponse {
            status,
            headers: headers.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect(),
            body: answer.as_bytes().to_vec(),
        },
    }
}

fn detail(result: Result<(), PluginError>) -> String {
    match result {
        Err(PluginError::Other(detail)) => detail,
        other => format!("{other:?}"),
    }
}

/// A session: the secret is matched in its recorded (redacted) form, the
/// redirect followed as a GET, the cookie sent back, the default header
/// added.
#[test]
fn a_session_replays_with_its_secret_redacted_and_its_cookies_kept() {
    let host = host("session").answer(Answer::Text("made-up key".into())).exchanges(vec![
        exchange(
            Method::Post,
            "https://api.example.com/login",
            Some("value=[redacted]"),
            303,
            &[("Location", "/welcome"), ("Set-Cookie", "s=[scrubbed]; Path=/; Secure")],
            "",
        ),
        exchange(Method::Get, "https://api.example.com/welcome", None, 200, &[], "welcome"),
        exchange(Method::Get, "https://api.example.com/accounts", None, 200, &[], "[]"),
    ]);
    assert_eq!(host.setup::<Probe>(), Ok(()));
    assert!(host.violations().is_empty(), "{:?}", host.violations());
    assert!(host.unused_exchanges().is_empty());
    let requests = host.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].method, Method::Get, "a 303 is followed as a GET");
    assert_eq!(requests[1].body, None);
    assert_eq!(requests[2].header_value("cookie"), Some("s=[scrubbed]"));
    assert_eq!(requests[2].header_value("accept"), Some("application/json"));
    assert_eq!(host.secret_checks(), [true]);
    assert_eq!(host.stored_state().unwrap().read_json::<String>(), Ok("[]".to_owned()));
}

#[test]
fn a_request_without_a_recorded_exchange_is_refused_and_noted() {
    let host = host("session").answer(Answer::Text("made-up key".into()));
    assert_eq!(
        host.setup::<Probe>(),
        Err(PluginError::Other(
            "the request was refused: no recorded exchange for POST https://api.example.com/login".into()
        ))
    );
    assert_eq!(host.violations(), ["no recorded exchange for POST https://api.example.com/login"]);
}

#[test]
fn the_state_round_trips_between_operations() {
    let host = host("state");
    assert_eq!(host.setup::<Probe>(), Ok(()));
    assert_eq!(host.setup::<Probe>(), Ok(()));
    let kept: String = host.stored_state().unwrap().read_json().unwrap();
    assert_eq!(kept, "after Some(\"after None\")");
}

#[test]
fn what_the_plugin_host_refuses_is_refused_and_noted() {
    for scenario in ["undeclared", "header"] {
        let refused = host(scenario);
        assert!(detail(refused.setup::<Probe>()).starts_with("the request was refused"), "{scenario}");
        assert_eq!(refused.violations().len(), 1, "{scenario}: {:?}", refused.violations());
    }
    // A secret of a kind it didn't declare.
    let password = host("password");
    assert_eq!(detail(password.setup::<Probe>()), "PromptError::NotAllowed");
    // A website plugin never gets a secret, not even the password it
    // declares (only the sign-in window gets it).
    let website = FakeHost::new(Grant::website(&["login.example.com"], &["main"])).setting("scenario", "password");
    assert_eq!(detail(website.setup::<Probe>()), "PromptError::NotAllowed");
    assert_eq!(website.violations().len(), 1);
    assert_eq!(website.unused_answers(), 0);
}

#[test]
fn prompts_are_bounded_per_operation() {
    let mut codes = host("codes");
    for _ in 0..6 {
        codes = codes.answer(Answer::Text("123456".into()));
    }
    assert_eq!(detail(codes.setup::<Probe>()), "Ok(6),Ok(6),Ok(6),Ok(6),Ok(6),Err(PromptError::LimitReached)");
    assert_eq!(codes.unused_answers(), 1);
    // The next operation has its own.
    assert_eq!(detail(codes.setup::<Probe>()), "Ok(6),Err(PromptError::Cancelled),Err(PromptError::Cancelled),Err(PromptError::Cancelled),Err(PromptError::Cancelled),Err(PromptError::LimitReached)");
}

#[test]
fn only_a_website_signs_in_and_gets_only_its_hosts_cookies() {
    assert_eq!(detail(host("sign-in").setup::<Probe>()), "refused");
    let cookie = |domain: &str| Cookie {
        name: "s".into(),
        value: "v".into(),
        domain: domain.into(),
        path: "/".into(),
        secure: true,
        http_only: true,
        expires: None,
    };
    let website =
        FakeHost::new(Grant::website(&["login.example.com"], &["main"])).setting("scenario", "sign-in").answer(
            Answer::Cookies(vec![cookie("login.example.com"), cookie(".example.com"), cookie("tracker.example.net")]),
        );
    let result = detail(website.setup::<Probe>());
    assert!(result.starts_with("Ok(["), "{result}");
    assert_eq!(result.matches("Cookie {").count(), 2, "the other host's cookie stays out: {result}");
    assert_eq!(website.prompts(), [Asked::SignIn("main".into())]);
}

#[test]
fn only_declared_links_open() {
    let linking = host("link").answer(Answer::Opened);
    assert_eq!(detail(linking.setup::<Probe>()), "Ok(()) Err(PromptError::NotAllowed)");
    assert_eq!(linking.violations().len(), 1);
}

#[test]
fn a_logged_secret_and_an_overlong_message_are_noted() {
    let leaking = host("leak").answer(Answer::Text("made-up key".into()));
    assert_eq!(leaking.setup::<Probe>(), Ok(()));
    assert_eq!(leaking.logs(), [(LogLevel::Debug, "got made-up key".to_owned())]);
    assert_eq!(leaking.violations(), ["the plugin logged a secret it was given"]);
    let long = host("long-message").answer(Answer::Approved);
    assert_eq!(long.setup::<Probe>(), Ok(()));
    assert_eq!(long.violations().len(), 1);
}

#[test]
fn the_answers_are_checked_like_the_plugin_host_does() {
    let dup = host("dup");
    assert_eq!(dup.refresh_accounts::<Probe>().map(|a| a.len()), Ok(2));
    assert_eq!(dup.violations(), ["two accounts with the reference \"a\""]);
    let fetching = FakeHost::new(grant());
    let asked = vec![AccountRequest { reference: "a".into(), balances: true, transactions: None }];
    assert!(fetching.fetch::<Probe>(&asked).is_ok());
    assert_eq!(fetching.violations().len(), 1, "transactions not asked for: {:?}", fetching.violations());
    let website_host = FakeHost::new(Grant::website(&["login.example.com"], &["main"]));
    website_host.describe::<Probe>();
    assert_eq!(website_host.violations().len(), 1, "another kind than the manifest's");
}

#[test]
fn consent_cancellation_and_the_date_come_from_the_host() {
    let consent = host("consent").today(Date { year: 2026, month: 12, day: 20 });
    assert_eq!(consent.setup::<Probe>(), Ok(()));
    assert_eq!(consent.consent_expires(), Some(Date { year: 2027, month: 1, day: 3 }));
    let cancelled = host_cancelled();
    assert_eq!(cancelled.setup::<Probe>(), Err(PluginError::Cancelled));
    let _ = Credentials::None;
}

fn host_cancelled() -> FakeHost {
    let host = host("cancelled");
    host.cancel();
    host
}

#[test]
#[should_panic(expected = "no plugin host")]
fn a_plugin_runs_only_under_a_host() {
    let _ = host::today();
}

#[test]
fn errors_of_requests_become_the_plugin_s() {
    let _ = PromptError::Cancelled;
    assert_eq!(PluginError::from(kontofux_plugin_sdk::http::HttpError::TimedOut), PluginError::Network);
    assert_eq!(PluginError::from(kontofux_plugin_sdk::http::HttpError::Cancelled), PluginError::Cancelled);
}

/// The names a recording scrubbed besides the default ones (its
/// `scrub.toml`) scrub the replayed requests too.
#[test]
fn a_replay_scrubs_the_names_its_recording_scrubbed() {
    let recorded = || {
        kontofux_plugin_testkit::Replay::new(vec![exchange(
            Method::Get,
            "https://api.example.com/x?client_ref=[scrubbed]&page=1",
            None,
            200,
            &[],
            "ok",
        )])
    };
    let scrubbing = host("tenant").replay(recorded().with_secret_fields(vec!["client_ref".into()]));
    assert_eq!(scrubbing.setup::<Probe>(), Ok(()));
    assert!(scrubbing.violations().is_empty(), "{:?}", scrubbing.violations());
    let without = host("tenant").replay(recorded());
    assert!(without.setup::<Probe>().is_err(), "unscrubbed, the request has no recorded exchange");
}
