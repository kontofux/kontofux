/* mod.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! Made-up open-banking.io answers for the plugin's tests: a made-up user
//! with a made-up key and API key, their accounts and transactions sealed
//! to that key ([`seal`]), replayed by the test kit's fake host. Nothing
//! here is anyone's real data.

#![allow(dead_code)]

pub mod seal;

use kontofux_plugin_sdk::http::Method;
use kontofux_plugin_testkit::fixture::{RecordedRequest, RecordedResponse};
use kontofux_plugin_testkit::{Answer, Exchange, FakeHost, Grant};
use p256::{PublicKey, SecretKey};
use serde_json::{json, Value};

pub const HOST: &str = "open-banking.io";
pub const API_KEY: &str = "obk_live_made_up_for_kontofux_tests_0001";
pub const GIRO_IBAN: &str = "DE09000000000000000001";
pub const SAVINGS_IBAN: &str = "DE79000000000000000002";

/// The made-up user's key.
pub fn user_key() -> SecretKey {
    seal::key("kontofux open-banking-io made-up user")
}

fn public() -> PublicKey {
    user_key().public_key()
}

/// The made-up user's `credentials.json`.
pub fn bundle() -> String {
    bundle_with(API_KEY, &seal::pkcs8_base64(&user_key()), "https://open-banking.io")
}

pub fn bundle_with(api_key: &str, private_key: &str, base: &str) -> String {
    json!({
        "service": "open-banking.io",
        "apiBaseUrl": base,
        "user": "erika@example.com",
        "exportedAt": "2026-12-01T10:00:00.000Z",
        "apiKey": api_key,
        "encryptionKey": {
            "scheme": "ECDH-P256 + HKDF-SHA256 + AES-256-GCM",
            "curve": "P-256",
            "privateKeyFormat": "pkcs8-base64",
            "privateKey": private_key,
        }
    })
    .to_string()
}

/// The private key's text in the bundle.
pub fn private_key_text() -> String {
    seal::pkcs8_base64(&user_key())
}

/// `payload` sealed to the made-up user's key.
pub fn sealed(payload: Value) -> Value {
    Value::String(seal::seal(&public(), payload.to_string().as_bytes()))
}

/// An account as `/api/accounts` lists it.
#[derive(Clone)]
pub struct Acc {
    pub id: &'static str,
    pub iban: Option<&'static str>,
    pub bban: Option<&'static str>,
    pub name: &'static str,
    pub kind: &'static str,
    pub uid: Option<&'static str>,
    pub needs_reconnect: bool,
    /// `(type, amount)`.
    pub balances: Vec<(&'static str, &'static str)>,
}

impl Acc {
    pub fn giro() -> Self {
        Acc {
            id: "11111111-0000-4000-8000-000000000001",
            iban: Some(GIRO_IBAN),
            bban: None,
            name: "Example Giro",
            kind: "CACC",
            uid: Some("uid-giro-1"),
            needs_reconnect: false,
            balances: vec![("ITBD", "1234.56"), ("ITAV", "1734.56"), ("OTHR", "1.00")],
        }
    }

    pub fn savings() -> Self {
        Acc {
            id: "11111111-0000-4000-8000-000000000002",
            iban: Some(SAVINGS_IBAN),
            bban: None,
            name: "Example Savings",
            kind: "SVGS",
            uid: Some("uid-savings-1"),
            needs_reconnect: false,
            balances: vec![("CLBD", "12000.00")],
        }
    }

    pub fn card() -> Self {
        Acc {
            id: "11111111-0000-4000-8000-000000000003",
            iban: None,
            bban: Some("4000 XXXX XXXX 0002"),
            name: "Example Card",
            kind: "CARD",
            uid: Some("uid-card-1"),
            needs_reconnect: false,
            balances: vec![("ITBD", "-250.10")],
        }
    }

    pub fn wire(&self) -> Value {
        let balances: Vec<Value> = self
            .balances
            .iter()
            .map(|(kind, amount)| {
                json!({
                    "type": kind, "name": null, "amount": 0, "currency": "EUR", "referenceDate": "2026-12-19",
                    "enc": sealed(json!({ "amount": amount, "name": "Erika Mustermann" })),
                })
            })
            .collect();
        json!({
            "id": self.id,
            "iban": null, "bban": null, "ownerName": null, "accountName": null, "displayName": null, "product": null,
            "aspspName": "Example Bank",
            "aspspCountry": "DE",
            "currency": "EUR",
            "accountType": self.kind,
            "bic": "EXMPDEFFXXX",
            "needsReconnect": self.needs_reconnect,
            "balances": balances,
            "enc": sealed(json!({
                "ownerName": "Erika Mustermann", "iban": self.iban, "bban": self.bban,
                "accountName": self.name, "product": "Example Product",
            })),
            "displayNameEnc": sealed(json!({ "displayName": self.name })),
            "uidEnc": self.uid.map(|uid| sealed(json!({ "uid": uid }))),
        })
    }
}

/// A transaction as a page lists it.
#[derive(Clone)]
pub struct Tx {
    pub id: &'static str,
    pub indicator: &'static str,
    pub status: Option<&'static str>,
    pub booking: Option<&'static str>,
    pub amount: Option<&'static str>,
    pub creditor: Option<&'static str>,
    pub debtor: Option<&'static str>,
    pub text: Option<&'static str>,
    pub raw: Option<Value>,
    pub currency: &'static str,
}

impl Tx {
    pub fn debit(id: &'static str, booking: &'static str, amount: &'static str, creditor: &'static str) -> Self {
        Tx {
            id,
            indicator: "DBIT",
            status: Some("BOOK"),
            booking: Some(booking),
            amount: Some(amount),
            creditor: Some(creditor),
            debtor: None,
            text: Some("Example purpose"),
            raw: None,
            currency: "EUR",
        }
    }

    pub fn credit(id: &'static str, booking: &'static str, amount: &'static str, debtor: &'static str) -> Self {
        Tx { indicator: "CRDT", creditor: None, debtor: Some(debtor), ..Tx::debit(id, booking, amount, "") }
    }

    pub fn status(self, status: &'static str) -> Self {
        Tx { status: Some(status), ..self }
    }

    pub fn raw(self, raw: Value) -> Self {
        Tx { raw: Some(raw), ..self }
    }

    pub fn wire(&self) -> Value {
        json!({
            "id": self.id,
            "amount": 0,
            "currency": self.currency,
            "creditDebitIndicator": self.indicator,
            "status": self.status,
            "bookingDate": self.booking,
            "valueDate": self.booking,
            "transactionDate": self.booking,
            "bankTransactionCode": "PMNT-ICDT-ESCT",
            "enc": sealed(json!({
                "amount": self.amount,
                "creditorName": self.creditor, "creditorIban": self.creditor.map(|_| "DE52000000000000000003"),
                "creditorAgentBic": self.creditor.map(|_| "EXMPDEFFXXX"),
                "debtorName": self.debtor, "debtorIban": self.debtor.map(|_| "DE52000000000000000004"),
                "remittanceInformation": self.text, "note": null, "referenceNumber": "RF18539007547034",
                "exchangeRate": null, "merchantCategoryCode": null,
                "rawJson": self.raw.as_ref().map(Value::to_string),
            })),
        })
    }
}

fn exchange(method: Method, path: &str, body: Option<Value>, status: u16, answer: Value) -> Exchange {
    Exchange {
        request: RecordedRequest {
            method,
            url: format!("https://{HOST}{path}"),
            headers: vec![],
            body: body.map(|body| body.to_string().into_bytes()),
        },
        response: RecordedResponse {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: answer.to_string().into_bytes(),
        },
    }
}

pub fn accounts(accounts: &[Acc]) -> Exchange {
    exchange(Method::Get, "/api/accounts", None, 200, Value::Array(accounts.iter().map(Acc::wire).collect()))
}

/// A connection (consent) holding `ids`, valid until `until`.
pub fn connection(until: &str, live: bool, ids: &[&str]) -> Value {
    json!({
        "sessionId": "22222222-0000-4000-8000-000000000001",
        "aspspName": "Example Bank",
        "aspspCountry": "DE",
        "validUntil": until,
        "status": "Active",
        "accountCount": ids.len(),
        "lastSyncedAt": "2026-12-19T06:00:00.000Z",
        "psuType": "personal",
        "accountIds": ids,
        "isLive": live,
    })
}

pub fn connections(connections: Vec<Value>) -> Exchange {
    exchange(Method::Get, "/api/connections", None, 200, Value::Array(connections))
}

/// The usual connection: all three made-up accounts, valid for months.
pub fn connections_live() -> Exchange {
    connections(vec![connection(
        "2027-06-01T16:00:00.000Z",
        true,
        &[Acc::giro().id, Acc::savings().id, Acc::card().id],
    )])
}

/// `POST /api/sync` of `items` (`(account id, uid)`) and its answer.
pub fn sync(items: &[(&str, &str)], status: u16, answer: Value) -> Exchange {
    let items: Vec<Value> = items.iter().map(|(id, uid)| json!({ "accountId": id, "uid": uid })).collect();
    exchange(Method::Post, "/api/sync", Some(json!({ "items": items })), status, answer)
}

pub fn synced(items: &[(&str, &str)]) -> Exchange {
    sync(items, 200, json!({ "accounts": items.len(), "newTransactions": 2, "failures": [] }))
}

/// A page of the account `id`'s transactions from `from` to `to`.
pub fn page(id: &str, from: &str, to: &str, offset: u64, items: &[Tx], total: u64, upcoming: &[Tx]) -> Exchange {
    let path = format!("/api/accounts/{id}/transactions?from={from}&to={to}&limit=500&offset={offset}");
    let answer = json!({
        "items": items.iter().map(Tx::wire).collect::<Vec<_>>(),
        "total": total,
        "upcoming": upcoming.iter().map(Tx::wire).collect::<Vec<_>>(),
        "upcomingAsOf": if upcoming.is_empty() { None } else { Some("2026-12-19T06:00:00.12345+00:00") },
    });
    exchange(Method::Get, &path, None, 200, answer)
}

/// An answer of `status` with `body` to `GET path`.
pub fn get_answer(path: &str, status: u16, body: Value, headers: Vec<(String, String)>) -> Exchange {
    let mut exchange = exchange(Method::Get, path, None, status, body);
    exchange.response.headers.extend(headers);
    exchange
}

/// A fake host with the plugin's grant, answering its prompts with the
/// made-up bundle `answers` times.
pub fn host(exchanges: Vec<Exchange>) -> FakeHost {
    FakeHost::new(Grant::aggregator(&[HOST])).answer(Answer::Text(bundle())).exchanges(exchanges)
}

/// What must never show anywhere but the API key header: the API key, the
/// private key, and the private key's base64 in parts.
pub fn secrets() -> Vec<String> {
    let private = private_key_text();
    let mut secrets = vec![API_KEY.to_owned(), private.clone(), bundle()];
    // Any 24 characters of the private key.
    secrets.extend(private.as_bytes().chunks(24).filter(|c| c.len() == 24).map(|c| String::from_utf8_lossy(c).into()));
    secrets
}

/// Checks that nothing `host` saw holds a secret (but the API key in the
/// `X-Api-Key` header of requests to the API), and what `outcome` says
/// doesn't either.
pub fn assert_no_secret_leaked(host: &FakeHost, outcome: &str) {
    let secrets = secrets();
    let leaked = |text: &str| secrets.iter().any(|secret| text.contains(secret.as_str()));
    assert!(!leaked(outcome), "the outcome holds a secret: {outcome}");
    for (level, line) in host.logs() {
        assert!(!leaked(&line), "a log line ({level:?}) holds a secret: {line}");
    }
    if let Some(state) = host.stored_state() {
        assert!(!leaked(&String::from_utf8_lossy(&state.data)), "the state holds a secret");
    }
    for request in host.requests() {
        assert!(request.url.starts_with("https://open-banking.io/api/"), "{}", request.url);
        assert!(!leaked(&request.url), "a request's address holds a secret");
        let body = String::from_utf8_lossy(request.body.as_deref().unwrap_or_default()).into_owned();
        assert!(!leaked(&body), "a request's body holds a secret");
        for header in &request.headers {
            if header.name.eq_ignore_ascii_case("x-api-key") {
                assert_eq!(header.value, API_KEY);
            } else {
                assert!(!leaked(&header.value), "the header {} holds a secret", header.name);
            }
        }
        let keys = request.headers.iter().filter(|h| h.name.eq_ignore_ascii_case("x-api-key")).count();
        assert_eq!(keys, 1, "every request carries the API key once");
    }
}
