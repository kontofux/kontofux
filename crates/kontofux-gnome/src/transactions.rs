/* transactions.rs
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

// The Transactions tab: a search bar, a toolbar (search, filters and
// order, collapse/expand all, add; for one account that sends transfers
// "add" is a split button that also offers them, see
// `crate::transfer_shortcut`) and one virtualized `GtkListView` of the
// whole history, grouped by month (collapsible) and day.
//
// The view is built once per window and kept. Its rows come from
// `crate::transaction_rows` (light row data, the filters and the diff); a
// refresh after a change replaces only the range of rows that differs, so
// the scroll position, collapsed months and expanded transactions survive
// every edit, import or sync.
//
// The list has three kinds of rows in one flat `GListModel` (a heading per
// month, a heading per day, then that day's transactions), each a small
// fixed shape that `GtkListView` estimates well (one row per day with all
// its transactions made scrolling jump). Widgets are built once per
// recycled list item (`setup`) and only filled in on `bind`; the details of
// an expanded transaction are looked up in the database by id when it is
// expanded.
//
// An unreviewed transaction has a small dot in the accent colour, a pending
// one faint stripes and a "Pending" label. A transfer between the user's
// accounts shows a transfer icon and its other account ("To “Tagesgeld”")
// instead of its category; its menu and details mark it as one or not
// (the user's mark wins over detection). Transactions can be selected for
// a batch edit (`RowSelection`, by id, so the selection survives every
// refresh): Ctrl+click (or Alt+click, where the window manager leaves it to
// the app) toggles one, Shift+click selects a range, Ctrl+Space and
// Shift+Up/Down do the same from the keyboard, Ctrl+A selects all shown,
// and the "Select" button turns on the selection mode for touch, where a
// tap toggles. In selection mode every row shows a check box and the
// selection bar at the bottom offers the batch edits; Escape leaves it.
// The menu of one of several selected transactions offers them too (with a
// heading naming how many), and Ctrl+M and Delete act on the selection
// wherever the focus is on the tab, except in a text field or a popover.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::{gettext, ngettext, pgettext};
use gtk::{gdk, gio, glib};
use kontofux_core::reports::Analysis;
use kontofux_core::{BookingStatus, Settings, Transaction};

use crate::dates;
use crate::depot_payments::{record_kind, record_label, RecordKind};
use crate::i18n;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::purpose_text;
use crate::style;
use crate::transaction_rows::{
    build_rows, changed_range, is_visible, neighbour, reversed, rows_by_id, CategoryLabel, CategorySource, Matches,
    MonthKey, Row, RowFilter, RowNames, RowSelection, SortOrder, Splice, TransferLabel,
};
use crate::transfer_shortcut::{AddButton, TargetsSource};

/// A batch edit of the selected transactions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BatchEdit {
    /// Mark them reviewed (or unreviewed).
    Reviewed(bool),
    /// Choose a category for them.
    Category,
    /// Mark them as one recurring payment.
    Recurring,
    /// Mark them as transfers between the user's accounts (or as none).
    Transfer(bool),
    /// Delete them (after asking).
    Delete,
}

/// The actions (in the group `transactions`) of the batch edits, behind
/// the selection bar and the menu of a selected transaction.
const BATCH_ACTIONS: [(&str, BatchEdit); 7] = [
    ("mark-reviewed", BatchEdit::Reviewed(true)),
    ("mark-unreviewed", BatchEdit::Reviewed(false)),
    ("categorise", BatchEdit::Category),
    ("mark-recurring", BatchEdit::Recurring),
    ("mark-transfer", BatchEdit::Transfer(true)),
    ("mark-not-transfer", BatchEdit::Transfer(false)),
    ("delete", BatchEdit::Delete),
];

/// The batch edits of whether transactions are transfers between the
/// user's accounts, as menu items.
fn transfer_items(menu: &gio::Menu) {
    menu.append(Some(&gettext("Mark as _Transfer Between My Accounts")), Some("transactions.mark-transfer"));
    menu.append(Some(&gettext("Mark as _Not a Transfer")), Some("transactions.mark-not-transfer"));
}

/// The menu of one of `n` (several) selected transactions: a heading
/// naming how many it acts on, the selection bar's edits of all of them,
/// and editing the one whose menu it is.
fn selection_menu(n: usize) -> gio::Menu {
    let edits = gio::Menu::new();
    edits.append(Some(&gettext("Mark as _Reviewed")), Some("transactions.mark-reviewed"));
    edits.append(Some(&gettext("Mark as _Unreviewed")), Some("transactions.mark-unreviewed"));
    edits.append(Some(&gettext("Change _Category…")), Some("transactions.categorise"));
    edits.append(Some(&gettext("_Mark as Recurring…")), Some("transactions.mark-recurring"));
    transfer_items(&edits);
    let single = gio::Menu::new();
    single.append(Some(&gettext("_Edit This Transaction…")), Some("row.edit"));
    let delete = gio::Menu::new();
    delete.append(Some(&gettext("_Delete…")), Some("transactions.delete"));
    // Translators: the heading of the menu of a selected transaction,
    // whose edits act on every selected one.
    let heading =
        ngettext("{n} Selected Transaction", "{n} Selected Transactions", to_u32(n)).replace("{n}", &n.to_string());
    let menu = gio::Menu::new();
    menu.append_section(Some(&heading), &edits);
    menu.append_section(None, &single);
    menu.append_section(None, &delete);
    menu
}

/// Whether the keyboard focus `focus` keeps the tab's keys for itself: a
/// text field (Ctrl+M or Delete there edit the text, not the selection)
/// or anything in a popover, such as an open menu.
fn focus_keeps_keys(focus: &gtk::Widget) -> bool {
    std::iter::successors(Some(focus.clone()), gtk::Widget::parent)
        .any(|widget| widget.is::<gtk::Editable>() || widget.is::<gtk::Popover>())
}

/// What a key press asks of the selection or of the focused transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyCommand {
    /// Ctrl+Space on a transaction: select or deselect it.
    ToggleRow,
    /// Shift+Down (`forward`) or Shift+Up on a transaction: extend the
    /// selection to the next one.
    Extend { forward: bool },
    /// Ctrl+A: select every shown transaction.
    SelectAll,
    /// Ctrl+M with a selection: mark it reviewed, or unreviewed if all are.
    MarkSelection,
    /// Ctrl+M on a transaction, nothing selected: toggle its mark.
    MarkRow,
    /// Delete with a selection: delete it, after asking.
    DeleteSelection,
    /// Delete on a transaction, nothing selected: delete it.
    DeleteRow,
}

/// The [`KeyCommand`] of `key` with `modifiers` (masked to the default
/// accelerator modifiers), pressed with the keyboard focus on a
/// transaction row (`on_row`) or elsewhere in the tab (e.g. on the
/// selection bar after using it). A selection wins over the focused row:
/// it is what the user chose to edit.
fn key_command(key: gdk::Key, modifiers: gdk::ModifierType, on_row: bool, has_selection: bool) -> Option<KeyCommand> {
    let ctrl = modifiers == gdk::ModifierType::CONTROL_MASK;
    let shift = modifiers == gdk::ModifierType::SHIFT_MASK;
    let none = modifiers.is_empty();
    let command = match key {
        gdk::Key::space if ctrl && on_row => KeyCommand::ToggleRow,
        gdk::Key::Up | gdk::Key::Down if shift && on_row => KeyCommand::Extend { forward: key == gdk::Key::Down },
        gdk::Key::a | gdk::Key::A if ctrl => KeyCommand::SelectAll,
        gdk::Key::m | gdk::Key::M if ctrl && has_selection => KeyCommand::MarkSelection,
        gdk::Key::m | gdk::Key::M if ctrl && on_row => KeyCommand::MarkRow,
        gdk::Key::Delete | gdk::Key::KP_Delete if none && has_selection => KeyCommand::DeleteSelection,
        gdk::Key::Delete | gdk::Key::KP_Delete if none && on_row => KeyCommand::DeleteRow,
        _ => return None,
    };
    Some(command)
}

/// How the view reports what the user asked for; performing it is the
/// window's job.
pub(crate) struct TransactionsCallbacks {
    /// The "+" (add transaction) button.
    pub(crate) on_create_requested: Box<dyn Fn()>,
    /// What the "+" button's "Transfer To" offers from an account, asked
    /// each time its menu opens.
    pub(crate) transfer_targets: TargetsSource,
    /// "Edit Transaction" in a row's menu.
    pub(crate) on_edit_requested: Box<dyn Fn(u64)>,
    /// "Delete Transaction" in a row's menu.
    pub(crate) on_delete_requested: Box<dyn Fn(u64)>,
    /// "Reviewed" in a row's menu (or Ctrl+M) set the given value.
    pub(crate) on_reviewed_changed: Box<dyn Fn(u64, bool)>,
    /// A batch edit of the selected transactions (never empty).
    pub(crate) on_batch_edit: Box<dyn Fn(HashSet<u64>, BatchEdit)>,
    /// "Change Category…" in a row's menu or details.
    pub(crate) on_category_requested: Box<dyn Fn(u64)>,
    /// "Mark as Recurring…" in a row's menu or details.
    pub(crate) on_recurring_requested: Box<dyn Fn(u64)>,
    /// "Transfer Between My Accounts" in a row's menu or details set the
    /// given value.
    pub(crate) on_transfer_changed: Box<dyn Fn(u64, bool)>,
    /// "Record as Securities Purchase/Sale…" in a row's menu.
    pub(crate) on_depot_record_requested: Box<dyn Fn(u64)>,
    /// Whether a row's menu offers "Add Payee to Address Book…" for the
    /// transaction, asked each time the menu opens.
    pub(crate) offers_payee: Box<dyn Fn(u64) -> bool>,
    /// "Add Payee to Address Book…" in a row's menu.
    pub(crate) on_save_payee_requested: Box<dyn Fn(u64)>,
    /// The user stopped showing only a figure's transactions.
    pub(crate) on_selection_cleared: Box<dyn Fn()>,
    /// The (label, value) details of a transaction that was expanded.
    pub(crate) details: Box<dyn Fn(u64) -> Vec<(String, String)>>,
}

/// The transactions behind a figure of the Reports tab, to show alone.
#[derive(Debug, Clone)]
pub(crate) struct TransactionSelection {
    /// What they are, e.g. "Groceries · 28 Oct – 27 Nov".
    pub(crate) label: String,
    pub(crate) ids: HashSet<u64>,
}

/// State shared by the view and its row widgets.
struct State {
    /// The rows in the store, in the same order.
    rows: RefCell<Vec<Row>>,
    collapsed: RefCell<HashSet<MonthKey>>,
    /// Ids of transactions the user expanded.
    expanded: RefCell<HashSet<u64>>,
    filter: RefCell<RowFilter>,
    /// What an active filter matches; `None` without one.
    matches: RefCell<Option<Matches>>,
    order: Cell<SortOrder>,
    settings: Cell<Settings>,
    callbacks: TransactionsCallbacks,
    /// The widgets of every list item, to fill in on bind.
    items: RefCell<HashMap<gtk::ListItem, Rc<ItemWidgets>>>,
    list_filter: OnceCell<glib::WeakRef<gtk::CustomFilter>>,
    list_view: OnceCell<glib::WeakRef<gtk::ListView>>,
    /// The transactions selected for a batch edit.
    selected: RefCell<RowSelection>,
    /// The selection mode is on: rows show check boxes and a click selects.
    /// On while anything is selected.
    selection_mode: Cell<bool>,
    selection_bar: OnceCell<SelectionBar>,
    /// The database has a securities account: a row's menu offers to
    /// record its transaction as a purchase or sale.
    has_depots: Cell<bool>,
}

impl State {
    /// Re-evaluates which rows are shown.
    fn refilter(&self) {
        let matches = {
            let filter = self.filter.borrow();
            filter.is_active().then(|| Matches::of(&self.rows.borrow(), &filter))
        };
        self.matches.replace(matches);
        if let Some(filter) = self.list_filter.get().and_then(glib::WeakRef::upgrade) {
            filter.changed(gtk::FilterChange::Different);
        }
        self.prune_selection();
    }

    /// Runs `f` with the rows and whether each is shown.
    fn with_shown<R>(&self, f: impl FnOnce(&[Row], &dyn Fn(&Row) -> bool) -> R) -> R {
        let filter = self.filter.borrow();
        let matches = self.matches.borrow();
        let collapsed = self.collapsed.borrow();
        let rows = self.rows.borrow();
        f(&rows, &|row| is_visible(row, &filter, matches.as_ref(), &collapsed))
    }

    /// Drops the selected transactions that are gone or hidden: a batch
    /// edit only reaches rows the user can see.
    fn prune_selection(&self) {
        if self.selected.borrow().is_empty() {
            return;
        }
        if self.with_shown(|rows, shown| self.selected.borrow_mut().retain_shown(rows, shown)) {
            self.selection_changed();
        }
    }

    /// Changes the selection with `change` (given the rows and whether
    /// each is shown) and shows the result.
    fn change_selection(&self, change: impl FnOnce(&mut RowSelection, &[Row], &dyn Fn(&Row) -> bool)) {
        self.with_shown(|rows, shown| change(&mut self.selected.borrow_mut(), rows, shown));
        self.selection_changed();
    }

    /// Turns the selection mode on or off; off forgets the selection.
    fn set_selection_mode(&self, on: bool) {
        if !on {
            self.selected.borrow_mut().clear();
        }
        self.selection_mode.set(on);
        self.selection_changed();
    }

    /// Shows the selection on the rows on screen and in the selection bar;
    /// selecting something turns the selection mode on.
    fn selection_changed(&self) {
        if !self.selected.borrow().is_empty() {
            self.selection_mode.set(true);
        }
        for widgets in self.items.borrow().values() {
            widgets.show_selection(self);
        }
        if let Some(bar) = self.selection_bar.get() {
            bar.update(self);
        }
    }

    /// Asks for `edit` of the selected transactions, if there are any.
    fn batch(&self, edit: BatchEdit) {
        let ids = self.selected.borrow().ids().clone();
        if !ids.is_empty() {
            (self.callbacks.on_batch_edit)(ids, edit);
        }
    }

    /// Marks the selected transactions reviewed, or all unreviewed if they
    /// all are.
    fn batch_toggle_reviewed(&self) {
        let reviewed = self.selected.borrow().reviewed_target(&self.rows.borrow());
        self.batch(BatchEdit::Reviewed(reviewed));
    }

    /// Runs a `command` that needs no row; `false` for one that does.
    fn run_selection_command(&self, command: KeyCommand) -> bool {
        match command {
            KeyCommand::SelectAll => {
                self.change_selection(|selection, rows, shown| selection.select_all(rows, shown));
            }
            KeyCommand::MarkSelection => self.batch_toggle_reviewed(),
            KeyCommand::DeleteSelection => self.batch(BatchEdit::Delete),
            KeyCommand::ToggleRow | KeyCommand::Extend { .. } | KeyCommand::MarkRow | KeyCommand::DeleteRow => {
                return false;
            }
        }
        true
    }

    /// Whether `widget` is (in) the expanded details of a transaction,
    /// whose keys are their own.
    fn in_details(&self, widget: &gtk::Widget) -> bool {
        self.items.borrow().values().any(|widgets| widgets.in_details(widget))
    }

    /// Moves the keyboard focus to transaction `id`, the next shown one
    /// after (`forward`) or before the list item at `near`.
    fn focus_transaction(&self, id: u64, near: u32, forward: bool) {
        let Some(list_view) = self.list_view.get().and_then(glib::WeakRef::upgrade) else { return };
        let Some(model) = list_view.model() else { return };
        let is_target = |position: &u32| {
            model
                .item(*position)
                .and_downcast::<glib::BoxedAnyObject>()
                .is_some_and(|boxed| matches!(&*boxed.borrow::<Row>(), Row::Transaction(row) if row.id == id))
        };
        // Usually a day or a month heading lies in between, but any number
        // of collapsed months' headings can.
        let found = if forward {
            (near.saturating_add(1)..model.n_items()).find(is_target)
        } else {
            (0..near).rev().find(is_target)
        };
        let Some(position) = found else { return };
        list_view.scroll_to(position, gtk::ListScrollFlags::FOCUS, None);
        let widgets = self.items.borrow().values().find(|widgets| widgets.bound_transaction() == Some(id)).cloned();
        if let Some(widgets) = widgets {
            widgets.focus_row();
        }
    }

    fn set_collapsed(&self, month: MonthKey, collapsed: bool) {
        if collapsed {
            self.collapsed.borrow_mut().insert(month);
        } else {
            self.collapsed.borrow_mut().remove(&month);
        }
        self.refilter();
    }

    /// Updates the chevrons of the month headings on screen.
    fn update_chevrons(&self) {
        let collapsed = self.collapsed.borrow();
        for widgets in self.items.borrow().values() {
            if let Some(Row::Month(key)) = &*widgets.bound.borrow() {
                widgets.chevron.set_icon_name(Some(chevron_icon_name(collapsed.contains(key))));
            }
        }
    }
}

/// The Transactions tab's content; see the module documentation.
pub(crate) struct TransactionsView {
    root: gtk::Box,
    store: gio::ListStore,
    filter_model: gtk::FilterListModel,
    scrolled: gtk::ScrolledWindow,
    content: gtk::Stack,
    empty: adw::StatusPage,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    /// Says that only a figure's transactions show.
    selection_banner: adw::Banner,
    actions: gio::SimpleActionGroup,
    add: Rc<AddButton>,
    /// The selection holds only securities accounts.
    only_depots: Cell<bool>,
    state: Rc<State>,
}

impl std::fmt::Debug for TransactionsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransactionsView").field("rows", &self.state.rows.borrow().len()).finish_non_exhaustive()
    }
}

impl TransactionsView {
    pub(crate) fn new(callbacks: TransactionsCallbacks) -> Rc<Self> {
        crate::style::ensure_loaded();
        let state = Rc::new(State {
            rows: RefCell::default(),
            collapsed: RefCell::default(),
            expanded: RefCell::default(),
            filter: RefCell::default(),
            matches: RefCell::default(),
            order: Cell::default(),
            settings: Cell::default(),
            callbacks,
            items: RefCell::default(),
            list_filter: OnceCell::new(),
            list_view: OnceCell::new(),
            selected: RefCell::default(),
            selection_mode: Cell::new(false),
            has_depots: Cell::new(false),
            selection_bar: OnceCell::new(),
        });

        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let weak = Rc::downgrade(&state);
        let filter = gtk::CustomFilter::new(move |item| {
            let Some(state) = weak.upgrade() else {
                return true;
            };
            let Some(boxed) = item.downcast_ref::<glib::BoxedAnyObject>() else {
                return false;
            };
            let row = boxed.borrow::<Row>();
            let visible =
                is_visible(&row, &state.filter.borrow(), state.matches.borrow().as_ref(), &state.collapsed.borrow());
            visible
        });
        let _ = state.list_filter.set(filter.downgrade());
        let filter_model = gtk::FilterListModel::new(Some(store.clone()), Some(filter));
        let selection_model = gtk::NoSelection::new(Some(filter_model.clone()));

        let list_view = gtk::ListView::builder()
            .model(&selection_model)
            .factory(&row_factory(&state))
            .single_click_activate(false)
            .margin_start(16)
            .margin_end(16)
            .margin_bottom(16)
            .css_classes(["boxed-list"])
            .build();
        let _ = state.list_view.set(list_view.downgrade());
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .child(&list_view)
            .build();
        let empty = adw::StatusPage::builder().icon_name("system-search-symbolic").vexpand(true).build();
        let content = gtk::Stack::new();
        content.add_named(&scrolled, Some("list"));
        content.add_named(&empty, Some("empty"));

        let search_entry = gtk::SearchEntry::builder()
            .placeholder_text(gettext("Search counterparty, purpose, IBAN, amount…"))
            .hexpand(true)
            .build();
        let search_bar = gtk::SearchBar::builder().child(&adw::Clamp::builder().child(&search_entry).build()).build();
        search_bar.connect_entry(&search_entry);

        let selection_banner = plain_text::banner("");
        selection_banner.set_button_label(Some(&gettext("Show _All")));
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let actions = gio::SimpleActionGroup::new();
        let weak = Rc::downgrade(&state);
        let add = AddButton::new(
            move || {
                if let Some(state) = weak.upgrade() {
                    (state.callbacks.on_create_requested)();
                }
            },
            Rc::clone(&state.callbacks.transfer_targets),
        );
        let view = Rc::new(TransactionsView {
            root,
            store,
            filter_model,
            scrolled,
            content,
            empty,
            search_bar,
            search_entry,
            selection_banner,
            actions,
            add,
            only_depots: Cell::new(false),
            state,
        });
        view.root.append(&view.selection_banner);
        let weak = Rc::downgrade(&view);
        view.selection_banner.connect_button_clicked(move |_| {
            if let Some(view) = weak.upgrade() {
                view.set_selection(None);
                (view.state.callbacks.on_selection_cleared)();
            }
        });
        view.build_toolbar();
        view.connect_search();
        view.root.append(&view.search_bar);
        view.root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        view.root.append(&view.content);
        view.build_selection_bar();
        view.root.insert_action_group("transactions", Some(&view.actions));
        view.connect_keys();
        let weak = Rc::downgrade(&view);
        view.filter_model.connect_items_changed(move |_, _, _, _| {
            if let Some(view) = weak.upgrade() {
                view.update_empty_state();
            }
        });
        view.update_empty_state();
        view
    }

    /// Whether the tab shows only securities accounts (which have no
    /// transactions): its empty page says where to look instead.
    pub(crate) fn set_only_depots(&self, only_depots: bool) {
        if self.only_depots.replace(only_depots) != only_depots {
            self.update_empty_state();
        }
    }

    /// Offers transfers from `sender` on the "+" button (see
    /// `crate::transfer_shortcut::sender_of`), or only "Add Transaction".
    pub(crate) fn set_transfer_sender(&self, sender: Option<u64>) {
        self.add.set_sender(sender);
    }

    /// The widget to put on the Transactions tab.
    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Shows `transactions` (newest first, see
    /// `Database::transactions_newest_first`), changing only the rows that
    /// differ from what is shown. `scroll_to_top` after a different
    /// account selection; the position is kept otherwise. Categories are
    /// the user's choices and what `analysis` found.
    pub(crate) fn update(
        &self,
        transactions: &[&Transaction],
        names: &RowNames,
        analysis: Option<&Analysis>,
        settings: Settings,
        scroll_to_top: bool,
    ) {
        // Rows show amounts in the number format; colours follow the CSS.
        // Their menus offer recording as purchases once there is a
        // securities account.
        let reformat = self.state.settings.replace(settings).number_format() != settings.number_format()
            || self.state.has_depots.replace(names.has_depots) != names.has_depots;
        let rows = {
            let old = self.state.rows.borrow();
            build_rows(transactions, self.state.order.get(), names, analysis, &rows_by_id(&old))
        };
        self.show_rows(rows, reformat);
        if scroll_to_top {
            self.scrolled.vadjustment().set_value(0.0);
        }
    }

    /// Replaces the shown rows by `rows`; only the range that differs,
    /// unless `everything` (e.g. the number format changed).
    fn show_rows(&self, rows: Vec<Row>, everything: bool) {
        let splice = {
            let old = self.state.rows.borrow();
            if everything {
                Some(Splice { position: 0, removed: old.len(), added: rows.len() })
            } else {
                changed_range(&old, &rows)
            }
        };
        let Some(Splice { position, removed, added }) = splice else {
            return;
        };
        let items: Vec<glib::BoxedAnyObject> =
            rows[position..position + added].iter().map(|row| glib::BoxedAnyObject::new(row.clone())).collect();
        let ids: HashSet<u64> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Transaction(row) => Some(row.id),
                _ => None,
            })
            .collect();
        self.state.expanded.borrow_mut().retain(|id| ids.contains(id));
        self.state.rows.replace(rows);
        if self.state.filter.borrow().is_active() {
            // New rows are judged by the new matches.
            self.state.matches.replace(Some(Matches::of(&self.state.rows.borrow(), &self.state.filter.borrow())));
        }
        self.store.splice(to_u32(position), to_u32(removed), &items);
        if self.state.filter.borrow().is_active() {
            // Headings elsewhere may have gained or lost their last match.
            self.state.refilter();
        } else {
            self.state.prune_selection();
        }
    }

    /// Shows only the transactions of `selection` (`None`: all again).
    pub(crate) fn set_selection(&self, selection: Option<TransactionSelection>) {
        match &selection {
            Some(selection) => {
                let n = selection.ids.len();
                let count = gettextrs::ngettext("{n} transaction", "{n} transactions", to_u32(n))
                    .replace("{n}", &n.to_string());
                // Translators: e.g. "Groceries · 28 Oct – 27 Nov · 34
                // transactions".
                self.selection_banner.set_title(
                    &gettext("{selection} · {count}")
                        .replace("{selection}", &selection.label)
                        .replace("{count}", &count),
                );
                self.selection_banner.set_revealed(true);
            }
            None => {
                self.selection_banner.set_revealed(false);
                self.selection_banner.set_title("");
            }
        }
        self.state.filter.borrow_mut().selection = selection.map(|selection| Rc::new(selection.ids));
        self.state.refilter();
    }

    /// Forgets everything shown (the database locked).
    pub(crate) fn clear(&self) {
        self.state.set_selection_mode(false);
        self.set_selection(None);
        self.search_bar.set_search_mode(false);
        self.search_entry.set_text("");
        self.state.filter.replace(RowFilter::default());
        self.state.matches.replace(None);
        for name in ["unreviewed", "pending"] {
            if let Some(action) = self.actions.lookup_action(name) {
                action.change_state(&false.to_variant());
            }
        }
        self.state.collapsed.borrow_mut().clear();
        self.state.expanded.borrow_mut().clear();
        self.state.rows.borrow_mut().clear();
        self.store.remove_all();
        for widgets in self.state.items.borrow().values() {
            widgets.blank();
        }
    }

    /// Opens the search bar and focuses it.
    pub(crate) fn start_search(&self) {
        self.search_bar.set_search_mode(true);
        self.search_entry.grab_focus();
    }

    fn update_empty_state(&self) {
        let empty = self.filter_model.n_items() == 0;
        if empty {
            if self.state.rows.borrow().is_empty() && self.only_depots.get() {
                self.empty.set_title(&gettext("No Transactions"));
                self.empty.set_plain_description(&gettext(
                    "Securities accounts have no transactions: purchases and sales appear on the paying account, and each securities account shows its own on its Holdings page.",
                ));
            } else if self.state.rows.borrow().is_empty() {
                self.empty.set_title(&gettext("No Transactions"));
                self.empty.set_plain_description(&gettext(
                    "Add one with the + button, import a statement file or synchronize with your bank.",
                ));
            } else {
                self.empty.set_title(&gettext("No Matching Transactions"));
                self.empty.set_plain_description(&gettext("Try a different search or filter."));
            }
        }
        self.content.set_visible_child_name(if empty { "empty" } else { "list" });
    }

    fn connect_search(self: &Rc<Self>) {
        let weak = Rc::downgrade(&self.state);
        self.search_entry.connect_search_changed(move |entry| {
            if let Some(state) = weak.upgrade() {
                state.filter.borrow_mut().set_search(&entry.text());
                state.refilter();
            }
        });
        let entry = self.search_entry.downgrade();
        self.search_bar.connect_search_mode_enabled_notify(move |bar| {
            if !bar.is_search_mode() {
                if let Some(entry) = entry.upgrade() {
                    entry.set_text("");
                }
            }
        });
    }

    /// The tab's keys wherever the focus is in it: Escape leaves the
    /// selection mode, and the selection's keys (see [`key_command`]) act
    /// on the selection also with the focus on the selection bar, the
    /// toolbar or a heading. A focused transaction row handles its keys
    /// first (see `ItemWidgets::connect_keys`); its expanded details, text
    /// fields and popovers keep theirs (see [`focus_keeps_keys`]).
    fn connect_keys(&self) {
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(&self.state);
        keys.connect_key_pressed(move |controller, key, _, modifiers| {
            let Some(state) = weak.upgrade() else { return glib::Propagation::Proceed };
            if key == gdk::Key::Escape && state.selection_mode.get() {
                state.set_selection_mode(false);
                return glib::Propagation::Stop;
            }
            let focus = controller.widget().and_then(|widget| widget.root()).and_then(|root| root.focus());
            if focus.is_some_and(|focus| focus_keeps_keys(&focus) || state.in_details(&focus)) {
                return glib::Propagation::Proceed;
            }
            let modifiers = modifiers & gtk::accelerator_get_default_mod_mask();
            let has_selection = !state.selected.borrow().is_empty();
            match key_command(key, modifiers, false, has_selection) {
                Some(command) if state.run_selection_command(command) => glib::Propagation::Stop,
                _ => glib::Propagation::Proceed,
            }
        });
        self.root.add_controller(keys);
    }

    fn build_toolbar(self: &Rc<Self>) {
        let toolbar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(4)
            .margin_start(16)
            .margin_end(16)
            .margin_top(8)
            .margin_bottom(4)
            .build();

        let search = gtk::ToggleButton::builder()
            .icon_name("system-search-symbolic")
            .tooltip_text(gettext("Search Transactions"))
            .build();
        search.add_css_class("flat");
        search.update_property(&[gtk::accessible::Property::Label(&gettext("Search Transactions"))]);
        search.bind_property("active", &self.search_bar, "search-mode-enabled").bidirectional().build();

        self.add_filter_actions();
        let show = gio::Menu::new();
        show.append(Some(&gettext("Only _Unreviewed")), Some("transactions.unreviewed"));
        show.append(Some(&gettext("Only _Pending")), Some("transactions.pending"));
        let order = gio::Menu::new();
        order.append(Some(&gettext("_Newest First")), Some("transactions.sort::newest"));
        order.append(Some(&gettext("_Oldest First")), Some("transactions.sort::oldest"));
        let menu = gio::Menu::new();
        menu.append_section(None, &show);
        menu.append_section(None, &order);
        let filters = gtk::MenuButton::builder()
            .icon_name("view-sort-descending-symbolic")
            .tooltip_text(gettext("Filter and Order"))
            .menu_model(&menu)
            .build();
        filters.add_css_class("flat");
        filters.update_property(&[gtk::accessible::Property::Label(&gettext("Filter and Order"))]);

        let collapse_all = gtk::Button::with_mnemonic(&gettext("_Collapse All"));
        collapse_all.add_css_class("flat");
        // Narrow windows ellipsize the two labels rather than grow.
        collapse_all.set_can_shrink(true);
        let weak = Rc::downgrade(&self.state);
        collapse_all.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                let months: Vec<MonthKey> = state
                    .rows
                    .borrow()
                    .iter()
                    .filter_map(|row| match row {
                        Row::Month(key) => Some(*key),
                        _ => None,
                    })
                    .collect();
                state.collapsed.borrow_mut().extend(months);
                state.update_chevrons();
                state.refilter();
            }
        });
        let expand_all = gtk::Button::with_mnemonic(&gettext("_Expand All"));
        expand_all.add_css_class("flat");
        expand_all.set_can_shrink(true);
        let weak = Rc::downgrade(&self.state);
        expand_all.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                state.collapsed.borrow_mut().clear();
                state.update_chevrons();
                state.refilter();
            }
        });

        let select = gtk::ToggleButton::builder()
            .icon_name("selection-mode-symbolic")
            .tooltip_text(gettext("Select Transactions"))
            .action_name("transactions.select-mode")
            .build();
        select.add_css_class("flat");
        select.update_property(&[gtk::accessible::Property::Label(&gettext("Select Transactions"))]);

        toolbar.append(&search);
        toolbar.append(&filters);
        toolbar.append(&collapse_all);
        toolbar.append(&expand_all);
        toolbar.append(&gtk::Box::builder().hexpand(true).build());
        toolbar.append(&select);
        toolbar.append(self.add.widget());
        self.root.append(&toolbar);
    }

    fn add_filter_actions(self: &Rc<Self>) {
        for (name, set) in [
            ("unreviewed", (|filter: &mut RowFilter, on| filter.unreviewed_only = on) as fn(&mut RowFilter, bool)),
            ("pending", |filter: &mut RowFilter, on| filter.pending_only = on),
        ] {
            let action = gio::SimpleAction::new_stateful(name, None, &false.to_variant());
            let weak = Rc::downgrade(&self.state);
            action.connect_change_state(move |action, value| {
                let (Some(state), Some(on)) = (weak.upgrade(), value.and_then(bool::from_variant)) else {
                    return;
                };
                action.set_state(&on.to_variant());
                set(&mut state.filter.borrow_mut(), on);
                state.refilter();
            });
            action.connect_activate(|action, _| {
                let on = action.state().and_then(|state| state.get::<bool>()).unwrap_or(false);
                action.change_state(&(!on).to_variant());
            });
            self.actions.add_action(&action);
        }

        let sort = gio::SimpleAction::new_stateful("sort", Some(glib::VariantTy::STRING), &"newest".to_variant());
        let weak = Rc::downgrade(self);
        sort.connect_activate(move |action, value| {
            let (Some(view), Some(value)) = (weak.upgrade(), value.and_then(String::from_variant)) else {
                return;
            };
            let order = if value == "oldest" { SortOrder::OldestFirst } else { SortOrder::NewestFirst };
            action.set_state(&value.to_variant());
            if view.state.order.replace(order) != order {
                let rows = reversed(&view.state.rows.borrow());
                view.show_rows(rows, false);
                view.scrolled.vadjustment().set_value(0.0);
            }
        });
        self.actions.add_action(&sort);
    }

    /// The selection bar at the bottom (count and batch edits) and the
    /// actions behind it and the "Select" button.
    fn build_selection_bar(self: &Rc<Self>) {
        let mode = gio::SimpleAction::new_stateful("select-mode", None, &false.to_variant());
        let weak = Rc::downgrade(&self.state);
        mode.connect_change_state(move |_, value| {
            if let (Some(state), Some(on)) = (weak.upgrade(), value.and_then(bool::from_variant)) {
                state.set_selection_mode(on);
            }
        });
        self.actions.add_action(&mode);

        let weak = Rc::downgrade(&self.state);
        let select_all = gio::SimpleAction::new("select-all", None);
        select_all.connect_activate(move |_, _| {
            if let Some(state) = weak.upgrade() {
                state.change_selection(|selection, rows, shown| selection.select_all(rows, shown));
            }
        });
        self.actions.add_action(&select_all);

        let mut batch_actions = Vec::new();
        for (name, edit) in BATCH_ACTIONS {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(&self.state);
            action.connect_activate(move |_, _| {
                if let Some(state) = weak.upgrade() {
                    state.batch(edit);
                }
            });
            self.actions.add_action(&action);
            batch_actions.push(action);
        }

        let count = gtk::Label::builder().ellipsize(gtk::pango::EllipsizeMode::End).build();
        count.add_css_class("heading");
        let reviewed = gtk::Button::builder()
            .label(gettext("Mark _Reviewed"))
            .use_underline(true)
            .can_shrink(true)
            .action_name("transactions.mark-reviewed")
            .build();
        let category = gtk::Button::builder()
            .label(gettext("C_ategory…"))
            .use_underline(true)
            .can_shrink(true)
            .action_name("transactions.categorise")
            .build();
        let menu = gio::Menu::new();
        menu.append(Some(&gettext("Mark as _Unreviewed")), Some("transactions.mark-unreviewed"));
        menu.append(Some(&gettext("_Mark as Recurring…")), Some("transactions.mark-recurring"));
        let transfers = gio::Menu::new();
        transfer_items(&transfers);
        menu.append_section(None, &transfers);
        menu.append(Some(&gettext("Select _All")), Some("transactions.select-all"));
        let delete = gio::Menu::new();
        delete.append(Some(&gettext("_Delete…")), Some("transactions.delete"));
        menu.append_section(None, &delete);
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(gettext("More Actions"))
            .menu_model(&menu)
            .build();
        more.update_property(&[gtk::accessible::Property::Label(&gettext("More Actions"))]);
        let bar = gtk::ActionBar::new();
        bar.pack_start(&count);
        bar.pack_end(&more);
        bar.pack_end(&category);
        bar.pack_end(&reviewed);
        self.root.append(&bar);
        let selection_bar = SelectionBar { bar, count, mode, batch_actions };
        selection_bar.update(&self.state);
        let _ = self.state.selection_bar.set(selection_bar);
    }
}

/// What shows the selection outside the rows.
struct SelectionBar {
    bar: gtk::ActionBar,
    /// "3 selected".
    count: gtk::Label,
    /// The "Select" button's action.
    mode: gio::SimpleAction,
    /// Enabled while something is selected.
    batch_actions: Vec<gio::SimpleAction>,
}

impl SelectionBar {
    fn update(&self, state: &State) {
        let on = state.selection_mode.get();
        let n = state.selected.borrow().len();
        self.bar.set_revealed(on);
        self.mode.set_state(&on.to_variant());
        self.count.set_label(&if n == 0 {
            gettext("Nothing selected")
        } else {
            ngettext("{n} selected", "{n} selected", to_u32(n)).replace("{n}", &n.to_string())
        });
        for action in &self.batch_actions {
            action.set_enabled(n > 0);
        }
    }
}

fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn chevron_icon_name(collapsed: bool) -> &'static str {
    if collapsed {
        "go-next-symbolic"
    } else {
        "go-down-symbolic"
    }
}

/// The factory of the list's rows: widgets per recycled list item, filled
/// in on bind.
fn row_factory(state: &Rc<State>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let weak = Rc::downgrade(state);
    factory.connect_setup(move |_, item| {
        let (Some(state), Some(item)) = (weak.upgrade(), item.downcast_ref::<gtk::ListItem>()) else {
            return;
        };
        // Every row's own click affordance (the month header's button, an
        // expander row's header) gives the feedback; the list item itself
        // is neither selectable nor activatable, and leaves the keyboard
        // focus to the row's own controls.
        item.set_selectable(false);
        item.set_activatable(false);
        item.set_focusable(false);
        let widgets = ItemWidgets::new(&state, item);
        item.set_child(Some(&widgets.stack));
        state.items.borrow_mut().insert(item.clone(), widgets);
    });
    let weak = Rc::downgrade(state);
    factory.connect_bind(move |_, item| {
        let (Some(state), Some(item)) = (weak.upgrade(), item.downcast_ref::<gtk::ListItem>()) else {
            return;
        };
        let Some(row) = item.item().and_downcast::<glib::BoxedAnyObject>().map(|boxed| boxed.borrow::<Row>().clone())
        else {
            return;
        };
        let widgets = state.items.borrow().get(item).cloned();
        if let Some(widgets) = widgets {
            widgets.bind(row, &state);
        }
    });
    let weak = Rc::downgrade(state);
    factory.connect_teardown(move |_, item| {
        if let (Some(state), Some(item)) = (weak.upgrade(), item.downcast_ref::<gtk::ListItem>()) {
            state.items.borrow_mut().remove(item);
        }
    });
    factory
}

/// The widgets of one list item: one of each row kind, the bound one shown.
struct ItemWidgets {
    /// The list item, for its position.
    item: glib::WeakRef<gtk::ListItem>,
    stack: gtk::Stack,
    month: gtk::Button,
    month_label: gtk::Label,
    chevron: gtk::Image,
    day: gtk::Label,
    transaction: adw::ExpanderRow,
    /// Shown in the selection mode.
    select: gtk::CheckButton,
    /// The accent-coloured dot of an unreviewed transaction.
    unreviewed: gtk::Box,
    category: gtk::Label,
    /// Shown before `category` for a transfer between the user's accounts.
    transfer_icon: gtk::Image,
    pending: gtk::Label,
    amount: gtk::Label,
    menu_button: gtk::MenuButton,
    /// The menu of this transaction alone.
    menu: gio::Menu,
    /// "Reviewed" in the row's menu.
    reviewed_action: gio::SimpleAction,
    /// "Transfer Between My Accounts" in the row's menu.
    transfer_action: gio::SimpleAction,
    /// The row menu's section with "Record as Securities Purchase/Sale…",
    /// and what it offers now.
    record_section: gio::Menu,
    record_kind: Cell<Option<RecordKind>>,
    /// The row menu's section with "Add Payee to Address Book…", filled
    /// each time the menu opens.
    payee_section: gio::Menu,
    details: RefCell<Vec<adw::ActionRow>>,
    /// The row currently shown.
    bound: RefCell<Option<Row>>,
}

impl ItemWidgets {
    fn new(state: &Rc<State>, item: &gtk::ListItem) -> Rc<Self> {
        let month_label = gtk::Label::builder().halign(gtk::Align::Start).hexpand(true).build();
        // Scrolling past a month boundary should be obvious at a glance.
        month_label.add_css_class("title-4");
        let chevron = gtk::Image::from_icon_name(chevron_icon_name(false));
        let month_inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .margin_start(8)
            .margin_end(8)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        month_inner.append(&month_label);
        month_inner.append(&chevron);
        let month = gtk::Button::builder().child(&month_inner).margin_top(12).margin_bottom(4).build();
        month.add_css_class("flat");
        month.add_css_class("kontofux-month-header");

        let day =
            gtk::Label::builder().halign(gtk::Align::Start).margin_start(4).margin_top(12).margin_bottom(2).build();
        day.add_css_class("caption-heading");
        day.add_css_class("dim-label");

        let transaction = plain_text::expander_row("", "");
        // The purpose in a paragraph; the expanded row has all of it.
        transaction.set_subtitle_lines(2);
        // A click on the row selects (see `connect`); the check box shows
        // and, from the keyboard, changes it.
        let select = gtk::CheckButton::builder().valign(gtk::Align::Center).can_target(false).visible(false).build();
        transaction.add_prefix(&select);
        // A slot of fixed width, so titles line up whether the dot shows.
        let unreviewed = gtk::Box::builder()
            .accessible_role(gtk::AccessibleRole::Img)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .tooltip_text(gettext("Unreviewed"))
            .build();
        unreviewed.add_css_class("kontofux-unreviewed-dot");
        unreviewed.update_property(&[gtk::accessible::Property::Label(&gettext("Unreviewed"))]);
        let dot_slot = gtk::Box::builder().width_request(8).valign(gtk::Align::Center).build();
        dot_slot.append(&unreviewed);
        transaction.add_prefix(&dot_slot);
        let category = gtk::Label::builder()
            .valign(gtk::Align::Center)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(18)
            .visible(false)
            .build();
        category.add_css_class("caption");
        let transfer_icon = gtk::Image::builder()
            .icon_name("transfer-symbolic")
            .valign(gtk::Align::Center)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .visible(false)
            .build();
        transfer_icon.add_css_class("dim-label");
        transaction.add_suffix(&transfer_icon);
        transaction.add_suffix(&category);
        let pending = gtk::Label::builder().label(gettext("Pending")).valign(gtk::Align::Center).visible(false).build();
        pending.add_css_class("caption");
        pending.add_css_class("dim-label");
        transaction.add_suffix(&pending);
        let amount = gtk::Label::builder().valign(gtk::Align::Center).build();
        amount.add_css_class("numeric");
        transaction.add_suffix(&amount);
        let menu = gio::Menu::new();
        let mark = gio::Menu::new();
        mark.append(Some(&gettext("_Reviewed")), Some("row.reviewed"));
        menu.append_section(None, &mark);
        let actions = gio::Menu::new();
        actions.append(Some(&gettext("_Edit Transaction…")), Some("row.edit"));
        actions.append(Some(&gettext("Change _Category…")), Some("row.category"));
        actions.append(Some(&gettext("_Mark as Recurring…")), Some("row.recurring"));
        actions.append(Some(&gettext("_Transfer Between My Accounts")), Some("row.transfer"));
        actions.append(Some(&gettext("_Delete Transaction")), Some("row.delete"));
        menu.append_section(None, &actions);
        let record_section = gio::Menu::new();
        menu.append_section(None, &record_section);
        let payee_section = gio::Menu::new();
        menu.append_section(None, &payee_section);
        let menu_button = crate::context_menu::attach(&transaction, menu.upcast_ref(), &gettext("Transaction Actions"));
        transaction.add_suffix(&menu_button);

        let stack = gtk::Stack::builder().hhomogeneous(false).vhomogeneous(false).build();
        stack.add_child(&month);
        stack.add_child(&day);
        stack.add_child(&transaction);

        let widgets = Rc::new(ItemWidgets {
            item: item.downgrade(),
            stack,
            month,
            month_label,
            chevron,
            day,
            transaction,
            select,
            unreviewed,
            category,
            transfer_icon,
            pending,
            amount,
            menu_button,
            menu,
            reviewed_action: gio::SimpleAction::new_stateful("reviewed", None, &false.to_variant()),
            transfer_action: gio::SimpleAction::new_stateful("transfer", None, &false.to_variant()),
            record_section,
            record_kind: Cell::new(None),
            payee_section,
            details: RefCell::default(),
            bound: RefCell::default(),
        });
        widgets.connect(state);
        widgets
    }

    /// The transaction currently shown, if a transaction row is.
    fn bound_transaction(&self) -> Option<u64> {
        match &*self.bound.borrow() {
            Some(Row::Transaction(row)) => Some(row.id),
            _ => None,
        }
    }

    /// Whether `widget` is (in) one of the expanded details.
    fn in_details(&self, widget: &gtk::Widget) -> bool {
        self.details.borrow().iter().any(|row| widget == row.upcast_ref::<gtk::Widget>() || widget.is_ancestor(row))
    }

    fn connect(self: &Rc<Self>, state: &Rc<State>) {
        let (this, shared) = (Rc::downgrade(self), Rc::downgrade(state));
        self.month.connect_clicked(move |_| {
            let (Some(this), Some(state)) = (this.upgrade(), shared.upgrade()) else {
                return;
            };
            let Some(Row::Month(key)) = this.bound.borrow().clone() else {
                return;
            };
            let collapse = !state.collapsed.borrow().contains(&key);
            this.chevron.set_icon_name(Some(chevron_icon_name(collapse)));
            state.set_collapsed(key, collapse);
        });

        let (this, shared) = (Rc::downgrade(self), Rc::downgrade(state));
        self.select.connect_toggled(move |button| {
            let (Some(this), Some(state)) = (this.upgrade(), shared.upgrade()) else {
                return;
            };
            // Showing the selection sets the shown value; only a change by
            // the user differs from it.
            let Some(id) = this.bound_transaction() else { return };
            let selected = button.is_active();
            if state.selected.borrow().contains(id) != selected {
                state.change_selection(|selection, _, _| selection.set(id, selected));
            }
        });

        self.connect_selection_clicks(state);
        self.connect_keys(state);

        let (this, shared) = (Rc::downgrade(self), Rc::downgrade(state));
        self.transaction.connect_expanded_notify(move |row| {
            let (Some(this), Some(state)) = (this.upgrade(), shared.upgrade()) else {
                return;
            };
            let Some(id) = this.bound_transaction() else {
                return;
            };
            if row.is_expanded() {
                state.expanded.borrow_mut().insert(id);
            } else {
                state.expanded.borrow_mut().remove(&id);
            }
            this.show_expansion(id, &state);
        });

        // The menu of one of several selected transactions is the
        // selection's (see `selection_menu`), chosen each time it opens;
        // the single transaction's actions follow.
        let (this, shared) = (Rc::downgrade(self), Rc::downgrade(state));
        self.menu_button.set_create_popup_func(move |button| {
            let (Some(this), Some(state)) = (this.upgrade(), shared.upgrade()) else {
                return;
            };
            let selected = this.bound_transaction().and_then(|id| {
                let selection = state.selected.borrow();
                selection.menu_acts_on_selection(id).then(|| selection.len())
            });
            match selected {
                Some(n) => button.set_menu_model(Some(&selection_menu(n))),
                None => {
                    this.offer_payee(&state);
                    if button.menu_model().as_ref() != Some(this.menu.upcast_ref()) {
                        button.set_menu_model(Some(&this.menu));
                    }
                }
            }
        });

        let actions = gio::SimpleActionGroup::new();
        type Request = fn(&TransactionsCallbacks, u64);
        let requests: [(&str, Request); 6] = [
            ("edit", |callbacks, id| (callbacks.on_edit_requested)(id)),
            ("category", |callbacks, id| (callbacks.on_category_requested)(id)),
            ("recurring", |callbacks, id| (callbacks.on_recurring_requested)(id)),
            ("delete", |callbacks, id| (callbacks.on_delete_requested)(id)),
            ("record-depot", |callbacks, id| (callbacks.on_depot_record_requested)(id)),
            ("save-payee", |callbacks, id| (callbacks.on_save_payee_requested)(id)),
        ];
        for (name, request) in requests {
            let action = gio::SimpleAction::new(name, None);
            let (this, shared) = (Rc::downgrade(self), Rc::downgrade(state));
            action.connect_activate(move |_, _| {
                let (Some(this), Some(state)) = (this.upgrade(), shared.upgrade()) else {
                    return;
                };
                if let Some(id) = this.bound_transaction() {
                    request(&state.callbacks, id);
                }
            });
            actions.add_action(&action);
        }
        // Binding sets the state without this handler; activating the menu
        // item toggles it through here.
        let (this, shared) = (Rc::downgrade(self), Rc::downgrade(state));
        self.reviewed_action.connect_change_state(move |_, value| {
            let (Some(this), Some(state), Some(reviewed)) =
                (this.upgrade(), shared.upgrade(), value.and_then(bool::from_variant))
            else {
                return;
            };
            if let Some(id) = this.bound_transaction() {
                (state.callbacks.on_reviewed_changed)(id, reviewed);
            }
        });
        actions.add_action(&self.reviewed_action);
        let (this, shared) = (Rc::downgrade(self), Rc::downgrade(state));
        self.transfer_action.connect_change_state(move |_, value| {
            let (Some(this), Some(state), Some(transfer)) =
                (this.upgrade(), shared.upgrade(), value.and_then(bool::from_variant))
            else {
                return;
            };
            if let Some(id) = this.bound_transaction() {
                (state.callbacks.on_transfer_changed)(id, transfer);
            }
        });
        actions.add_action(&self.transfer_action);
        self.transaction.insert_action_group("row", Some(&actions));
    }

    /// Offers "Add Payee to Address Book…" in the row's menu if the
    /// transaction's payee could be added now.
    fn offer_payee(&self, state: &State) {
        let offered = self.bound_transaction().is_some_and(|id| (state.callbacks.offers_payee)(id));
        if offered != (self.payee_section.n_items() > 0) {
            self.payee_section.remove_all();
            if offered {
                self.payee_section.append(Some(&gettext("Add Payee to _Address Book…")), Some("row.save-payee"));
            }
        }
    }

    /// Ctrl+click (or Alt+click) toggles the row's selection, Shift+click
    /// selects a range (Ctrl+Shift+click adds it), and in the selection
    /// mode a plain click or tap toggles. Caught before the row expands;
    /// the menu button and the expanded details keep their own clicks.
    fn connect_selection_clicks(self: &Rc<Self>, state: &Rc<State>) {
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (this, shared) = (Rc::downgrade(self), Rc::downgrade(state));
        click.connect_pressed(move |gesture, _, x, y| {
            let (Some(this), Some(state)) = (this.upgrade(), shared.upgrade()) else {
                return;
            };
            let Some(id) = this.bound_transaction() else { return };
            let modifiers = gesture.current_event_state();
            let toggle = modifiers.intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK);
            let range = modifiers.contains(gdk::ModifierType::SHIFT_MASK);
            if !(toggle || range || state.selection_mode.get()) {
                return;
            }
            if let Some(target) = this.transaction.pick(x, y, gtk::PickFlags::DEFAULT) {
                let menu: &gtk::Widget = this.menu_button.upcast_ref();
                if &target == menu || target.is_ancestor(menu) || this.in_details(&target) {
                    return;
                }
            }
            gesture.set_state(gtk::EventSequenceState::Claimed);
            if range {
                state.change_selection(|selection, rows, shown| selection.extend_to(rows, shown, None, id, toggle));
            } else {
                state.change_selection(|selection, _, _| selection.toggle(id));
            }
            // Claiming the click keeps the row from taking the focus, as
            // any click on a list item does: without it, the selection's
            // keys (Ctrl+M, Delete, Shift+Up/Down) would go wherever the
            // focus was before, e.g. the view switcher.
            this.focus_row();
        });
        self.transaction.add_controller(click);
    }

    /// The selection's keys on a transaction row (outside its details):
    /// Ctrl+Space toggles it, Shift+Up/Down extend the selection to the
    /// next row, Ctrl+A selects every shown row, Ctrl+M marks it (or the
    /// selection) reviewed or unreviewed, Delete deletes it (or the
    /// selection, after asking); see [`key_command`]. Caught before the
    /// row's own list sees them.
    fn connect_keys(self: &Rc<Self>, state: &Rc<State>) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (this, shared) = (Rc::downgrade(self), Rc::downgrade(state));
        keys.connect_key_pressed(move |controller, key, _, modifiers| {
            let (Some(this), Some(state)) = (this.upgrade(), shared.upgrade()) else {
                return glib::Propagation::Proceed;
            };
            let Some(row) = this.bound.borrow().clone() else { return glib::Propagation::Proceed };
            let Row::Transaction(row) = row else { return glib::Propagation::Proceed };
            let focus = controller.widget().and_then(|widget| widget.root()).and_then(|root| root.focus());
            if focus.is_some_and(|focus| focus_keeps_keys(&focus) || this.in_details(&focus)) {
                return glib::Propagation::Proceed;
            }
            let modifiers = modifiers & gtk::accelerator_get_default_mod_mask();
            let has_selection = !state.selected.borrow().is_empty();
            let Some(command) = key_command(key, modifiers, true, has_selection) else {
                return glib::Propagation::Proceed;
            };
            match command {
                KeyCommand::ToggleRow => state.change_selection(|selection, _, _| selection.toggle(row.id)),
                KeyCommand::Extend { forward } => this.extend_to_neighbour(&state, row.id, forward),
                KeyCommand::MarkRow => (state.callbacks.on_reviewed_changed)(row.id, !row.reviewed),
                KeyCommand::DeleteRow => (state.callbacks.on_delete_requested)(row.id),
                KeyCommand::SelectAll | KeyCommand::MarkSelection | KeyCommand::DeleteSelection => {
                    state.run_selection_command(command);
                }
            }
            glib::Propagation::Stop
        });
        self.transaction.add_controller(keys);
    }

    /// Shift+Up/Down: extends the selection from its anchor (or this row)
    /// to the next shown transaction and moves the focus there.
    fn extend_to_neighbour(&self, state: &State, id: u64, forward: bool) {
        let Some(next) = state.with_shown(|rows, shown| neighbour(rows, shown, id, forward)) else { return };
        state.change_selection(|selection, rows, shown| selection.extend_to(rows, shown, Some(id), next, false));
        if let Some(position) = self.item.upgrade().map(|item| item.position()) {
            state.focus_transaction(next, position, forward);
        }
    }

    /// Gives this row the keyboard focus.
    fn focus_row(&self) {
        if !self.transaction.grab_focus() {
            self.transaction.child_focus(gtk::DirectionType::TabForward);
        }
    }

    fn bind(&self, row: Row, state: &State) {
        self.bound.replace(Some(row.clone()));
        match row {
            Row::Month((year, month)) => {
                self.month_label.set_label(&dates::format_month(year, month));
                let collapsed = state.collapsed.borrow().contains(&(year, month));
                self.chevron.set_icon_name(Some(chevron_icon_name(collapsed)));
                self.stack.set_visible_child(&self.month);
            }
            Row::Day(date) => {
                self.day.set_label(&dates::format_long_date(date));
                self.stack.set_visible_child(&self.day);
            }
            Row::Transaction(row) => {
                self.clear_details();
                self.transaction.set_title(&row.counterparty);
                self.transaction.set_subtitle(&purpose_text::purpose_summary(&row.purpose));
                let settings = state.settings.get();
                self.amount.set_label(&format!(
                    "{} {}",
                    settings.format_money(row.amount),
                    i18n::currency_symbol(row.amount.currency().as_str())
                ));
                style::mark_negative(&self.amount, row.amount.is_negative());
                show_category(&self.category, &self.transfer_icon, row.category.as_ref(), row.transfer.as_ref());
                self.transfer_action.set_state(&row.transfer.is_some().to_variant());
                let record = record_kind(state.has_depots.get(), row.amount, row.transfer.as_ref());
                if self.record_kind.replace(record) != record {
                    self.record_section.remove_all();
                    if let Some(record) = record {
                        self.record_section.append(Some(&record_label(record)), Some("row.record-depot"));
                    }
                }
                let provisional = provisional_label(row.status);
                self.pending.set_visible(provisional.is_some());
                self.pending.set_label(provisional.as_deref().unwrap_or_default());
                set_class(&self.transaction, "kontofux-pending-transaction", provisional.is_some());
                self.unreviewed.set_visible(!row.reviewed);
                self.reviewed_action.set_state(&row.reviewed.to_variant());
                self.transaction
                    .update_property(&[gtk::accessible::Property::Description(&row_states(row.reviewed, row.status))]);
                // Translators: the check box selecting a transaction, e.g.
                // "Select “REWE Markt”".
                let select = gettext("Select “{name}”").replace("{name}", &row.counterparty);
                self.select.update_property(&[gtk::accessible::Property::Label(&select)]);
                let expanded = state.expanded.borrow().contains(&row.id);
                self.transaction.set_expanded(expanded);
                self.show_expansion(row.id, state);
                self.show_selection(state);
                self.stack.set_visible_child(&self.transaction);
            }
        }
    }

    /// Shows whether the bound transaction is selected: the check box (in
    /// the selection mode), a tint and the accessible state.
    fn show_selection(&self, state: &State) {
        let Some(id) = self.bound_transaction() else { return };
        let selecting = state.selection_mode.get();
        let selected = state.selected.borrow().contains(id);
        self.select.set_visible(selecting);
        self.select.set_active(selected);
        set_class(&self.transaction, "kontofux-selected-transaction", selected);
        self.transaction.update_state(&[gtk::accessible::State::Selected(selecting.then_some(selected))]);
    }

    /// Marks the row as expanded or not and, the first time it is
    /// expanded, adds its details.
    fn show_expansion(&self, id: u64, state: &State) {
        let expanded = self.transaction.is_expanded();
        // A persistent marker, not the row's transient `:hover` state.
        set_class(&self.transaction, "kontofux-expanded-transaction", expanded);
        if !expanded || !self.details.borrow().is_empty() {
            return;
        }
        let (purpose, category, transfer, recurring) = match &*self.bound.borrow() {
            Some(Row::Transaction(row)) => {
                (purpose_detail_row(&row.purpose), row.category.clone(), row.transfer.clone(), row.recurring)
            }
            _ => (None, None, None, None),
        };
        let recurring = recurring.map(crate::report_text::series_membership);
        let mut rows: Vec<adw::ActionRow> = purpose.into_iter().collect();
        rows.extend([
            category_detail_row(category.as_ref()),
            transfer_detail_row(transfer.as_ref()),
            recurring_detail_row(recurring.as_deref()),
        ]);
        rows.extend((state.callbacks.details)(id).iter().map(|(label, value)| detail_row(label, value)));
        for row in &rows {
            self.transaction.add_row(row);
        }
        self.details.replace(rows);
    }

    /// Removes every text a recycled item may still hold.
    fn blank(&self) {
        self.bound.replace(None);
        self.clear_details();
        self.transaction.set_title("");
        self.transaction.set_subtitle("");
        self.amount.set_label("");
        self.category.set_label("");
        self.transfer_icon.set_visible(false);
        self.month_label.set_label("");
        self.day.set_label("");
        // The check box's name holds the counterparty.
        self.select.reset_property(gtk::AccessibleProperty::Label);
    }

    fn clear_details(&self) {
        for row in self.details.take() {
            self.transaction.remove(&row);
        }
    }
}

/// Adds or removes the style class `name`.
fn set_class(widget: &impl IsA<gtk::Widget>, name: &str, on: bool) {
    if on {
        widget.add_css_class(name);
    } else {
        widget.remove_css_class(name);
    }
}

/// What a transaction row says beyond its texts, for screen readers (the
/// dot and the stripes are only seen).
fn row_states(reviewed: bool, status: BookingStatus) -> String {
    let mut states = Vec::new();
    if !reviewed {
        states.push(gettext("Unreviewed"));
    }
    states.extend(provisional_label(status));
    // Translators: separates states of a transaction, e.g. "Unreviewed,
    // Pending".
    states.join(&gettext(", "))
}

/// What a row says about an entry the bank hasn't booked yet; `None` for a
/// booked one.
fn provisional_label(status: BookingStatus) -> Option<String> {
    match status {
        BookingStatus::Booked => None,
        BookingStatus::Pending => Some(gettext("Pending")),
        // Translators: a transaction the bank has on its books for a later
        // date (not booked yet), shown like "Pending".
        BookingStatus::Future => Some(pgettext("transaction status", "Future")),
    }
}

/// Why a category applies, in words; `None` for the user's own choice.
fn source_text(source: CategorySource) -> Option<String> {
    match source {
        CategorySource::Manual => None,
        CategorySource::Automatic => Some(gettext("Categorised automatically")),
        CategorySource::Rule => Some(gettext("Categorised by your rule")),
        CategorySource::OwnTransfer => Some(gettext("A transfer between your accounts")),
    }
}

/// Shows a transaction's category on its row, dimmed when automatic; a
/// transfer between the user's accounts shows its other account instead,
/// with `icon`.
fn show_category(
    label: &gtk::Label,
    icon: &gtk::Image,
    category: Option<&CategoryLabel>,
    transfer: Option<&TransferLabel>,
) {
    icon.set_visible(transfer.is_some());
    if let Some(transfer) = transfer {
        label.set_label(&crate::report_text::transfer_text(transfer.account.as_deref(), transfer.incoming));
        label.set_visible(true);
        label.add_css_class("dim-label");
        let found = crate::report_text::transfer_found_text(transfer.found);
        label.set_tooltip_text(Some(&found));
        icon.set_tooltip_text(Some(&found));
        return;
    }
    let Some(category) = category else {
        label.set_visible(false);
        label.set_label("");
        return;
    };
    label.set_label(&category.name);
    label.set_visible(true);
    let automatic = source_text(category.source);
    if automatic.is_some() {
        label.add_css_class("dim-label");
    } else {
        label.remove_css_class("dim-label");
    }
    label.set_tooltip_text(automatic.as_deref());
}

/// The category row of a transaction's details, with "Change…".
fn category_detail_row(category: Option<&CategoryLabel>) -> adw::ActionRow {
    let value = match category {
        None => gettext("Without category"),
        Some(category) => match category.source {
            CategorySource::Manual => category.name.to_string(),
            // Translators: a category chosen by Kontofux, e.g. "Groceries
            // (automatic)".
            _ => gettext("{category} (automatic)").replace("{category}", &category.name),
        },
    };
    let row = detail_row(&gettext("Category"), &value);
    if let Some(source) = category.and_then(|category| source_text(category.source)) {
        row.set_subtitle(&source);
    }
    let change = gtk::Button::builder()
        .label(gettext("C_hange…"))
        .use_underline(true)
        .valign(gtk::Align::Center)
        .action_name("row.category")
        .build();
    row.add_suffix(&change);
    row
}

/// The transfer row of a transaction's details: its other account and how
/// Kontofux knows (`None`: no transfer), with a button saying the
/// opposite.
fn transfer_detail_row(transfer: Option<&TransferLabel>) -> adw::ActionRow {
    let value = transfer.map_or_else(
        || gettext("No"),
        |transfer| crate::report_text::transfer_text(transfer.account.as_deref(), transfer.incoming),
    );
    let row = detail_row(&gettext("Transfer Between Your Accounts"), &value);
    if let Some(transfer) = transfer {
        row.set_subtitle(&crate::report_text::transfer_found_text(transfer.found));
    }
    let (label, name) = if transfer.is_some() {
        (gettext("_Not a Transfer"), gettext("Not a Transfer Between My Accounts"))
    } else {
        (gettext("Mark as _Transfer"), gettext("Mark as Transfer Between My Accounts"))
    };
    let button = gtk::Button::builder()
        .label(label)
        .use_underline(true)
        .valign(gtk::Align::Center)
        .action_name("row.transfer")
        .build();
    button.update_property(&[gtk::accessible::Property::Label(&name)]);
    row.add_suffix(&button);
    row
}

/// The recurring payment row of a transaction's details: the series it
/// belongs to (`None`: none), with "Mark…" or "Edit…".
fn recurring_detail_row(series: Option<&str>) -> adw::ActionRow {
    let value = series.map_or_else(|| gettext("No"), str::to_owned);
    let row = detail_row(&gettext("Recurring Payment"), &value);
    let (label, name) = if series.is_some() {
        (gettext("Ed_it…"), gettext("Edit Recurring Payment…"))
    } else {
        (gettext("_Mark…"), gettext("Mark as Recurring…"))
    };
    let button = gtk::Button::builder()
        .label(label)
        .use_underline(true)
        .valign(gtk::Align::Center)
        .action_name("row.recurring")
        .build();
    button.update_property(&[gtk::accessible::Property::Label(&name)]);
    row.add_suffix(&button);
    row
}

/// A "label: value" row for a transaction's expanded detail area. The value
/// is selectable so the user can copy e.g. an IBAN or a mandate reference
/// out of it.
/// The purpose row of a transaction's details: the bank's text in its
/// lines (see [`purpose_text::purpose_lines`]), selectable; `None` without
/// a purpose.
fn purpose_detail_row(purpose: &str) -> Option<adw::ActionRow> {
    let lines = purpose_text::purpose_lines(purpose);
    if lines.is_empty() {
        return None;
    }
    let row = plain_text::action_row(&gettext("Purpose"), &lines.join("\n"));
    row.add_css_class("property");
    row.set_subtitle_selectable(true);
    Some(row)
}

fn detail_row(label: &str, value: &str) -> adw::ActionRow {
    let row = plain_text::action_row(label, "");

    let value_label = gtk::Label::builder().label(value).valign(gtk::Align::Center).selectable(true).build();
    value_label.add_css_class("dim-label");
    row.add_suffix(&value_label);

    row
}

/// Every field on `tx` worth showing beyond what the collapsed row already
/// shows (counterparty, purpose, amount, currency), as (translated label,
/// display value) pairs — only for fields that actually have a value, so
/// an expanded transaction with few optional fields set doesn't show a wall
/// of empty rows. `provenance` is deliberately excluded: it's import
/// bookkeeping (dedup keys), not data about the transaction itself.
pub(crate) fn transaction_details(tx: &kontofux_core::Transaction) -> Vec<(String, String)> {
    let mut details = vec![
        (gettext("Booking Date"), dates::format_date(tx.booking_date)),
        (gettext("Status"), provisional_label(tx.status).unwrap_or_else(|| gettext("Booked"))),
        (gettext("Reviewed"), if tx.checkmark { gettext("Yes") } else { gettext("No") }),
    ];

    if let Some(value_date) = tx.value_date {
        details.push((gettext("Value Date"), dates::format_date(value_date)));
    }
    if let Some(iban) = &tx.counterparty_iban {
        details.push((gettext("Counterparty IBAN"), iban.clone()));
    }
    if let Some(bic) = &tx.counterparty_bic {
        details.push((gettext("Counterparty BIC"), bic.clone()));
    }
    if let Some(comment) = &tx.comment {
        details.push((gettext("Comment"), comment.clone()));
    }
    if let Some(v) = &tx.mandate_reference {
        details.push((gettext("Mandate Reference"), v.clone()));
    }
    if let Some(v) = &tx.creditor_id {
        details.push((gettext("Creditor ID"), v.clone()));
    }
    if let Some(v) = &tx.end_to_end_reference {
        details.push((gettext("End-to-End Reference"), v.clone()));
    }
    if let Some(v) = &tx.customer_reference {
        details.push((gettext("Customer Reference"), v.clone()));
    }
    if let Some(v) = &tx.purpose_code {
        details.push((gettext("Purpose Code"), v.clone()));
    }
    if let Some(v) = &tx.transaction_code {
        details.push((gettext("Transaction Code"), v.clone()));
    }
    if let Some(v) = &tx.booking_key {
        details.push((gettext("Booking Key"), v.clone()));
    }
    if let Some(v) = &tx.booking_text {
        details.push((gettext("Booking Text"), v.clone()));
    }
    if let Some(v) = &tx.text_key_extension {
        details.push((gettext("Text Key Extension"), v.clone()));
    }
    if let Some(v) = &tx.primanota_number {
        details.push((gettext("Primanota Number"), v.clone()));
    }
    if let Some(v) = &tx.batch_reference {
        details.push((gettext("Batch Reference"), v.clone()));
    }
    if let Some(v) = &tx.return_reason {
        details.push((gettext("Return Reason"), v.clone()));
    }

    details
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: gdk::ModifierType = gdk::ModifierType::CONTROL_MASK;
    const SHIFT: gdk::ModifierType = gdk::ModifierType::SHIFT_MASK;
    const NONE: gdk::ModifierType = gdk::ModifierType::empty();

    #[test]
    fn a_provisional_entry_says_what_the_bank_announced() {
        assert_eq!(row_states(true, BookingStatus::Booked), "");
        assert_eq!(row_states(false, BookingStatus::Pending), "Unreviewed, Pending");
        assert_eq!(row_states(true, BookingStatus::Future), "Future");
        let future = Transaction { status: BookingStatus::Future, ..Transaction::default() };
        let status = transaction_details(&future).into_iter().find(|(label, _)| label == "Status").map(|(_, v)| v);
        assert_eq!(status.as_deref(), Some("Future"));
    }

    #[test]
    fn the_selection_keys_act_on_the_selection_wherever_the_focus_is() {
        // Selecting by a click doesn't need to leave the focus on a row:
        // the bar's buttons, the toolbar or a heading may have it.
        for on_row in [true, false] {
            assert_eq!(key_command(gdk::Key::m, CTRL, on_row, true), Some(KeyCommand::MarkSelection));
            assert_eq!(key_command(gdk::Key::M, CTRL, on_row, true), Some(KeyCommand::MarkSelection));
            assert_eq!(key_command(gdk::Key::Delete, NONE, on_row, true), Some(KeyCommand::DeleteSelection));
            assert_eq!(key_command(gdk::Key::KP_Delete, NONE, on_row, true), Some(KeyCommand::DeleteSelection));
            assert_eq!(key_command(gdk::Key::a, CTRL, on_row, false), Some(KeyCommand::SelectAll));
        }
    }

    #[test]
    fn without_a_selection_the_keys_act_on_the_focused_row_only() {
        assert_eq!(key_command(gdk::Key::m, CTRL, true, false), Some(KeyCommand::MarkRow));
        assert_eq!(key_command(gdk::Key::Delete, NONE, true, false), Some(KeyCommand::DeleteRow));
        assert_eq!(key_command(gdk::Key::m, CTRL, false, false), None, "no row, nothing selected");
        assert_eq!(key_command(gdk::Key::Delete, NONE, false, false), None, "never deletes off a row");
    }

    #[test]
    fn toggling_and_extending_need_a_row() {
        assert_eq!(key_command(gdk::Key::space, CTRL, true, true), Some(KeyCommand::ToggleRow));
        assert_eq!(key_command(gdk::Key::Down, SHIFT, true, false), Some(KeyCommand::Extend { forward: true }));
        assert_eq!(key_command(gdk::Key::Up, SHIFT, true, true), Some(KeyCommand::Extend { forward: false }));
        assert_eq!(key_command(gdk::Key::space, CTRL, false, true), None);
        assert_eq!(key_command(gdk::Key::Down, SHIFT, false, true), None);
    }

    #[test]
    fn other_modifiers_leave_the_keys_alone() {
        assert_eq!(key_command(gdk::Key::m, NONE, true, true), None, "typing an m");
        assert_eq!(key_command(gdk::Key::m, CTRL | SHIFT, true, true), None);
        assert_eq!(key_command(gdk::Key::Delete, SHIFT, true, true), None);
        assert_eq!(key_command(gdk::Key::Delete, CTRL, false, true), None);
        assert_eq!(key_command(gdk::Key::Escape, NONE, true, true), None, "the tab's own key");
    }

    /// The action names of `menu`'s items, section by section, and the
    /// sections' labels.
    fn menu_actions(menu: &gio::MenuModel) -> (Vec<String>, Vec<String>) {
        let (mut actions, mut labels) = (Vec::new(), Vec::new());
        for i in 0..menu.n_items() {
            if let Some(section) = menu.item_link(i, gio::MENU_LINK_SECTION) {
                let label = menu.item_attribute_value(i, gio::MENU_ATTRIBUTE_LABEL, None);
                labels.extend(label.and_then(|label| label.get::<String>()));
                let (inner, _) = menu_actions(&section);
                actions.extend(inner);
            }
            let action = menu.item_attribute_value(i, gio::MENU_ATTRIBUTE_ACTION, None);
            actions.extend(action.and_then(|action| action.get::<String>()));
        }
        (actions, labels)
    }

    #[test]
    fn the_menu_of_a_selected_transaction_edits_the_whole_selection() {
        let (actions, labels) = menu_actions(selection_menu(3).upcast_ref());
        assert_eq!(labels, ["3 Selected Transactions"], "says what it acts on");
        let batch: Vec<String> = BATCH_ACTIONS.iter().map(|(name, _)| format!("transactions.{name}")).collect();
        for action in &actions {
            assert!(batch.contains(action) || action == "row.edit", "{action} acts on one transaction");
        }
        for action in &batch {
            assert!(actions.contains(action), "{action} is missing");
        }
    }

    #[test]
    fn selection_commands_need_no_row_and_row_commands_do() {
        let needs_row = |command| {
            !matches!(command, KeyCommand::SelectAll | KeyCommand::MarkSelection | KeyCommand::DeleteSelection)
        };
        // Whatever the keys give off a row, the tab can run.
        for key in [gdk::Key::a, gdk::Key::m, gdk::Key::Delete, gdk::Key::space, gdk::Key::Up] {
            for modifiers in [NONE, CTRL, SHIFT] {
                for has_selection in [true, false] {
                    if let Some(command) = key_command(key, modifiers, false, has_selection) {
                        assert!(!needs_row(command), "{command:?}");
                    }
                }
            }
        }
    }
}
