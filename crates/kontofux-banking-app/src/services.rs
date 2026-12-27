/* services.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the bank offers each account of a login, as the backend reports it
//! with every request that carries the login's state ([`LoginReport`]): kept
//! with the account links, so the app offers only what the bank offers (see
//! [`crate::sync::plan`]).

use kontofux_core::{BankAccount, Database};

use kontofux_banking::types::LoginReport;

/// Keeps what `report` says about the accounts of the connection
/// `connection_id` with their links; how many links it reached. Accounts
/// that aren't linked are left out.
pub fn apply_report(database: &mut Database, connection_id: u64, report: &LoginReport) -> usize {
    report
        .accounts
        .iter()
        .filter(|entry| {
            let account = BankAccount {
                backend_ref: entry.account.backend_ref.clone(),
                iban: entry.account.iban.clone(),
                account_number: entry.account.account_number.clone(),
                sub_account_id: entry.account.sub_account_id.clone(),
                bank_code: entry.account.bank_code.clone(),
                ..BankAccount::default()
            };
            database.set_link_services(connection_id, &account, entry.services)
        })
        .count()
}

#[cfg(test)]
mod tests {
    use kontofux_banking::types::{AccountRef, AccountServicesReport};
    use kontofux_core::{
        AccountServices, AccountType, Availability, BackendId, ConnectionKind, Currency, FinTsPinTan, LinkDecision,
        Money,
    };

    use super::*;

    const IBAN: &str = "DE02120300000000202051";

    fn services(transactions: Availability) -> AccountServices {
        AccountServices {
            balance: Availability::Offered,
            transactions,
            statements: Availability::NotOffered,
            transfers: Availability::Offered,
            instant_transfers: Availability::NotOffered,
            scheduled_transfers: Availability::NotOffered,
            standing_orders: Availability::NotOffered,
            standing_order_changes: Availability::NotOffered,
            standing_order_change_rules: None,
            payee_verification: Availability::Offered,
            scheduled_transfer_lead_days: None,
            standing_order_lead_days: None,
            standing_order_dated_changes: None,
            standing_order_dated_deletions: None,
            retention_days: Some(90),
            holdings: Availability::NotOffered,
            holdings_tan_required: false,
            depot_movements: Availability::NotOffered,
            statements_tan_required: false,
            more: Default::default(),
        }
    }

    fn linked() -> (Database, u64, u64) {
        let mut db = Database::default();
        let kind = ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.invalid/".into(),
            user_id: "user".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        });
        let connection = db.add_bank_connection("Bank".into(), kind, BackendId::new("fake").unwrap(), Some("1".into()));
        let account = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let bank_account =
            BankAccount { backend_ref: Some("f1.a".into()), iban: Some(IBAN.into()), ..BankAccount::default() };
        db.link_bank_accounts(connection, &[(bank_account, LinkDecision::Link(account))]).unwrap();
        (db, connection, account)
    }

    fn entry(backend_ref: &str, iban: &str, transactions: Availability) -> AccountServicesReport {
        AccountServicesReport {
            account: AccountRef {
                backend_ref: Some(backend_ref.into()),
                iban: Some(iban.into()),
                ..AccountRef::default()
            },
            services: services(transactions),
        }
    }

    #[test]
    fn a_report_reaches_the_linked_accounts_only() {
        let (mut db, connection, account) = linked();
        let report = LoginReport {
            accounts: vec![
                entry("f1.a", IBAN, Availability::NotOffered),
                entry("f1.b", "DE89370400440532013000", Availability::Offered),
            ],
            tracked_orders: vec![],
        };

        assert_eq!(apply_report(&mut db, connection, &report), 1);

        let link = db.account_link(account).unwrap();
        assert_eq!(link.services, Some(services(Availability::NotOffered)));
    }

    #[test]
    fn a_report_for_another_connection_changes_nothing() {
        let (mut db, connection, account) = linked();
        let report =
            LoginReport { accounts: vec![entry("f1.a", IBAN, Availability::NotOffered)], tracked_orders: vec![] };

        assert_eq!(apply_report(&mut db, connection + 1, &report), 0);

        assert_eq!(db.account_link(account).unwrap().services, None);
    }
}
