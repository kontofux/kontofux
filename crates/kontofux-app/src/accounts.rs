/* accounts.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the account sidebar is scoped to and what it offers (the GNOME
// app's `accounts` builds the rows): the selection (`AccountFilter`), what
// it shows about accounts besides their balance (`AccountMarks`), the
// totals of groups, and what an account's or a group's menu offers
// (`AccountMenu`, `GroupMenu`).

use std::collections::HashMap;

use kontofux_core::{AccountGroup, Currency, Database, Money, MoneyError, Settings};

use crate::depot_rows::money_text;
use crate::i18n::{gettext, ngettext};

/// Shown instead of a figure that couldn't be computed (an overflow,
/// which only absurd amounts can cause).
pub const UNAVAILABLE: &str = "—";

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

/// The name of the selection `filter`: "All Accounts", or its group's or
/// account's; empty if that is gone.
pub fn selection_name(database: &Database, filter: AccountFilter) -> String {
    match filter {
        AccountFilter::All => gettext("All Accounts"),
        AccountFilter::Group(id) => database.group(id).map(|group| group.name.clone()).unwrap_or_default(),
        AccountFilter::Account(id) => database.account(id).map(|account| account.name.clone()).unwrap_or_default(),
    }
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

/// One line of a total: the amount in one currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmountLine {
    pub text: String,
    /// Shown red.
    pub negative: bool,
}

/// A total ([`Database::total_balances`]) as the Overview and the sidebar
/// show it: a line per currency, "0,00 €" without any, and a dash if it
/// couldn't be computed.
pub fn total_lines(totals: Result<Vec<Money>, MoneyError>, settings: Settings) -> Vec<AmountLine> {
    let totals = match totals {
        Ok(totals) if totals.is_empty() => vec![Money::zero(Currency::EUR)],
        Ok(totals) => totals,
        Err(e) => {
            log::error!("Failed to compute a total balance: {e}");
            return vec![AmountLine { text: UNAVAILABLE.to_string(), negative: false }];
        }
    };
    totals
        .into_iter()
        .map(|total| AmountLine { text: money_text(total, settings), negative: total.is_negative() })
        .collect()
}

/// The total of `group`'s accounts as the sidebar shows it, if it is to
/// show it.
pub fn group_total_lines(database: &Database, group: &AccountGroup, settings: Settings) -> Option<Vec<AmountLine>> {
    group.show_total.then(|| {
        let ids: Vec<u64> = group.accounts.iter().map(|account| account.id).collect();
        total_lines(database.total_balances(Some(&ids)), settings)
    })
}

/// The totals of the groups that show theirs, by group id.
pub fn group_totals(database: &Database, settings: Settings) -> HashMap<u64, Vec<AmountLine>> {
    database
        .account_groups
        .iter()
        .filter_map(|group| Some((group.id, group_total_lines(database, group, settings)?)))
        .collect()
}

/// What a group row's context menu is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupMenu {
    pub group_id: u64,
    pub group_name: String,
    pub show_total: bool,
    /// Without accounts: offers "Delete Group".
    pub empty: bool,
}

impl GroupMenu {
    pub fn of(group: &AccountGroup) -> Self {
        GroupMenu {
            group_id: group.id,
            group_name: group.name.clone(),
            show_total: group.show_total,
            empty: group.accounts.is_empty(),
        }
    }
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

    /// Only where the bank said that it takes them, unlike the others.
    pub fn offers_debit_returns(&self) -> bool {
        self.linked && self.services.is_some_and(|services| services.offers_debit_returns())
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::AccountType;

    use super::*;

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    #[test]
    fn a_selection_is_named_by_its_group_or_account() {
        let mut db = Database::default();
        let giro = db.add_account("Everyday", "Giro".into(), AccountType::Checking, eur(0));
        let group = db.group_of(giro).unwrap().id;

        assert_eq!(selection_name(&db, AccountFilter::All), "All Accounts");
        assert_eq!(selection_name(&db, AccountFilter::Group(group)), "Everyday");
        assert_eq!(selection_name(&db, AccountFilter::Account(giro)), "Giro");
        assert_eq!(selection_name(&db, AccountFilter::Group(group + 100)), "");
    }

    /// The total the sidebar shows of a group with these balances.
    fn total_of(balances: &[Money]) -> Vec<(String, bool)> {
        let mut db = Database::default();
        let id = db.add_group("Group").unwrap();
        db.set_group_show_total(id, true);
        for balance in balances {
            db.add_account("Group", "Account".into(), AccountType::Checking, *balance);
        }
        // Not part of the group.
        db.add_account("Other", "Other".into(), AccountType::Checking, eur(99_999));
        let lines = group_total_lines(&db, db.group(id).unwrap(), Settings::default()).unwrap();
        lines.into_iter().map(|line| (line.text, line.negative)).collect()
    }

    #[test]
    fn a_group_s_total_is_the_sum_of_its_accounts_per_currency() {
        let usd = |minor| Money::from_minor(minor, Currency::new("USD").unwrap());
        let line = |text: &str, negative| (text.to_string(), negative);

        assert_eq!(total_of(&[eur(300_000), eur(500_000)]), [line("8.000,00 €", false)]);
        assert_eq!(total_of(&[eur(10_000), eur(-43_210)]), [line("-332,10 €", true)], "a credit card");
        assert_eq!(total_of(&[eur(10_000), usd(-500), usd(200)]), [line("100,00 €", false), line("-3,00 $", true)]);
        assert_eq!(total_of(&[]), [line("0,00 €", false)], "an empty group");
        assert_eq!(total_of(&[eur(i64::MAX), eur(1)]), [line(UNAVAILABLE, false)], "an overflow");
    }

    #[test]
    fn only_groups_set_to_show_their_total_have_one() {
        let mut db = Database::default();
        db.add_account("Shown", "Giro".into(), AccountType::Checking, eur(1));
        db.add_account("Hidden", "Cash".into(), AccountType::Cash, eur(1));
        let shown = db.account_groups[0].id;
        assert!(group_totals(&db, Settings::default()).is_empty(), "off by default");

        db.set_group_show_total(shown, true);

        assert_eq!(group_totals(&db, Settings::default()).into_keys().collect::<Vec<_>>(), [shown]);
    }

    /// A securities account counts with its value, not its balance (here
    /// in another currency, so that a sum of balances would show).
    #[test]
    fn a_depot_counts_with_its_value_in_a_group_s_total() {
        let settings = Settings::default();
        let mut db = kontofux_core::test_support::demo_database(kontofux_core::Date::new(2026, 12, 17).unwrap());
        let mut accounts = db.account_groups.iter().flat_map(|g| &g.accounts).map(|a| a.id);
        let depot = accounts.find(|&id| db.depot_valuation(id).is_some()).expect("the demo data has a depot");
        let value = db.depot_valuation(depot).unwrap().total.expect("valued");
        db.account_mut(depot).unwrap().balance = Money::from_minor(1, Currency::new("USD").unwrap());
        let group = db.add_group("Depot Only").unwrap();
        assert!(db.place_account(depot, group, None).unwrap());
        db.set_group_show_total(group, true);

        let lines = group_total_lines(&db, db.group(group).unwrap(), settings).unwrap();

        let shown: Vec<String> = lines.into_iter().map(|line| line.text).collect();
        assert_eq!(shown, [money_text(value, settings)]);
        assert_ne!(value.currency(), Currency::new("USD").unwrap());
    }

    /// The same figures as the Overview, for every group of the demo data.
    #[test]
    fn a_group_s_total_is_the_overview_s_for_the_same_group() {
        let settings = Settings::default();
        let today = kontofux_core::Date::new(2026, 12, 17).unwrap();
        let mut db = kontofux_core::test_support::demo_database(today);
        let groups: Vec<u64> = db.account_groups.iter().map(|group| group.id).collect();
        assert!(db.account_groups.iter().flat_map(|g| &g.accounts).any(|a| db.depot_valuation(a.id).is_some()));
        for id in groups {
            db.set_group_show_total(id, true);
            let group = db.group(id).unwrap();
            let ids: Vec<u64> = group.accounts.iter().map(|account| account.id).collect();
            let overview = db.overview_figures(Some(&ids), kontofux_core::BalancePeriod::Month, today);
            assert_eq!(group_total_lines(&db, group, settings), Some(total_lines(overview.totals, settings)));
        }
    }

    #[test]
    fn only_an_empty_group_offers_to_be_deleted() {
        let mut db = Database::default();
        let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, eur(0));
        assert!(!GroupMenu::of(&db.account_groups[0]).empty);
        db.remove_account(giro);
        assert!(GroupMenu::of(&db.account_groups[0]).empty);
    }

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
            more: Default::default(),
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

        assert!(!unknown.offers_debit_returns(), "never tried to see");
        let mut returns = services(Availability::NotOffered, Availability::NotOffered);
        returns.more.set(kontofux_core::BankService::DirectDebitReturn, Availability::Offered, false);
        assert!(!menu(true, Some(returns)).offers_debit_returns(), "without a list there is nothing to choose from");
        returns.more.set(kontofux_core::BankService::ReturnableDebits, Availability::BankDecides, true);
        assert!(menu(true, Some(returns)).offers_debit_returns());
        assert!(!menu(false, Some(returns)).offers_debit_returns());
    }
}
