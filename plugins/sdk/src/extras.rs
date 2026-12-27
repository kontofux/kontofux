/* extras.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! Extras: further data of an account's balances or a transaction, under
//! the keys Kontofux documents (docs/plugins.md, "Extras"), for what the
//! records have no field for.
//!
//! ```
//! use kontofux_plugin_sdk::extras::{self, keys};
//! use kontofux_plugin_sdk::types::Money;
//!
//! let extras = vec![
//!     extras::text(keys::TERMINAL_NAME, "Café am Markt"),
//!     extras::amount(keys::CHARGES, &Money::new(150, "EUR")),
//! ];
//! assert_eq!(extras[1].value, "1.50 EUR");
//! ```
//!
//! At most [`MAX_EXTRAS`] per record, each key once, a value one line of
//! at most [`MAX_VALUE_LEN`] bytes: breaking these fails the answer.
//! Kontofux ignores what it can't use: keys it doesn't know (a later
//! version may read them), its own keys and values not in their key's form
//! (the test kit reports these two, so a test finds them).

pub use crate::types::Extra;
use crate::types::{Date, Money};

/// The most extras of one account, account data or transaction.
pub const MAX_EXTRAS: usize = 16;
/// The longest key, in bytes.
pub const MAX_KEY_LEN: usize = 64;
/// The longest value, in bytes.
pub const MAX_VALUE_LEN: usize = 512;

/// The keys Kontofux reads, by what they are about.
pub mod keys {
    // Of a transaction.
    /// The ultimate payer or payee on the counterparty's side.
    pub const ULTIMATE_PARTY: &str = "ultimate-party";
    /// The ultimate payer or payee on the account's side.
    pub const OWN_ULTIMATE_PARTY: &str = "own-ultimate-party";
    /// Who had the payment made, where that is neither side.
    pub const INITIATING_PARTY: &str = "initiating-party";
    /// The counterparty's postal address, one line.
    pub const ADDRESS: &str = "address";
    /// The structured creditor reference (`RF…`).
    pub const CREDITOR_REFERENCE: &str = "creditor-reference";
    /// The name of the counterparty's bank.
    pub const BANK_NAME: &str = "bank-name";
    /// The card's number, masked: at most the first six and the last four
    /// digits, the rest `*`, `x` or `•`.
    pub const CARD_NUMBER: &str = "card-number";
    pub const CARD_BRAND: &str = "card-brand";
    /// The name of the terminal the card was used at.
    pub const TERMINAL_NAME: &str = "terminal-name";
    pub const TERMINAL_ID: &str = "terminal-id";
    /// The unique end-to-end transaction reference, a UUID.
    pub const UETR: &str = "uetr";
    /// The fees deducted, an amount without a sign ([`super::amount`]).
    pub const CHARGES: &str = "charges";

    // Of an account, with its balances (`AccountData`).
    /// The provider's name for the kind of account.
    pub const PRODUCT_NAME: &str = "product-name";
    /// The credit line, an amount without a sign.
    pub const CREDIT_LINE: &str = "credit-line";
    /// The balance of the pending transactions, with its sign.
    pub const PENDING_BALANCE: &str = "pending-balance";
    /// When a credit card account is charged ([`super::day`]).
    pub const DUE_DATE: &str = "due-date";
}

/// The extra `key` with a text.
pub fn text(key: &str, value: impl Into<String>) -> Extra {
    Extra { key: key.into(), value: value.into() }
}

/// The extra `key` with an amount, as Kontofux reads it (`-12.50 EUR`).
pub fn amount(key: &str, amount: &Money) -> Extra {
    text(key, amount.to_string())
}

/// The extra `key` with a day (`2027-01-15`).
pub fn day(key: &str, day: &Date) -> Extra {
    text(key, day.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_written_as_kontofux_reads_them() {
        assert_eq!(amount(keys::CREDIT_LINE, &Money::new(500_000, "EUR")).value, "5000.00 EUR");
        assert_eq!(amount(keys::PENDING_BALANCE, &Money::new(-1_234, "EUR")).value, "-12.34 EUR");
        assert_eq!(amount(keys::CHARGES, &Money::new(150, "JPY")).value, "150 JPY");
        assert_eq!(day(keys::DUE_DATE, &Date::new(2027, 1, 5).unwrap()).value, "2027-01-05");
        assert_eq!(text(keys::CARD_NUMBER, "4111 11** **** 1111").key, "card-number");
    }
}
