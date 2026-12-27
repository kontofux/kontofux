/* identity.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The backend's references (`backend_ref`) to logins and accounts.
//!
//! A login's reference is the library's identity of the access
//! ([`AccessId`]: bank, user, customer) in its canonical bytes; an account's
//! is the account's IBAN and national identification. Both are versioned
//! ([`REF_PREFIX`]) and base64url-encoded, so they fit the protocol's text
//! fields and a later encoding can be told apart.
//!
//! References come back from the app, which stores them: untrusted and
//! possibly stale. They are resolved strictly (fail closed): a login's
//! reference must be the access the connection's settings describe, and an
//! account's must name exactly one account the bank listed.
//!
//! The bank lists a login's accounts twice: in the user parameter data
//! (every account, an IBAN only where the bank gives one) and in the SEPA
//! account list (SEPA accounts with IBAN and BIC, which some banks need to
//! address an account). [`accounts_of`] merges both, and an account is
//! found by what both lists know of it: its IBAN, else its national
//! number.

use base64ct::{Base64UrlUnpadded, Encoding};
use kontofux_banking::types::{AccountRef as NeutralAccount, ConnectionRef};
use kontofux_banking::{BankError, BankErrorKind};
use kontofux_fints_banking::{AccessId, Account, BankCode, CustomerId, UserId};
use kontofux_model::{ConnectionKind, FinTsPinTan};
use serde::{Deserialize, Serialize};

/// The version prefix of every reference this backend hands out.
pub const REF_PREFIX: &str = "f1.";

/// The longest reference this backend reads: its references are well below
/// (an access is at most 95 bytes, an account a little more).
const MAX_REF_LEN: usize = 512;

/// The reference of the login `access`.
pub fn login_ref(access: &AccessId) -> String {
    encode(&access.to_bytes())
}

/// The access the settings of a FinTS login describe.
///
/// # Errors
///
/// [`BankErrorKind::InvalidRequest`] if a setting isn't one FinTS allows.
pub fn access_of(settings: &FinTsPinTan) -> Result<AccessId, BankError> {
    let invalid = |what: &str| BankError::new(BankErrorKind::InvalidRequest, format!("the login's {what} is invalid"));
    let bank = BankCode::germany(&settings.bank_code).map_err(|_| invalid("bank code"))?;
    let user = UserId::new(&settings.user_id).map_err(|_| invalid("user id"))?;
    let customer =
        settings.customer_id.as_deref().map(CustomerId::new).transpose().map_err(|_| invalid("customer id"))?;
    Ok(AccessId::new(bank, user, customer))
}

/// The FinTS settings of a login of `kind`.
///
/// # Errors
///
/// [`BankErrorKind::InvalidRequest`] for a login of another kind (a
/// plugin's): this backend serves FinTS logins only.
pub fn fints_settings(kind: &ConnectionKind) -> Result<&FinTsPinTan, BankError> {
    kind.fints().ok_or_else(|| BankError::new(BankErrorKind::InvalidRequest, "the login is no FinTS login"))
}

/// The access `connection` refers to: its reference, which must be the
/// access its settings describe.
///
/// # Errors
///
/// [`BankErrorKind::NotFound`] if the connection has no reference, one this
/// backend didn't hand out, or one of another login; the errors of
/// [`fints_settings`] and [`access_of`].
pub fn resolve_login(connection: &ConnectionRef) -> Result<AccessId, BankError> {
    let described = access_of(fints_settings(&connection.kind)?)?;
    let unknown = || BankError::new(BankErrorKind::NotFound, "the connection refers to no login of this backend");
    let reference = connection.backend_ref.as_deref().ok_or_else(unknown)?;
    let referred = AccessId::from_bytes(&decode(reference).ok_or_else(unknown)?).map_err(|_| unknown())?;
    if referred != described {
        return Err(BankError::new(BankErrorKind::NotFound, "the connection's reference is of another login"));
    }
    Ok(referred)
}

/// How an account is identified: everything the bank's account list says
/// about where it is. Encoded in its reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AccountKey {
    iban: Option<String>,
    number: Option<String>,
    subaccount: Option<String>,
    bank: Option<(u16, String)>,
}

impl AccountKey {
    fn of(account: &Account) -> Self {
        let reference = account.reference();
        Self {
            iban: reference.iban().map(|iban| iban.as_str().to_owned()),
            number: reference.number().map(str::to_owned),
            subaccount: reference.subaccount().map(str::to_owned),
            bank: reference.bank().map(|bank| (bank.country(), bank.code().to_owned())),
        }
    }

    /// The account the app describes by its fields.
    fn described(wanted: &NeutralAccount) -> Self {
        Self {
            iban: wanted.iban.as_deref().map(compact),
            number: wanted.account_number.clone(),
            subaccount: wanted.sub_account_id.clone(),
            bank: wanted.bank_code.clone().map(|code| (0, code)),
        }
    }

    /// Whether `other` names the same account: by IBAN where both know one
    /// (sub-accounts sharing their main account's IBAN stay apart where
    /// both name one), else by the national account number, sub-account and
    /// bank code.
    fn same_account(&self, other: &Self) -> bool {
        let code = |key: &Self| key.bank.as_ref().map(|(_, code)| code.clone());
        match (&self.iban, &other.iban) {
            (Some(own), Some(theirs)) => {
                own == theirs && !matches!((&self.subaccount, &other.subaccount), (Some(a), Some(b)) if a != b)
            }
            _ => {
                self.number.is_some()
                    && self.number == other.number
                    && self.subaccount == other.subaccount
                    && code(self) == code(other)
            }
        }
    }
}

/// The login's accounts: the SEPA accounts (`sepa`, with IBAN and BIC) and
/// the accounts of the user parameter data (`listed`) that aren't among
/// them (credit cards, depots and other accounts without SEPA payments).
pub fn accounts_of(sepa: Vec<Account>, listed: &[Account]) -> Vec<Account> {
    let keys: Vec<AccountKey> = sepa.iter().map(AccountKey::of).collect();
    let others = listed.iter().filter(|account| {
        let key = AccountKey::of(account);
        !keys.iter().any(|sepa| sepa.same_account(&key))
    });
    let others: Vec<Account> = others.cloned().collect();
    sepa.into_iter().chain(others).collect()
}

/// Whether `one` and `other` (as the bank listed them, in either list) are
/// the same account.
pub fn same_account(one: &Account, other: &Account) -> bool {
    AccountKey::of(one).same_account(&AccountKey::of(other))
}

/// An IBAN as entered (spaces, lowercase) in its electronic form.
fn compact(iban: &str) -> String {
    iban.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_ascii_uppercase()).collect()
}

/// The neutral reference of an account the bank listed.
pub fn account_ref(account: &Account) -> NeutralAccount {
    let key = AccountKey::of(account);
    let encoded = postcard::to_stdvec(&key).map(|bytes| encode(&bytes)).ok();
    NeutralAccount {
        backend_ref: encoded,
        iban: key.iban,
        account_number: key.number,
        sub_account_id: key.subaccount,
        bank_code: key.bank.map(|(_, code)| code),
    }
}

/// The account of `known` (the accounts the bank listed) that `wanted`
/// refers to: by what its reference encodes if it has one, else by its
/// fields.
///
/// # Errors
///
/// [`BankErrorKind::NotFound`] unless exactly one account matches, or if
/// the reference is not one this backend handed out.
pub fn resolve_account<'a>(known: &'a [Account], wanted: &NeutralAccount) -> Result<&'a Account, BankError> {
    let not_found = |detail: &str| BankError::new(BankErrorKind::NotFound, detail);
    let key = match wanted.backend_ref.as_deref() {
        Some(reference) => decode(reference)
            .and_then(|bytes| postcard::from_bytes::<AccountKey>(&bytes).ok())
            .ok_or_else(|| not_found("the account reference is not one of this backend"))?,
        None => AccountKey::described(wanted),
    };
    let matches: Vec<&Account> = known.iter().filter(|account| AccountKey::of(account).same_account(&key)).collect();
    match matches.as_slice() {
        [account] => Ok(account),
        [] => Err(not_found("the bank lists no such account")),
        _ => Err(not_found("the account reference fits several accounts")),
    }
}

fn encode(bytes: &[u8]) -> String {
    format!("{REF_PREFIX}{}", Base64UrlUnpadded::encode_string(bytes))
}

/// The bytes of a reference; `None` for anything this backend didn't hand
/// out.
fn decode(reference: &str) -> Option<Vec<u8>> {
    if reference.len() > MAX_REF_LEN {
        return None;
    }
    Base64UrlUnpadded::decode_vec(reference.strip_prefix(REF_PREFIX)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(user: &str, customer: Option<&str>) -> FinTsPinTan {
        FinTsPinTan {
            bank_code: "99912345".into(),
            bic: None,
            server_url: "https://127.0.0.1:3443/fints/demo".into(),
            user_id: user.into(),
            customer_id: customer.map(str::to_owned),
            tan_method: None,
            tan_medium: None,
        }
    }

    fn connection(settings: FinTsPinTan, backend_ref: Option<String>) -> ConnectionRef {
        ConnectionRef { kind: ConnectionKind::FinTsPinTan(settings), backend_ref }
    }

    /// A plugin's login never reaches the FinTS library.
    #[test]
    fn a_plugin_login_is_refused() {
        let kind = ConnectionKind::Plugin(kontofux_model::PluginLogin {
            plugin: kontofux_model::PluginId::new("demo").unwrap(),
            signer: kontofux_model::SignerId::from_bytes([1; 32]),
            settings: kontofux_model::PluginSettings::default(),
        });
        assert_eq!(fints_settings(&kind).unwrap_err().kind, BankErrorKind::InvalidRequest);
        let reference = login_ref(&access_of(&settings("alice", None)).unwrap());
        let plugin = ConnectionRef { kind, backend_ref: Some(reference) };
        assert_eq!(resolve_login(&plugin).unwrap_err().kind, BankErrorKind::InvalidRequest);
    }

    #[test]
    fn a_login_reference_resolves_to_its_access() {
        let access = access_of(&settings("alice", None)).unwrap();
        let reference = login_ref(&access);
        assert!(reference.starts_with(REF_PREFIX));
        assert_eq!(resolve_login(&connection(settings("alice", None), Some(reference.clone()))).unwrap(), access);
        // The customer id given as the user id is the same access.
        let explicit = connection(settings("alice", Some("alice")), Some(reference));
        assert_eq!(resolve_login(&explicit).unwrap(), access);
    }

    #[test]
    fn a_login_reference_must_be_the_connections_own() {
        let alice = login_ref(&access_of(&settings("alice", None)).unwrap());
        let refused = [
            connection(settings("bob", None), Some(alice.clone())),
            connection(settings("alice", Some("company")), Some(alice.clone())),
            connection(settings("alice", None), None),
            connection(settings("alice", None), Some(alice.trim_start_matches(REF_PREFIX).to_owned())),
            connection(settings("alice", None), Some(format!("f2.{}", alice.trim_start_matches(REF_PREFIX)))),
            connection(settings("alice", None), Some(format!("{REF_PREFIX}!!"))),
            connection(settings("alice", None), Some(format!("{REF_PREFIX}AAAA"))),
            connection(settings("alice", None), Some(format!("{alice}{}", "A".repeat(MAX_REF_LEN)))),
        ];
        for connection in refused {
            assert_eq!(resolve_login(&connection).unwrap_err().kind, BankErrorKind::NotFound, "{connection:?}");
        }
    }

    #[test]
    fn invalid_login_settings_are_refused() {
        for bad in [
            FinTsPinTan { bank_code: "1234".into(), ..settings("alice", None) },
            settings("", None),
            settings(&"x".repeat(31), None),
            settings("alice", Some("")),
        ] {
            assert_eq!(access_of(&bad).unwrap_err().kind, BankErrorKind::InvalidRequest, "{bad:?}");
        }
    }
}
