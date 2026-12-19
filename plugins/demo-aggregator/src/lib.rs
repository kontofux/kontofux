/* lib.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! Dev mode's demo of an account-information service: it takes any
//! credential bundle, has a made-up current and savings account with
//! transactions made from the dates asked for, and a consent that ends
//! after the days its setting `consent_days` says (90 if it is empty; `0`:
//! already ended), which it reports from two weeks before. It reaches
//! nothing. Kontofux runs it only in dev mode.

use kontofux_plugin_sdk::prelude::*;
use kontofux_plugin_sdk::prompt::{self, SecretKind};
use kontofux_plugin_sdk::{host, state};
use serde::{Deserialize, Serialize};

const STATE_FORMAT: u32 = 1;
const CHECKING: &str = "demo-checking";
const SAVINGS: &str = "demo-savings";

pub struct DemoAggregator;

#[derive(Serialize, Deserialize)]
struct Kept {
    consent_until: Date,
}

fn consent_days(login: &Login) -> Result<i64, PluginError> {
    match login.setting("consent_days").map(str::trim).filter(|days| !days.is_empty()) {
        None => Ok(90),
        Some(days) => days
            .parse::<i64>()
            .ok()
            .filter(|days| (0..=3650).contains(days))
            .ok_or_else(|| PluginError::Other("consent_days is not a number of days".into())),
    }
}

/// The consent's end, from the state; reports it if it ends soon, fails if
/// it ended.
fn check_consent() -> Result<(), PluginError> {
    let kept: Kept = state::load()
        .filter(|state| state.format == STATE_FORMAT)
        .ok_or_else(|| PluginError::Other("set the connection up again".into()))?
        .read_json()?;
    let today = host::today();
    if kept.consent_until < today {
        return Err(PluginError::ConsentExpired);
    }
    if today.add_days(14).is_some_and(|soon| kept.consent_until <= soon) {
        host::consent_expires(kept.consent_until);
    }
    Ok(())
}

fn account(reference: &str, iban: &str, name: &str, account_type: AccountType) -> Account {
    Account {
        reference: reference.into(),
        iban: Some(iban.into()),
        bic: None,
        account_number: None,
        name: Some(name.into()),
        owner: Some("Demo User".into()),
        currency: Some("EUR".into()),
        account_type: Some(account_type),
        extras: Vec::new(),
    }
}

fn eur(cents: i64) -> Money {
    Money::new(cents, "EUR")
}

fn entry(day: Date, cents: i64, counterparty: &str, purpose: &str, reference: String) -> Transaction {
    Transaction {
        booking_date: day,
        value_date: Some(day),
        amount: eur(cents),
        status: BookingStatus::Booked,
        counterparty_name: Some(counterparty.into()),
        counterparty_iban: None,
        counterparty_bic: None,
        purpose: purpose.into(),
        end_to_end_reference: None,
        mandate_reference: None,
        creditor_id: None,
        booking_text: None,
        original_amount: None,
        card_holder: None,
        bank_reference: Some(reference),
        extras: Vec::new(),
    }
}

/// The made-up transactions of `account` on `day`.
fn on(account: &str, day: Date) -> Vec<Transaction> {
    let reference = |n: u32| format!("{account}-{day}-{n}");
    let mut found = Vec::new();
    match account {
        CHECKING => {
            if day.day == 1 {
                found.push(entry(day, -95_000, "Demo Housing", "Rent", reference(1)));
            }
            if day.day == 28 {
                found.push(entry(day, 310_000, "Demo Employer", "Salary", reference(2)));
            }
            if day.day % 7 == 3 {
                let cents = -(2_000 + i64::from(day.day) * 137 % 4_000);
                found.push(entry(day, cents, "Demo Market", "Groceries", reference(3)));
            }
        }
        SAVINGS if day.day == 1 && day.month % 3 == 1 => {
            found.push(entry(day, 1_250, "Demo Bank", "Interest", reference(1)));
        }
        _ => {}
    }
    found
}

fn read(asked: &AccountRequest, today: Date) -> Result<AccountData, PluginError> {
    let balance = match asked.reference.as_str() {
        CHECKING => 254_310,
        SAVINGS => 1_200_000,
        _ => return Err(PluginError::NotFound),
    };
    let mut data = AccountData {
        booked_balance: asked.balances.then(|| Balance { amount: eur(balance), date: Some(today) }),
        available_balance: None,
        transactions: None,
        range_read: None,
        incomplete: false,
        extras: Vec::new(),
    };
    if let Some(range) = &asked.transactions {
        let end = range.end.unwrap_or(today).min(today);
        let mut day = range.start.max(today.add_days(-730).unwrap_or(range.start));
        let mut transactions = Vec::new();
        while day <= end {
            transactions.extend(on(&asked.reference, day));
            day = day.add_days(1).ok_or(PluginError::NotFound)?;
        }
        data.transactions = Some(transactions);
        data.range_read = Some(DateRange { start: range.start, end: Some(end) });
    }
    Ok(data)
}

impl Plugin for DemoAggregator {
    fn describe() -> Capabilities {
        Capabilities {
            kind: PluginKind::Aggregator,
            account_types: vec![AccountType::Checking, AccountType::Savings],
            pending: false,
            history_days: Some(730),
        }
    }

    fn setup(login: &Login) -> Result<(), PluginError> {
        let days = consent_days(login)?;
        let bundle = prompt::secret(SecretKind::CredentialBundle, Some("Any text will do for the demo."))
            .map_err(|_| PluginError::Cancelled)?;
        if bundle.trim().is_empty() {
            prompt::secret_checked(false);
            return Err(PluginError::BadCredentials);
        }
        prompt::secret_checked(true);
        let consent_until = host::today().add_days(days).ok_or(PluginError::NotFound)?;
        state::store(&state::State::json(STATE_FORMAT, &Kept { consent_until })?)
    }

    fn refresh_accounts(_login: &Login) -> Result<Vec<Account>, PluginError> {
        check_consent()?;
        Ok(vec![
            // The dev-mode demo database's checking account, which the
            // offline demo bank keeps up to date: setting this plugin up
            // shows the question of which source keeps it up to date.
            account(CHECKING, "DE79123456780012340001", "Demo Current Account", AccountType::Checking),
            account(SAVINGS, "DE95000000000000000005", "Demo Savings", AccountType::Savings),
        ])
    }

    fn fetch(_login: &Login, accounts: &[AccountRequest]) -> FetchResult {
        check_consent()?;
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

kontofux_plugin_sdk::export_plugin!(DemoAggregator);
