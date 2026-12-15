/* mapping/accounts.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A statement read from a file as the app's imported account
//! (docs/architecture.md, "File import"): the account it names, its closing
//! balances and its transactions, mapped like a sync's
//! ([`super::transactions`]).
//!
//! - The account is named by its IBAN, else by bank code and account
//!   number: an MT940 `:25:` has both; a camt proprietary id
//!   (`Othr/Id`) is the account number, which German banks write as
//!   `<8-digit bank code>/<number>` (or with a space) and is split then.
//! - The booked balance is the statement's closing balance (camt `CLBD`,
//!   MT940 `:62F:`), the available one its `CLAV`/`:64:`; a balance the app
//!   can't hold exactly is left out and counted as skipped.

use kontofux_banking::types::{AccountData, AccountRef, Balance, ImportedAccount};
use kontofux_banking::validate::MAX_SHORT_TEXT;
use kontofux_fints_banking::statement::{BalanceKind, Statement};
use kontofux_model::Currency;

use super::transactions::{bounded, statements};
use super::{date, money, Budget};

/// The length of a German bank code ("Bankleitzahl").
const BANK_CODE_DIGITS: usize = 8;

/// `statement` as the app's imported account, with what else it says as
/// far as `budget` allows.
pub fn imported_account(statement: &Statement, budget: &mut Budget) -> ImportedAccount {
    let party = statement.account();
    let short = |text: &str| bounded(text, MAX_SHORT_TEXT);
    let mapped = statements([statement], budget);
    let mut data = AccountData {
        transactions: Some(mapped.entries),
        statements: mapped.statements,
        skipped_entries: mapped.skipped,
        ..AccountData::default()
    };
    data.booked_balance = balance(statement, BalanceKind::Closing, &mut data.skipped_entries);
    data.available_balance = balance(statement, BalanceKind::Available, &mut data.skipped_entries);
    ImportedAccount {
        account: account_ref(
            party.iban().map(|iban| iban.as_str().to_owned()),
            party.bank_code().map(short),
            party.account_number().map(short),
        ),
        bic: party.bic().map(|bic| bic.as_str().to_owned()),
        currency: statement.currency().and_then(|currency| Currency::new(currency.as_str()).ok()),
        owner: party.name().map(short),
        data,
    }
}

/// The balance of `kind`, if the statement has one the app can hold;
/// one it can't is counted in `skipped`.
fn balance(statement: &Statement, kind: BalanceKind, skipped: &mut u32) -> Option<Balance> {
    let balance = statement.balance(kind)?;
    match money(balance.amount()) {
        Some(amount) => Some(Balance { amount, date: balance.date().and_then(date) }),
        None => {
            *skipped = skipped.saturating_add(1);
            None
        }
    }
}

/// The account a statement names: by IBAN, else by bank code and number,
/// a proprietary id split where it is written as both.
fn account_ref(iban: Option<String>, bank_code: Option<String>, number: Option<String>) -> AccountRef {
    let (bank_code, account_number) = match (&iban, bank_code, number) {
        (None, None, Some(number)) => split_bank_account(&number),
        (_, bank_code, number) => (bank_code, number),
    };
    AccountRef { iban, bank_code, account_number, ..AccountRef::default() }
}

/// A proprietary account id as (bank code, account number): an 8-digit
/// bank code and an alphanumeric number separated by `/` or a space;
/// anything else is the account number alone.
fn split_bank_account(id: &str) -> (Option<String>, Option<String>) {
    let id = id.trim();
    if id.is_empty() {
        return (None, None);
    }
    let split =
        id.split_once(['/', ' ']).map(|(code, number)| (code.trim(), number.trim())).filter(|(code, number)| {
            code.len() == BANK_CODE_DIGITS
                && code.bytes().all(|byte| byte.is_ascii_digit())
                && !number.is_empty()
                && number.bytes().all(|byte| byte.is_ascii_alphanumeric())
        });
    match split {
        Some((code, number)) => (Some(code.to_owned()), Some(number.to_owned())),
        None => (None, Some(id.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proprietary_id_is_split_into_bank_code_and_number_where_it_is_both() {
        let split = |id: &str| split_bank_account(id);
        assert_eq!(split("12030000/202051"), (Some("12030000".into()), Some("202051".into())));
        assert_eq!(split(" 12030000 202051 "), (Some("12030000".into()), Some("202051".into())));
        for whole in ["ACC-77", "1203000/202051", "12030000/", "12030000/20-51", "1203000X/1"] {
            assert_eq!(split(whole), (None, Some(whole.into())), "{whole}");
        }
        assert_eq!(split("  "), (None, None));
    }

    #[test]
    fn an_iban_or_an_explicit_bank_code_is_never_split() {
        let iban = account_ref(Some("DE02120300000000202051".into()), None, Some("12030000/202051".into()));
        assert_eq!(iban.account_number.as_deref(), Some("12030000/202051"));
        assert_eq!(iban.bank_code, None);
        let mt940 = account_ref(None, Some("12030000".into()), Some("202051".into()));
        assert_eq!((mt940.bank_code.as_deref(), mt940.account_number.as_deref()), (Some("12030000"), Some("202051")));
    }
}
