/* demo.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

use kontofux_plugin_demo_website::DemoWebsite;
use kontofux_plugin_sdk::prelude::*;
use kontofux_plugin_sdk::prompt::Cookie;
use kontofux_plugin_testkit::{Answer, Asked, FakeHost, Grant};

fn host() -> FakeHost {
    FakeHost::new(Grant::website(&["card.demo.invalid"], &["main"])).setting("username", "demo")
}

fn session() -> Cookie {
    Cookie {
        name: "session".into(),
        value: "made-up".into(),
        domain: "card.demo.invalid".into(),
        path: "/".into(),
        secure: true,
        http_only: true,
        expires: None,
    }
}

#[test]
fn it_signs_in_through_the_sign_in_window_and_reads_its_card() {
    let host = host()
        .answer(Answer::Cookies(vec![session()]))
        .answer(Answer::Cookies(vec![session()]))
        .answer(Answer::Cookies(vec![session()]));
    assert_eq!(host.setup::<DemoWebsite>(), Ok(()));
    assert_eq!(host.prompts(), [Asked::SignIn("main".into())]);
    let accounts = host.refresh_accounts::<DemoWebsite>().unwrap();
    assert_eq!(accounts[0].account_type, Some(AccountType::CreditCard));
    let start = Date::new(2026, 11, 1).unwrap();
    let asked = [AccountRequest {
        reference: accounts[0].reference.clone(),
        balances: true,
        transactions: Some(DateRange { start, end: None }),
    }];
    let data = host.fetch::<DemoWebsite>(&asked).unwrap().remove(0).unwrap();
    let transactions = data.transactions.unwrap();
    assert!(transactions.iter().all(|t| t.amount.minor_units < 0), "card payments");
    assert!(transactions.iter().any(|t| t.status == BookingStatus::Pending));
    assert!(transactions.iter().any(|t| t.original_amount.as_ref().is_some_and(|o| o.currency == "USD")));
    let holders: std::collections::BTreeSet<_> = transactions.iter().filter_map(|t| t.card_holder.clone()).collect();
    assert_eq!(holders.len(), 2);
    assert!(data.booked_balance.unwrap().amount.minor_units < 0);
    assert!(host.violations().is_empty(), "{:?}", host.violations());
    assert!(host.requests().is_empty(), "it reaches nothing");
}

#[test]
fn a_changed_page_means_outdated_and_a_cancel_cancels() {
    let changed = host().answer(Answer::PageChanged);
    assert_eq!(changed.setup::<DemoWebsite>(), Err(PluginError::Outdated));
    let cancelled = host().answer(Answer::Cancel);
    assert_eq!(cancelled.setup::<DemoWebsite>(), Err(PluginError::Cancelled));
}
