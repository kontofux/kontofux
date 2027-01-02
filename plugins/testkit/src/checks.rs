/* checks.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! What the plugin host checks of a plugin's requests and answers, so a
//! test finds it before a user does.

use kontofux_plugin_sdk::extras::{MAX_EXTRAS, MAX_KEY_LEN, MAX_VALUE_LEN};
use kontofux_plugin_sdk::types::{
    Account, AccountData, AccountRequest, BookingStatus, Date, Extra, Money, PluginError,
};

/// The longest account reference.
const MAX_ACCOUNT_REF_LEN: usize = 256;
/// The most accounts of a login.
const MAX_ACCOUNTS: usize = 256;
/// The most transactions of one fetch.
const MAX_TRANSACTIONS_TOTAL: usize = 200_000;

/// Whether `url` is one the plugin host sends: `https://`, a granted host
/// exactly, at most the port 443, no user name, no fragment, only visible
/// ASCII.
pub fn url(url: &str, hosts: &[String]) -> Result<(), String> {
    if !url.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("the URL may hold only visible ASCII".into());
    }
    if url.contains('#') {
        return Err("the URL has a fragment".into());
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err("only https:// URLs".into());
    };
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.contains('@') {
        return Err("the URL has user info".into());
    }
    let host = match authority.rsplit_once(':') {
        Some((host, "443")) => host,
        Some(_) => return Err("only port 443".into()),
        None => authority,
    };
    if !hosts.iter().any(|granted| granted == host) {
        return Err(format!("{host:?} is not one of the plugin's hosts"));
    }
    Ok(())
}

fn currency(code: &str) -> bool {
    code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase())
}

fn date(day: &Date) -> bool {
    Date::new(day.year, day.month, day.day).is_some()
}

fn money(amount: &Money) -> bool {
    currency(&amount.currency)
}

/// What a set of extras is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtrasOf {
    /// An account as `refresh-accounts` lists it: no key is read yet.
    Account,
    /// What `fetch` read of an account with its balances.
    AccountData,
    Transaction,
}

/// How a known key's value is written (docs/plugins.md, "Extras").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    Text,
    CardNumber,
    Uuid,
    /// An amount without a sign.
    Magnitude,
    /// An amount with its sign.
    Amount,
    Day,
}

/// The keys Kontofux reads, as the plugin host has them.
const KNOWN: &[(&str, ExtrasOf, Form)] = &[
    ("ultimate-party", ExtrasOf::Transaction, Form::Text),
    ("own-ultimate-party", ExtrasOf::Transaction, Form::Text),
    ("initiating-party", ExtrasOf::Transaction, Form::Text),
    ("address", ExtrasOf::Transaction, Form::Text),
    ("creditor-reference", ExtrasOf::Transaction, Form::Text),
    ("bank-name", ExtrasOf::Transaction, Form::Text),
    ("card-number", ExtrasOf::Transaction, Form::CardNumber),
    ("card-brand", ExtrasOf::Transaction, Form::Text),
    ("terminal-name", ExtrasOf::Transaction, Form::Text),
    ("terminal-id", ExtrasOf::Transaction, Form::Text),
    ("uetr", ExtrasOf::Transaction, Form::Uuid),
    ("charges", ExtrasOf::Transaction, Form::Magnitude),
    ("product-name", ExtrasOf::AccountData, Form::Text),
    ("credit-line", ExtrasOf::AccountData, Form::Magnitude),
    ("pending-balance", ExtrasOf::AccountData, Form::Amount),
    ("due-date", ExtrasOf::AccountData, Form::Day),
];

/// The keys only Kontofux sets: the plugin host leaves them out.
const KONTOFUX_ONLY: &[&str] = &[
    "learned-iban",
    "order-payee-name",
    "order-payee-iban",
    "order-payee-bic",
    "learned-purpose",
    "read-earlier-through",
    "movements-need-tan",
    "consent-valid-until",
    "plugin-version",
    "possible-duplicate",
    "also-reported-as",
    "from-pending-list",
    "pending-list-needs-tan",
    "pending-list-paused-until",
    "instant-status-at",
    "instant-status-given-up",
    "instant-status",
    "instant-status-asked",
    "instant-status-paused-until",
    "held-orders-fetching",
    "held-orders-want-tan",
    "trusted-entry-name",
    "trusted-former-entry-name",
    "trusted-former-name",
    "trusted-former-iban",
    "trusted-former-bic",
    "trusted-was-not-listed",
    "exemption-valid-from",
    "exemption-valid-to",
    "exemption-marital-status",
    "exemption-partner-consent",
    "exemption-bank-code",
    "exemption-submitted",
    "exemption-listed-times",
    "exemption-former-amount",
    "exemption-former-valid-from",
    "exemption-former-valid-to",
    "exemption-former-marital-status",
    "exemption-was-not-listed",
    "exemption-elsewhere",
];

/// Whether `c` is invisible formatting the plugin host refuses in a text
/// (bidirectional controls, zero-width characters, the byte order mark),
/// as Kontofux's `kontofux_model::text::is_invisible_format` has them.
fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}

/// Whether `value` is one line of plain text: no control character, no
/// invisible formatting.
fn is_plain(value: &str) -> bool {
    !value.chars().any(|c| c.is_control() || is_invisible_format(c))
}

/// `<decimal> <ISO 4217>`, exactly in that currency's minor units and
/// within the range Kontofux keeps amounts in (64-bit minor units).
fn is_amount(text: &str, signed: bool) -> bool {
    let Some((number, code)) = text.split_once(' ') else { return false };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let negative = signed && number.starts_with('-');
    let unsigned = if negative { &number[1..] } else { number };
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let places = kontofux_plugin_sdk::minor_digits(code) as usize;
    let fraction_ok = (fraction.is_empty() && !unsigned.ends_with('.'))
        || (digits(fraction) && fraction.trim_end_matches('0').len() <= places);
    if !(currency(code) && digits(whole) && fraction_ok) {
        return false;
    }
    // The amount in minor units, bounded as it grows so no digit count
    // overflows.
    let limit = i128::from(i64::MAX) + 1;
    let kept = &fraction[..fraction.len().min(places)];
    let mut minor: i128 = 0;
    for digit in whole.bytes().chain(kept.bytes()).chain(std::iter::repeat_n(b'0', places - kept.len())) {
        minor = minor * 10 + i128::from(digit - b'0');
        if minor > limit {
            return false;
        }
    }
    minor < limit || negative
}

fn is_card_number(text: &str) -> bool {
    let allowed = |c: char| c.is_ascii_digit() || matches!(c, '*' | 'x' | 'X' | '•' | ' ' | '-');
    let digits = text.chars().filter(char::is_ascii_digit).count();
    text.chars().all(allowed) && (1..=10).contains(&digits)
}

fn is_uuid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, len)| group.len() == len && group.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_day(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    let [year, month, day] = parts[..] else { return false };
    let number = |part: &str, len: usize| {
        (part.len() == len && part.bytes().all(|b| b.is_ascii_digit())).then(|| part.parse().ok()).flatten()
    };
    match (number(year, 4), number(month, 2), number(day, 2)) {
        (Some(year), Some(month), Some(day)) => Date::new(year, month as u8, day as u8).is_some(),
        _ => false,
    }
}

/// What is wrong with `extras` of `of`: what the plugin host refuses (more
/// than 16, a malformed key, a key twice, a value over 512 bytes) and what
/// it leaves out (a key only Kontofux sets, a known key's value not in its
/// form, docs/plugins.md, "Extras"), both reported so a test finds them.
/// Every value should be one plain line (no control character, no invisible
/// formatting), and an amount plainly written (no `+`, digits on both sides
/// of a `.`): stricter than the host there.
pub fn extras(of: ExtrasOf, extras: &[Extra]) -> Option<String> {
    if extras.len() > MAX_EXTRAS {
        return Some(format!("more than {MAX_EXTRAS} extras"));
    }
    for (index, Extra { key, value }) in extras.iter().enumerate() {
        let bytes = key.as_bytes();
        let key_ok = (1..=MAX_KEY_LEN).contains(&bytes.len())
            && bytes[0].is_ascii_lowercase()
            && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
        if !key_ok {
            return Some(format!(
                "an extra's key {key:?} is not lowercase letters, digits and '-' (at most {MAX_KEY_LEN} bytes)"
            ));
        }
        if extras[..index].iter().any(|earlier| earlier.key == *key) {
            return Some(format!("the extra {key:?} twice"));
        }
        if value.len() > MAX_VALUE_LEN || !is_plain(value) {
            return Some(format!("the extra {key:?} is not one line of plain text of at most {MAX_VALUE_LEN} bytes"));
        }
        if KONTOFUX_ONLY.contains(&key.as_str()) {
            return Some(format!("the extra {key:?} is Kontofux's own: it is left out"));
        }
        let Some(&(_, _, form)) = KNOWN.iter().find(|(name, about, _)| name == key && *about == of) else {
            continue;
        };
        let text = value.trim();
        if text.is_empty() {
            continue;
        }
        let fits = match form {
            Form::Text => true,
            Form::CardNumber => is_card_number(text),
            Form::Uuid => is_uuid(text),
            Form::Magnitude => is_amount(text, false),
            Form::Amount => is_amount(text, true),
            Form::Day => is_day(text),
        };
        if !fits {
            return Some(format!("the extra {key:?} is not in its key's form: it is left out"));
        }
    }
    None
}

/// What the plugin host would refuse in a login's `accounts`.
pub fn accounts(accounts: &[Account]) -> Vec<String> {
    let mut problems = Vec::new();
    if accounts.len() > MAX_ACCOUNTS {
        problems.push(format!("more than {MAX_ACCOUNTS} accounts"));
    }
    let mut references: Vec<&str> = Vec::new();
    for account in accounts {
        let reference = account.reference.as_str();
        if reference.is_empty() || reference.len() > MAX_ACCOUNT_REF_LEN || reference.chars().any(char::is_control) {
            problems.push(format!("an unusable account reference {reference:?}"));
        }
        if references.contains(&reference) {
            problems.push(format!("two accounts with the reference {reference:?}"));
        }
        references.push(reference);
        if account.currency.as_deref().is_some_and(|code| !currency(code)) {
            problems.push(format!("account {reference:?}: no ISO 4217 currency"));
        }
        if account.iban.as_deref().is_some_and(|iban| !crate::scrub::is_iban(iban)) {
            problems.push(format!("account {reference:?}: no valid IBAN (without spaces)"));
        }
        if let Some(problem) = extras(ExtrasOf::Account, &account.extras) {
            problems.push(format!("account {reference:?}: {problem}"));
        }
    }
    problems
}

/// What the plugin host would refuse in `fetch`'s answer to `asked`.
pub fn fetched(asked: &[AccountRequest], results: &[Result<AccountData, PluginError>]) -> Vec<String> {
    let mut problems = Vec::new();
    if results.len() != asked.len() {
        problems.push(format!("{} results for {} accounts asked", results.len(), asked.len()));
        return problems;
    }
    let total: usize = results.iter().flatten().filter_map(|data| data.transactions.as_ref()).map(Vec::len).sum();
    if total > MAX_TRANSACTIONS_TOTAL {
        problems.push("more transactions than one fetch may bring".into());
    }
    for (request, result) in asked.iter().zip(results) {
        let Ok(data) = result else { continue };
        let reference = &request.reference;
        if data.transactions.is_some() != request.transactions.is_some() {
            problems.push(format!("account {reference:?}: transactions not asked for, or none though asked"));
        }
        let balances = [&data.booked_balance, &data.available_balance];
        for balance in balances.into_iter().flatten() {
            if !money(&balance.amount) || balance.date.as_ref().is_some_and(|day| !date(day)) {
                problems.push(format!("account {reference:?}: an invalid balance"));
            }
        }
        if let Some(problem) = extras(ExtrasOf::AccountData, &data.extras) {
            problems.push(format!("account {reference:?}: {problem}"));
        }
        for transaction in data.transactions.iter().flatten() {
            if let Some(problem) = extras(ExtrasOf::Transaction, &transaction.extras) {
                problems.push(format!("account {reference:?}: a transaction ({}): {problem}", transaction.purpose));
            }
            let dates_ok = date(&transaction.booking_date) && transaction.value_date.as_ref().is_none_or(date);
            let amounts_ok = money(&transaction.amount) && transaction.original_amount.as_ref().is_none_or(money);
            if !dates_ok || !amounts_ok {
                problems.push(format!("account {reference:?}: an invalid transaction ({})", transaction.purpose));
            }
            if transaction.status == BookingStatus::Pending && transaction.bank_reference.is_some() {
                problems.push(format!(
                    "account {reference:?}: a pending entry with a booking reference (its id changes; Kontofux drops it)"
                ));
            }
        }
        for day in [data.range_read.as_ref().map(|r| &r.start), data.range_read.as_ref().and_then(|r| r.end.as_ref())]
            .into_iter()
            .flatten()
        {
            if !date(day) {
                problems.push(format!("account {reference:?}: an invalid range read"));
            }
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_go_only_to_granted_hosts_over_https() {
        let hosts = vec!["api.example.com".to_owned()];
        assert_eq!(url("https://api.example.com/v1?x=1", &hosts), Ok(()));
        assert_eq!(url("https://api.example.com:443/", &hosts), Ok(()));
        for bad in [
            "http://api.example.com/",
            "https://other.example.com/",
            "https://api.example.com.evil.com/",
            "https://api.example.com:8443/",
            "https://u@api.example.com/",
            "https://api.example.com/#x",
            "https://api.example.com/ x",
        ] {
            assert!(url(bad, &hosts).is_err(), "{bad}");
        }
    }

    fn account(reference: &str) -> Account {
        Account {
            reference: reference.into(),
            iban: None,
            bic: None,
            account_number: None,
            name: None,
            owner: None,
            currency: Some("EUR".into()),
            account_type: None,
            extras: Vec::new(),
        }
    }

    #[test]
    fn accounts_need_unique_usable_references() {
        assert!(accounts(&[account("a"), account("b")]).is_empty());
        assert_eq!(accounts(&[account("a"), account("a")]).len(), 1);
        assert_eq!(accounts(&[account("")]).len(), 1);
        assert_eq!(accounts(&[account("a\nb")]).len(), 1);
        assert_eq!(accounts(&[Account { currency: Some("eur".into()), ..account("a") }]).len(), 1);
        assert_eq!(accounts(&[Account { iban: Some("DE89 3704".into()), ..account("a") }]).len(), 1);
        assert!(accounts(&[Account { iban: Some("DE89370400440532013000".into()), ..account("a") }]).is_empty());
    }

    #[test]
    fn extras_are_bounded() {
        let extra = |key: &str, value: &str| Extra { key: key.into(), value: value.into() };
        let of = ExtrasOf::Transaction;
        assert_eq!(extras(of, &[extra("card-number", "4111 11** **** 1111"), extra("later-key", "x")]), None);
        let many: Vec<Extra> = (0..=MAX_EXTRAS).map(|n| extra(&format!("k{n}"), "x")).collect();
        assert!(extras(of, &many).is_some());
        assert!(extras(of, &many[..MAX_EXTRAS]).is_none());
        for key in ["", "Key", "1key", "a_b", &"k".repeat(MAX_KEY_LEN + 1)] {
            assert!(extras(of, &[extra(key, "x")]).is_some(), "{key:?}");
        }
        assert!(extras(of, &[extra("a", "x"), extra("a", "y")]).is_some());
        assert!(extras(of, &[extra("a", "two\nlines")]).is_some());
        assert!(extras(of, &[extra("a", &"x".repeat(MAX_VALUE_LEN + 1))]).is_some());
        let account = Account { extras: vec![extra("A", "x")], ..account("a") };
        assert_eq!(accounts(&[account]).len(), 1);
    }

    /// What the plugin host leaves out is reported too.
    #[test]
    fn extras_the_host_leaves_out_are_reported() {
        let extra = |key: &str, value: &str| Extra { key: key.into(), value: value.into() };
        let left_out = |of, key: &str, value: &str| extras(of, &[extra(key, value)]).is_some();
        let tx = ExtrasOf::Transaction;
        assert!(left_out(tx, "possible-duplicate", "yes"));
        for card in ["4111111111111111", "4111 11ab **** 1111", "**** ****"] {
            assert!(left_out(tx, "card-number", card), "{card}");
        }
        assert!(left_out(tx, "uetr", "123e4567e89b12d3a456426614174000"));
        assert!(left_out(tx, "uetr", "123e4567-e89b-12d3-a456-426614174000-0000"));
        assert!(!left_out(tx, "uetr", "123e4567-e89b-12d3-a456-426614174000"));
        for amount in ["1.50", "1,50 EUR", "1.505 EUR", "1.50 eur", "-1.50 EUR", "1.50  EUR", "EUR 1.50", "1. EUR"] {
            assert!(left_out(tx, "charges", amount), "{amount}");
        }
        for amount in ["1.50 EUR", "1.500 EUR", "150 JPY", "5000 EUR"] {
            assert!(!left_out(tx, "charges", amount), "{amount}");
        }
        let data = ExtrasOf::AccountData;
        assert!(!left_out(data, "pending-balance", "-12.34 EUR"));
        assert!(left_out(data, "credit-line", "-1.00 EUR"));
        assert!(left_out(data, "due-date", "15.01.2027"));
        assert!(left_out(data, "due-date", "2027-02-30"));
        assert!(!left_out(data, "due-date", "2027-01-15"));
        assert!(!left_out(data, "card-number", "1234567890123456"), "not read of account data");
    }

    /// The examples the plugin host's tests run too: the kit reports what
    /// the host leaves out or fails on, and what it is stricter about.
    #[test]
    fn the_shared_examples_are_reported_as_the_host_treats_them() {
        for &(about, key, value, outcome) in crate::extras_examples::EXTRAS_EXAMPLES {
            let of = match about {
                "transaction" => ExtrasOf::Transaction,
                "account-data" => ExtrasOf::AccountData,
                "account" => ExtrasOf::Account,
                other => panic!("no such scope {other:?}"),
            };
            let reported = extras(of, &[Extra { key: key.into(), value: value.into() }]);
            match outcome {
                "kept" => assert_eq!(reported, None, "{about} {key} {value:?}"),
                "left-out" | "fails" | "kit-reports" => assert!(reported.is_some(), "{about} {key} {value:?}"),
                other => panic!("no such outcome {other:?}"),
            }
        }
    }
}
