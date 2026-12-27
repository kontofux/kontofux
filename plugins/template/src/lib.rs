/* lib.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! A Kontofux plugin to start from. It reads the "Example Bank API", which
//! is made up: a JSON API at `api.example.com` that takes the user's API key
//! (the connection's credential bundle) for a session token, and lists
//! accounts, balances and transactions page by page. The tests replay its
//! made-up exchanges (`tests/fixtures`).
//!
//! What a real plugin does the same way:
//!
//! - the secret only through `prompt::secret`, never from a setting, and
//!   `secret_checked` once the provider has accepted or refused it;
//! - every request through `http`, to the manifest's hosts only;
//! - amounts exactly (`Money::parse`), never as floating point;
//! - an error of the right kind (`BadCredentials`, `ConsentExpired`,
//!   `RateLimited`, `Outdated` when an answer no longer has the expected
//!   form), and `incomplete` when it couldn't read all of a range;
//! - nothing about the user's accounts in its log.

use kontofux_plugin_sdk::http::{Client, Request, Response};
use kontofux_plugin_sdk::prelude::*;
use kontofux_plugin_sdk::prompt::{self, SecretKind};
use kontofux_plugin_sdk::{host, state, Separators};
use serde::Deserialize;

const API: &str = "https://api.example.com/v1";
/// The format of the state this version keeps.
const STATE_FORMAT: u32 = 1;
/// The most pages of transactions read for one account.
const MAX_PAGES: u32 = 50;

pub struct ExampleApi;

#[derive(Deserialize)]
struct Session {
    token: String,
    consent_until: Option<String>,
}

#[derive(Deserialize)]
struct Accounts {
    accounts: Vec<ApiAccount>,
}

#[derive(Deserialize)]
struct ApiAccount {
    id: String,
    iban: Option<String>,
    name: Option<String>,
    currency: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct ApiBalance {
    booked: String,
    available: Option<String>,
    currency: String,
    date: String,
}

#[derive(Deserialize)]
struct Page {
    transactions: Vec<ApiTransaction>,
    next_page: Option<u32>,
}

#[derive(Deserialize)]
struct ApiTransaction {
    id: Option<String>,
    booked: String,
    value: Option<String>,
    amount: String,
    currency: String,
    pending: bool,
    counterparty: Option<String>,
    counterparty_iban: Option<String>,
    purpose: Option<String>,
}

/// What this plugin keeps between operations.
#[derive(serde::Serialize, Deserialize)]
struct Kept {
    consent_until: Option<String>,
}

/// An answer that doesn't have the form the plugin knows: the API changed.
fn outdated<T>(_: T) -> PluginError {
    PluginError::Outdated
}

/// A session at the API, with the connection's API key.
fn sign_in(login: &Login) -> Result<Client, PluginError> {
    let customer = login.required("customer")?;
    host::progress(host::Step::LoggingIn);
    let key = prompt::secret(SecretKind::CredentialBundle, None).map_err(|_| PluginError::Cancelled)?;
    let mut client = Client::new().default_header("Accept", "application/json");
    let body = serde_json::json!({ "customer": customer, "api_key": key.trim() });
    let response = client.post_json(&format!("{API}/session"), &body)?;
    if response.status == 401 {
        prompt::secret_checked(false);
        return Err(PluginError::BadCredentials);
    }
    let session: Session = response.check_status()?.json().map_err(outdated)?;
    prompt::secret_checked(true);
    if let Some(until) = session.consent_until.as_deref().and_then(Date::parse_iso) {
        if until < host::today() {
            return Err(PluginError::ConsentExpired);
        }
        if host::today().add_days(14).is_some_and(|soon| until <= soon) {
            host::consent_expires(until);
        }
    }
    let kept = Kept { consent_until: session.consent_until };
    state::store(&state::State::json(STATE_FORMAT, &kept)?)?;
    Ok(client.default_header("Authorization", &format!("Bearer {}", session.token)))
}

fn get(client: &mut Client, url: &str) -> Result<Response, PluginError> {
    if host::cancelled() {
        return Err(PluginError::Cancelled);
    }
    let response = client.send(Request::get(url))?;
    match response.status {
        401 | 403 => Err(PluginError::ConsentExpired),
        404 => Err(PluginError::NotFound),
        _ => response.check_status(),
    }
}

fn account(account: ApiAccount) -> Account {
    let account_type = match account.kind.as_str() {
        "checking" => Some(AccountType::Checking),
        "savings" => Some(AccountType::Savings),
        _ => None,
    };
    Account {
        reference: account.id,
        iban: account.iban,
        bic: None,
        account_number: None,
        name: account.name,
        owner: None,
        currency: Some(account.currency),
        account_type,
        extras: Vec::new(),
    }
}

fn money(amount: &str, currency: &str) -> Result<Money, PluginError> {
    Money::parse(amount, currency, Separators { decimal: '.', grouping: None }).ok_or(PluginError::Outdated)
}

fn date(text: &str) -> Result<Date, PluginError> {
    Date::parse_iso(text).ok_or(PluginError::Outdated)
}

fn transaction(entry: ApiTransaction) -> Result<Transaction, PluginError> {
    Ok(Transaction {
        booking_date: date(&entry.booked)?,
        value_date: entry.value.as_deref().map(date).transpose()?,
        amount: money(&entry.amount, &entry.currency)?,
        status: if entry.pending { BookingStatus::Pending } else { BookingStatus::Booked },
        counterparty_name: entry.counterparty,
        counterparty_iban: entry.counterparty_iban,
        counterparty_bic: None,
        purpose: entry.purpose.unwrap_or_default(),
        end_to_end_reference: None,
        mandate_reference: None,
        creditor_id: None,
        booking_text: None,
        original_amount: None,
        card_holder: None,
        // A pending entry's id changes once it is booked.
        bank_reference: entry.id.filter(|_| !entry.pending),
        extras: Vec::new(),
    })
}

fn read_account(client: &mut Client, asked: &AccountRequest) -> Result<AccountData, PluginError> {
    let base = format!("{API}/accounts/{}", kontofux_plugin_sdk::url::encode_component(&asked.reference));
    let mut data = AccountData {
        booked_balance: None,
        available_balance: None,
        transactions: None,
        range_read: None,
        incomplete: false,
        extras: Vec::new(),
    };
    if asked.balances {
        let balance: ApiBalance = get(client, &format!("{base}/balance"))?.json().map_err(outdated)?;
        let day = Some(date(&balance.date)?);
        let currency = balance.currency.as_str();
        data.booked_balance = Some(Balance { amount: money(&balance.booked, currency)?, date: day });
        data.available_balance =
            balance.available.map(|a| money(&a, currency).map(|amount| Balance { amount, date: day })).transpose()?;
    }
    if let Some(range) = &asked.transactions {
        let to = range.end.unwrap_or_else(host::today);
        let mut transactions = Vec::new();
        let mut page = Some(1);
        while let Some(number) = page {
            if number > MAX_PAGES {
                // Never pass part of the range off as all of it.
                data.incomplete = true;
                break;
            }
            let url = kontofux_plugin_sdk::url::with_query(
                &format!("{base}/transactions"),
                &[("from", &range.start.to_string()), ("to", &to.to_string()), ("page", &number.to_string())],
            );
            let read: Page = get(client, &url)?.json().map_err(outdated)?;
            for entry in read.transactions {
                transactions.push(transaction(entry)?);
            }
            page = read.next_page;
        }
        data.transactions = Some(transactions);
        data.range_read = Some(DateRange { start: range.start, end: Some(to) });
    }
    Ok(data)
}

impl Plugin for ExampleApi {
    fn describe() -> Capabilities {
        Capabilities {
            kind: PluginKind::Aggregator,
            account_types: vec![AccountType::Checking, AccountType::Savings],
            pending: true,
            history_days: Some(365),
        }
    }

    fn setup(login: &Login) -> Result<(), PluginError> {
        sign_in(login).map(drop)
    }

    fn refresh_accounts(login: &Login) -> Result<Vec<Account>, PluginError> {
        let mut client = sign_in(login)?;
        let accounts: Accounts = get(&mut client, &format!("{API}/accounts"))?.json().map_err(outdated)?;
        Ok(accounts.accounts.into_iter().map(account).collect())
    }

    fn fetch(login: &Login, accounts: &[AccountRequest]) -> FetchResult {
        let mut client = sign_in(login)?;
        let mut results = Vec::with_capacity(accounts.len());
        for (index, asked) in accounts.iter().enumerate() {
            host::progress(host::Step::Account(index as u32));
            results.push(read_account(&mut client, asked));
        }
        if !results.is_empty() && results.iter().all(Result::is_err) {
            // Only a failure of all of them fails the call.
            return Err(results.swap_remove(0).err().unwrap_or(PluginError::NotFound));
        }
        Ok(results)
    }
}

kontofux_plugin_sdk::export_plugin!(ExampleApi);
