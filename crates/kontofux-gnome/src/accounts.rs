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

// Builds the account sidebar list: a selectable "All Accounts" row, then per
// group a selectable row with a menu to rename that group, followed by one
// selectable row per account, indented, with a menu ("Edit", "Delete", and
// the online banking entries for linked accounts). All are Adw.ActionRows,
// so their menu buttons line up. Each menu has a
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
use crate::sidebar_layout::SidebarEntry;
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

/// The callbacks the sidebar reports user intent through, bundled into one
/// struct purely to keep [`SidebarRows::update`]'s parameter list short — each is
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
    /// Fires with the account id when the user picks "Statements" or
    /// clicks the badge of its new statements.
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

/// What the sidebar shows: the accounts by group, formatted per `settings`,
/// with `marks`. Accounts in `marks.last_syncs` are linked to a bank: their
/// rows offer "Synchronize" and tell when they were last synchronized.
/// "Statements" is offered for linked accounts and for accounts with stored
/// statements (`marks.statement_counts`, which also feeds the "new" badge).
pub(crate) struct SidebarData<'a> {
    pub(crate) groups: &'a [kontofux_core::AccountGroup],
    pub(crate) settings: kontofux_core::Settings,
    pub(crate) marks: &'a AccountMarks,
}

/// The rows of the account sidebar as they were built: an "All Accounts"
/// row, then per group its row (with a menu to edit the group) and one row
/// per account, indented one step (see `crate::sidebar_layout`). Every row
/// is an `AdwActionRow`, so their menu buttons share one column.
///
/// A refresh that leaves the rows what they are (the same groups and
/// accounts in the same order, with the same names and menus) only updates
/// the account rows' balances, tooltips and badges in place: keyboard focus
/// and hover stay, and no widgets or closures are made anew. Anything else
/// rebuilds the list.
#[derive(Debug, Default)]
pub(crate) struct SidebarRows {
    /// What the rows were built for, top to bottom.
    shape: Vec<RowKey>,
    /// The account rows, to update in place.
    accounts: Vec<AccountRowWidgets>,
}

impl SidebarRows {
    /// Shows `data` in `account_list`, rebuilding the rows only if they
    /// changed (`callbacks` is asked for only then).
    ///
    /// `selected_filter` is the scope the caller considers selected; its
    /// row is selected afterwards. Removing and restoring rows emits
    /// `row-selected`, so the handler connected once through
    /// [`connect_selection_changed`] must ignore selections made while the
    /// caller updates the list.
    ///
    /// Returns the scope actually rendered as selected, which is
    /// `selected_filter` itself unless it named a group/account that no
    /// longer exists, in which case it's `AccountFilter::All` — the caller
    /// should cache this back as its own new "currently selected" state, so
    /// a stale reference left over from a just-deleted group/account doesn't
    /// linger past this update.
    pub(crate) fn update(
        &mut self,
        account_list: &gtk::ListBox,
        data: &SidebarData<'_>,
        selected_filter: AccountFilter,
        callbacks: impl FnOnce() -> AccountsCallbacks,
    ) -> AccountFilter {
        let accounts: HashMap<u64, &kontofux_core::Account> =
            data.groups.iter().flat_map(|group| &group.accounts).map(|account| (account.id, account)).collect();
        // Falls back to "All Accounts" if the previously selected
        // group/account no longer exists (e.g. it was just deleted, or was
        // the last account in its group and the group disappeared with it),
        // so selection state always repairs itself rather than pointing at
        // nothing.
        let selection_still_valid = match selected_filter {
            AccountFilter::All => true,
            AccountFilter::Account(id) => accounts.contains_key(&id),
            AccountFilter::Group(id) => data.groups.iter().any(|g| g.id == id),
        };
        let selected_filter = if selection_still_valid { selected_filter } else { AccountFilter::All };

        let shape = row_keys(data.groups, &accounts, data.marks);
        let today = crate::dates::today();
        if shape == self.shape {
            for widgets in &self.accounts {
                if let Some(account) = accounts.get(&widgets.account_id) {
                    widgets.fill(account, data, today);
                }
            }
        } else {
            self.rebuild(account_list, shape, &accounts, data, callbacks());
        }

        let name = widget_name_for(selected_filter);
        if account_list.selected_row().is_none_or(|row| row.widget_name() != name) {
            account_list.select_row(find_row_by_name(account_list, &name).as_ref());
        }
        selected_filter
    }

    /// Removes every row (the database locked).
    pub(crate) fn clear(&mut self, account_list: &gtk::ListBox) {
        while let Some(child) = account_list.first_child() {
            account_list.remove(&child);
        }
        self.shape.clear();
        self.accounts.clear();
    }

    fn rebuild(
        &mut self,
        account_list: &gtk::ListBox,
        shape: Vec<RowKey>,
        accounts: &HashMap<u64, &kontofux_core::Account>,
        data: &SidebarData<'_>,
        callbacks: AccountsCallbacks,
    ) {
        self.clear(account_list);
        let (callbacks, on_edit_group_requested) = row_callbacks(callbacks);
        let today = crate::dates::today();
        for key in &shape {
            let row = match &key.content {
                RowContent::All => plain_text::action_row(&gettext("All Accounts"), ""),
                RowContent::Group { id, name } => build_group_row(*id, name, &on_edit_group_requested),
                RowContent::Account(menu) => {
                    let widgets = build_account_row(menu.clone(), &callbacks);
                    if let Some(account) = accounts.get(&menu.account_id) {
                        widgets.fill(account, data, today);
                    }
                    let row = widgets.row.clone();
                    self.accounts.push(widgets);
                    row
                }
            };
            row.set_widget_name(&widget_name_for(key.entry.filter));
            if let Some(width) = crate::sidebar_layout::indent_for(key.entry.depth) {
                row.add_prefix(&indentation(width));
            }
            account_list.append(&row);
        }
        self.shape = shape;
    }
}

/// What one sidebar row is built for: where it goes and what it names and
/// offers. Rows are updated in place only while these stay the same.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RowKey {
    entry: SidebarEntry,
    content: RowContent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RowContent {
    All,
    Group { id: u64, name: String },
    Account(AccountMenu),
}

/// The keys of the sidebar's rows, in the order of
/// [`crate::sidebar_layout::sidebar_layout`].
fn row_keys(
    groups: &[kontofux_core::AccountGroup],
    accounts: &HashMap<u64, &kontofux_core::Account>,
    marks: &AccountMarks,
) -> Vec<RowKey> {
    crate::sidebar_layout::sidebar_layout(groups)
        .into_iter()
        .filter_map(|entry| {
            let content = match entry.filter {
                AccountFilter::All => RowContent::All,
                AccountFilter::Group(id) => {
                    let group = groups.iter().find(|group| group.id == id)?;
                    RowContent::Group { id, name: group.name.clone() }
                }
                AccountFilter::Account(id) => RowContent::Account(AccountMenu::of(accounts.get(&id)?, marks)),
            };
            Some(RowKey { entry, content })
        })
        .collect()
}

/// An empty prefix `width` pixels wide that indents a row.
fn indentation(width: i32) -> gtk::Box {
    gtk::Box::builder().width_request(width).accessible_role(gtk::AccessibleRole::Presentation).build()
}

/// Calls `on_selection_changed` with the scope of each row selected in
/// `account_list`, whether by the user or by [`SidebarRows::update`]
/// restoring it. Connect it exactly once per list: updates run on every
/// refresh, and connecting there would stack one more handler per refresh.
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

/// A group's row: selectable (picking it scopes the main view to every
/// account in the group), its name in bold, with a menu offering "Edit
/// Group".
fn build_group_row(group_id: u64, group_name: &str, on_edit_group_requested: &EditGroupCallback) -> adw::ActionRow {
    let row = plain_text::action_row(group_name, "");
    row.add_css_class("kontofux-sidebar-group");

    let menu = gio::Menu::new();
    menu.append(Some(&gettext("_Edit Group…")), Some("group.edit"));
    let actions = gio::SimpleActionGroup::new();
    let edit_action = gio::SimpleAction::new("edit", None);
    let on_edit_group_requested = Rc::clone(on_edit_group_requested);
    let group_name = group_name.to_owned();
    edit_action.connect_activate(move |_, _| {
        on_edit_group_requested(group_id, group_name.clone());
    });
    actions.add_action(&edit_action);
    row.insert_action_group("group", Some(&actions));
    row.add_suffix(&crate::context_menu::attach(&row, menu.upcast_ref(), &gettext("Group Actions")));
    row
}

/// The parts of an account's row that change without a rebuild.
#[derive(Debug)]
struct AccountRowWidgets {
    account_id: u64,
    row: adw::ActionRow,
    /// Tells that the account has statements the user hasn't opened yet,
    /// and opens them; hidden while it has none.
    badge: gtk::Button,
}

impl AccountRowWidgets {
    /// Shows `account`'s balance (red if negative), its last
    /// synchronization and its new statements.
    fn fill(&self, account: &kontofux_core::Account, data: &SidebarData<'_>, today: kontofux_core::Date) {
        let marks = data.marks;
        let balance = crate::depot_rows::money_text(account.balance, data.settings);
        self.row.set_subtitle(&crate::depot_rows::sidebar_subtitle(
            &balance,
            marks.depot_prices.get(&account.id).copied(),
            today,
        ));
        crate::style::mark_negative(&self.row, account.balance.is_negative());
        let last_sync = marks.last_syncs.get(&account.id).map(|last_sync| crate::bank_sync::last_sync_text(*last_sync));
        self.row.set_tooltip_text(last_sync.as_deref());
        let unviewed = marks.statement_counts.get(&account.id).map_or(0, |counts| counts.unviewed);
        self.badge.set_visible(unviewed > 0);
        if unviewed > 0 {
            let text = new_statements_text(unviewed);
            self.badge.set_tooltip_text(Some(&text));
            self.badge.update_property(&[gtk::accessible::Property::Label(&text)]);
        }
    }
}

/// An account's row with its badge and menu; [`AccountRowWidgets::fill`]
/// gives it its figures.
fn build_account_row(menu: AccountMenu, callbacks: &AccountRowCallbacks) -> AccountRowWidgets {
    let row = plain_text::action_row(&menu.account_name, "");
    let account_id = menu.account_id;
    let badge = gtk::Button::builder()
        .icon_name("x-office-document-symbolic")
        .valign(gtk::Align::Center)
        .visible(false)
        .css_classes(["flat", "accent"])
        .build();
    let on_statements_requested = Rc::clone(&callbacks.on_statements_requested);
    badge.connect_clicked(move |_| on_statements_requested(account_id));
    row.add_suffix(&badge);
    attach_account_context_menu(&row, menu, callbacks);
    AccountRowWidgets { account_id, row, badge }
}

/// "{n} new statements", for the sidebar's badge.
fn new_statements_text(count: usize) -> String {
    ngettext("{n} new statement", "{n} new statements", u32::try_from(count).unwrap_or(u32::MAX))
        .replace("{n}", &count.to_string())
}

/// A group row's "Edit Group", shared by every group row.
type EditGroupCallback = Rc<Box<dyn Fn(u64, String)>>;

/// Splits `callbacks` into those of the account rows and the group rows'
/// "Edit Group".
fn row_callbacks(callbacks: AccountsCallbacks) -> (AccountRowCallbacks, EditGroupCallback) {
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
    let account_rows = AccountRowCallbacks {
        on_delete_requested: Rc::new(on_delete_requested),
        on_edit_requested: Rc::new(on_edit_requested),
        on_sync_requested: Rc::new(on_sync_requested),
        on_statements_requested: Rc::new(on_statements_requested),
        on_forget_dismissed_requested: Rc::new(on_forget_dismissed_requested),
        payments: Rc::new(PaymentCallbacks {
            on_transfer_requested,
            transfer_targets,
            on_standing_orders_requested,
            on_scheduled_transfers_requested,
        }),
    };
    (account_rows, Rc::new(on_edit_group_requested))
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
#[derive(Debug, Clone, PartialEq, Eq)]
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
    fn of(account: &kontofux_core::Account, marks: &AccountMarks) -> Self {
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

    /// The accounts of `db` by id and the sidebar's row keys for them.
    fn keys(db: &kontofux_core::Database, marks: &AccountMarks) -> Vec<RowKey> {
        let accounts = db.account_groups.iter().flat_map(|g| &g.accounts).map(|a| (a.id, a)).collect();
        row_keys(&db.account_groups, &accounts, marks)
    }

    fn no_marks() -> AccountMarks {
        AccountMarks {
            last_syncs: HashMap::new(),
            statement_counts: HashMap::new(),
            dismissed_counts: HashMap::new(),
            services: HashMap::new(),
            depot_prices: HashMap::new(),
        }
    }

    fn sample() -> (kontofux_core::Database, u64) {
        use kontofux_core::{AccountType, Currency, Money};
        let mut db = kontofux_core::Database::default();
        let giro = db.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        db.add_account("Wallet", "Cash".into(), AccountType::Cash, Money::zero(Currency::EUR));
        (db, giro)
    }

    #[test]
    fn row_keys_follow_the_layout_with_names_and_menus() {
        let (db, giro) = sample();
        let keys = keys(&db, &no_marks());
        let filters: Vec<AccountFilter> = keys.iter().map(|key| key.entry.filter).collect();
        assert_eq!(
            filters,
            crate::sidebar_layout::sidebar_layout(&db.account_groups).iter().map(|e| e.filter).collect::<Vec<_>>()
        );
        assert_eq!(keys[1].content, RowContent::Group { id: db.account_groups[0].id, name: "Bank".into() });
        assert!(
            matches!(&keys[2].content, RowContent::Account(menu) if menu.account_id == giro && menu.account_name == "Giro")
        );
    }

    /// Balances, synchronization times and new statements of an account
    /// that already has statements are updated in place.
    #[test]
    fn figures_and_badges_leave_the_rows_as_they_are() {
        use kontofux_core::{Money, StatementCounts, Timestamp};
        let (mut db, giro) = sample();
        let mut marks = no_marks();
        marks.last_syncs.insert(giro, None);
        marks.statement_counts.insert(giro, StatementCounts { total: 2, unviewed: 0 });
        let before = keys(&db, &marks);

        db.account_mut(giro).unwrap().balance = Money::from_minor(-500, kontofux_core::Currency::EUR);
        marks.last_syncs.insert(giro, Some(Timestamp(1_780_000_000)));
        marks.statement_counts.insert(giro, StatementCounts { total: 3, unviewed: 1 });
        marks.depot_prices.insert(giro, kontofux_core::Date::new(2026, 12, 1).unwrap());

        assert_eq!(keys(&db, &marks), before);
    }

    #[test]
    fn names_menus_and_accounts_rebuild_the_rows() {
        use kontofux_core::{AccountType, Currency, Money, StatementCounts};
        let (db, giro) = sample();
        let before = keys(&db, &no_marks());
        let changed = |change: &dyn Fn(&mut kontofux_core::Database, &mut AccountMarks)| {
            let (mut db, mut marks) = (db.clone(), no_marks());
            change(&mut db, &mut marks);
            keys(&db, &marks) != before
        };

        assert!(changed(&|db, _| db.account_mut(giro).unwrap().name = "Main".into()), "renamed account");
        assert!(changed(&|db, _| db.account_groups[1].name = "Purse".into()), "renamed group");
        assert!(
            changed(&|_, marks| {
                marks.last_syncs.insert(giro, None);
            }),
            "linked"
        );
        assert!(
            changed(&|_, marks| {
                marks.statement_counts.insert(giro, StatementCounts { total: 1, unviewed: 1 });
            }),
            "first statement adds the menu entry"
        );
        assert!(
            changed(&|_, marks| {
                marks.dismissed_counts.insert(giro, 1);
            }),
            "remembers deletions"
        );
        assert!(
            changed(&|db, _| {
                db.add_account("Bank", "Savings".into(), AccountType::Savings, Money::zero(Currency::EUR));
            }),
            "new account"
        );
        assert!(changed(&|db, _| db.account_groups.reverse()), "new order");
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
