/* reference.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The reference account of an account linked to a bank: a securities
//! account's clearing account (its purchases are paid from it, its sales
//! and dividends paid to it), a savings account's account to transfer to
//! (its "Transfer To" shortcut offers only that one). The user chooses it
//! per account, any time, among all accounts that aren't depots; this only
//! presets it where the choice is obvious: a login with exactly one
//! checking account linked. A reference account already set is never
//! replaced, and one the user cleared is never preset again.

use kontofux_core::{AccountType, Database};

/// Presets the reference account of every depot and savings account
/// linked to the connection `connection_id` that has none (see
/// [`preset`]), e.g. after the connection's accounts were linked; how many
/// it set.
pub fn preset_all(database: &mut Database, connection_id: u64) -> usize {
    let accounts: Vec<u64> = database.account_links_of(connection_id).map(|link| link.account_id).collect();
    accounts.into_iter().filter(|account| preset(database, *account, connection_id)).count()
}

/// Sets the reference account of the depot or savings account
/// `account_id` to the checking account linked to the connection
/// `connection_id`, if the account never had one
/// ([`kontofux_core::Account::reference_unset`]) and the connection has
/// exactly one; whether it did. Any other account is left alone.
pub fn preset(database: &mut Database, account_id: u64, connection_id: u64) -> bool {
    let is_unset = database
        .account(account_id)
        .is_some_and(|account| has_preset_reference(account.account_type) && account.reference_unset());
    if !is_unset {
        return false;
    }
    let checking: Vec<u64> = database
        .account_links_of(connection_id)
        .map(|link| link.account_id)
        .filter(|id| database.account(*id).is_some_and(|account| account.account_type == AccountType::Checking))
        .collect();
    match checking.as_slice() {
        [only] => database.set_reference_account(account_id, Some(*only)).is_ok(),
        _ => false,
    }
}

/// Whether an account of `account_type` gets its reference account preset.
fn has_preset_reference(account_type: AccountType) -> bool {
    matches!(account_type, AccountType::Depot | AccountType::Savings)
}

#[cfg(test)]
mod tests {
    use kontofux_core::{BackendId, BankAccount, ConnectionKind, Currency, FinTsPinTan, LinkDecision, Money};

    use super::*;

    fn kind(bank_code: &str) -> ConnectionKind {
        ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: bank_code.into(),
            bic: None,
            server_url: "https://fints.invalid/".into(),
            user_id: "user".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        })
    }

    /// A connection with linked accounts of `types` (in order); their ids.
    fn linked(db: &mut Database, bank_code: &str, types: &[AccountType]) -> (u64, Vec<u64>) {
        let connection = db.add_bank_connection("Bank".into(), kind(bank_code), BackendId::new("fake").unwrap(), None);
        let mut ids = Vec::new();
        let mut decisions = Vec::new();
        for (index, account_type) in types.iter().enumerate() {
            let id = db.add_account("Bank", format!("Account {index}"), *account_type, Money::zero(Currency::EUR));
            let remote = BankAccount { backend_ref: Some(format!("{bank_code}.{index}")), ..BankAccount::default() };
            decisions.push((remote, LinkDecision::Link(id)));
            ids.push(id);
        }
        db.link_bank_accounts(connection, &decisions).unwrap();
        (connection, ids)
    }

    #[test]
    fn the_only_checking_account_of_the_login_becomes_the_reference() {
        let mut db = Database::default();
        let (connection, ids) =
            linked(&mut db, "12030000", &[AccountType::Checking, AccountType::Savings, AccountType::Depot]);

        assert_eq!(preset_all(&mut db, connection), 2);

        assert_eq!(db.account(ids[1]).unwrap().reference_account_id(), Some(ids[0]), "the savings account");
        assert_eq!(db.account(ids[2]).unwrap().reference_account_id(), Some(ids[0]), "the depot");
        assert_eq!(db.account(ids[0]).unwrap().reference_account_id(), None, "the checking account");
    }

    #[test]
    fn no_reference_is_guessed_without_exactly_one_checking_account() {
        let mut db = Database::default();
        let (two, two_ids) =
            linked(&mut db, "12030000", &[AccountType::Checking, AccountType::Checking, AccountType::Depot]);
        let (none, none_ids) = linked(&mut db, "10020030", &[AccountType::Savings, AccountType::Depot]);

        assert_eq!(preset_all(&mut db, two) + preset_all(&mut db, none), 0);

        assert_eq!(db.account(two_ids[2]).unwrap().reference_account_id(), None);
        assert_eq!(db.account(none_ids[0]).unwrap().reference_account_id(), None);
        assert_eq!(db.account(none_ids[1]).unwrap().reference_account_id(), None);
    }

    #[test]
    fn a_reference_the_user_chose_stays() {
        let mut db = Database::default();
        let (connection, ids) =
            linked(&mut db, "12030000", &[AccountType::Checking, AccountType::Depot, AccountType::Savings]);
        let elsewhere = db.add_account("Cash", "Wallet".into(), AccountType::Cash, Money::zero(Currency::EUR));
        for account in [ids[1], ids[2]] {
            db.set_reference_account(account, Some(elsewhere)).unwrap();

            assert!(!preset(&mut db, account, connection));

            assert_eq!(db.account(account).unwrap().reference_account_id(), Some(elsewhere));
        }
    }

    #[test]
    fn a_reference_the_user_cleared_is_not_preset_again() {
        let mut db = Database::default();
        let (connection, ids) =
            linked(&mut db, "12030000", &[AccountType::Checking, AccountType::Depot, AccountType::Savings]);
        assert_eq!(preset_all(&mut db, connection), 2);
        for account in [ids[1], ids[2]] {
            db.set_reference_account(account, None).unwrap();
        }

        // E.g. the connection's accounts are linked again.
        assert_eq!(preset_all(&mut db, connection), 0);

        for account in [ids[1], ids[2]] {
            assert_eq!(db.account(account).unwrap().reference_account_id(), None);
            assert!(!db.account(account).unwrap().reference_unset());
        }
    }

    #[test]
    fn only_depots_and_savings_accounts_get_a_reference_preset() {
        let mut db = Database::default();
        let others = [AccountType::CreditCard, AccountType::Cash, AccountType::Loan, AccountType::Investment];
        let (connection, ids) = linked(&mut db, "12030000", &[&[AccountType::Checking][..], &others[..]].concat());

        assert_eq!(preset_all(&mut db, connection), 0);
        assert!(!preset(&mut db, ids[0], connection), "the checking account itself");
        assert!(!preset(&mut db, 999, connection), "an unknown account");

        assert!(ids.iter().all(|id| db.account(*id).unwrap().reference_account_id().is_none()));
    }
}
