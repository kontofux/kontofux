/* accounts.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the account sidebar is scoped to and what it offers (the GNOME
// app's `accounts` builds the rows): the selection (`AccountFilter`), what
// it shows about accounts besides their balance (`AccountMarks`), and
// what an account's menu offers (`AccountMenu`).

use std::collections::HashMap;

use crate::i18n::ngettext;

/// What the account sidebar is currently scoped to. `Group` covers every
/// account in that group at once (its own accounts, not sub-groups — this
/// app has no nested groups); resolving that to concrete account ids is the
/// caller's job (see `window.rs`'s `selected_account_ids`), since this
/// module only renders and reports selection, it doesn't hold the database.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum AccountFilter {
    #[default]
    All,
    Account(u64),
    Group(u64),
}

/// What the sidebar shows about accounts besides their balance, by
/// account id.
pub struct AccountMarks {
    /// Accounts linked to a bank, with their last synchronization.
    pub last_syncs: HashMap<u64, Option<kontofux_core::Timestamp>>,
    pub statement_counts: HashMap<u64, kontofux_core::StatementCounts>,
    /// How many deleted bank and file bookings are remembered.
    pub dismissed_counts: HashMap<u64, usize>,
    /// What the bank offers linked accounts, where it said.
    pub services: HashMap<u64, kontofux_core::AccountServices>,
    /// The day of the prices of securities accounts with a valuation.
    pub depot_prices: HashMap<u64, kontofux_core::Date>,
}

/// "{n} new statements", for the sidebar's badge.
pub fn new_statements_text(count: usize) -> String {
    ngettext("{n} new statement", "{n} new statements", u32::try_from(count).unwrap_or(u32::MAX))
        .replace("{n}", &count.to_string())
}

/// What an account row's context menu is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountMenu {
    pub account_id: u64,
    pub account_name: String,
    /// Linked to a bank account: offers "Synchronize", payments and
    /// statements.
    pub linked: bool,
    /// What the bank offers the account, if it said: standing orders and
    /// scheduled transfers are offered only where it does (or might).
    pub services: Option<kontofux_core::AccountServices>,
    /// Has stored statements (e.g. from before its link was removed):
    /// offers "Statements" even when unlinked.
    pub has_statements: bool,
    /// Remembers deleted bank or file bookings: offers to allow them again.
    pub remembers_deletions: bool,
}

impl AccountMenu {
    pub fn of(account: &kontofux_core::Account, marks: &AccountMarks) -> Self {
        let id = account.id;
        AccountMenu {
            account_id: id,
            account_name: account.name.clone(),
            linked: marks.last_syncs.contains_key(&id),
            services: marks.services.get(&id).copied(),
            has_statements: marks.statement_counts.get(&id).is_some_and(|counts| counts.total > 0),
            remembers_deletions: marks.dismissed_counts.get(&id).is_some_and(|n| *n > 0),
        }
    }

    pub fn offers_statements(&self) -> bool {
        self.linked || self.has_statements
    }

    pub fn offers_standing_orders(&self) -> bool {
        self.linked && self.services.is_none_or(|services| services.standing_orders.is_usable())
    }

    pub fn offers_scheduled_transfers(&self) -> bool {
        self.linked && self.services.is_none_or(|services| services.scheduled_transfers.is_usable())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_are_offered_for_linked_accounts_and_accounts_that_have_some() {
        let menu = |linked, has_statements| AccountMenu {
            account_id: 1,
            account_name: "Giro".into(),
            linked,
            services: None,
            has_statements,
            remembers_deletions: false,
        };
        assert!(menu(true, false).offers_statements());
        assert!(menu(false, true).offers_statements());
        assert!(!menu(false, false).offers_statements());
    }

    #[test]
    fn standing_orders_and_scheduled_transfers_are_offered_where_the_bank_may_offer_them() {
        use kontofux_core::{AccountServices, Availability};
        let services = |standing, scheduled| AccountServices {
            balance: Availability::Offered,
            transactions: Availability::Offered,
            statements: Availability::NotOffered,
            transfers: Availability::Offered,
            instant_transfers: Availability::NotOffered,
            scheduled_transfers: scheduled,
            standing_orders: standing,
            standing_order_changes: Availability::NotOffered,
            standing_order_change_rules: None,
            payee_verification: Availability::Offered,
            scheduled_transfer_lead_days: None,
            standing_order_lead_days: None,
            standing_order_dated_changes: None,
            standing_order_dated_deletions: None,
            retention_days: None,
            holdings: Availability::NotOffered,
            holdings_tan_required: false,
            depot_movements: Availability::NotOffered,
            statements_tan_required: false,
        };
        let menu = |linked, services| AccountMenu {
            account_id: 1,
            account_name: "Giro".into(),
            linked,
            services,
            has_statements: false,
            remembers_deletions: false,
        };
        let unknown = menu(true, None);
        assert!(unknown.offers_standing_orders() && unknown.offers_scheduled_transfers(), "not reported yet");
        let decides = menu(true, Some(services(Availability::BankDecides, Availability::NotOffered)));
        assert!(decides.offers_standing_orders() && !decides.offers_scheduled_transfers());
        assert!(!menu(false, None).offers_standing_orders(), "only for linked accounts");
    }
}
