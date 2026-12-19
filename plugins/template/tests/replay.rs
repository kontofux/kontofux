/* replay.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The template against its made-up exchanges (`tests/fixtures`), natively
//! with the test kit's fake host: what a plugin's tests look like.

use kontofux_plugin_sdk::prelude::*;
use kontofux_plugin_template::ExampleApi;
use kontofux_plugin_testkit::fixture::{RecordedRequest, RecordedResponse};
use kontofux_plugin_testkit::{Answer, Exchange, FakeHost, Grant, Replay};

const KEY: &str = "made-up API key";

fn grant() -> Grant {
    Grant::aggregator(&["api.example.com"])
}

fn host() -> FakeHost {
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
    FakeHost::new(grant()).setting("customer", "C-000001").replay(Replay::from_dir(fixtures).unwrap())
}

#[test]
fn a_whole_sync_reads_both_accounts() {
    let host =
        host().answer(Answer::Text(KEY.into())).answer(Answer::Text(KEY.into())).answer(Answer::Text(KEY.into()));
    assert_eq!(host.setup::<ExampleApi>(), Ok(()));
    let accounts = host.refresh_accounts::<ExampleApi>().unwrap();
    let references: Vec<_> = accounts.iter().map(|a| a.reference.as_str()).collect();
    assert_eq!(references, ["acc-1", "acc-2"]);
    assert_eq!(accounts[1].account_type, Some(AccountType::Savings));
    let range = DateRange { start: Date::new(2026, 11, 19).unwrap(), end: None };
    let asked: Vec<_> = accounts
        .iter()
        .map(|a| AccountRequest { reference: a.reference.clone(), balances: true, transactions: Some(range) })
        .collect();
    let results = host.fetch::<ExampleApi>(&asked).unwrap();
    let giro = results[0].as_ref().unwrap();
    assert_eq!(giro.booked_balance.as_ref().unwrap().amount, Money::new(123_456, "EUR"));
    let transactions = giro.transactions.as_ref().unwrap();
    assert_eq!(transactions.len(), 4, "both pages");
    assert_eq!(transactions[1].amount, Money::new(-85_000, "EUR"));
    assert_eq!(transactions[3].status, BookingStatus::Pending);
    assert_eq!(transactions[3].bank_reference, None, "a pending entry's id isn't kept");
    assert_eq!(giro.range_read.unwrap().end, Date::new(2026, 12, 19));
    let savings = results[1].as_ref().unwrap();
    assert_eq!(savings.available_balance, None);
    assert_eq!(savings.transactions.as_deref(), Some(&[][..]));

    assert!(host.violations().is_empty(), "{:?}", host.violations());
    assert!(host.unused_exchanges().is_empty(), "{:?}", host.unused_exchanges());
    assert_eq!(host.secret_checks(), [true, true, true]);
    assert_eq!(host.consent_expires(), None, "the consent lasts beyond two weeks");
    assert!(host.logs().is_empty(), "nothing about the accounts in the log");
}

fn session_answer(status: u16, body: &str) -> Exchange {
    Exchange {
        request: RecordedRequest {
            method: kontofux_plugin_sdk::http::Method::Post,
            url: "https://api.example.com/v1/session".into(),
            headers: vec![],
            body: Some(br#"{"api_key":"[scrubbed]","customer":"[scrubbed]"}"#.to_vec()),
        },
        response: RecordedResponse { status, headers: vec![], body: body.as_bytes().to_vec() },
    }
}

#[test]
fn a_refused_key_is_reported_and_no_longer_remembered() {
    let host = FakeHost::new(grant())
        .setting("customer", "C-000001")
        .answer(Answer::Text(KEY.into()))
        .exchanges(vec![session_answer(401, "")]);
    assert_eq!(host.setup::<ExampleApi>(), Err(PluginError::BadCredentials));
    assert_eq!(host.secret_checks(), [false]);
}

#[test]
fn a_consent_that_ends_soon_is_said_and_an_ended_one_fails() {
    let soon = FakeHost::new(grant())
        .setting("customer", "C-000001")
        .answer(Answer::Text(KEY.into()))
        .exchanges(vec![session_answer(200, r#"{"token": "t", "consent_until": "2026-12-30"}"#)]);
    assert_eq!(soon.setup::<ExampleApi>(), Ok(()));
    assert_eq!(soon.consent_expires(), Date::new(2026, 12, 30));
    let ended = FakeHost::new(grant())
        .setting("customer", "C-000001")
        .answer(Answer::Text(KEY.into()))
        .exchanges(vec![session_answer(200, r#"{"token": "t", "consent_until": "2026-12-18"}"#)]);
    assert_eq!(ended.setup::<ExampleApi>(), Err(PluginError::ConsentExpired));
}

#[test]
fn an_answer_of_another_form_means_the_api_changed() {
    let host = FakeHost::new(grant())
        .setting("customer", "C-000001")
        .answer(Answer::Text(KEY.into()))
        .exchanges(vec![session_answer(200, r#"{"session": "new form"}"#)]);
    assert_eq!(host.setup::<ExampleApi>(), Err(PluginError::Outdated));
}

#[test]
fn a_rate_limit_is_passed_on() {
    let mut limited = session_answer(429, "");
    limited.response.headers = vec![("Retry-After".into(), "120".into())];
    let host = FakeHost::new(grant())
        .setting("customer", "C-000001")
        .answer(Answer::Text(KEY.into()))
        .exchanges(vec![limited]);
    assert_eq!(host.setup::<ExampleApi>(), Err(PluginError::RateLimited(Some(120))));
}

#[test]
fn it_says_what_its_manifest_says() {
    let host = FakeHost::new(grant());
    let capabilities = host.describe::<ExampleApi>();
    assert_eq!(capabilities.kind, PluginKind::Aggregator);
    assert!(host.violations().is_empty());
}
