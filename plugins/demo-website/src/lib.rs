/* lib.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! Dev mode's demo of a website plugin: it signs in through the sign-in
//! window (any user name and password on the demo login page), and has one
//! made-up credit card in two holders' names, with card payments, some in
//! dollars and some still pending, made from the dates asked for. It
//! reaches nothing. Kontofux runs it only in dev mode.
//!
//! Until Kontofux has the sign-in window, the plugin host answers the
//! sign-in with "unavailable"; the demo then goes on without it.

use kontofux_plugin_sdk::prelude::*;
use kontofux_plugin_sdk::prompt::{self, LoginError};
use kontofux_plugin_sdk::{host, state, CookieJar};
use serde::{Deserialize, Serialize};

const STATE_FORMAT: u32 = 1;
const CARD: &str = "demo-card";

pub struct DemoWebsite;

#[derive(Serialize, Deserialize)]
struct Kept {
    /// The session's cookies, as the sign-in window gave them.
    cookies: Vec<prompt::Cookie>,
}

/// Signs in through the sign-in window and keeps its cookies.
fn sign_in() -> Result<(), PluginError> {
    host::progress(host::Step::LoggingIn);
    let cookies = match prompt::interactive_login("main") {
        Ok(cookies) => cookies,
        // A Kontofux built without the sign-in window: the demo needs none.
        Err(LoginError::Unavailable) => Vec::new(),
        Err(LoginError::PageChanged) => return Err(PluginError::Outdated),
        Err(LoginError::Cancelled | LoginError::TimedOut) => return Err(PluginError::Cancelled),
        Err(LoginError::Refused) => return Err(PluginError::AccessBlocked),
    };
    let jar = CookieJar::from_cookies(cookies);
    state::store(&state::State::json(STATE_FORMAT, &Kept { cookies: jar.cookies() })?)
}

fn card_payment(day: Date, index: u32, today: Date) -> Option<Transaction> {
    let seed = i64::from(day.day) * 31 + i64::from(day.month) * 7 + i64::from(index);
    if seed % 3 != 0 {
        return None;
    }
    let shops = ["Demo Coffee", "Demo Books", "Demo Travel", "Demo Grocer", "Demo Cinema"];
    let shop = shops[(seed % shops.len() as i64) as usize];
    let cents = -(500 + seed * 173 % 9_000);
    let in_dollars = seed % 5 == 0;
    let pending = today.add_days(-2).is_some_and(|recent| day > recent);
    Some(Transaction {
        booking_date: day,
        value_date: Some(day),
        amount: Money::new(cents, "EUR"),
        status: if pending { BookingStatus::Pending } else { BookingStatus::Booked },
        counterparty_name: Some(shop.into()),
        counterparty_iban: None,
        counterparty_bic: None,
        purpose: format!("{shop} card payment"),
        end_to_end_reference: None,
        mandate_reference: None,
        creditor_id: None,
        booking_text: Some("Card payment".into()),
        original_amount: in_dollars.then(|| Money::new(cents * 108 / 100, "USD")),
        card_holder: Some(if seed % 2 == 0 { "Erika Demo" } else { "Max Demo" }.into()),
        bank_reference: (!pending).then(|| format!("{CARD}-{day}-{index}")),
        extras: Vec::new(),
    })
}

fn read(asked: &AccountRequest, today: Date) -> Result<AccountData, PluginError> {
    if asked.reference != CARD {
        return Err(PluginError::NotFound);
    }
    let mut data = AccountData {
        booked_balance: asked.balances.then(|| Balance { amount: Money::new(-48_217, "EUR"), date: Some(today) }),
        available_balance: asked.balances.then(|| Balance { amount: Money::new(451_783, "EUR"), date: Some(today) }),
        transactions: None,
        range_read: None,
        incomplete: false,
        extras: Vec::new(),
    };
    if let Some(range) = &asked.transactions {
        let end = range.end.unwrap_or(today).min(today);
        let mut day = range.start.max(today.add_days(-365).unwrap_or(range.start));
        let mut transactions = Vec::new();
        while day <= end {
            transactions.extend((0..2).filter_map(|index| card_payment(day, index, today)));
            day = day.add_days(1).ok_or(PluginError::NotFound)?;
        }
        data.transactions = Some(transactions);
        data.range_read = Some(DateRange { start: range.start, end: Some(end) });
    }
    Ok(data)
}

impl Plugin for DemoWebsite {
    fn describe() -> Capabilities {
        Capabilities {
            kind: PluginKind::Website,
            account_types: vec![AccountType::CreditCard],
            pending: true,
            history_days: Some(365),
        }
    }

    fn setup(login: &Login) -> Result<(), PluginError> {
        login.required("username")?;
        sign_in()
    }

    fn refresh_accounts(_login: &Login) -> Result<Vec<Account>, PluginError> {
        sign_in()?;
        Ok(vec![Account {
            reference: CARD.into(),
            iban: None,
            bic: None,
            account_number: Some("XXXX XXXX XXXX 0001".into()),
            name: Some("Demo Card".into()),
            owner: Some("Erika Demo".into()),
            currency: Some("EUR".into()),
            account_type: Some(AccountType::CreditCard),
            extras: Vec::new(),
        }])
    }

    fn fetch(_login: &Login, accounts: &[AccountRequest]) -> FetchResult {
        sign_in()?;
        let today = host::today();
        Ok(accounts
            .iter()
            .enumerate()
            .map(|(index, asked)| {
                host::progress(host::Step::Account(index as u32));
                read(asked, today)
            })
            .collect())
    }
}

kontofux_plugin_sdk::export_plugin!(DemoWebsite);
