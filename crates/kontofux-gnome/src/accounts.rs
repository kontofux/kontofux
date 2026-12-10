/* accounts.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Builds the account sidebar list: a selectable "All Accounts" row, then one
// selectable heading row per group (with a menu to rename that group), then
// one selectable Adw.ActionRow per account with a menu ("Edit", "Delete",
// and the online banking entries for linked accounts). Each menu has a
// visible button and also opens on right-click, long press, the Menu key
// and Shift+F10 (see `crate::context_menu`). Selecting any of these — "All
// Accounts", a group, or a single account — drives what the rest of the
// main view (summary, chart, transactions) is scoped to; see
// `AccountFilter`.
//
// Purely rendering — reports user intent via callbacks; confirming and
// actually performing mutations, and resolving a selected `AccountFilter`
// into the concrete account ids it covers, is owned by the window, which is
// the one with access to the session and persistence.

use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::gio;

use crate::plain_text;
use crate::transfer_shortcut::{TargetsSource, TransferToSlot};

/// What the account sidebar is currently scoped to. `Group` covers every
/// account in that group at once (its own accounts, not sub-groups — this
/// app has no nested groups); resolving that to concrete account ids is the
/// caller's job (see `window.rs`'s `selected_account_ids`), since this
/// module only renders and reports selection, it doesn't hold the database.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AccountFilter {
    #[default]
    All,
    Account(u64),
    Group(u64),
}

/// Widget name stamped on the "All Accounts" row, so the row-selected
/// handler can tell it apart from a group/account row without any side
/// table. Group and account rows use `"group:<id>"`/`"account:<id>"`
/// instead of a bare id, since group ids and account ids are separate
/// numbering spaces that would otherwise collide.
const ALL_ACCOUNTS_WIDGET_NAME: &str = "all-accounts";

/// The callbacks `populate` reports user intent through, bundled into one
/// struct purely to keep `populate`'s own parameter list short — each is
/// independent and fires from a different row/menu action.
pub(crate) struct AccountsCallbacks {
    /// Fires with (id, name) when the user picks "Delete" on an account row.
    pub(crate) on_delete_requested: Box<dyn Fn(u64, String)>,
    /// Fires with the account id when the user picks "Edit" on an account row.
    pub(crate) on_edit_requested: Box<dyn Fn(u64)>,
    /// Fires with (group id, current name) when the user picks "Edit Group"
    /// on a group heading.
    pub(crate) on_edit_group_requested: Box<dyn Fn(u64, String)>,
    /// Fires with the account id when the user picks "Synchronize" on a
    /// bank-linked account row.
    pub(crate) on_sync_requested: Box<dyn Fn(u64)>,
    /// Fires with the account id when the user picks "Statements".
    pub(crate) on_statements_requested: Box<dyn Fn(u64)>,
    /// Fires with the account id when the user picks "New Transfer" on a
    /// bank-linked account row.
    pub(crate) on_transfer_requested: Box<dyn Fn(u64)>,
    /// What a bank-linked account row's "Transfer To" submenu offers, asked
    /// each time its menu opens.
    pub(crate) transfer_targets: TargetsSource,
    /// Fires with the account id when the user picks "Standing Orders" on
    /// a bank-linked account row.
    pub(crate) on_standing_orders_requested: Box<dyn Fn(u64)>,
    /// Fires with the account id when the user picks "Scheduled
    /// Transfers" on a bank-linked account row.
    pub(crate) on_scheduled_transfers_requested: Box<dyn Fn(u64)>,
    /// Fires with (id, name) when the user picks "Allow Deleted
    /// Transactions Again" on an account that remembers deleted bookings.
    pub(crate) on_forget_dismissed_requested: Box<dyn Fn(u64, String)>,
}

/// What the sidebar shows about accounts besides their balance, by
/// account id.
pub(crate) struct AccountMarks {
    /// Accounts linked to a bank, with their last synchronization.
    pub(crate) last_syncs: HashMap<u64, Option<kontofux_core::Timestamp>>,
    pub(crate) statement_counts: HashMap<u64, kontofux_core::StatementCounts>,
    /// How many deleted bank and file bookings are remembered.
    pub(crate) dismissed_counts: HashMap<u64, usize>,
    /// What the bank offers linked accounts, where it said.
    pub(crate) services: HashMap<u64, kontofux_core::AccountServices>,
    /// The day of the prices of securities accounts with a valuation.
    pub(crate) depot_prices: HashMap<u64, kontofux_core::Date>,
}

/// Populates `account_list` with an "All Accounts" row followed by one
/// heading + one row per account in `account_groups`, formatting balances
/// per `settings`. Accounts in `marks.last_syncs` are linked to a bank: their
/// rows offer "Synchronize" and tell when they were last synchronized.
/// "Statements" is offered for linked accounts and for accounts with stored
/// statements (`marks.statement_counts`, which also feeds the "new" badge).
///
/// `selected_filter` is the scope the caller currently considers selected;
/// it's used to restore the right row's selected state after a rebuild.
/// Restoring it emits `row-selected`, so the handler connected once through
/// [`connect_selection_changed`] must ignore selections made while the
/// caller rebuilds the list.
///
/// Returns the scope actually rendered as selected, which is `selected_filter`
/// itself unless it named a group/account that no longer exists, in which
/// case it's `AccountFilter::All` — the caller should cache this back as its
/// own new "currently selected" state, so a stale reference left over from a
/// just-deleted group/account doesn't linger past this rebuild.
pub(crate) fn populate(
    account_list: &gtk::ListBox,
    account_groups: &[kontofux_core::AccountGroup],
    settings: kontofux_core::Settings,
    selected_filter: AccountFilter,
    marks: &AccountMarks,
    callbacks: AccountsCallbacks,
) -> AccountFilter {
    let AccountsCallbacks {
        on_delete_requested,
        on_edit_requested,
        on_edit_group_requested,
        on_sync_requested,
        on_statements_requested,
        on_transfer_requested,
        transfer_targets,
        on_standing_orders_requested,
        on_scheduled_transfers_requested,
        on_forget_dismissed_requested,
    } = callbacks;
    let on_statements_requested = Rc::new(on_statements_requested);
    let payments = Rc::new(PaymentCallbacks {
        on_transfer_requested: Box::new(on_transfer_requested),
        transfer_targets,
        on_standing_orders_requested: Box::new(on_standing_orders_requested),
        on_scheduled_transfers_requested: Box::new(on_scheduled_transfers_requested),
    });
    let on_delete_requested = Rc::new(on_delete_requested);
    let on_edit_requested = Rc::new(on_edit_requested);
    let on_sync_requested = Rc::new(on_sync_requested);
    let on_edit_group_requested = Rc::new(on_edit_group_requested);
    let on_forget_dismissed_requested = Rc::new(on_forget_dismissed_requested);

    let all_accounts_row = plain_text::action_row(&gettext("All Accounts"), "");
    all_accounts_row.set_widget_name(ALL_ACCOUNTS_WIDGET_NAME);
    account_list.append(&all_accounts_row);

    // Falls back to "All Accounts" if the previously selected group/account
    // no longer exists (e.g. it was just deleted, or was the last account
    // in its group and the group disappeared with it), so selection state
    // always repairs itself rather than pointing at nothing.
    let selection_still_valid = match selected_filter {
        AccountFilter::All => true,
        AccountFilter::Account(id) => account_groups.iter().flat_map(|g| &g.accounts).any(|a| a.id == id),
        AccountFilter::Group(id) => account_groups.iter().any(|g| g.id == id),
    };
    let selected_filter = if selection_still_valid { selected_filter } else { AccountFilter::All };

    for group in account_groups {
        let header_row = build_group_header_row(group, &on_edit_group_requested);
        account_list.append(&header_row);

        for account in &group.accounts {
            let row = plain_text::action_row(&account.name, "");
            let balance = crate::depot_rows::money_text(account.balance, settings);
            row.set_subtitle(&crate::depot_rows::sidebar_subtitle(
                &balance,
                marks.depot_prices.get(&account.id).copied(),
                crate::dates::today(),
            ));
            crate::style::mark_negative(&row, account.balance.is_negative());
            row.set_widget_name(&widget_name_for(AccountFilter::Account(account.id)));
            let last_sync = marks.last_syncs.get(&account.id).copied();
            if let Some(last_sync) = last_sync {
                row.set_tooltip_text(Some(&crate::bank_sync::last_sync_text(last_sync)));
            }
            let statements = marks.statement_counts.get(&account.id).copied().unwrap_or_default();
            if statements.unviewed > 0 {
                row.add_suffix(&new_statements_badge(statements.unviewed));
            }
            attach_account_context_menu(
                &row,
                AccountMenu {
                    account_id: account.id,
                    account_name: account.name.clone(),
                    linked: last_sync.is_some(),
                    services: marks.services.get(&account.id).copied(),
                    has_statements: statements.total > 0,
                    remembers_deletions: marks.dismissed_counts.get(&account.id).is_some_and(|n| *n > 0),
                },
                &AccountRowCallbacks {
                    on_delete_requested: Rc::clone(&on_delete_requested),
                    on_edit_requested: Rc::clone(&on_edit_requested),
                    on_sync_requested: Rc::clone(&on_sync_requested),
                    on_statements_requested: Rc::clone(&on_statements_requested),
                    on_forget_dismissed_requested: Rc::clone(&on_forget_dismissed_requested),
                    payments: Rc::clone(&payments),
                },
            );
            account_list.append(&row);
        }
    }

    // Restore whichever row matches the caller's notion of "selected".
    let row_to_select = find_row_by_name(account_list, &widget_name_for(selected_filter));
    account_list.select_row(row_to_select.as_ref());

    selected_filter
}

/// Calls `on_selection_changed` with the scope of each row selected in
/// `account_list`, whether by the user or by [`populate`] restoring it.
/// Connect it exactly once per list: `populate` runs on every refresh, and
/// connecting there would stack one more handler per refresh.
pub(crate) fn connect_selection_changed(
    account_list: &gtk::ListBox,
    on_selection_changed: impl Fn(AccountFilter) + 'static,
) {
    account_list.connect_row_selected(move |_, row| {
        if let Some(filter) = row.and_then(|row| parse_widget_name(&row.widget_name())) {
            on_selection_changed(filter);
        }
    });
}

fn widget_name_for(filter: AccountFilter) -> String {
    match filter {
        AccountFilter::All => ALL_ACCOUNTS_WIDGET_NAME.to_string(),
        AccountFilter::Account(id) => format!("account:{id}"),
        AccountFilter::Group(id) => format!("group:{id}"),
    }
}

fn parse_widget_name(name: &str) -> Option<AccountFilter> {
    if name == ALL_ACCOUNTS_WIDGET_NAME {
        Some(AccountFilter::All)
    } else if let Some(id) = name.strip_prefix("account:") {
        id.parse().ok().map(AccountFilter::Account)
    } else if let Some(id) = name.strip_prefix("group:") {
        id.parse().ok().map(AccountFilter::Group)
    } else {
        None
    }
}

/// Linear scan for the row whose `widget-name` is `name`. `GtkListBox` has
/// no direct "find by name" lookup, and the list is short enough (a
/// handful of accounts) that this is simpler than maintaining a side map.
fn find_row_by_name(account_list: &gtk::ListBox, name: &str) -> Option<gtk::ListBoxRow> {
    let mut index = 0;
    while let Some(row) = account_list.row_at_index(index) {
        if row.widget_name() == name {
            return Some(row);
        }
        index += 1;
    }
    None
}

/// A group heading row: selectable (picking it scopes the main view to
/// every account in the group), with a menu offering "Edit Group".
fn build_group_header_row(
    group: &kontofux_core::AccountGroup,
    on_edit_group_requested: &Rc<impl Fn(u64, String) + 'static>,
) -> gtk::ListBoxRow {
    let header = gtk::Label::builder()
        .label(&group.name)
        .halign(gtk::Align::Start)
        .hexpand(true)
        .margin_start(12)
        .margin_top(8)
        .margin_bottom(2)
        .build();
    header.add_css_class("heading");
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.append(&header);
    let header_row = gtk::ListBoxRow::builder().child(&content).build();
    header_row.set_widget_name(&widget_name_for(AccountFilter::Group(group.id)));

    let menu = gio::Menu::new();
    menu.append(Some(&gettext("_Edit Group…")), Some("group.edit"));
    let actions = gio::SimpleActionGroup::new();
    let edit_action = gio::SimpleAction::new("edit", None);
    let on_edit_group_requested = on_edit_group_requested.clone();
    let group_id = group.id;
    let group_name = group.name.clone();
    edit_action.connect_activate(move |_, _| {
        on_edit_group_requested(group_id, group_name.clone());
    });
    actions.add_action(&edit_action);
    header_row.insert_action_group("group", Some(&actions));
    content.append(&crate::context_menu::attach(&header_row, menu.upcast_ref(), &gettext("Group Actions")));

    header_row
}

/// Tells that an account has statements the user hasn't opened yet.
fn new_statements_badge(count: usize) -> gtk::Image {
    let text = ngettext("{n} new statement", "{n} new statements", u32::try_from(count).unwrap_or(u32::MAX))
        .replace("{n}", &count.to_string());
    let icon = gtk::Image::from_icon_name("x-office-document-symbolic");
    icon.add_css_class("accent");
    icon.set_tooltip_text(Some(&text));
    icon.update_property(&[gtk::accessible::Property::Label(&text)]);
    icon
}

/// The payment entries of a linked account's context menu.
struct PaymentCallbacks {
    on_transfer_requested: Box<dyn Fn(u64)>,
    transfer_targets: TargetsSource,
    on_standing_orders_requested: Box<dyn Fn(u64)>,
    on_scheduled_transfers_requested: Box<dyn Fn(u64)>,
}

/// The callbacks of an account row's menu.
struct AccountRowCallbacks {
    on_delete_requested: Rc<Box<dyn Fn(u64, String)>>,
    on_edit_requested: Rc<Box<dyn Fn(u64)>>,
    on_sync_requested: Rc<Box<dyn Fn(u64)>>,
    on_statements_requested: Rc<Box<dyn Fn(u64)>>,
    on_forget_dismissed_requested: Rc<Box<dyn Fn(u64, String)>>,
    payments: Rc<PaymentCallbacks>,
}

/// What an account row's context menu is about.
struct AccountMenu {
    account_id: u64,
    account_name: String,
    /// Linked to a bank account: offers "Synchronize", payments and
    /// statements.
    linked: bool,
    /// What the bank offers the account, if it said: standing orders and
    /// scheduled transfers are offered only where it does (or might).
    services: Option<kontofux_core::AccountServices>,
    /// Has stored statements (e.g. from before its link was removed):
    /// offers "Statements" even when unlinked.
    has_statements: bool,
    /// Remembers deleted bank or file bookings: offers to allow them again.
    remembers_deletions: bool,
}

impl AccountMenu {
    fn offers_statements(&self) -> bool {
        self.linked || self.has_statements
    }

    fn offers_standing_orders(&self) -> bool {
        self.linked && self.services.is_none_or(|services| services.standing_orders.is_usable())
    }

    fn offers_scheduled_transfers(&self) -> bool {
        self.linked && self.services.is_none_or(|services| services.scheduled_transfers.is_usable())
    }
}

/// Gives `row` its menu: "Edit" and "Delete", "Synchronize" and the payment
/// entries for bank-linked accounts ("Transfer To" filled in each time the
/// menu opens, see `crate::transfer_shortcut`), "Statements", and "Allow
/// Deleted Transactions Again" where they apply.
fn attach_account_context_menu(row: &adw::ActionRow, target: AccountMenu, callbacks: &AccountRowCallbacks) {
    let offers_statements = target.offers_statements();
    let (standing_orders, scheduled_transfers) = (target.offers_standing_orders(), target.offers_scheduled_transfers());
    let AccountMenu { account_id, account_name, linked, remembers_deletions, .. } = target;
    let menu = gio::Menu::new();
    let actions = gio::SimpleActionGroup::new();
    let add = |label: &str, name: &str, activate: Box<dyn Fn()>| {
        menu.append(Some(label), Some(&format!("row.{name}")));
        let action = gio::SimpleAction::new(name, None);
        action.connect_activate(move |_, _| activate());
        actions.add_action(&action);
    };

    if linked {
        let on_sync_requested = Rc::clone(&callbacks.on_sync_requested);
        add(&gettext("_Synchronize"), "synchronize", Box::new(move || on_sync_requested(account_id)));
        let payments = Rc::clone(&callbacks.payments);
        add(&gettext("New _Transfer…"), "transfer", Box::new(move || (payments.on_transfer_requested)(account_id)));
    }
    let transfer_to = linked.then(|| TransferToSlot::new(&menu));
    if standing_orders {
        let payments = Rc::clone(&callbacks.payments);
        add(
            &gettext("Standing _Orders"),
            "standing-orders",
            Box::new(move || (payments.on_standing_orders_requested)(account_id)),
        );
    }
    if scheduled_transfers {
        let payments = Rc::clone(&callbacks.payments);
        add(
            &gettext("Sc_heduled Transfers"),
            "scheduled-transfers",
            Box::new(move || (payments.on_scheduled_transfers_requested)(account_id)),
        );
    }
    if offers_statements {
        let on_statements_requested = Rc::clone(&callbacks.on_statements_requested);
        add(&gettext("S_tatements"), "statements", Box::new(move || on_statements_requested(account_id)));
    }
    let on_edit_requested = Rc::clone(&callbacks.on_edit_requested);
    add(&gettext("_Edit…"), "edit", Box::new(move || on_edit_requested(account_id)));
    if remembers_deletions {
        let on_forget = Rc::clone(&callbacks.on_forget_dismissed_requested);
        let name = account_name.clone();
        add(
            &gettext("_Allow Deleted Transactions Again…"),
            "forget-deleted",
            Box::new(move || on_forget(account_id, name.clone())),
        );
    }
    let on_delete_requested = Rc::clone(&callbacks.on_delete_requested);
    add(&gettext("_Delete…"), "delete", Box::new(move || on_delete_requested(account_id, account_name.clone())));

    row.insert_action_group("row", Some(&actions));
    let button = crate::context_menu::attach(row, menu.upcast_ref(), &gettext("Account Actions"));
    if let Some(slot) = transfer_to {
        let targets = Rc::clone(&callbacks.payments.transfer_targets);
        button.connect_active_notify(move |button| {
            if button.is_active() {
                slot.fill(account_id, &targets(account_id));
            }
        });
    }
    row.add_suffix(&button);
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

    #[test]
    fn widget_name_round_trips_through_parse_widget_name() {
        for filter in [AccountFilter::All, AccountFilter::Account(42), AccountFilter::Group(7)] {
            assert_eq!(parse_widget_name(&widget_name_for(filter)), Some(filter));
        }
    }

    #[test]
    fn parse_widget_name_rejects_unknown_names() {
        assert_eq!(parse_widget_name("something-else"), None);
        assert_eq!(parse_widget_name("account:not-a-number"), None);
    }
}
