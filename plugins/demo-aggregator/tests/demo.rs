/* demo.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

use kontofux_plugin_demo_aggregator::DemoAggregator;
use kontofux_plugin_sdk::prelude::*;
use kontofux_plugin_testkit::{Answer, FakeHost, Grant};

fn host(consent_days: &str) -> FakeHost {
    FakeHost::new(Grant::aggregator(&["openbanking.demo.invalid"])).setting("consent_days", consent_days)
}

fn asked(reference: &str) -> AccountRequest {
    let start = Date::new(2026, 10, 1).unwrap();
    AccountRequest { reference: reference.into(), balances: true, transactions: Some(DateRange { start, end: None }) }
}

#[test]
fn any_bundle_sets_it_up_and_it_reads_made_up_accounts() {
    let host = host("").answer(Answer::Text("anything".into()));
    assert_eq!(host.setup::<DemoAggregator>(), Ok(()));
    assert_eq!(host.secret_checks(), [true]);
    let accounts = host.refresh_accounts::<DemoAggregator>().unwrap();
    assert_eq!(accounts.len(), 2);
    let results =
        host.fetch::<DemoAggregator>(&[asked(&accounts[0].reference), asked(&accounts[1].reference)]).unwrap();
    let checking = results[0].as_ref().unwrap().transactions.as_ref().unwrap();
    assert!(checking.iter().any(|t| t.amount.minor_units < 0) && checking.iter().any(|t| t.amount.minor_units > 0));
    assert!(checking.iter().all(|t| t.booking_date <= Date::new(2026, 12, 19).unwrap()));
    assert!(host.violations().is_empty(), "{:?}", host.violations());
    assert!(host.requests().is_empty(), "it reaches nothing");
    assert_eq!(host.consent_expires(), None);
}

#[test]
fn its_consent_ends_and_says_so_before() {
    let soon = host("10").answer(Answer::Text("anything".into()));
    assert_eq!(soon.setup::<DemoAggregator>(), Ok(()));
    assert!(soon.refresh_accounts::<DemoAggregator>().is_ok());
    assert_eq!(soon.consent_expires(), Date::new(2026, 12, 29));
    let ended = host("0").answer(Answer::Text("anything".into()));
    assert_eq!(ended.setup::<DemoAggregator>(), Ok(()));
    let later = FakeHost::new(Grant::aggregator(&["openbanking.demo.invalid"]))
        .today(Date::new(2026, 12, 20).unwrap())
        .state(1, &ended.stored_state().unwrap().data);
    assert_eq!(later.fetch::<DemoAggregator>(&[asked("demo-checking")]), Err(PluginError::ConsentExpired));
}

#[test]
fn an_empty_bundle_is_refused() {
    let host = host("").answer(Answer::Text("  ".into()));
    assert_eq!(host.setup::<DemoAggregator>(), Err(PluginError::BadCredentials));
    assert_eq!(host.secret_checks(), [false]);
}
