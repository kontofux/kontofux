/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The plugin host's test plugin. What `setup` does is the login's setting
//! `scenario` (see `run`); `refresh-accounts` and `fetch` answer from fixed
//! data unless the scenario says otherwise. Results a test inspects come
//! back as the detail of an `other` error or in the login's state.

wit_bindgen::generate!({ path: "../../../../plugin-api/wit/1.0", world: "plugin" });

use exports::kontofux::plugin::reader::Guest;
use kontofux::plugin::host::{self, LogLevel, State, Step};
use kontofux::plugin::http::{self, Header, Method, Request};
use kontofux::plugin::prompts::{self, SecretKind};
use kontofux::plugin::types::{
    Account, AccountData, AccountRequest, AccountType, Balance, BookingStatus, Capabilities, Date, Extra, Money,
    PluginError, PluginKind, Setting, Transaction,
};

struct TestPlugin;

/// For the scenario `odd-extras`: extras a later Kontofux might read
/// otherwise (a known key in another form, a key only Kontofux sets), and
/// one Kontofux reads now.
fn odd_extras(settings: &[Setting]) -> Vec<Extra> {
    if setting(settings, "scenario") != "odd-extras" {
        return Vec::new();
    }
    let extra = |key: &str, value: &str| Extra { key: key.into(), value: value.into() };
    vec![extra("charges", "free-of-charge-4711"), extra("possible-duplicate", "yes-4712"), extra("card-brand", "Visa")]
}

fn setting<'a>(settings: &'a [Setting], key: &str) -> &'a str {
    settings.iter().find(|s| s.key == key).map(|s| s.value.as_str()).unwrap_or("")
}

/// An `other` error with `detail`, which the host logs only through the
/// plugin's log: the test reads it from the login's state (format 99).
fn other(detail: impl Into<String>) -> PluginError {
    let detail = detail.into();
    let _ = host::store_state(&State { format: 99, data: detail.clone().into_bytes() });
    PluginError::Other(detail)
}

fn get(url: &str) -> Result<http::Response, http::HttpError> {
    http::send(&Request { method: Method::Get, url: url.into(), headers: vec![], body: None })
}

fn describe_response(result: Result<http::Response, http::HttpError>) -> String {
    match result {
        Ok(response) => format!("{} {}", response.status, String::from_utf8_lossy(&response.body)),
        Err(error) => format!("{error:?}"),
    }
}

/// What `setup` does for `scenario`.
fn run(scenario: &str, settings: &[Setting]) -> Result<(), PluginError> {
    match scenario {
        "ok" => {
            host::progress(Step::LoggingIn);
            host::store_state(&State { format: 1, data: b"first state".to_vec() }).map_err(other)
        }
        "state" => {
            let before = host::load_state().map(|state| String::from_utf8_lossy(&state.data).into_owned());
            host::store_state(&State { format: 2, data: b"second state".to_vec() }).map_err(other)?;
            Err(other(format!("before: {before:?}")))
        }
        "credential" => {
            let bundle = prompts::secret(SecretKind::CredentialBundle, Some("Your API key"))
                .map_err(|e| other(format!("{e:?}")))?;
            host::log(LogLevel::Info, &format!("got the bundle {bundle}"));
            println!("printed {bundle}");
            prompts::secret_checked(true);
            Err(other(format!("bundle of {} bytes", bundle.len())))
        }
        "password" => match prompts::secret(SecretKind::Password, None) {
            Ok(_) => Err(other("got a password")),
            Err(error) => Err(other(format!("{error:?}"))),
        },
        "many-secrets" => {
            let mut answers = Vec::new();
            for _ in 0..4 {
                answers.push(format!("{:?}", prompts::secret(SecretKind::CredentialBundle, None).map(|s| s.len())));
            }
            Err(other(answers.join(",")))
        }
        "many-codes" => {
            let mut answers = Vec::new();
            for _ in 0..6 {
                answers.push(format!("{:?}", prompts::code(prompts::CodeChannel::Sms, None).map(|s| s.len())));
            }
            Err(other(answers.join(",")))
        }
        "sign-in" => {
            let name = |result: Result<Vec<prompts::Cookie>, prompts::LoginError>| match result {
                Ok(cookies) => {
                    // The cookies in the log, which redacts them.
                    for cookie in &cookies {
                        host::log(
                            LogLevel::Error,
                            &format!("cookie {}={} for {}", cookie.name, cookie.value, cookie.domain),
                        );
                    }
                    format!("{} cookies", cookies.len())
                }
                Err(error) => error.name().to_owned(),
            };
            let first = name(prompts::interactive_login("main"));
            let undeclared = name(prompts::interactive_login("other"));
            let again = name(prompts::interactive_login("main"));
            Err(other(format!("{first} {undeclared} {again}")))
        }
        "links" => {
            let name = |result: Result<(), prompts::PromptError>| match result {
                Ok(()) => "opened".to_owned(),
                Err(error) => format!("{error:?}"),
            };
            let opened: Vec<String> = [prompts::Link::Renew, prompts::Link::Help, prompts::Link::Renew]
                .into_iter()
                .chain(std::iter::repeat_n(prompts::Link::Renew, 2))
                .map(|link| name(prompts::open_link(link)))
                .collect();
            Err(other(opened.join(" ")))
        }
        "consent" => {
            host::consent_expires(day(30));
            host::consent_expires(day(28));
            host::consent_expires(Date { year: 2026, month: 2, day: 30 });
            Ok(())
        }
        "fail" => Err(other(setting(settings, "text"))),
        "http-count" => {
            let (mut refused, mut limited) = (0, 0);
            for _ in 0..50 {
                match get(setting(settings, "url")) {
                    Err(http::HttpError::Refused(_)) => refused += 1,
                    Err(http::HttpError::LimitReached) => limited += 1,
                    _ => {}
                }
            }
            Err(other(format!("{refused} {limited}")))
        }
        "http-loop" => loop {
            let _ = get(setting(settings, "url"));
        },
        "http" => Err(other(describe_response(get(setting(settings, "url"))))),
        "http-header" => {
            let request = Request {
                method: Method::Get,
                url: setting(settings, "url").into(),
                headers: vec![Header { name: setting(settings, "header").into(), value: "x".into() }],
                body: None,
            };
            Err(other(describe_response(http::send(&request))))
        }
        "http-twice" => {
            let first = describe_response(get(setting(settings, "url")));
            let second = describe_response(get(setting(settings, "url")));
            Err(other(format!("{first} | {second}")))
        }
        "log" => {
            host::log(LogLevel::Error, setting(settings, "text"));
            eprintln!("stderr {}", setting(settings, "text"));
            Ok(())
        }
        "spin" => {
            let mut n: u64 = 0;
            loop {
                n = std::hint::black_box(n.wrapping_add(1));
            }
        }
        "sleep" => {
            std::thread::sleep(std::time::Duration::from_secs(30));
            Ok(())
        }
        "hog" => {
            let mut kept: Vec<Vec<u8>> = Vec::new();
            loop {
                kept.push(vec![1u8; 8 << 20]);
                std::hint::black_box(&kept);
            }
        }
        "exit" => std::process::exit(3),
        "panic" => panic!("the test plugin panics"),
        "env" => Err(other(format!(
            "{} {} {:?} {}",
            std::env::vars().count(),
            std::env::args().count(),
            std::env::current_dir().ok(),
            host::locale()
        ))),
        #[cfg(feature = "filesystem")]
        "file" => Err(other(format!("{:?}", std::fs::read("/etc/passwd").map(|b| b.len())))),
        other_scenario => Err(other(format!("unknown scenario {other_scenario}"))),
    }
}

fn day(day: u8) -> Date {
    Date { year: 2026, month: 12, day }
}

impl Guest for TestPlugin {
    fn describe() -> Capabilities {
        Capabilities {
            kind: PluginKind::Aggregator,
            account_types: vec![AccountType::Checking, AccountType::CreditCard],
            pending: true,
            history_days: Some(90),
        }
    }

    fn setup(settings: Vec<Setting>) -> Result<(), PluginError> {
        run(setting(&settings, "scenario"), &settings)
    }

    fn refresh_accounts(settings: Vec<Setting>) -> Result<Vec<Account>, PluginError> {
        let account = |reference: &str, name: &str| Account {
            reference: reference.into(),
            iban: None,
            bic: None,
            account_number: None,
            name: Some(name.into()),
            owner: None,
            currency: Some("EUR".into()),
            account_type: Some(AccountType::CreditCard),
            extras: Vec::new(),
        };
        match setting(&settings, "scenario") {
            "dup" => Ok(vec![account("card-1", "Card"), account("card-1", "Card again")]),
            _ => Ok(vec![account("card-1", "Card"), account("card-2", "Second card")]),
        }
    }

    fn fetch(
        settings: Vec<Setting>,
        accounts: Vec<AccountRequest>,
    ) -> Result<Vec<Result<AccountData, PluginError>>, PluginError> {
        let mut results: Vec<_> = accounts
            .iter()
            .enumerate()
            .map(|(index, asked)| {
                host::progress(Step::Account(index as u32));
                if asked.reference == "gone" {
                    return Err(PluginError::NotFound);
                }
                Ok(AccountData {
                    booked_balance: asked.balances.then(|| Balance {
                        amount: Money { minor_units: -5410, currency: "EUR".into() },
                        date: Some(day(19)),
                    }),
                    available_balance: None,
                    transactions: asked.transactions.as_ref().map(|_| {
                        vec![Transaction {
                            booking_date: day(18),
                            value_date: Some(day(17)),
                            amount: Money { minor_units: -5410, currency: "EUR".into() },
                            status: BookingStatus::Booked,
                            counterparty_name: Some("Café".into()),
                            counterparty_iban: None,
                            counterparty_bic: None,
                            purpose: "Coffee".into(),
                            end_to_end_reference: None,
                            mandate_reference: None,
                            creditor_id: None,
                            booking_text: None,
                            original_amount: None,
                            card_holder: None,
                            bank_reference: Some(format!("{}-1", asked.reference)),
                            extras: odd_extras(&settings),
                        }]
                    }),
                    range_read: asked.transactions.clone(),
                    incomplete: false,
                    extras: Vec::new(),
                })
            })
            .collect();
        if setting(&settings, "scenario") == "short" {
            results.pop();
        }
        Ok(results)
    }
}

export!(TestPlugin);
