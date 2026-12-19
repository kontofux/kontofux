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

/// What the plugin host would refuse in `extras` (its count, keys and
/// values; it also refuses Kontofux's own keys and invalid values of the
/// keys it reads, docs/plugins.md, "Extras").
pub fn extras(extras: &[Extra]) -> Option<String> {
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
        if value.len() > MAX_VALUE_LEN || value.chars().any(char::is_control) {
            return Some(format!("the extra {key:?} is not one line of at most {MAX_VALUE_LEN} bytes"));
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
        if let Some(problem) = extras(&account.extras) {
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
        if let Some(problem) = extras(&data.extras) {
            problems.push(format!("account {reference:?}: {problem}"));
        }
        for transaction in data.transactions.iter().flatten() {
            if let Some(problem) = extras(&transaction.extras) {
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
        assert_eq!(extras(&[extra("card-number", "4111 11** **** 1111"), extra("later-key", "x")]), None);
        let many: Vec<Extra> = (0..=MAX_EXTRAS).map(|n| extra(&format!("k{n}"), "x")).collect();
        assert!(extras(&many).is_some());
        assert!(extras(&many[..MAX_EXTRAS]).is_none());
        for key in ["", "Key", "1key", "a_b", &"k".repeat(MAX_KEY_LEN + 1)] {
            assert!(extras(&[extra(key, "x")]).is_some(), "{key:?}");
        }
        assert!(extras(&[extra("a", "x"), extra("a", "y")]).is_some());
        assert!(extras(&[extra("a", "two\nlines")]).is_some());
        assert!(extras(&[extra("a", &"x".repeat(MAX_VALUE_LEN + 1))]).is_some());
        let account = Account { extras: vec![extra("A", "x")], ..account("a") };
        assert_eq!(accounts(&[account]).len(), 1);
    }
}
