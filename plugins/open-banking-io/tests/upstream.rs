/* upstream.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The copied open-banking-io 3.0.0 code against upstream itself: its files
//! are unchanged, it opens upstream's own interop vectors (`upstream/`,
//! from github.com/open-banking-io/clients at the 3.0.0 release, MIT; the
//! account and balance vectors are left out, as they hold a company's
//! account data), the plugin reads upstream's sample transactions page, and
//! what the tests' sealer makes opens with it.

mod support;

use kontofux_plugin_open_banking_io::envelope;
use kontofux_plugin_open_banking_io::OpenBankingIo;
use kontofux_plugin_sdk::prelude::*;
use kontofux_plugin_testkit::{Answer, FakeHost, Grant};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use support::*;

/// SHA-256 of open-banking-io 3.0.0's `src/envelope.rs`, `src/error.rs`,
/// `src/models.rs` and `LICENSE` as crates.io serves them. An update of
/// the copy changes these on purpose, after its diff was reviewed.
const UPSTREAM: [(&str, &str); 4] = [
    ("envelope.rs", "f0b202da6cd7bee92a2a2d348211d54abf592e1dd804673c7af6663f14ba3048"),
    ("error.rs", "6a6f8cd38d7a4fa7ad87dcc69aed3fda09c9abd504c07d016aaa69151a01f505"),
    ("models.rs", "35fc669a831012411fbe896ce1bc8e22e8454d3141cf457aa632ab0e34411ac1"),
    ("LICENSE", "89756eef239b6df1ecad37852a66fe1a9aa140bdeb2b05e8129119a77d11801a"),
];

const ACCOUNT_ID: &str = "11111111-1111-4111-8111-111111111111";
const UID: &str = "c5d93aa7-5e23-4da0-ba88-42b9a584492c";

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/upstream/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn upstream_key_text() -> String {
    fixture("keypair.json")["privateKeyPkcs8B64"].as_str().unwrap().to_owned()
}

#[test]
fn the_copied_modules_are_upstream_s_unchanged() {
    for (file, expected) in UPSTREAM {
        let path = format!("{}/src/upstream/{file}", env!("CARGO_MANIFEST_DIR"));
        let digest = Sha256::digest(std::fs::read(&path).unwrap());
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(hex, expected, "{file} differs from open-banking-io 3.0.0's");
    }
}

#[test]
fn upstream_s_vectors_open() {
    let key = envelope::load_private_key(&upstream_key_text()).unwrap();
    let envelopes = fixture("envelopes.json");
    let open = |name: &str| -> Value { envelope::decrypt_to(&key, envelopes[name].as_str()).unwrap().unwrap() };
    assert_eq!(open("displayName")["displayName"], "Drift");
    assert_eq!(open("uid")["uid"], UID);
    let transaction = open("transaction");
    assert_eq!(transaction["amount"], "194.23");
    assert!(transaction["amount"].is_string(), "amounts are text, never floating point");
    assert_eq!(transaction["creditorName"], "One.com");
}

#[test]
fn what_the_tests_seal_opens_with_upstream_s_code() {
    let payload = json!({ "displayName": "Made-up Giro" });
    let sealed = seal::seal(&user_key().public_key(), payload.to_string().as_bytes());
    let opened: Value = envelope::decrypt_to(&user_key(), Some(&sealed)).unwrap().unwrap();
    assert_eq!(opened, payload);
    let other = seal::key("someone else");
    assert!(envelope::decrypt_to::<Value>(&other, Some(&sealed)).is_err(), "only to its key");
}

#[test]
fn the_plugin_reads_upstream_s_sample_page() {
    let envelopes = fixture("envelopes.json");
    // A made-up account wire around upstream's uid and name envelopes.
    let account = json!([{
        "id": ACCOUNT_ID, "aspspName": "Lunar", "aspspCountry": "DK", "currency": "DKK", "accountType": "CACC",
        "bic": "LUNADK22", "needsReconnect": false, "balances": [], "enc": null,
        "displayNameEnc": envelopes["displayName"], "uidEnc": envelopes["uid"],
    }]);
    let exchanges = vec![
        get_answer("/api/accounts", 200, account.clone(), vec![]),
        connections(vec![connection("2027-06-01T16:00:00.000Z", true, &[ACCOUNT_ID])]),
        synced(&[(ACCOUNT_ID, UID)]),
        get_answer("/api/accounts", 200, account, vec![]),
        get_answer(
            &format!("/api/accounts/{ACCOUNT_ID}/transactions?from=2026-06-01&to=2026-12-19&limit=500&offset=0"),
            200,
            fixture("transactions.json"),
            vec![],
        ),
    ];
    let bundle = bundle_with(API_KEY, &upstream_key_text(), "https://open-banking.io");
    let host = FakeHost::new(Grant::aggregator(&[HOST])).answer(Answer::Text(bundle)).exchanges(exchanges);
    let start = Date::new(2026, 6, 1).unwrap();
    let asked = AccountRequest {
        reference: format!("id:{ACCOUNT_ID}"),
        balances: true,
        transactions: Some(DateRange { start, end: None }),
    };
    let results = host.fetch::<OpenBankingIo>(&[asked]).unwrap();
    assert!(host.violations().is_empty(), "{:?}", host.violations());
    assert!(host.unused_exchanges().is_empty(), "{:?}", host.unused_exchanges());
    let data = results[0].as_ref().unwrap();
    let [booked, pending] = &data.transactions.as_ref().unwrap()[..] else { panic!("{data:?}") };
    assert_eq!(booked.amount, Money::new(-19_423, "DKK"));
    assert_eq!(booked.booking_date, Date::new(2026, 6, 8).unwrap());
    assert_eq!(booked.counterparty_name.as_deref(), Some("One.com"));
    assert_eq!(booked.purpose, "One.com");
    assert_eq!(booked.bank_reference, None, "its record names no entry reference");
    assert_eq!(pending.status, BookingStatus::Pending);
    assert_eq!(pending.amount, Money::new(-125_000, "DKK"));
    assert_eq!(pending.booking_date, Date::new(2027, 1, 2).unwrap());
    assert_eq!(pending.counterparty_name.as_deref(), Some("Boligforening"));
    assert_eq!(pending.bank_reference, None);
    assert!(!data.incomplete);
}
