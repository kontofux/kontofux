/* offline_demo.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Dev mode's offline demo bank: what the demo database (`kontofux-core`
//! seeds its connection) and the offline demo backend
//! (`kontofux-banking-demo`, run by the bank helper with `--demo-offline`)
//! share. Made-up data only; nothing here belongs to a real bank or
//! person.
//!
//! The connection names a server under `.invalid` (RFC 2606: never
//! resolves), so nothing could ever reach a bank with it: the demo backend
//! serves only connections naming [`SERVER_URL`], and the app starts it
//! only for connections of [`BACKEND_ID`] and only in dev mode.

use crate::account::AccountType;
use crate::connection::{ConnectionKind, FinTsPinTan, FinTsTanMethod};

/// The demo backend's id, stored with the demo connection.
pub const BACKEND_ID: &str = "kontofux-demo";
/// The demo connection's server: a reserved name that never resolves.
pub const SERVER_URL: &str = "https://demo.invalid/";
/// The demo bank's bank code (made up, no bank has it).
pub const BANK_CODE: &str = "12345678";
/// The demo bank's BIC (made up).
pub const BIC: &str = "DEMODEFFXXX";
/// The demo login's user id.
pub const USER_ID: &str = "demo";
/// The demo backend's reference of its only login.
pub const LOGIN: &str = "demo";
/// The demo connection's name.
pub const CONNECTION_NAME: &str = "Demo Bank (offline)";
/// The demo login's TAN method (FinTS security function code and name).
pub const TAN_METHOD: u32 = 900;
pub const TAN_METHOD_NAME: &str = "Demo TAN";

/// An account of the demo login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DemoAccount {
    pub iban: &'static str,
    /// The bank's name for the product.
    pub product: &'static str,
    pub owner: &'static str,
    pub account_type: AccountType,
}

/// The demo login's accounts: the demo database's checking and savings
/// accounts (valid IBANs at [`BANK_CODE`]).
pub const ACCOUNTS: [DemoAccount; 4] = [
    DemoAccount {
        iban: "DE79123456780012340001",
        product: "Girokonto",
        owner: "Alex Example",
        account_type: AccountType::Checking,
    },
    DemoAccount {
        iban: "DE52123456780012340002",
        product: "Gemeinschaftskonto",
        owner: "Alex Example, Alex Partner",
        account_type: AccountType::Checking,
    },
    DemoAccount {
        iban: "DE25123456780012340003",
        product: "Tagesgeld",
        owner: "Alex Example",
        account_type: AccountType::Savings,
    },
    DemoAccount {
        iban: "DE95123456780012340004",
        product: "Sparkonto",
        owner: "Alex Example",
        account_type: AccountType::Savings,
    },
];

/// An account holder as the demo bank's Verification of Payee knows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DemoHolder {
    pub iban: &'static str,
    pub name: &'static str,
}

/// The holders the demo bank's Verification of Payee knows: the demo
/// login's own accounts and the payees of the demo database (its address
/// book and the counterparties of its transfers). Any other IBAN can't be
/// checked.
pub const HOLDERS: [DemoHolder; 10] = [
    DemoHolder { iban: ACCOUNTS[0].iban, name: ACCOUNTS[0].owner },
    DemoHolder { iban: ACCOUNTS[1].iban, name: ACCOUNTS[1].owner },
    DemoHolder { iban: ACCOUNTS[2].iban, name: ACCOUNTS[2].owner },
    DemoHolder { iban: ACCOUNTS[3].iban, name: ACCOUNTS[3].owner },
    DemoHolder { iban: "DE70500105170000000002", name: "Hausverwaltung Schmidt" },
    DemoHolder { iban: "DE53123456780000004300", name: "Erika Mustermann" },
    DemoHolder { iban: "DE26123456780000004301", name: "Sportverein Musterstadt e.V." },
    DemoHolder { iban: "DE97500105170000000001", name: "ACME Software GmbH" },
    DemoHolder { iban: "DE16500105170000000004", name: "Alex Partner" },
    DemoHolder { iban: "DE37123456780000004200", name: "Alex Example" },
];

/// The demo connection's settings.
pub fn connection_kind() -> ConnectionKind {
    ConnectionKind::FinTsPinTan(FinTsPinTan {
        bank_code: BANK_CODE.to_owned(),
        bic: Some(BIC.to_owned()),
        server_url: SERVER_URL.to_owned(),
        user_id: USER_ID.to_owned(),
        customer_id: None,
        tan_method: Some(FinTsTanMethod { function: TAN_METHOD, name: Some(TAN_METHOD_NAME.to_owned()) }),
        tan_medium: None,
    })
}

/// Whether `kind` names the demo bank's server: the only connections the
/// demo backend serves.
pub fn is_demo_connection(kind: &ConnectionKind) -> bool {
    kind.fints().is_some_and(|settings| settings.server_url == SERVER_URL)
}

/// The demo account with `iban` (compared normalized), if it is one.
pub fn account(iban: &str) -> Option<&'static DemoAccount> {
    let iban = crate::sepa::normalize_iban(iban);
    ACCOUNTS.iter().find(|account| account.iban == iban)
}

/// The holder the demo bank knows for `iban` (compared normalized).
pub fn holder(iban: &str) -> Option<&'static DemoHolder> {
    let iban = crate::sepa::normalize_iban(iban);
    HOLDERS.iter().find(|holder| holder.iban == iban)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sepa::validate_iban;

    #[test]
    fn every_demo_iban_is_valid_and_known_once() {
        for holder in HOLDERS {
            assert_eq!(validate_iban(holder.iban).as_deref(), Ok(holder.iban), "{holder:?}");
            assert_eq!(HOLDERS.iter().filter(|other| other.iban == holder.iban).count(), 1, "{holder:?}");
        }
        for account in ACCOUNTS {
            assert_eq!(holder(account.iban).map(|h| h.name), Some(account.owner));
            assert!(account.iban.get(4..12) == Some(BANK_CODE), "{account:?}");
        }
    }

    #[test]
    fn the_demo_connection_is_the_only_one_served() {
        assert!(is_demo_connection(&connection_kind()));
        let mut other = connection_kind();
        other.fints_mut().unwrap().server_url = "https://fints.example.com/".into();
        assert!(!is_demo_connection(&other));
        let plugin = crate::PluginLogin {
            plugin: crate::PluginId::new("demo").unwrap(),
            signer: crate::SignerId::from_bytes([0; 32]),
            settings: crate::PluginSettings::default(),
        };
        assert!(!is_demo_connection(&ConnectionKind::Plugin(plugin)));
        assert!(crate::BackendId::new(BACKEND_ID).is_ok());
    }

    #[test]
    fn accounts_and_holders_are_found_by_any_spelling_of_their_iban() {
        assert_eq!(account("de79 1234 5678 0012 3400 01").map(|a| a.product), Some("Girokonto"));
        assert_eq!(holder("DE53 1234 5678 0000 0043 00").map(|h| h.name), Some("Erika Mustermann"));
        assert_eq!(account("DE53123456780000004300"), None, "a payee, not an account of the login");
        assert_eq!(holder("DE89370400440532013000"), None);
    }
}
