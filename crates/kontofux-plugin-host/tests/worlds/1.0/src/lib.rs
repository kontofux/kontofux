/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The compatibility plugin of the plugin interface 1.0: it calls every
//! function its world imports and answers every export with every field
//! set, so that the current host shows it still runs plugins built for 1.0.
//! What `setup` does is the login's setting `scenario`; what it found comes
//! back in the login's state (format 1 when it succeeds, 99 with an `other`
//! error). Built for the frozen world only: `plugin-api/wit/1.0`.

wit_bindgen::generate!({ path: "../../../../../plugin-api/wit/1.0", world: "plugin" });

use exports::kontofux::plugin::reader::Guest;
use kontofux::plugin::host::{self, LogLevel, State, Step};
use kontofux::plugin::http::{self, Header, Method, Request};
use kontofux::plugin::prompts::{self, CodeChannel, Link, SecretKind};
use kontofux::plugin::types::{
    Account, AccountData, AccountRequest, AccountType, Balance, BookingStatus, Capabilities, Date, DateRange, Money,
    PluginError, PluginKind, Setting, Transaction,
};

struct Fixture;

fn setting<'a>(settings: &'a [Setting], key: &str) -> &'a str {
    settings.iter().find(|s| s.key == key).map(|s| s.value.as_str()).unwrap_or("")
}

/// Ends `setup` with `report` in the login's state (format 99).
fn report(report: String) -> PluginError {
    let _ = host::store_state(&State { format: 99, data: report.clone().into_bytes() });
    PluginError::Other(report)
}

fn date(year: i32, month: u8, day: u8) -> Date {
    Date { year, month, day }
}

fn eur(minor_units: i64) -> Money {
    Money { minor_units, currency: "EUR".into() }
}

fn some(text: &str) -> Option<String> {
    Some(text.into())
}

fn host_functions() -> Result<(), PluginError> {
    host::progress(Step::LoggingIn);
    host::progress(Step::Account(0));
    for level in [LogLevel::Error, LogLevel::Warn, LogLevel::Info, LogLevel::Debug, LogLevel::Trace] {
        host::log(level, "fixture log line");
    }
    let before = host::load_state().map(|state| (state.format, String::from_utf8_lossy(&state.data).into_owned()));
    let Date { year, month, day } = host::today();
    host::consent_expires(date(2026, 12, 30));
    let found = format!(
        "today={year}-{month:02}-{day:02} locale={} cancelled={} before={before:?}",
        host::locale(),
        host::cancelled()
    );
    host::store_state(&State { format: 1, data: found.into_bytes() }).map_err(report)
}

fn prompt_functions() -> PluginError {
    let secret = prompts::secret(SecretKind::CredentialBundle, Some("Your key")).map(|secret| secret.len());
    prompts::secret_checked(true);
    let password = prompts::secret(SecretKind::Password, None).map(|secret| secret.len());
    let code = prompts::code(CodeChannel::Sms, Some("The code we sent")).map(|code| code.len());
    let approval = prompts::approval(Some("Approve in the app"));
    let link = prompts::open_link(Link::Renew);
    let sign_in = prompts::interactive_login("main").map(|cookies| cookies.len());
    report(format!("{secret:?} {password:?} {code:?} {approval:?} {link:?} {sign_in:?}"))
}

fn sign_in() -> PluginError {
    match prompts::interactive_login("main") {
        Ok(cookies) => {
            let names: Vec<String> = cookies
                .iter()
                .map(|c| format!("{}@{}{} {} {} {:?}", c.name, c.domain, c.path, c.secure, c.http_only, c.expires))
                .collect();
            report(names.join(","))
        }
        Err(error) => report(format!("{error:?}")),
    }
}

fn http_function() -> PluginError {
    let request = Request {
        method: Method::Post,
        url: "https://api.example.com/headers".into(),
        headers: vec![Header { name: "x-fixture".into(), value: "1.0".into() }],
        body: Some(b"{}".to_vec()),
    };
    match http::send(&request) {
        Ok(response) => {
            let echoed = String::from_utf8_lossy(&response.body).to_ascii_lowercase().contains("x-fixture: 1.0");
            let headers = response.headers.len();
            report(format!("{} echoed={echoed} headers={}", response.status, headers > 0))
        }
        Err(error) => report(format!("{error:?}")),
    }
}

fn error(name: &str) -> PluginError {
    match name {
        "outdated" => PluginError::Outdated,
        "human-check" => PluginError::HumanCheckRequired,
        "consent" => PluginError::ConsentExpired,
        "rate" => PluginError::RateLimited(Some(30)),
        "unavailable" => PluginError::ServiceUnavailable,
        "credentials" => PluginError::BadCredentials,
        "blocked" => PluginError::AccessBlocked,
        "network" => PluginError::Network,
        "cancelled" => PluginError::Cancelled,
        "not-found" => PluginError::NotFound,
        other => PluginError::Other(other.into()),
    }
}

impl Guest for Fixture {
    fn describe() -> Capabilities {
        Capabilities {
            kind: PluginKind::Aggregator,
            account_types: vec![
                AccountType::Checking,
                AccountType::Savings,
                AccountType::CreditCard,
                AccountType::Loan,
                AccountType::Investment,
            ],
            pending: true,
            history_days: Some(400),
        }
    }

    fn setup(settings: Vec<Setting>) -> Result<(), PluginError> {
        match setting(&settings, "scenario") {
            "host" => host_functions(),
            "prompts" => Err(prompt_functions()),
            "sign-in" => Err(sign_in()),
            "http" => Err(http_function()),
            "error" => Err(error(setting(&settings, "error"))),
            "describe" => {
                let described = Self::describe();
                Err(report(format!(
                    "{:?} {} {} {:?}",
                    described.kind,
                    described.account_types.len(),
                    described.pending,
                    described.history_days
                )))
            }
            _ => Ok(()),
        }
    }

    fn refresh_accounts(_settings: Vec<Setting>) -> Result<Vec<Account>, PluginError> {
        Ok(vec![
            Account {
                reference: "card-1".into(),
                iban: some("DE02120300000000202051"),
                bic: some("BYLADEM1001"),
                account_number: some("202051"),
                name: some("Fixture Card"),
                owner: some("Erika Mustermann"),
                currency: some("EUR"),
                account_type: Some(AccountType::CreditCard),
            },
            Account {
                reference: "plain".into(),
                iban: None,
                bic: None,
                account_number: None,
                name: None,
                owner: None,
                currency: None,
                account_type: None,
            },
        ])
    }

    fn fetch(
        _settings: Vec<Setting>,
        accounts: Vec<AccountRequest>,
    ) -> Result<Vec<Result<AccountData, PluginError>>, PluginError> {
        let answer = |request: &AccountRequest| {
            if request.reference != "card-1" {
                return Err(PluginError::NotFound);
            }
            let booked = Transaction {
                booking_date: date(2026, 12, 3),
                value_date: Some(date(2026, 12, 2)),
                amount: eur(-5410),
                status: BookingStatus::Booked,
                counterparty_name: some("Example Shop"),
                counterparty_iban: some("DE89370400440532013000"),
                counterparty_bic: some("COBADEFFXXX"),
                purpose: "Order 4711".into(),
                end_to_end_reference: some("E2E-4711"),
                mandate_reference: some("MANDATE-1"),
                creditor_id: some("DE98ZZZ09999999999"),
                booking_text: some("Card payment"),
                original_amount: Some(Money { minor_units: 6000, currency: "USD".into() }),
                card_holder: some("Erika Mustermann"),
                bank_reference: some("booking-1"),
            };
            let pending = Transaction {
                booking_date: date(2026, 12, 18),
                value_date: None,
                amount: eur(-1200),
                status: BookingStatus::Pending,
                counterparty_name: None,
                counterparty_iban: None,
                counterparty_bic: None,
                purpose: "Reserved".into(),
                end_to_end_reference: None,
                mandate_reference: None,
                creditor_id: None,
                booking_text: None,
                original_amount: None,
                card_holder: None,
                bank_reference: some("changes-each-time"),
            };
            Ok(AccountData {
                booked_balance: request
                    .balances
                    .then(|| Balance { amount: eur(-5410), date: Some(date(2026, 12, 18)) }),
                available_balance: request.balances.then(|| Balance { amount: eur(94590), date: None }),
                transactions: request.transactions.as_ref().map(|_| vec![booked, pending]),
                range_read: request
                    .transactions
                    .as_ref()
                    .map(|range| DateRange { start: range.start.clone(), end: range.end.clone() }),
                incomplete: false,
            })
        };
        Ok(accounts.iter().map(answer).collect())
    }
}

export!(Fixture);
