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
// group a selectable row with its total (if it is to show it) and a menu
// ("Show Total", "Edit Group", "Delete Group"), followed by one
// selectable row per account, indented, with a menu ("Edit", "Delete", and
// the online banking entries for linked accounts). All are Adw.ActionRows,
// so their menu buttons line up. Each menu has a
// visible button and also opens on right-click, long press, the Menu key
// and Shift+F10 (see `crate::context_menu`). Accounts and groups are moved
// with their menus, with Alt+Up and Alt+Down, and by dragging them
// (`crate::sidebar_drag`); what a move does is
// `kontofux_app::sidebar_moves`. Selecting any of these — "All
// Accounts", a group, or a single account — drives what the rest of the
// main view (summary, chart, transactions) is scoped to; see
// `AccountFilter`.
//
// Purely rendering — reports user intent via callbacks; confirming and
// actually performing mutations, and resolving a selected `AccountFilter`
// into the concrete account ids it covers, is owned by the window, which is
// the one with access to the session and persistence. The selection and
// what an account's menu offers are `kontofux_app::accounts`.

use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};

use crate::plain_text;
use crate::sidebar_layout::SidebarEntry;
use crate::transfer_shortcut::{TargetsSource, TransferToSlot};
use kontofux_app::accounts::{new_statements_text, AccountFilter, AccountMarks, AccountMenu, AmountLine, GroupMenu};
use kontofux_app::sidebar_moves::{step_move, Direction, SidebarItem, SidebarMove};

/// Widget name stamped on the "All Accounts" row, so the row-selected
/// handler can tell it apart from a group/account row without any side
/// table. Group and account rows use `"group:<id>"`/`"account:<id>"`
/// instead of a bare id, since group ids and account ids are separate
/// numbering spaces that would otherwise collide.
const ALL_ACCOUNTS_WIDGET_NAME: &str = "all-accounts";

/// The callbacks the sidebar reports user intent through, shared by its
/// rows; each fires from a different row or menu action.
pub(crate) struct AccountsCallbacks {
    /// Fires with (id, name) when the user picks "Delete" on an account row.
    pub(crate) on_delete_requested: Box<dyn Fn(u64, String)>,
    /// Fires with the account id when the user picks "Edit" on an account row.
    pub(crate) on_edit_requested: Box<dyn Fn(u64)>,
    /// Fires with the group id when the user picks "Edit Group" on a group
    /// row.
    pub(crate) on_edit_group_requested: Box<dyn Fn(u64)>,
    /// Fires with (group id, whether to show its total) when the user picks
    /// "Show Total" on a group row.
    pub(crate) on_group_total_toggled: Box<dyn Fn(u64, bool)>,
    /// Fires with the group id when the user picks "Delete Group" on a group
    /// row without accounts.
    pub(crate) on_delete_group_requested: Box<dyn Fn(u64)>,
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
    /// Fires with the account id when the user picks "Returnable Direct
    /// Debits" on an account row whose bank takes returns.
    pub(crate) on_returnable_debits_requested: Box<dyn Fn(u64)>,
    /// Fires when the user picks "Move Up" or "Move Down" on an account or
    /// group row.
    pub(crate) on_step_requested: Box<dyn Fn(SidebarItem, Direction)>,
    /// Fires when the user picks a group in an account row's "Move to
    /// Group".
    pub(crate) on_move_requested: Box<dyn Fn(SidebarMove)>,
    /// Fires with the account id when the user picks "New Group…" there.
    pub(crate) on_move_to_new_group_requested: Box<dyn Fn(u64)>,
    /// Fires with (id, name) when the user picks "Allow Deleted
    /// Transactions Again" on an account that remembers deleted bookings.
    pub(crate) on_forget_dismissed_requested: Box<dyn Fn(u64, String)>,
}

/// What the sidebar shows: the accounts by group, formatted per `settings`,
/// with `marks`. Accounts in `marks.last_syncs` are linked to a bank: their
/// rows offer "Synchronize" and tell when they were last synchronized.
/// "Statements" is offered for linked accounts and for accounts with stored
/// statements (`marks.statement_counts`, which also feeds the "new" badge).
///
/// `totals` has the groups that show their total, by id.
pub(crate) struct SidebarData<'a> {
    pub(crate) groups: &'a [kontofux_core::AccountGroup],
    pub(crate) totals: &'a HashMap<u64, Vec<AmountLine>>,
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
/// balances, totals, tooltips and badges in place: keyboard focus and hover
/// stay, and no widgets or closures are made anew. Anything else rebuilds
/// the list; the row that had the keyboard focus gets it back.
#[derive(Debug, Default)]
pub(crate) struct SidebarRows {
    /// What the rows were built for, top to bottom.
    shape: Vec<RowKey>,
    /// The account rows, to update in place.
    accounts: Vec<AccountRowWidgets>,
    /// The group rows, to update in place.
    groups: Vec<GroupRowWidgets>,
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
        // group/account no longer exists (e.g. it was just deleted), so
        // selection state always repairs itself rather than pointing at
        // nothing.
        let selection_still_valid = match selected_filter {
            AccountFilter::All => true,
            AccountFilter::Account(id) => accounts.contains_key(&id),
            AccountFilter::Group(id) => data.groups.iter().any(|g| g.id == id),
        };
        let selected_filter = if selection_still_valid { selected_filter } else { AccountFilter::All };

        let shape = row_keys(data, &accounts);
        if shape != self.shape {
            let focused = focused_row(account_list).map(|row| (row.widget_name(), row.index()));
            let scrolled = account_list.adjustment().map(|adjustment| (adjustment.value(), adjustment));
            self.rebuild(account_list, shape, data.groups, callbacks());
            // A row that went away (deleted from its own menu) leaves the
            // focus to the one now at its place.
            let to_focus = focused.and_then(|(name, index)| {
                find_row_by_name(account_list, &name).or_else(|| row_at_or_last(account_list, index))
            });
            if let Some(row) = to_focus {
                row.grab_focus();
            }
            // The new rows have no place yet, so focusing one may have
            // scrolled anywhere.
            if let Some((value, adjustment)) = scrolled {
                adjustment.set_value(value);
            }
        }
        let today = kontofux_app::dates::today();
        for widgets in &self.accounts {
            if let Some(account) = accounts.get(&widgets.account_id) {
                widgets.fill(account, data, today);
            }
        }
        for widgets in &self.groups {
            widgets.fill(data.totals.get(&widgets.group_id).map_or(&[], Vec::as_slice));
        }

        let name = widget_name_for(selected_filter);
        if account_list.selected_row().is_none_or(|row| row.widget_name() != name) {
            account_list.select_row(find_row_by_name(account_list, &name).as_ref());
        }
        selected_filter
    }

    /// Removes every row (the database locked).
    pub(crate) fn clear(&mut self, account_list: &gtk::ListBox) {
        account_list.remove_all();
        self.shape.clear();
        self.accounts.clear();
        self.groups.clear();
    }

    /// Builds the rows anew; the caller fills in their figures.
    ///
    /// What a row's menu offers for moving depends on the rows around it:
    /// any change of the layout rebuilds every row, so it stays right.
    fn rebuild(
        &mut self,
        account_list: &gtk::ListBox,
        shape: Vec<RowKey>,
        groups: &[kontofux_core::AccountGroup],
        callbacks: AccountsCallbacks,
    ) {
        self.clear(account_list);
        let callbacks = Rc::new(callbacks);
        for key in &shape {
            let row = match &key.content {
                RowContent::All => plain_text::action_row(&gettext("All Accounts"), ""),
                RowContent::Group { menu, total_lines } => {
                    let widgets = build_group_row(menu, *total_lines, groups, &callbacks);
                    let row = widgets.row.clone();
                    self.groups.push(widgets);
                    row
                }
                RowContent::Account(menu) => {
                    let widgets = build_account_row(menu.clone(), groups, &callbacks);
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

/// Puts the keyboard focus on the row of `filter` and scrolls it into view,
/// in a moment: a row just added has no place yet, and a menu or dialog
/// closing now first gives the focus back to where it was.
pub(crate) fn focus_row_soon(account_list: &gtk::ListBox, filter: AccountFilter) {
    if let Some(row) = find_row(account_list, filter) {
        focus_soon(row);
    }
}

/// [`focus_row_soon`] for the row at `index`, or the last one if there are
/// fewer: where a deleted row was.
pub(crate) fn focus_row_at_soon(account_list: &gtk::ListBox, index: i32) {
    if let Some(row) = row_at_or_last(account_list, index) {
        focus_soon(row);
    }
}

/// The row at `index`, or the last one if there are fewer.
fn row_at_or_last(account_list: &gtk::ListBox, index: i32) -> Option<gtk::ListBoxRow> {
    account_list.row_at_index(index.max(0)).or_else(|| {
        // Not every child is a row (a placeholder isn't).
        std::iter::successors(account_list.last_child(), |child| child.prev_sibling())
            .find_map(|child| child.downcast().ok())
    })
}

fn focus_soon(row: gtk::ListBoxRow) {
    // A frame's tick comes before its layout: by the second one, the row has
    // its place.
    let first = std::cell::Cell::new(true);
    row.add_tick_callback(move |row, _| {
        if first.replace(false) {
            return glib::ControlFlow::Continue;
        }
        row.grab_focus();
        if let Some(viewport) = row.ancestor(gtk::Viewport::static_type()).and_downcast::<gtk::Viewport>() {
            viewport.scroll_to(row, None);
        }
        glib::ControlFlow::Break
    });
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
    /// `total_lines`: in how many currencies its total is shown (0: not
    /// shown).
    Group {
        menu: GroupMenu,
        total_lines: usize,
    },
    Account(AccountMenu),
}

/// The keys of the sidebar's rows, in the order of
/// [`crate::sidebar_layout::sidebar_layout`].
fn row_keys(data: &SidebarData<'_>, accounts: &HashMap<u64, &kontofux_core::Account>) -> Vec<RowKey> {
    crate::sidebar_layout::sidebar_layout(data.groups)
        .into_iter()
        .filter_map(|entry| {
            let content = match entry.filter {
                AccountFilter::All => RowContent::All,
                AccountFilter::Group(id) => {
                    let group = data.groups.iter().find(|group| group.id == id)?;
                    RowContent::Group {
                        menu: GroupMenu::of(group),
                        total_lines: data.totals.get(&id).map_or(0, Vec::len),
                    }
                }
                AccountFilter::Account(id) => RowContent::Account(AccountMenu::of(accounts.get(&id)?, data.marks)),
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
        if let Some(filter) = row.and_then(row_filter) {
            on_selection_changed(filter);
        }
    });
}

/// Selects the row of `filter` as the user does (see
/// [`connect_selection_changed`]); nothing if there is none.
pub(crate) fn select(account_list: &gtk::ListBox, filter: AccountFilter) {
    if let Some(row) = find_row(account_list, filter) {
        account_list.select_row(Some(&row));
    }
}

/// Lets Alt+Up and Alt+Down move the account or group whose row has the
/// keyboard focus; `on_step` says whether it moved. Connect it once per
/// list.
pub(crate) fn connect_move_keys(
    account_list: &gtk::ListBox,
    on_step: impl Fn(SidebarItem, Direction) -> bool + 'static,
) {
    let on_step = Rc::new(on_step);
    let shortcuts = gtk::ShortcutController::new();
    for (keys, direction) in [("<Alt>Up", Direction::Up), ("<Alt>Down", Direction::Down)] {
        let on_step = Rc::clone(&on_step);
        let step = gtk::CallbackAction::new(move |list, _| {
            let item = list
                .downcast_ref::<gtk::ListBox>()
                .and_then(focused_row)
                .and_then(|row| row_filter(&row))
                .and_then(SidebarItem::of);
            if !item.is_some_and(|item| on_step(item, direction)) {
                // "All Accounts", or already at the very end.
                list.error_bell();
            }
            glib::Propagation::Stop
        });
        shortcuts.add_shortcut(gtk::Shortcut::new(gtk::ShortcutTrigger::parse_string(keys), Some(step)));
    }
    account_list.add_controller(shortcuts);
}

fn widget_name_for(filter: AccountFilter) -> String {
    match filter {
        AccountFilter::All => ALL_ACCOUNTS_WIDGET_NAME.to_string(),
        AccountFilter::Account(id) => format!("account:{id}"),
        AccountFilter::Group(id) => format!("group:{id}"),
    }
}

/// The scope the row stands for.
pub(crate) fn row_filter(row: &gtk::ListBoxRow) -> Option<AccountFilter> {
    parse_widget_name(&row.widget_name())
}

/// The row of `filter`.
pub(crate) fn find_row(account_list: &gtk::ListBox, filter: AccountFilter) -> Option<gtk::ListBoxRow> {
    find_row_by_name(account_list, &widget_name_for(filter))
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

/// The row of `account_list` that has the keyboard focus, itself or on
/// something in it (its menu).
fn focused_row(account_list: &gtk::ListBox) -> Option<gtk::ListBoxRow> {
    let focus = account_list.root()?.focus()?;
    let row = focus.ancestor(gtk::ListBoxRow::static_type()).and_downcast::<gtk::ListBoxRow>()?;
    row.is_ancestor(account_list).then_some(row)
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

/// The parts of a group's row that change without a rebuild.
#[derive(Debug)]
struct GroupRowWidgets {
    group_id: u64,
    row: adw::ActionRow,
    /// One label per currency of a total in several; empty for one, which
    /// is the row's subtitle like an account's balance.
    amounts: Vec<gtk::Label>,
}

impl GroupRowWidgets {
    /// Shows the group's total (nothing without `lines`), negative amounts
    /// red.
    fn fill(&self, lines: &[AmountLine]) {
        if let [line] = lines {
            self.row.set_subtitle(&line.text);
            crate::style::mark_negative(&self.row, line.negative);
            return;
        }
        for (label, line) in self.amounts.iter().zip(lines) {
            label.set_label(&line.text);
            crate::style::mark_negative(label, line.negative);
        }
    }
}

/// A group's row: selectable (picking it scopes the main view to every
/// account in the group), its name in bold, with its menu and the place for
/// a total of `total_lines` currencies; [`GroupRowWidgets::fill`] gives it
/// its figures.
fn build_group_row(
    menu: &GroupMenu,
    total_lines: usize,
    groups: &[kontofux_core::AccountGroup],
    callbacks: &Rc<AccountsCallbacks>,
) -> GroupRowWidgets {
    let row = plain_text::action_row(&menu.group_name, "");
    row.add_css_class("kontofux-sidebar-group");
    let amounts: Vec<gtk::Label> = if total_lines > 1 {
        let column = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
        let labels = (0..total_lines)
            .map(|_| {
                let label = gtk::Label::builder().xalign(1.0).css_classes(["caption", "numeric"]).build();
                column.append(&label);
                label
            })
            .collect::<Vec<_>>();
        row.add_suffix(&column);
        // A row is described by its (here empty) subtitle only: screen
        // readers would leave the amounts out.
        let described_by: Vec<&gtk::Accessible> = labels.iter().map(|label| label.upcast_ref()).collect();
        row.update_relation(&[gtk::accessible::Relation::DescribedBy(&described_by)]);
        labels
    } else {
        Vec::new()
    };
    row.add_suffix(&attach_group_context_menu(&row, menu, groups, callbacks));
    GroupRowWidgets { group_id: menu.group_id, row, amounts }
}

/// Gives `row` its menu: "Show Total", moving, "Edit Group", and "Delete Group" for
/// a group without accounts. Returns the menu's button.
fn attach_group_context_menu(
    row: &adw::ActionRow,
    target: &GroupMenu,
    groups: &[kontofux_core::AccountGroup],
    callbacks: &Rc<AccountsCallbacks>,
) -> gtk::MenuButton {
    let group_id = target.group_id;
    let actions = gio::SimpleActionGroup::new();
    let show_total = gio::SimpleAction::new_stateful("show-total", None, &target.show_total.to_variant());
    let on_toggled = Rc::clone(callbacks);
    let shown = target.show_total;
    // The change rebuilds the row, with the new state.
    show_total.connect_activate(move |_, _| (on_toggled.on_group_total_toggled)(group_id, !shown));
    actions.add_action(&show_total);
    let add = |menu: &gio::Menu, label: &str, name: &str, activate: Box<dyn Fn()>| {
        menu.append(Some(label), Some(&format!("group.{name}")));
        let action = gio::SimpleAction::new(name, None);
        action.connect_activate(move |_, _| activate());
        actions.add_action(&action);
    };

    let menu = gio::Menu::new();
    let display = gio::Menu::new();
    display.append(Some(&gettext("Show _Total")), Some("group.show-total"));
    menu.append_section(None, &display);
    menu.append_section(None, &step_entries("group", &actions, groups, SidebarItem::Group(group_id), callbacks));
    let group = gio::Menu::new();
    let edit = Rc::clone(callbacks);
    add(&group, &gettext("_Edit Group…"), "edit", Box::new(move || (edit.on_edit_group_requested)(group_id)));
    if target.empty {
        let delete = Rc::clone(callbacks);
        add(
            &group,
            &gettext("_Delete Group"),
            "delete",
            Box::new(move || (delete.on_delete_group_requested)(group_id)),
        );
    }
    menu.append_section(None, &group);

    row.insert_action_group("group", Some(&actions));
    crate::context_menu::attach(row, menu.upcast_ref(), &gettext("Group Actions"))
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
        let balance = kontofux_app::depot_rows::money_text(account.balance, data.settings);
        self.row.set_subtitle(&kontofux_app::depot_rows::sidebar_subtitle(
            &balance,
            marks.depot_prices.get(&account.id).copied(),
            today,
        ));
        crate::style::mark_negative(&self.row, account.balance.is_negative());
        let last_sync =
            marks.last_syncs.get(&account.id).map(|last_sync| kontofux_app::bank_sync::last_sync_text(*last_sync));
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
fn build_account_row(
    menu: AccountMenu,
    groups: &[kontofux_core::AccountGroup],
    callbacks: &Rc<AccountsCallbacks>,
) -> AccountRowWidgets {
    let row = plain_text::action_row(&menu.account_name, "");
    let account_id = menu.account_id;
    let badge = gtk::Button::builder()
        .icon_name("x-office-document-symbolic")
        .valign(gtk::Align::Center)
        .visible(false)
        .css_classes(["flat", "accent"])
        .build();
    let on_badge = Rc::clone(callbacks);
    badge.connect_clicked(move |_| (on_badge.on_statements_requested)(account_id));
    row.add_suffix(&badge);
    attach_account_context_menu(&row, menu, groups, callbacks);
    AccountRowWidgets { account_id, row, badge }
}

/// "Move Up" and "Move Down" for `item`, insensitive where there is no
/// further step; their actions go into `actions`, inserted as `prefix`.
fn step_entries(
    prefix: &str,
    actions: &gio::SimpleActionGroup,
    groups: &[kontofux_core::AccountGroup],
    item: SidebarItem,
    callbacks: &Rc<AccountsCallbacks>,
) -> gio::Menu {
    let menu = gio::Menu::new();
    for (label, name, direction) in
        [(gettext("Move _Up"), "move-up", Direction::Up), (gettext("Move Do_wn"), "move-down", Direction::Down)]
    {
        menu.append(Some(&label), Some(&format!("{prefix}.{name}")));
        let action = gio::SimpleAction::new(name, None);
        action.set_enabled(step_move(groups, item, direction).is_some());
        let callbacks = Rc::clone(callbacks);
        action.connect_activate(move |_, _| (callbacks.on_step_requested)(item, direction));
        actions.add_action(&action);
    }
    menu
}

/// An account's entries for moving it: a step up or down, and "Move to
/// Group" with the other groups and a new one.
fn move_entries(
    actions: &gio::SimpleActionGroup,
    groups: &[kontofux_core::AccountGroup],
    account_id: u64,
    callbacks: &Rc<AccountsCallbacks>,
) -> gio::Menu {
    let menu = step_entries("row", actions, groups, SidebarItem::Account(account_id), callbacks);
    let others = gio::Menu::new();
    for group in groups.iter().filter(|group| group.accounts.iter().all(|account| account.id != account_id)) {
        // A name's underscores are no access keys.
        let item = gio::MenuItem::new(Some(&plain_text::without_mnemonics(&group.name)), None);
        item.set_action_and_target_value(Some("row.move-to-group"), Some(&group.id.to_variant()));
        others.append_item(&item);
    }
    let to_group = gio::SimpleAction::new("move-to-group", Some(&u64::static_variant_type()));
    let on_group = Rc::clone(callbacks);
    to_group.connect_activate(move |_, target| {
        if let Some(group) = target.and_then(u64::from_variant) {
            (on_group.on_move_requested)(SidebarMove::Account { id: account_id, group, before: None });
        }
    });
    actions.add_action(&to_group);

    let new_group = gio::Menu::new();
    new_group.append(Some(&gettext("New Group…")), Some("row.move-to-new-group"));
    let to_new_group = gio::SimpleAction::new("move-to-new-group", None);
    let on_new_group = Rc::clone(callbacks);
    to_new_group.connect_activate(move |_, _| (on_new_group.on_move_to_new_group_requested)(account_id));
    actions.add_action(&to_new_group);

    let submenu = gio::Menu::new();
    submenu.append_section(None, &others);
    submenu.append_section(None, &new_group);
    menu.append_submenu(Some(&gettext("Move to _Group")), &submenu);
    menu
}

/// Gives `row` its menu: "Edit" and "Delete", moving, "Synchronize" and the payment
/// entries for bank-linked accounts ("Transfer To" filled in each time the
/// menu opens, see `crate::transfer_shortcut`), "Statements", and "Allow
/// Deleted Transactions Again" where they apply.
fn attach_account_context_menu(
    row: &adw::ActionRow,
    target: AccountMenu,
    groups: &[kontofux_core::AccountGroup],
    callbacks: &Rc<AccountsCallbacks>,
) {
    let offers_statements = target.offers_statements();
    let (standing_orders, scheduled_transfers) = (target.offers_standing_orders(), target.offers_scheduled_transfers());
    let debit_returns = target.offers_debit_returns();
    let AccountMenu { account_id, account_name, linked, remembers_deletions, .. } = target;
    let menu = gio::Menu::new();
    let actions = gio::SimpleActionGroup::new();
    let add = |menu: &gio::Menu, label: &str, name: &str, activate: Box<dyn Fn()>| {
        menu.append(Some(label), Some(&format!("row.{name}")));
        let action = gio::SimpleAction::new(name, None);
        action.connect_activate(move |_, _| activate());
        actions.add_action(&action);
    };

    // An entry that calls `callback` with the account's id.
    let on_account = |callback: fn(&AccountsCallbacks) -> &dyn Fn(u64)| -> Box<dyn Fn()> {
        let callbacks = Rc::clone(callbacks);
        Box::new(move || callback(&callbacks)(account_id))
    };
    if linked {
        add(&menu, &gettext("_Synchronize"), "synchronize", on_account(|on| &on.on_sync_requested));
        add(&menu, &gettext("New _Transfer…"), "transfer", on_account(|on| &on.on_transfer_requested));
    }
    let transfer_to = linked.then(|| TransferToSlot::new(&menu));
    if standing_orders {
        add(&menu, &gettext("Standing _Orders"), "standing-orders", on_account(|on| &on.on_standing_orders_requested));
    }
    if scheduled_transfers {
        let label = gettext("Sc_heduled Transfers");
        add(&menu, &label, "scheduled-transfers", on_account(|on| &on.on_scheduled_transfers_requested));
    }
    if debit_returns {
        let label = gettext("_Returnable Direct Debits");
        add(&menu, &label, "returnable-debits", on_account(|on| &on.on_returnable_debits_requested));
    }
    if offers_statements {
        add(&menu, &gettext("S_tatements"), "statements", on_account(|on| &on.on_statements_requested));
    }
    menu.append_section(None, &move_entries(&actions, groups, account_id, callbacks));
    let account = gio::Menu::new();
    add(&account, &gettext("_Edit…"), "edit", on_account(|on| &on.on_edit_requested));
    if remembers_deletions {
        let on_forget = Rc::clone(callbacks);
        let name = account_name.clone();
        add(
            &account,
            &gettext("_Allow Deleted Transactions Again…"),
            "forget-deleted",
            Box::new(move || (on_forget.on_forget_dismissed_requested)(account_id, name.clone())),
        );
    }
    let on_delete = Rc::clone(callbacks);
    add(
        &account,
        &gettext("_Delete…"),
        "delete",
        Box::new(move || (on_delete.on_delete_requested)(account_id, account_name.clone())),
    );

    menu.append_section(None, &account);

    row.insert_action_group("row", Some(&actions));
    let button = crate::context_menu::attach(row, menu.upcast_ref(), &gettext("Account Actions"));
    if let Some(slot) = transfer_to {
        let targets = Rc::clone(&callbacks.transfer_targets);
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

    /// The accounts of `db` by id and the sidebar's row keys for them.
    fn keys(db: &kontofux_core::Database, marks: &AccountMarks) -> Vec<RowKey> {
        let accounts = db.account_groups.iter().flat_map(|g| &g.accounts).map(|a| (a.id, a)).collect();
        let settings = kontofux_core::Settings::default();
        let totals = kontofux_app::accounts::group_totals(db, settings);
        row_keys(&SidebarData { groups: &db.account_groups, totals: &totals, settings, marks }, &accounts)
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
        assert_eq!(keys[1].content, RowContent::Group { menu: GroupMenu::of(&db.account_groups[0]), total_lines: 0 });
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
        let bank = db.account_groups[0].id;
        db.set_group_show_total(bank, true);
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
        assert!(changed(&|db, _| db.account_groups[0].show_total = true), "a total to show");
        assert!(
            changed(&|db, _| {
                db.remove_account(giro);
            }),
            "an empty group can be deleted"
        );
        let mut db = db.clone();
        db.account_groups[0].show_total = true;
        let in_one_currency = keys(&db, &no_marks());
        let usd = Money::zero(Currency::new("USD").unwrap());
        db.add_account("Bank", "Dollars".into(), AccountType::Checking, usd);
        let group_key = |keys: &[RowKey]| keys[1].content.clone();
        assert_ne!(group_key(&keys(&db, &no_marks())), group_key(&in_one_currency), "a total in two currencies");
    }

    fn ignored<A: 'static>() -> Box<dyn Fn(A)> {
        Box::new(|_| {})
    }

    fn no_callbacks() -> AccountsCallbacks {
        AccountsCallbacks {
            on_delete_requested: Box::new(|_, _| {}),
            on_edit_requested: ignored(),
            on_edit_group_requested: ignored(),
            on_group_total_toggled: Box::new(|_, _| {}),
            on_delete_group_requested: ignored(),
            on_sync_requested: ignored(),
            on_statements_requested: ignored(),
            on_transfer_requested: ignored(),
            transfer_targets: Rc::new(|_| Vec::new()),
            on_standing_orders_requested: ignored(),
            on_scheduled_transfers_requested: ignored(),
            on_returnable_debits_requested: ignored(),
            on_step_requested: Box::new(|_, _| {}),
            on_move_requested: ignored(),
            on_move_to_new_group_requested: ignored(),
            on_forget_dismissed_requested: Box::new(|_, _| {}),
        }
    }

    /// Shows `db` in `list`; whether that rebuilt the rows.
    fn show(rows: &mut SidebarRows, list: &gtk::ListBox, db: &kontofux_core::Database) -> bool {
        let settings = kontofux_core::Settings::default();
        let totals = kontofux_app::accounts::group_totals(db, settings);
        let data = SidebarData { groups: &db.account_groups, totals: &totals, settings, marks: &no_marks() };
        let mut rebuilt = false;
        rows.update(list, &data, AccountFilter::All, || {
            rebuilt = true;
            no_callbacks()
        });
        rebuilt
    }

    #[test]
    fn a_group_s_total_is_its_subtitle_and_follows_the_balances_in_place() {
        crate::display_test::with_gtk(|| {
            use kontofux_core::{Currency, Money};
            let (mut db, giro) = sample();
            let bank = db.account_groups[0].id;
            let (mut rows, list) = (SidebarRows::default(), gtk::ListBox::new());
            let group_row = |list: &gtk::ListBox| list.row_at_index(1).and_downcast::<adw::ActionRow>().unwrap();
            assert!(show(&mut rows, &list, &db));
            assert_eq!(group_row(&list).subtitle().unwrap_or_default(), "", "off by default");

            db.set_group_show_total(bank, true);
            assert!(show(&mut rows, &list, &db));
            assert_eq!(group_row(&list).subtitle().unwrap(), "0,00 €");

            db.account_mut(giro).unwrap().balance = Money::from_minor(-1_250, Currency::EUR);
            assert!(!show(&mut rows, &list, &db), "in place");
            assert_eq!(group_row(&list).subtitle().unwrap(), "-12,50 €");
            assert!(group_row(&list).has_css_class("kontofux-negative"));
        });
    }

    /// A subtitle has one colour: several currencies get a label each.
    #[test]
    fn a_group_s_total_in_several_currencies_is_a_column_coloured_by_line() {
        crate::display_test::with_gtk(|| {
            use kontofux_core::{AccountType, Currency, Money};
            let (mut db, _) = sample();
            let bank = db.account_groups[0].id;
            let dollars = Money::from_minor(-200, Currency::new("USD").unwrap());
            db.add_account("Bank", "Dollars".into(), AccountType::Checking, dollars);
            db.set_group_show_total(bank, true);
            let (mut rows, list) = (SidebarRows::default(), gtk::ListBox::new());

            show(&mut rows, &list, &db);

            let group = &rows.groups[0];
            let shown: Vec<(String, bool)> = group
                .amounts
                .iter()
                .map(|label| (label.label().to_string(), label.has_css_class("kontofux-negative")))
                .collect();
            assert_eq!(shown, [("0,00 €".to_string(), false), ("-2,00 $".to_string(), true)]);
            assert_eq!(group.row.subtitle().unwrap_or_default(), "");
            assert!(!group.row.has_css_class("kontofux-negative"));
        });
    }

    /// The widget name of the row of `list` with the keyboard focus.
    fn focused_name(list: &gtk::ListBox) -> Option<String> {
        focused_row(list).map(|row| row.widget_name().to_string())
    }

    /// A list in a window (never shown), with `db`'s rows.
    fn in_window(rows: &mut SidebarRows, db: &kontofux_core::Database) -> (gtk::ListBox, gtk::Window) {
        let list = gtk::ListBox::new();
        let window = gtk::Window::builder().child(&list).build();
        show(rows, &list, db);
        (list, window)
    }

    /// Moving a row on and on (Alt+Down) acts on the focused row: a new
    /// order rebuilds the rows, and the moved one keeps the focus.
    #[test]
    fn a_rebuilt_list_gives_the_focus_back_to_the_same_row() {
        crate::display_test::with_gtk(|| {
            let (mut db, giro) = sample();
            let mut rows = SidebarRows::default();
            let (list, window) = in_window(&mut rows, &db);
            let name = widget_name_for(AccountFilter::Account(giro));
            assert!(find_row_by_name(&list, &name).unwrap().grab_focus());
            let wallet = db.account_groups[1].id;

            assert!(db.place_account(giro, wallet, None).unwrap());
            assert!(show(&mut rows, &list, &db), "rebuilt");

            assert_eq!(focused_name(&list), Some(name));
            assert_eq!(find_row_by_name(&list, &widget_name_for(AccountFilter::Account(giro))).unwrap().index(), 4);
            window.destroy();
        });
    }

    /// A row deleted from its own menu had the focus: the row now at its
    /// place gets it, the last one at the end.
    #[test]
    fn the_focus_of_a_row_that_went_away_goes_to_the_one_at_its_place() {
        crate::display_test::with_gtk(|| {
            let (mut db, _) = sample();
            let wallet = db.account_groups[1].id;
            let (middle, last) = (db.add_group("Middle").unwrap(), db.add_group("Last").unwrap());
            db.place_group(middle, Some(wallet)).unwrap();
            let mut rows = SidebarRows::default();
            let (list, window) = in_window(&mut rows, &db);
            let focus = |filter| assert!(find_row_by_name(&list, &widget_name_for(filter)).unwrap().grab_focus());

            focus(AccountFilter::Group(middle));
            db.remove_empty_group(middle).unwrap();
            show(&mut rows, &list, &db);
            assert_eq!(focused_name(&list), Some(widget_name_for(AccountFilter::Group(wallet))));

            focus(AccountFilter::Group(last));
            db.remove_empty_group(last).unwrap();
            show(&mut rows, &list, &db);
            let cash = db.account_groups[1].accounts[0].id;
            assert_eq!(focused_name(&list), Some(widget_name_for(AccountFilter::Account(cash))));
            window.destroy();
        });
    }

    /// The entries of a menu by label, each with whether its action (in
    /// `actions`) is enabled; a submenu's and a section's follow in place.
    fn entries(menu: &gio::MenuModel, actions: &gio::SimpleActionGroup, found: &mut Vec<(String, bool)>) {
        for index in 0..menu.n_items() {
            let text = |name| menu.item_attribute_value(index, name, None).and_then(|value| value.get::<String>());
            if let (Some(label), Some(action)) = (text("label"), text("action")) {
                let name = action.split_once('.').unwrap().1;
                found.push((label, actions.is_action_enabled(name)));
            }
            for link in ["section", "submenu"] {
                if let Some(inner) = menu.item_link(index, link) {
                    entries(&inner, actions, found);
                }
            }
        }
    }

    #[test]
    fn an_account_s_moves_are_offered_where_there_is_a_place_for_it() {
        crate::display_test::with_gtk(|| {
            let (mut db, giro) = sample();
            db.add_group("My_Group").unwrap();
            let cash = db.account_groups[1].accounts[0].id;
            let offered = |account| {
                let actions = gio::SimpleActionGroup::new();
                let menu = move_entries(&actions, &db.account_groups, account, &Rc::new(no_callbacks()));
                let mut found = Vec::new();
                entries(menu.upcast_ref(), &actions, &mut found);
                found
            };
            let entry = |label: &str, enabled| (label.to_string(), enabled);
            // In the first group, as its only account: up leads nowhere.
            assert_eq!(
                offered(giro),
                [
                    entry("Move _Up", false),
                    entry("Move Do_wn", true),
                    entry("Wallet", true),
                    // Its underscore is no access key.
                    entry("My__Group", true),
                    entry("New Group…", true),
                ]
            );
            assert_eq!(offered(cash)[..2], [entry("Move _Up", true), entry("Move Do_wn", true)]);
        });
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
