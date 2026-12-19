/* plugin.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The plugin against made-up open-banking.io answers (`support`),
//! replayed by the test kit's fake host: setup, accounts, a whole fetch,
//! and every way the service or the consent can refuse.

mod support;

use kontofux_plugin_open_banking_io::OpenBankingIo;
use kontofux_plugin_sdk::prelude::*;
use kontofux_plugin_testkit::{Answer, Exchange, FakeHost, Grant};
use serde_json::json;
use support::*;

fn day(month: u8, day: u8) -> Date {
    Date::new(2026, month, day).unwrap()
}

/// A fake host answering `calls` credential prompts with the bundle.
fn host_for(calls: usize, exchanges: Vec<Exchange>) -> FakeHost {
    let mut host = FakeHost::new(Grant::aggregator(&[HOST])).exchanges(exchanges);
    for _ in 0..calls {
        host = host.answer(Answer::Text(bundle()));
    }
    host
}

fn asked(reference: &str) -> AccountRequest {
    AccountRequest {
        reference: reference.into(),
        balances: true,
        transactions: Some(DateRange { start: day(11, 19), end: None }),
    }
}

fn clean(host: &FakeHost) {
    assert!(host.violations().is_empty(), "{:?}", host.violations());
    assert!(host.unused_exchanges().is_empty(), "{:?}", host.unused_exchanges());
    assert_no_secret_leaked(host, "");
}

fn giro_ref() -> String {
    format!("iban:{GIRO_IBAN}")
}

fn savings_ref() -> String {
    format!("iban:{SAVINGS_IBAN}")
}

/// The usual exchanges of a fetch of `accounts` up to the pages.
fn fetch_start(accounts: &[Acc], synced_items: &[(&str, &str)]) -> Vec<Exchange> {
    vec![
        support::accounts(accounts),
        connections_live(),
        synced(synced_items),
        // Listed again for the balances the sync left.
        support::accounts(accounts),
    ]
}

// -- Setup and accounts ----------------------------------------------------------

#[test]
fn setup_checks_the_credentials_and_keeps_the_references() {
    let host = host_for(1, vec![support::accounts(&[Acc::giro(), Acc::card()])]);
    assert_eq!(host.setup::<OpenBankingIo>(), Ok(()));
    clean(&host);
    assert_eq!(host.secret_checks(), [true]);
    let state = String::from_utf8(host.stored_state().unwrap().data).unwrap();
    assert!(state.contains(&giro_ref()) && state.contains(Acc::giro().id), "{state}");
    assert_no_secret_leaked(&host, "");
}

#[test]
fn the_accounts_are_named_by_iban_or_card_number_and_typed() {
    let host = host_for(1, vec![support::accounts(&[Acc::giro(), Acc::savings(), Acc::card()]), connections_live()]);
    let accounts = host.refresh_accounts::<OpenBankingIo>().unwrap();
    clean(&host);
    assert_eq!(accounts.len(), 3);
    let giro = &accounts[0];
    assert_eq!(giro.reference, giro_ref());
    assert_eq!(giro.iban.as_deref(), Some(GIRO_IBAN));
    assert_eq!(giro.name.as_deref(), Some("Example Giro"));
    assert_eq!(giro.owner.as_deref(), Some("Erika Mustermann"));
    assert_eq!(giro.bic.as_deref(), Some("EXMPDEFFXXX"));
    assert_eq!(giro.currency.as_deref(), Some("EUR"));
    assert_eq!(giro.account_type, Some(AccountType::Checking));
    assert_eq!(accounts[1].account_type, Some(AccountType::Savings));
    let card = &accounts[2];
    assert!(card.reference.starts_with("h:"), "{}", card.reference);
    assert_eq!((card.iban.as_deref(), card.account_number.as_deref()), (None, Some("4000 XXXX XXXX 0002")));
    assert_eq!(card.account_type, Some(AccountType::CreditCard));
    assert_eq!(host.consent_expires(), None, "the consent lasts beyond two weeks");
    assert!(host.logs().iter().all(|(_, line)| !line.contains("Erika") && !line.contains("DE09")), "no account data");
    assert_no_secret_leaked(&host, "");
}

#[test]
fn an_account_keeps_its_reference_when_the_user_connects_its_bank_again() {
    // A new consent: the service lists the same accounts under new ids.
    let mut giro = Acc::giro();
    giro.id = "33333333-0000-4000-8000-000000000001";
    let mut card = Acc::card();
    card.id = "33333333-0000-4000-8000-000000000003";
    let before = host_for(1, vec![support::accounts(&[Acc::giro(), Acc::card()]), connections_live()]);
    let after = host_for(1, vec![support::accounts(&[giro, card]), connections(vec![])]);
    let references = |host: &FakeHost| -> Vec<String> {
        host.refresh_accounts::<OpenBankingIo>().unwrap().into_iter().map(|a| a.reference).collect()
    };
    assert_eq!(references(&before), references(&after));
}

/// Refreshing lists every bank's accounts, linked or not: what it would
/// say of their consents isn't the linked accounts' (a fetch says that).
#[test]
fn refreshing_the_accounts_says_no_consent_s_end() {
    let soon = connection("2026-12-30T16:00:00.000Z", true, &[Acc::giro().id]);
    let host = host_for(1, vec![support::accounts(&[Acc::giro()]), connections(vec![soon])]);
    host.refresh_accounts::<OpenBankingIo>().unwrap();
    clean(&host);
    assert_eq!(host.consent_expires(), None);
}

#[test]
fn a_reference_kept_from_an_earlier_listing_still_finds_its_account() {
    // Listed with its card number (h:), then without (id:): Kontofux may
    // still ask by the first reference.
    let first = host_for(1, vec![support::accounts(&[Acc::card()]), connections_live()]);
    let reference = first.refresh_accounts::<OpenBankingIo>().unwrap()[0].reference.clone();
    assert!(reference.starts_with("h:"));
    let mut numberless = Acc::card();
    numberless.bban = None;
    let state = first.stored_state().unwrap();
    let second = host_for(1, vec![support::accounts(&[numberless.clone()]), connections_live()])
        .state(state.format, &state.data);
    assert!(second.refresh_accounts::<OpenBankingIo>().unwrap()[0].reference.starts_with("id:"));
    let state = second.stored_state().unwrap();
    let card = Acc::card();
    let mut exchanges = fetch_start(&[numberless], &[(card.id, "uid-card-1")]);
    exchanges.push(page(card.id, "2026-11-19", "2026-12-19", 0, &[], 0, &[]));
    let fetch = host_for(1, exchanges).state(state.format, &state.data);
    assert!(fetch.fetch::<OpenBankingIo>(&[asked(&reference)]).unwrap()[0].is_ok());
    clean(&fetch);
}

#[test]
fn an_iban_under_an_ended_and_a_renewed_connection_names_the_renewed_one() {
    let mut ended = Acc::giro();
    ended.id = "33333333-0000-4000-8000-000000000009";
    ended.needs_reconnect = true;
    let renewed = Acc::giro();
    let listed = vec![ended.clone(), renewed.clone()];
    let exchanges = vec![
        support::accounts(&listed),
        connections_live(),
        synced(&[(renewed.id, "uid-giro-1")]),
        support::accounts(&listed),
        page(renewed.id, "2026-11-19", "2026-12-19", 0, &[], 0, &[]),
    ];
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]).unwrap();
    clean(&host);
    assert!(results[0].is_ok(), "{:?}", results[0]);
}

// -- Credentials -----------------------------------------------------------------

fn refused_with(answer: &str, exchanges: Vec<Exchange>) -> (FakeHost, Result<(), PluginError>) {
    let host = FakeHost::new(Grant::aggregator(&[HOST])).answer(Answer::Text(answer.into())).exchanges(exchanges);
    let outcome = host.setup::<OpenBankingIo>();
    (host, outcome)
}

#[test]
fn an_api_key_the_service_refuses_is_no_longer_remembered() {
    let refused = get_answer("/api/accounts", 401, json!({ "error": "unauthorized" }), vec![]);
    let (host, outcome) = refused_with(&bundle(), vec![refused]);
    assert_eq!(outcome, Err(PluginError::BadCredentials));
    assert_eq!(host.secret_checks(), [false]);
    assert_no_secret_leaked(&host, &format!("{outcome:?}"));
}

#[test]
fn a_private_key_that_doesn_t_open_the_data_is_refused() {
    let other = seal::pkcs8_base64(&seal::key("someone else"));
    let (host, outcome) =
        refused_with(&bundle_with(API_KEY, &other, "https://open-banking.io"), vec![support::accounts(&[Acc::giro()])]);
    assert_eq!(outcome, Err(PluginError::BadCredentials));
    assert_eq!(host.secret_checks(), [false]);
    assert_no_secret_leaked(&host, &format!("{outcome:?}"));
}

#[test]
fn a_bundle_without_its_parts_is_refused_before_anything_is_sent() {
    for answer in [
        "not json".to_owned(),
        "[1, 2]".to_owned(),
        bundle_with("", &private_key_text(), ""),
        bundle_with("key with\nline break", &private_key_text(), ""),
        bundle_with(API_KEY, "", ""),
        bundle_with(API_KEY, "bm90LWEta2V5", ""),
    ] {
        let (host, outcome) = refused_with(&answer, vec![]);
        assert_eq!(outcome, Err(PluginError::BadCredentials), "{answer}");
        assert_eq!(host.secret_checks(), [false]);
        assert!(host.requests().is_empty(), "nothing sent");
        assert_no_secret_leaked(&host, &format!("{outcome:?}"));
    }
}

#[test]
fn a_bundle_for_another_server_is_sent_nowhere() {
    let staging = bundle_with(API_KEY, &private_key_text(), "https://api.staging.open-banking.io");
    let (host, outcome) = refused_with(&staging, vec![]);
    assert_eq!(outcome, Err(PluginError::BadCredentials), "the user is told it wasn't accepted");
    assert!(host.requests().is_empty());
    assert!(host.secret_checks().is_empty(), "the bundle itself may be fine");
    assert!(host.logs().iter().any(|(_, line)| line.contains("another server")), "the log says why");
    assert_no_secret_leaked(&host, "");
}

#[test]
fn a_refusal_of_a_known_key_is_a_block_and_judges_nothing() {
    let refused = get_answer("/api/accounts", 403, json!({ "error": "forbidden" }), vec![]);
    let (host, outcome) = refused_with(&bundle(), vec![refused]);
    assert_eq!(outcome, Err(PluginError::AccessBlocked));
    assert!(host.secret_checks().is_empty(), "the stored bundle stays");
    assert_no_secret_leaked(&host, "");
}

#[test]
fn the_credentials_never_show_themselves() {
    let credentials = kontofux_plugin_open_banking_io::credentials::Credentials::parse(&bundle()).unwrap();
    let shown = format!("{credentials:?}");
    assert!(secrets().iter().all(|secret| !shown.contains(secret.as_str())), "{shown}");
    for error in [
        kontofux_plugin_open_banking_io::credentials::Credentials::parse("{").unwrap_err(),
        kontofux_plugin_open_banking_io::credentials::Credentials::parse(&bundle_with(API_KEY, "", "")).unwrap_err(),
    ] {
        let said = format!("{error} {error:?}");
        assert!(secrets().iter().all(|secret| !said.contains(secret.as_str())), "{said}");
    }
}

#[test]
fn a_cancelled_prompt_cancels() {
    let host = FakeHost::new(Grant::aggregator(&[HOST])).answer(Answer::Cancel);
    assert_eq!(host.setup::<OpenBankingIo>(), Err(PluginError::Cancelled));
    assert!(host.requests().is_empty());
}

// -- Fetch -------------------------------------------------------------------------

fn salary() -> Tx {
    Tx::credit("t-1", "2026-11-28", "2500.00", "Example Employer").raw(json!({
        "entry_reference": "2026112800001",
        "bank_transaction_code": { "description": "SEPA Credit Transfer", "code": "RCDT" },
    }))
}

fn rent() -> Tx {
    Tx::debit("t-2", "2026-12-01", "850.00", "Example Landlord").raw(json!({ "entry_reference": "NONREF" }))
}

fn card_payment() -> Tx {
    Tx::debit("t-3", "2026-12-10", "42.17", "Example Shop").raw(json!({
        "entry_reference": "0000000000",
        "exchange_rate": { "unit_currency": "USD", "instructed_amount": { "amount": "45.99", "currency": "USD" } },
    }))
}

fn pending_hold() -> Tx {
    Tx::debit("p-1", "2026-12-18", "12.50", "Example Cafe")
        .status("HOLD")
        .raw(json!({ "entry_reference": "1234567890" }))
}

#[test]
fn a_fetch_syncs_once_then_reads_balances_and_transactions() {
    let giro = Acc::giro();
    let items = [(giro.id, "uid-giro-1"), (Acc::savings().id, "uid-savings-1")];
    let mut exchanges = fetch_start(&[Acc::giro(), Acc::savings()], &items);
    exchanges.push(page(
        giro.id,
        "2026-11-19",
        "2026-12-19",
        0,
        &[card_payment(), rent(), salary()],
        3,
        &[pending_hold()],
    ));
    exchanges.push(page(Acc::savings().id, "2026-11-19", "2026-12-19", 0, &[], 0, &[]));
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref()), asked(&savings_ref())]).unwrap();
    clean(&host);
    assert_eq!(host.secret_checks(), [true]);

    let data = results[0].as_ref().unwrap();
    assert_eq!(data.booked_balance.as_ref().unwrap().amount, Money::new(123_456, "EUR"));
    assert_eq!(data.booked_balance.as_ref().unwrap().date, Some(day(12, 19)));
    assert_eq!(data.available_balance.as_ref().unwrap().amount, Money::new(173_456, "EUR"));
    assert_eq!(data.range_read, Some(DateRange { start: day(11, 19), end: Some(day(12, 19)) }));
    assert!(!data.incomplete);
    let found = data.transactions.as_ref().unwrap();
    assert_eq!(found.len(), 4);
    let [card, rent, salary, hold] = &found[..] else { panic!() };

    assert_eq!(salary.amount, Money::new(250_000, "EUR"), "a credit is positive");
    assert_eq!(salary.counterparty_name.as_deref(), Some("Example Employer"));
    assert_eq!(salary.counterparty_iban.as_deref(), Some("DE52000000000000000004"));
    assert_eq!(salary.booking_date, day(11, 28));
    assert_eq!(salary.purpose, "Example purpose");
    assert_eq!(salary.booking_text.as_deref(), Some("SEPA Credit Transfer"));
    assert_eq!(salary.bank_reference.as_deref(), Some("2026112800001"), "the bank's entry reference");
    assert_eq!(salary.status, BookingStatus::Booked);

    assert_eq!(rent.amount, Money::new(-85_000, "EUR"), "a debit is negative");
    assert_eq!(rent.counterparty_name.as_deref(), Some("Example Landlord"));
    assert_eq!(rent.counterparty_bic.as_deref(), Some("EXMPDEFFXXX"));
    assert_eq!(rent.bank_reference, None, "a placeholder is no reference");

    assert_eq!(card.original_amount, Some(Money::new(4599, "USD")));
    assert_eq!(card.bank_reference, None, "zeros are no reference");

    assert_eq!(hold.status, BookingStatus::Pending);
    assert_eq!(hold.amount, Money::new(-1250, "EUR"));
    assert_eq!(hold.bank_reference, None, "a pending entry never has one");

    let savings = results[1].as_ref().unwrap();
    assert_eq!(savings.booked_balance.as_ref().unwrap().amount, Money::new(1_200_000, "EUR"), "closing booked");
    assert_eq!(savings.available_balance, None);
    assert_eq!(savings.transactions.as_deref(), Some(&[][..]));
    let syncs = host.requests().iter().filter(|r| r.url.ends_with("/api/sync")).count();
    assert_eq!(syncs, 1, "one sync for both");
    assert_no_secret_leaked(&host, "");
    assert!(host.logs().iter().all(|(_, line)| !line.contains("Example")), "no account data in the log");
}

#[test]
fn every_page_is_read_and_each_booking_once() {
    let giro = Acc::giro();
    let first: Vec<Tx> = (0..500)
        .map(|n| Tx { id: Box::leak(format!("t-{n}").into_boxed_str()), ..Tx::debit("", "2026-12-02", "1.00", "Shop") })
        .collect();
    // The list moved by one between the pages: t-499 comes again.
    let second = vec![first[499].clone(), Tx::debit("t-500", "2026-11-20", "2.00", "Shop")];
    let mut exchanges = fetch_start(&[Acc::giro()], &[(giro.id, "uid-giro-1")]);
    exchanges.push(page(giro.id, "2026-11-19", "2026-12-19", 0, &first, 501, &[]));
    exchanges.push(page(giro.id, "2026-11-19", "2026-12-19", 500, &second, 501, &[]));
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]).unwrap();
    clean(&host);
    let found = results[0].as_ref().unwrap().transactions.as_ref().unwrap();
    assert_eq!(found.len(), 501);
    assert!(!results[0].as_ref().unwrap().incomplete);
}

#[test]
fn without_a_total_the_pages_are_read_until_a_short_one() {
    let giro = Acc::giro();
    let full: Vec<Tx> = (0..500)
        .map(|n| Tx { id: Box::leak(format!("t-{n}").into_boxed_str()), ..Tx::debit("", "2026-12-02", "1.00", "Shop") })
        .collect();
    let mut exchanges = fetch_start(&[Acc::giro()], &[(giro.id, "uid-giro-1")]);
    exchanges.push(page(giro.id, "2026-11-19", "2026-12-19", 0, &full, 0, &[]));
    exchanges.push(page(giro.id, "2026-11-19", "2026-12-19", 500, &[], 0, &[]));
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]).unwrap();
    clean(&host);
    assert_eq!(results[0].as_ref().unwrap().transactions.as_ref().unwrap().len(), 500);
}

#[test]
fn bookings_without_an_id_are_all_kept() {
    let giro = Acc::giro();
    let entries = [Tx::debit("", "2026-12-02", "1.00", "Shop"), Tx::debit("", "2026-12-03", "2.00", "Shop")];
    let mut exchanges = fetch_start(&[Acc::giro()], &[(giro.id, "uid-giro-1")]);
    exchanges.push(page(giro.id, "2026-11-19", "2026-12-19", 0, &entries, 2, &[]));
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]).unwrap();
    assert_eq!(results[0].as_ref().unwrap().transactions.as_ref().unwrap().len(), 2);
}

#[test]
fn what_can_t_be_read_faithfully_is_left_out_and_said() {
    let giro = Acc::giro();
    let unknown_direction = Tx { indicator: "", ..Tx::debit("t-1", "2026-12-02", "1.00", "Shop") };
    let no_amount = Tx { amount: None, ..Tx::debit("t-2", "2026-12-02", "1.00", "Shop") };
    let no_date = Tx { booking: None, ..Tx::debit("t-3", "2026-12-02", "1.00", "Shop") };
    let too_exact = Tx::debit("t-4", "2026-12-02", "1.001", "Shop");
    let scheduled = Tx::debit("s-1", "2027-01-01", "800.00", "Example Landlord").status("SCHD");
    let cancelled = Tx::debit("t-5", "2026-12-02", "5.00", "Shop").status("CNCL");
    let fine = Tx::debit("t-6", "2026-12-03", "3.00", "Shop");
    let mut exchanges = fetch_start(&[Acc::giro()], &[(giro.id, "uid-giro-1")]);
    exchanges.push(page(
        giro.id,
        "2026-11-19",
        "2026-12-19",
        0,
        &[unknown_direction, no_amount, no_date, too_exact, cancelled, fine],
        6,
        &[scheduled],
    ));
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]).unwrap();
    let data = results[0].as_ref().unwrap();
    let found = data.transactions.as_ref().unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].amount, Money::new(-300, "EUR"));
    assert!(data.incomplete, "never passed off as complete");
}

#[test]
fn a_scheduled_or_cancelled_entry_alone_leaves_the_read_complete() {
    let giro = Acc::giro();
    let scheduled = Tx::debit("s-1", "2027-01-01", "800.00", "Example Landlord").status("SCHD");
    let mut exchanges = fetch_start(&[Acc::giro()], &[(giro.id, "uid-giro-1")]);
    exchanges.push(page(giro.id, "2026-11-19", "2026-12-19", 0, &[], 0, &[scheduled]));
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]).unwrap();
    let data = results[0].as_ref().unwrap();
    assert_eq!(data.transactions.as_deref(), Some(&[][..]));
    assert!(!data.incomplete);
}

#[test]
fn every_upcoming_entry_is_pending_whatever_its_status_says() {
    let giro = Acc::giro();
    let unsaid = Tx { status: None, ..Tx::debit("p-1", "2026-12-18", "5.00", "Example Shop") };
    let other = Tx::debit("p-2", "2026-12-18", "6.00", "Example Shop").status("OTHR");
    let mut exchanges = fetch_start(&[Acc::giro()], &[(giro.id, "uid-giro-1")]);
    exchanges.push(page(giro.id, "2026-11-19", "2026-12-19", 0, &[], 0, &[unsaid, other]));
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]).unwrap();
    let found = results[0].as_ref().unwrap().transactions.as_ref().unwrap();
    assert_eq!(found.len(), 2);
    assert!(found.iter().all(|t| t.status == BookingStatus::Pending && t.bank_reference.is_none()));
}

#[test]
fn an_original_amount_is_only_one_in_another_currency() {
    let giro = Acc::giro();
    let same = Tx::debit("t-1", "2026-12-10", "42.17", "Example Shop").raw(json!({
        "exchange_rate": { "instructed_amount": { "amount": "42.17", "currency": "EUR" } },
    }));
    let mut exchanges = fetch_start(&[Acc::giro()], &[(giro.id, "uid-giro-1")]);
    exchanges.push(page(giro.id, "2026-11-19", "2026-12-19", 0, &[same], 1, &[]));
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]).unwrap();
    let found = results[0].as_ref().unwrap().transactions.as_ref().unwrap();
    assert_eq!(found[0].original_amount, None);
}

#[test]
fn a_transaction_in_another_currency_than_its_account_s_is_left_out() {
    let giro = Acc::giro();
    let mut dollars = Tx::debit("t-9", "2026-12-02", "10.00", "Example Shop");
    dollars.currency = "USD";
    let mut exchanges = fetch_start(&[Acc::giro()], &[(giro.id, "uid-giro-1")]);
    exchanges.push(page(giro.id, "2026-11-19", "2026-12-19", 0, &[dollars, salary()], 2, &[]));
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]).unwrap();
    clean(&host);
    let data = results[0].as_ref().unwrap();
    let found = data.transactions.as_ref().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].amount.currency, "EUR");
    assert!(data.incomplete);
}

#[test]
fn an_entry_that_doesn_t_open_is_left_out_not_the_account() {
    let giro = Acc::giro();
    let mut exchanges = fetch_start(&[Acc::giro()], &[(giro.id, "uid-giro-1")]);
    let mut listed = page(giro.id, "2026-11-19", "2026-12-19", 0, &[salary(), rent()], 2, &[]);
    let mut body: serde_json::Value = serde_json::from_slice(&listed.response.body).unwrap();
    // Another key's envelope: its tag doesn't hold.
    body["items"][0]["enc"] = serde_json::Value::String(seal::seal(&seal::key("someone else").public_key(), b"{}"));
    listed.response.body = body.to_string().into_bytes();
    exchanges.push(listed);
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]).unwrap();
    clean(&host);
    let data = results[0].as_ref().unwrap();
    assert_eq!(data.transactions.as_ref().unwrap().len(), 1);
    assert!(data.incomplete);
}

#[test]
fn days_after_today_are_an_empty_read_never_claimed_complete() {
    let giro = Acc::giro();
    let exchanges = fetch_start(&[Acc::giro()], &[(giro.id, "uid-giro-1")]);
    let host = host_for(1, exchanges);
    let future = AccountRequest {
        reference: giro_ref(),
        balances: true,
        transactions: Some(DateRange { start: day(12, 24), end: None }),
    };
    let results = host.fetch::<OpenBankingIo>(&[future]).unwrap();
    clean(&host);
    let data = results[0].as_ref().unwrap();
    assert_eq!(data.transactions.as_deref(), Some(&[][..]));
    let range = data.range_read.unwrap();
    assert!(range.end.is_some_and(|end| range.start <= end), "a valid range");
    assert!(data.incomplete);
}

#[test]
fn unreadable_consents_end_nothing_and_an_account_s_reconnect_still_counts() {
    for answer in [
        get_answer("/api/connections", 404, json!({ "error": "not found" }), vec![]),
        get_answer("/api/connections", 200, json!({ "connections": "of another form" }), vec![]),
    ] {
        let mut savings = Acc::savings();
        savings.needs_reconnect = true;
        let giro = Acc::giro();
        let exchanges = vec![
            support::accounts(&[Acc::giro(), savings.clone()]),
            answer,
            synced(&[(giro.id, "uid-giro-1")]),
            support::accounts(&[Acc::giro(), savings]),
            page(giro.id, "2026-11-19", "2026-12-19", 0, &[], 0, &[]),
        ];
        let host = host_for(1, exchanges);
        let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref()), asked(&savings_ref())]).unwrap();
        clean(&host);
        assert!(results[0].is_ok());
        assert_eq!(results[1], Err(PluginError::ConsentExpired));
        assert_eq!(host.consent_expires(), None);
    }
}

#[test]
fn an_upcoming_entry_without_a_date_is_dated_by_its_sync() {
    let giro = Acc::giro();
    let undated = Tx { booking: None, ..Tx::debit("p-1", "", "9.99", "Example Shop").status("PDNG") };
    let mut exchanges = fetch_start(&[Acc::giro()], &[(giro.id, "uid-giro-1")]);
    exchanges.push(page(giro.id, "2026-11-19", "2026-12-19", 0, &[], 0, &[undated]));
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]).unwrap();
    let found = results[0].as_ref().unwrap().transactions.as_ref().unwrap();
    assert_eq!((found[0].status, found[0].booking_date), (BookingStatus::Pending, day(12, 19)));
}

// -- Consent ------------------------------------------------------------------------

#[test]
fn an_account_whose_consent_ended_fails_alone_and_isn_t_synced() {
    let (giro, savings) = (Acc::giro(), Acc::savings());
    let ended = connection("2026-12-10T16:00:00.000Z", false, &[giro.id]);
    let live = connection("2027-06-01T16:00:00.000Z", true, &[savings.id]);
    let exchanges = vec![
        support::accounts(&[Acc::giro(), Acc::savings()]),
        connections(vec![ended, live]),
        synced(&[(savings.id, "uid-savings-1")]),
        support::accounts(&[Acc::giro(), Acc::savings()]),
        page(savings.id, "2026-11-19", "2026-12-19", 0, &[], 0, &[]),
    ];
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref()), asked(&savings_ref())]).unwrap();
    clean(&host);
    assert_eq!(results[0], Err(PluginError::ConsentExpired));
    assert!(results[1].is_ok());
}

#[test]
fn an_account_the_service_says_needs_a_reconnect_fails_with_the_consent() {
    let mut giro = Acc::giro();
    giro.needs_reconnect = true;
    let host = host_for(1, vec![support::accounts(&[giro]), connections_live()]);
    assert_eq!(host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]), Err(PluginError::ConsentExpired));
    clean(&host);
    assert!(host.requests().iter().all(|r| !r.url.ends_with("/api/sync")), "nothing to sync");
}

#[test]
fn an_account_without_a_session_fails_with_the_consent() {
    let mut giro = Acc::giro();
    giro.uid = None;
    let host = host_for(1, vec![support::accounts(&[giro]), connections_live()]);
    assert_eq!(host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]), Err(PluginError::ConsentExpired));
    clean(&host);
}

#[test]
fn a_fetch_says_when_the_consent_of_its_accounts_ends_soon() {
    let giro = Acc::giro();
    let soon = connection("2026-12-25T16:00:00.000Z", true, &[giro.id]);
    let mut exchanges = fetch_start(&[Acc::giro()], &[(giro.id, "uid-giro-1")]);
    exchanges[1] = connections(vec![soon]);
    exchanges.push(page(giro.id, "2026-11-19", "2026-12-19", 0, &[], 0, &[]));
    let host = host_for(1, exchanges);
    assert!(host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]).is_ok());
    clean(&host);
    assert_eq!(host.consent_expires(), Some(day(12, 25)));
}

#[test]
fn a_sync_refused_for_the_consent_fails_that_account() {
    let (giro, savings) = (Acc::giro(), Acc::savings());
    let items = [(giro.id, "uid-giro-1"), (savings.id, "uid-savings-1")];
    let answer = json!({ "accounts": 1, "newTransactions": 0, "failures": [
        { "accountId": giro.id, "reason": "reconnect_needed", "bankErrorCode": "ASPSP_ACCOUNT_NOT_ACCESSIBLE" },
    ]});
    let exchanges = vec![
        support::accounts(&[Acc::giro(), Acc::savings()]),
        connections_live(),
        sync(&items, 200, answer),
        support::accounts(&[Acc::giro(), Acc::savings()]),
        page(savings.id, "2026-11-19", "2026-12-19", 0, &[], 0, &[]),
    ];
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref()), asked(&savings_ref())]).unwrap();
    clean(&host);
    assert_eq!(results[0], Err(PluginError::ConsentExpired));
    assert!(results[1].is_ok());
}

#[test]
fn a_session_a_renewal_replaced_is_synced_once_more_with_the_new_one() {
    let giro = Acc::giro();
    let mut renewed = Acc::giro();
    renewed.uid = Some("uid-giro-2");
    let outdated = json!({ "accounts": 0, "newTransactions": 0, "failures": [
        { "accountId": giro.id, "reason": "uid_outdated" },
    ]});
    let exchanges = vec![
        support::accounts(&[Acc::giro()]),
        connections_live(),
        sync(&[(giro.id, "uid-giro-1")], 200, outdated),
        support::accounts(&[renewed.clone()]),
        synced(&[(giro.id, "uid-giro-2")]),
        support::accounts(&[renewed.clone()]),
        page(giro.id, "2026-11-19", "2026-12-19", 0, &[], 0, &[]),
    ];
    let host = host_for(1, exchanges);
    assert!(host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]).unwrap()[0].is_ok());
    clean(&host);
}

#[test]
fn a_session_still_outdated_after_that_fails_with_the_consent() {
    let giro = Acc::giro();
    let outdated = || json!({ "accounts": 0, "newTransactions": 0, "failures": [{ "accountId": giro.id, "reason": "uid_outdated" }]});
    let exchanges = vec![
        support::accounts(&[Acc::giro()]),
        connections_live(),
        sync(&[(giro.id, "uid-giro-1")], 200, outdated()),
        support::accounts(&[Acc::giro()]),
        sync(&[(giro.id, "uid-giro-1")], 200, outdated()),
    ];
    let host = host_for(1, exchanges);
    assert_eq!(host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]), Err(PluginError::ConsentExpired));
    clean(&host);
    let syncs = host.requests().iter().filter(|r| r.url.ends_with("/api/sync")).count();
    assert_eq!(syncs, 2, "once more, not again");
}

// -- Rate limits and failures -----------------------------------------------------

#[test]
fn a_rate_limited_sync_is_reported_and_never_retried() {
    let giro = Acc::giro();
    let mut limited = sync(&[(giro.id, "uid-giro-1")], 429, json!({ "reason": "rate_limited" }));
    limited.response.headers.push(("Retry-After".into(), "120".into()));
    let host = host_for(1, vec![support::accounts(&[Acc::giro()]), connections_live(), limited]);
    assert_eq!(host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]), Err(PluginError::RateLimited(Some(120))));
    clean(&host);
    assert_eq!(host.requests().len(), 3, "nothing after the refusal");
}

#[test]
fn a_bank_that_throttles_one_account_fails_only_that_one() {
    let (giro, savings) = (Acc::giro(), Acc::savings());
    let items = [(giro.id, "uid-giro-1"), (savings.id, "uid-savings-1")];
    let answer = json!({ "accounts": 1, "newTransactions": 0, "failures": [
        { "accountId": savings.id, "reason": "rate_limited" },
    ]});
    let exchanges = vec![
        support::accounts(&[Acc::giro(), Acc::savings()]),
        connections_live(),
        sync(&items, 200, answer),
        support::accounts(&[Acc::giro(), Acc::savings()]),
        page(giro.id, "2026-11-19", "2026-12-19", 0, &[], 0, &[]),
    ];
    let host = host_for(1, exchanges);
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref()), asked(&savings_ref())]).unwrap();
    clean(&host);
    assert!(results[0].is_ok());
    assert_eq!(results[1], Err(PluginError::RateLimited(None)));
    let syncs = host.requests().iter().filter(|r| r.url.ends_with("/api/sync")).count();
    assert_eq!(syncs, 1, "never retried");
}

#[test]
fn a_sync_the_service_refuses_for_the_account_is_a_block() {
    let giro = Acc::giro();
    let refused = sync(&[(giro.id, "uid-giro-1")], 403, json!({ "error": "forbidden" }));
    let host = host_for(1, vec![support::accounts(&[Acc::giro()]), connections_live(), refused]);
    assert_eq!(host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]), Err(PluginError::AccessBlocked));
    clean(&host);
    assert_eq!(host.secret_checks(), [true], "the key was taken: nothing else judged");
}

#[test]
fn a_rate_limit_of_the_service_itself_is_reported() {
    let limited = get_answer("/api/accounts", 429, json!({}), vec![("Retry-After".into(), "30".into())]);
    let host = host_for(1, vec![limited]);
    assert_eq!(host.refresh_accounts::<OpenBankingIo>(), Err(PluginError::RateLimited(Some(30))));
    assert_eq!(host.requests().len(), 1);
    assert!(host.secret_checks().is_empty(), "the key wasn't judged");
}

#[test]
fn a_service_failure_and_an_answer_of_another_form_are_told_apart() {
    let down = host_for(1, vec![get_answer("/api/accounts", 503, json!({}), vec![])]);
    assert_eq!(down.setup::<OpenBankingIo>(), Err(PluginError::ServiceUnavailable));
    let changed = host_for(1, vec![get_answer("/api/accounts", 200, json!({ "accounts": [] }), vec![])]);
    assert_eq!(changed.setup::<OpenBankingIo>(), Err(PluginError::Outdated));
    let moved = host_for(
        1,
        vec![get_answer(
            "/api/accounts",
            302,
            json!({}),
            vec![("Location".into(), "https://open-banking.io/login".into())],
        )],
    );
    assert!(matches!(moved.setup::<OpenBankingIo>(), Err(PluginError::Other(_))));
    assert_eq!(moved.requests().len(), 1, "a redirect isn't followed");
}

#[test]
fn an_account_no_longer_listed_is_not_found() {
    let host = host_for(
        1,
        vec![
            support::accounts(&[Acc::giro()]),
            connections_live(),
            synced(&[(Acc::giro().id, "uid-giro-1")]),
            support::accounts(&[Acc::giro()]),
            page(Acc::giro().id, "2026-11-19", "2026-12-19", 0, &[], 0, &[]),
        ],
    );
    let results = host.fetch::<OpenBankingIo>(&[asked(&giro_ref()), asked("iban:DE52000000000000000099")]).unwrap();
    clean(&host);
    assert!(results[0].is_ok());
    assert_eq!(results[1], Err(PluginError::NotFound));
}

#[test]
fn a_card_whose_number_the_bank_stopped_sending_is_found_through_the_state() {
    let card = Acc::card();
    let setup = host_for(1, vec![support::accounts(&[Acc::card()]), connections_live()]);
    let reference = setup.refresh_accounts::<OpenBankingIo>().unwrap()[0].reference.clone();
    let state = setup.stored_state().unwrap();
    let mut numberless = Acc::card();
    numberless.bban = None;
    let exchanges = vec![
        support::accounts(&[numberless.clone()]),
        connections_live(),
        synced(&[(card.id, "uid-card-1")]),
        support::accounts(&[numberless.clone()]),
        page(card.id, "2026-11-19", "2026-12-19", 0, &[], 0, &[]),
    ];
    let later = host_for(1, exchanges).state(state.format, &state.data);
    let results = later.fetch::<OpenBankingIo>(&[asked(&reference)]).unwrap();
    clean(&later);
    assert!(results[0].is_ok());
    let kept = String::from_utf8(later.stored_state().unwrap().data).unwrap();
    assert!(kept.contains(&reference), "still kept: {kept}");
}

#[test]
fn a_cancelled_fetch_stops() {
    let host = host_for(1, vec![support::accounts(&[Acc::giro()])]);
    host.cancel();
    assert_eq!(host.fetch::<OpenBankingIo>(&[asked(&giro_ref())]), Err(PluginError::Cancelled));
}

#[test]
fn it_says_what_its_manifest_says() {
    let host = FakeHost::new(Grant::aggregator(&[HOST]));
    let capabilities = host.describe::<OpenBankingIo>();
    assert_eq!(capabilities.kind, PluginKind::Aggregator);
    assert!(capabilities.pending);
    let manifest = include_str!("../manifest.toml");
    for kind in ["checking", "savings", "credit-card", "loan"] {
        assert!(manifest.contains(&format!("\"{kind}\"")), "{kind}");
    }
    assert!(manifest.contains("hosts = [\"open-banking.io\"]"));
    assert!(host.violations().is_empty());
}
