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
// `kontofux_app::row_list` (the rows, filters and what changes on screen, over
// `kontofux_app::transaction_rows`), shown through `crate::row_model`, which
// makes list items only for the rows on screen. A change replaces only the
// rows it touched (the window says which, see `kontofux_app::change::Touched`),
// so the scroll position, collapsed months and expanded transactions
// survive every edit, import or sync.
//
// The list has three kinds of rows in one flat `GListModel` (a heading per
// month, a heading per day, then that day's transactions), each a small
// fixed shape that `GtkListView` estimates well (one row per day with all
// its transactions made scrolling jump). Widgets are built once per
// recycled list item, when it shows its first row, and only filled in on
// `bind` from then on; when the list gets new rows, the items below the
// screen get theirs over the next frames (`crate::first_screen`), an item
// GTK asks for at any other time at once.
// The details of an expanded transaction are looked up in the database by
// id when it is expanded.
//
// The rows read as a table: payee and purpose take the room the others
// leave, category, amount, menu button and arrow sit in columns of the same
// width in every row (`kontofux_app::row_columns`), kept where a row has nothing
// to show in one. In a narrow list the category is under the amount, and
// with large text in the narrowest windows the menu button too. The details
// of an expanded row wrap, so that they never widen the list.
//
// An unreviewed transaction has a small dot in the accent colour, a pending
// one faint stripes and "Pending" under its amount. A transfer between the
// user's accounts shows a transfer icon and its other account ("To
// “Tagesgeld”") instead of its category; its menu and details mark it as one or not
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
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gdk, gio, glib};
use kontofux_core::reports::Analysis;
use kontofux_core::{Database, Settings, Transaction};

use crate::detail_row::detail_row;
use crate::first_screen;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::row_model::RowModel;
use crate::row_stack::RowStack;
use crate::side_by_side::side_by_side;
use crate::style;
use crate::transfer_shortcut::{AddButton, TargetsSource};
use crate::widgets::set_tooltip_of_new;
use kontofux_app::add_button::AddOptions;
use kontofux_app::bank_details::Section;
use kontofux_app::dates;
use kontofux_app::depot_payments::{record_kind, record_label, RecordKind};
use kontofux_app::detail_row::DetailTexts;
use kontofux_app::row_columns::{self, Columns, WidthClass};
use kontofux_app::row_list::{CatchUp, RowList, SearchTexts, Splice};
use kontofux_app::search_text::SharedName;
use kontofux_app::search_warmup::{self, Job, RowsState, SearchWarmup, Steps};
use kontofux_app::transaction_details::TransactionDetails;
use kontofux_app::transaction_rows::{
    neighbour, row_subtitle, row_title, source_text, CategoryLabel, CategorySource, CategoryText, DayHeading, MonthKey,
    Row, RowFilter, RowLabels, RowNames, RowSelection, SortOrder, TransactionRow, TransferLabel,
};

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
    /// Whether the transaction belongs to the recurring payment it was
    /// suggested for.
    pub(crate) on_suggestion_answered: Box<dyn Fn(u64, bool)>,
    /// "Transfer Between My Accounts" in a row's menu or details set the
    /// given value.
    pub(crate) on_transfer_changed: Box<dyn Fn(u64, bool)>,
    /// "Record as Securities Purchase/Sale…" in a row's menu.
    pub(crate) on_depot_record_requested: Box<dyn Fn(u64)>,
    /// "Return…" in the details of a direct debit.
    pub(crate) on_return_debit_requested: Box<dyn Fn(u64)>,
    /// Whether a row's menu offers "Add Payee to Address Book…" for the
    /// transaction, asked each time the menu opens.
    pub(crate) offers_payee: Box<dyn Fn(u64) -> bool>,
    /// "Add Payee to Address Book…" in a row's menu.
    pub(crate) on_save_payee_requested: Box<dyn Fn(u64)>,
    /// The user stopped showing only a figure's transactions.
    pub(crate) on_selection_cleared: Box<dyn Fn()>,
    /// What a transaction shows that was expanded.
    pub(crate) details: Box<dyn Fn(u64) -> TransactionDetails>,
}

/// The transactions behind a figure of the Reports tab, to show alone.
#[derive(Debug, Clone)]
pub(crate) struct TransactionSelection {
    /// What they are, e.g. "Groceries · 28 Oct – 27 Nov".
    pub(crate) label: String,
    pub(crate) ids: HashSet<u64>,
}

/// What the Transactions tab shows, read from the session when it catches
/// up (see [`TransactionsView::catch_up`]).
pub(crate) struct Source<'a> {
    pub(crate) database: &'a Database,
    /// The selected accounts; `None` for all.
    pub(crate) account_ids: Option<&'a [u64]>,
    pub(crate) analysis: Option<&'a Arc<Analysis>>,
    pub(crate) settings: Settings,
}

impl Source<'_> {
    fn analysis(&self) -> Option<&Analysis> {
        self.analysis.map(|analysis| &**analysis)
    }
}

/// A reload waiting for the search texts of its new rows to be built on a
/// worker thread (see `kontofux_app::search_warmup`): what it shows once they are.
struct DeferredReload {
    job: u64,
    cancelled: Arc<AtomicBool>,
    /// The transactions of the selected accounts, newest first, and what
    /// labels them, as they were when the reload was asked for.
    transactions: Vec<Arc<Transaction>>,
    names: RowNames,
    analysis: Option<Arc<Analysis>>,
    reformat: bool,
    to_top: bool,
}

/// The texts of the day and month headings, each made once (a few
/// thousand days at most), not each time a heading is bound.
#[derive(Default)]
struct Headings {
    days: RefCell<HashMap<kontofux_core::Date, Rc<str>>>,
    months: RefCell<HashMap<MonthKey, Rc<str>>>,
}

impl Headings {
    fn day(&self, date: kontofux_core::Date) -> Rc<str> {
        Rc::clone(self.days.borrow_mut().entry(date).or_insert_with(|| dates::format_long_date(date).into()))
    }

    fn month(&self, (year, month): MonthKey) -> Rc<str> {
        let mut months = self.months.borrow_mut();
        Rc::clone(months.entry((year, month)).or_insert_with(|| dates::format_month(year, month).into()))
    }

    fn clear(&self) {
        self.days.take();
        self.months.take();
    }
}

/// State shared by the view and its row widgets.
struct State {
    /// The headings' texts.
    headings: Headings,
    /// The balance at the end of each day it is known for, shown in the
    /// days' headings (see [`TransactionsView::set_balances`]).
    balances: RefCell<HashMap<kontofux_core::Date, kontofux_core::Money>>,
    /// The rows; changed only through `model`.
    list: Rc<RefCell<RowList>>,
    /// The list view's model of the rows `list` shows.
    model: RowModel,
    /// Ids of transactions the user expanded.
    expanded: RefCell<HashSet<u64>>,
    /// A transaction to show once its row is there (see
    /// [`TransactionsView::reveal`]).
    reveal: Cell<Option<u64>>,
    settings: Cell<Settings>,
    /// The columns of every transaction row; changed only through
    /// [`State::set_columns`].
    columns: Cell<Columns>,
    callbacks: TransactionsCallbacks,
    /// The widgets of every list item that has them, to fill in on bind.
    items: RefCell<HashMap<gtk::ListItem, Rc<ItemWidgets>>>,
    /// The list items whose widgets the next frames build (see
    /// `crate::first_screen`).
    waiting: RefCell<HashSet<gtk::ListItem>>,
    /// The next frame builds waiting items.
    building_waiting: Cell<bool>,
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
    /// When the search texts are built and a search applied.
    warmup: RefCell<SearchWarmup>,
    /// The build of search texts running, and its cancel flag.
    building: RefCell<Option<(Job, Arc<AtomicBool>)>>,
    /// A reload waiting for its rows' search texts.
    deferred: RefCell<Option<DeferredReload>>,
    /// The number of the last reload deferred.
    last_deferred: Cell<u64>,
}

impl State {
    /// Narrows the list to what the filter changed by `change` matches;
    /// a search waits for the rows' search texts (see
    /// `kontofux_app::search_warmup`).
    fn change_filter(self: &Rc<Self>, change: impl FnOnce(&mut RowFilter)) {
        let held = self.warmup.borrow().held().cloned();
        let mut filter = held.unwrap_or_else(|| self.list.borrow().filter().clone());
        change(&mut filter);
        let steps = self.warmup.borrow_mut().change(filter, self.rows_state());
        self.take_steps(steps);
    }

    fn rows_state(&self) -> RowsState {
        RowsState { missing: self.list.borrow().lacks_search_texts() }
    }

    /// The search bar opened or closed.
    fn set_search_open(self: &Rc<Self>, open: bool) {
        let steps = self.warmup.borrow_mut().set_open(open, self.rows_state());
        self.take_steps(steps);
    }

    /// Does what the search warm-up decided.
    fn take_steps(self: &Rc<Self>, steps: Steps) {
        if let Some(job) = steps.cancel {
            if let Some((running, cancelled)) = self.building.take() {
                if running == job {
                    cancelled.store(true, Ordering::Relaxed);
                } else {
                    self.building.replace(Some((running, cancelled)));
                }
            }
        }
        if let Some(filter) = steps.apply {
            self.model.change(|list| (list.set_filter(filter), ()));
            self.prune_selection();
        }
        if steps.forget {
            self.list.borrow().forget_search_texts();
        }
        if let Some(job) = steps.build {
            self.build_search_texts(job);
        }
    }

    /// Builds the search texts the rows lack on a worker thread, as `job`,
    /// and gives them to the rows still there.
    fn build_search_texts(self: &Rc<Self>, job: Job) {
        let (rows, transactions): (Vec<Weak<TransactionRow>>, Vec<Arc<Transaction>>) =
            self.list.borrow().without_search_text().map(|row| (Rc::downgrade(row), Arc::clone(&row.tx))).unzip();
        let cancelled = Arc::new(AtomicBool::new(false));
        self.building.replace(Some((job, Arc::clone(&cancelled))));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let texts = gio::spawn_blocking(move || search_warmup::build_texts(&transactions, &cancelled)).await;
            let Some(state) = weak.upgrade() else { return };
            if !state.warmup.borrow().is_running(job) {
                return;
            }
            state.building.take();
            let done = match texts {
                Ok(Some(texts)) => {
                    for (row, text) in rows.iter().zip(texts) {
                        if let Some(row) = row.upgrade() {
                            row.set_search_text(text);
                        }
                    }
                    true
                }
                Ok(None) => false,
                Err(_) => {
                    log::warn!("Building the search texts failed");
                    false
                }
            };
            let steps = state.warmup.borrow_mut().built(job, done, state.rows_state());
            state.take_steps(steps);
        });
    }

    /// Defers the reload `deferred` (without its job) until the search
    /// texts of `lacking`, the transactions whose new rows would lack them,
    /// are built on a worker thread; then makes it.
    fn defer_reload(
        self: &Rc<Self>,
        deferred: impl FnOnce(u64, Arc<AtomicBool>) -> DeferredReload,
        lacking: Vec<Arc<Transaction>>,
    ) {
        let job = self.last_deferred.get() + 1;
        self.last_deferred.set(job);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.deferred.replace(Some(deferred(job, Arc::clone(&cancelled))));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let built = gio::spawn_blocking(move || {
                search_warmup::build_texts(&lacking, &cancelled).map(|texts| (lacking, texts))
            })
            .await;
            let Some(state) = weak.upgrade() else { return };
            let current = state.deferred.borrow().as_ref().is_some_and(|deferred| deferred.job == job);
            let Some(deferred) = state.deferred.take().filter(|_| current) else { return };
            // Texts no search needs any more aren't kept.
            let searching = state.list.borrow().filter().has_search();
            let texts: SearchTexts = match built {
                Ok(Some((lacking, texts))) if searching => {
                    lacking.into_iter().zip(texts).map(|(tx, text)| (tx.id, (tx, text))).collect()
                }
                Ok(_) => SearchTexts::default(),
                Err(_) => {
                    log::warn!("Building the search texts failed");
                    SearchTexts::default()
                }
            };
            let transactions: Vec<&Arc<Transaction>> = deferred.transactions.iter().collect();
            state.replace_rows(deferred.to_top, |list| {
                list.reload_with_search_texts(&transactions, deferred.names, deferred.analysis.as_deref(), &texts)
            });
            state.caught_up(deferred.reformat);
            state.refresh_details(None);
        });
    }

    /// Replaces the rows with `change`, shown from the first one on if
    /// `to_top`, else where the list is.
    fn replace_rows(&self, to_top: bool, change: impl FnOnce(&mut RowList) -> Vec<Splice>) {
        let list_view = self.list_view.get().and_then(glib::WeakRef::upgrade).filter(|_| to_top);
        let Some(list_view) = list_view else {
            self.model.change(|list| (change(list), ()));
            return;
        };
        // New rows have no height until they are laid out: scrolled to its
        // top before that, the list could end up at its end. It would also
        // ask for the widgets of the rows there when no change is
        // announced, so none of them could wait (see `Self::may_wait`).
        // Given its model anew, it starts at the first row.
        let shown = list_view.model();
        list_view.set_model(None::<&gtk::SelectionModel>);
        if let Some(position) = list_view.vadjustment() {
            position.set_value(0.0);
        }
        self.model.change(|list| (change(list), ()));
        self.model.announce(|| list_view.set_model(shown.as_ref()));
    }

    /// Cancels the reload waiting for search texts, if any; returns it.
    fn cancel_deferred_reload(&self) -> Option<DeferredReload> {
        let deferred = self.deferred.take()?;
        deferred.cancelled.store(true, Ordering::Relaxed);
        Some(deferred)
    }

    /// Gives every row other columns: once when the list's room or its
    /// widest amount changes, so binding a row needn't look.
    fn set_columns(&self, columns: Columns) {
        if self.columns.replace(columns) != columns {
            for widgets in self.items.borrow().values() {
                widgets.set_columns(columns);
            }
        }
    }

    /// The widgets of `item`, built if it has none, shown instead of what
    /// kept its place while it waited.
    fn widgets_of(self: &Rc<Self>, item: &gtk::ListItem) -> Rc<ItemWidgets> {
        if let Some(widgets) = self.items.borrow().get(item) {
            return Rc::clone(widgets);
        }
        let widgets = ItemWidgets::new(self);
        item.set_child(Some(&widgets.stack));
        self.items.borrow_mut().insert(item.clone(), Rc::clone(&widgets));
        widgets
    }

    /// Whether `item`, which gets a row now, may wait for its widgets: only
    /// one of the many GTK asks for when the rows changed. It asks for a
    /// single one to give it the keyboard focus (the End key: the last row,
    /// however far below), which an empty widget can't take. The last row
    /// of a short list is among the many and never waits, for the same key.
    fn may_wait(&self, item: &gtk::ListItem) -> bool {
        self.model.is_announcing()
            && !self.items.borrow().contains_key(item)
            && item.position() + 1 < self.model.n_items()
            && self.can_wait(item)
    }

    /// Whether the widgets of `item`, which has none, may be built later
    /// (see `crate::first_screen`).
    fn can_wait(&self, item: &gtk::ListItem) -> bool {
        let Some(list_view) = self.list_view.get().and_then(glib::WeakRef::upgrade) else { return false };
        // The list is at most as high as its window; its own height isn't
        // known yet when the tab is first shown.
        let room = std::iter::successors(list_view.parent(), |widget| widget.parent()).map(|widget| widget.height());
        let offset = list_view.vadjustment().map_or(0.0, |position| position.value());
        first_screen::can_wait(item.position(), room.max().unwrap_or(0), offset)
    }

    /// Keeps the place of `row` in `item` until a later frame builds its
    /// widgets.
    fn wait(self: &Rc<Self>, item: &gtk::ListItem, row: &Row) {
        item.set_child(Some(&gtk::Box::builder().height_request(first_screen::height_of_waiting(row)).build()));
        self.waiting.borrow_mut().insert(item.clone());
        let Some(list_view) = self.list_view.get().and_then(glib::WeakRef::upgrade) else { return };
        if self.building_waiting.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        // The first frame only shows the rows that have their widgets.
        let budget = Cell::new(Duration::ZERO);
        list_view.add_tick_callback(move |_, _| {
            let Some(state) = weak.upgrade() else { return glib::ControlFlow::Break };
            state.build_waiting(Some(budget.replace(first_screen::FRAME_BUDGET)));
            let done = state.waiting.borrow().is_empty();
            state.building_waiting.set(!done);
            if done {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    /// Builds the widgets of waiting items from the top down: those that
    /// can't wait any longer (the list was scrolled), and more of them for
    /// as long as `budget` (`None`: all).
    fn build_waiting(self: &Rc<Self>, budget: Option<Duration>) {
        let started = Instant::now();
        let mut items: Vec<gtk::ListItem> = self.waiting.borrow().iter().cloned().collect();
        items.sort_unstable_by_key(|item| item.position());
        for item in items {
            if budget.is_some_and(|budget| started.elapsed() >= budget) && self.can_wait(&item) {
                break;
            }
            self.waiting.borrow_mut().remove(&item);
            if let Some(row) = item.item().as_ref().and_then(RowModel::row_of) {
                self.describe(&item, &row);
                self.widgets_of(&item).bind(row, self);
            }
        }
    }

    /// Shows every row on screen anew (in another number format).
    fn bind_again(&self) {
        self.bind_again_if(|_| true);
    }

    /// Shows the rows on screen that are `chosen` anew.
    fn bind_again_if(&self, chosen: impl Fn(&Row) -> bool) {
        let items: Vec<(gtk::ListItem, Rc<ItemWidgets>)> =
            self.items.borrow().iter().map(|(item, widgets)| (item.clone(), Rc::clone(widgets))).collect();
        for (item, widgets) in items {
            let row = widgets.bound.borrow().clone();
            if let Some(row) = row.filter(&chosen) {
                self.describe(&item, &row);
                widgets.bind(row, self);
            }
        }
    }

    /// The heading of the day `date`.
    fn day_heading(&self, date: kontofux_core::Date) -> DayHeading {
        let balance = self.balances.borrow().get(&date).copied();
        DayHeading::of(&self.headings.day(date), balance, self.settings.get())
    }

    /// Makes `item` with `row` take the keyboard focus or not, and say what
    /// it is. The focus is for the row's own controls. A day's heading has
    /// none, but the arrow keys, Tab and the Page keys go from item to item
    /// and stop before one that can't take the focus.
    fn describe(&self, item: &gtk::ListItem, row: &Row) {
        let day = if let Row::Day(date) = row { Some(self.day_heading(*date).spoken) } else { None };
        item.set_focusable(day.is_some());
        item.set_accessible_label(day.as_deref().unwrap_or_default());
    }

    /// Ends catching up with a change: sizes the columns, shows every row
    /// anew in other formats (`reformat`), lets go of what is gone and
    /// lets the search warm-up look at the new rows.
    fn caught_up(self: &Rc<Self>, reformat: bool) {
        let amount_chars = self.list.borrow().amounts().chars(self.settings.get());
        self.set_columns(Columns { amount_chars, ..self.columns.get() });
        if reformat {
            self.bind_again();
        }
        self.rows_changed();
        let steps = self.warmup.borrow_mut().rows_changed(self.rows_state());
        self.take_steps(steps);
        self.reveal_waiting();
    }

    /// Shows the transaction waiting to be revealed, once it has a row: its
    /// month opened, the row expanded, in view and with the focus.
    fn reveal_waiting(self: &Rc<Self>) {
        let Some(id) = self.reveal.get() else { return };
        let Some(month) = self.list.borrow().month_of(id) else { return };
        self.reveal.set(None);
        if self.list.borrow().is_collapsed(month) {
            self.set_collapsed(month, false);
        }
        self.expanded.borrow_mut().insert(id);
        self.focus_transaction(id);
    }

    /// Runs `f` with the rows and whether each is shown.
    fn with_shown<R>(&self, f: impl FnOnce(&[Row], &dyn Fn(&Row) -> bool) -> R) -> R {
        let list = self.list.borrow();
        f(list.rows(), &|row| list.is_shown(row))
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
        let reviewed = self.selected.borrow().reviewed_target(self.list.borrow().rows());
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

    /// Reads the details that rows show again, of the transactions `only`
    /// (`None`: of all), and shows them anew where they changed. A change
    /// may alter them and leave the row as it was, so that nothing binds it
    /// again: an order removed from the history, an account edited.
    fn refresh_details(&self, only: Option<&HashSet<u64>>) {
        let items: Vec<Rc<ItemWidgets>> =
            self.items.borrow().values().filter(|widgets| widgets.shown_details.borrow().is_some()).cloned().collect();
        for widgets in items {
            let Some(id) = widgets.bound_transaction().filter(|id| only.is_none_or(|only| only.contains(id))) else {
                continue;
            };
            let details = (self.callbacks.details)(id);
            if widgets.shown_details.borrow().as_ref() != Some(&details) {
                widgets.clear_details();
                widgets.show_expansion(id, self);
            }
        }
    }

    /// Moves the keyboard focus to transaction `id`, if it is shown.
    fn focus_transaction(self: &Rc<Self>, id: u64) {
        let Some(list_view) = self.list_view.get().and_then(glib::WeakRef::upgrade) else { return };
        let Some(position) = self.list.borrow().position_of(id) else { return };
        list_view.scroll_to(to_u32(position), gtk::ListScrollFlags::FOCUS, None);
        self.build_waiting(None);
        let widgets = self.items.borrow().values().find(|widgets| widgets.bound_transaction() == Some(id)).cloned();
        if let Some(widgets) = widgets {
            widgets.stack.grab_focus();
        }
    }

    fn set_collapsed(&self, month: MonthKey, collapsed: bool) {
        self.model.change(|list| (list.set_collapsed(month, collapsed), ()));
        self.prune_selection();
    }

    /// Collapses (`collapse`) or expands every month.
    fn set_all_collapsed(&self, collapse: bool) {
        self.model.change(|list| (if collapse { list.collapse_all() } else { list.expand_all() }, ()));
        self.update_chevrons();
        self.prune_selection();
    }

    /// Updates the chevrons of the month headings on screen.
    fn update_chevrons(&self) {
        let list = self.list.borrow();
        for widgets in self.items.borrow().values() {
            if let Some(Row::Month(key)) = &*widgets.bound.borrow() {
                widgets.chevron.set_icon_name(Some(chevron_icon_name(list.is_collapsed(*key))));
            }
        }
    }

    /// After the rows changed: forgets expanded and selected transactions
    /// that are gone or hidden.
    fn rows_changed(&self) {
        let list = self.list.borrow();
        self.expanded.borrow_mut().retain(|&id| list.contains(id));
        drop(list);
        self.prune_selection();
    }
}

/// The Transactions tab's content; see the module documentation.
pub(crate) struct TransactionsView {
    root: gtk::Box,
    content: gtk::Stack,
    empty: adw::StatusPage,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    /// Says that only a figure's transactions show.
    selection_banner: adw::Banner,
    actions: gio::SimpleActionGroup,
    add: Rc<AddButton>,
    state: Rc<State>,
}

impl std::fmt::Debug for TransactionsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransactionsView").field("shown", &self.state.list.borrow().len()).finish_non_exhaustive()
    }
}

impl TransactionsView {
    pub(crate) fn new(callbacks: TransactionsCallbacks) -> Rc<Self> {
        crate::style::ensure_loaded();
        let list = Rc::new(RefCell::new(RowList::default()));
        let state = Rc::new(State {
            headings: Headings::default(),
            balances: RefCell::default(),
            model: RowModel::new(Rc::clone(&list)),
            list,
            expanded: RefCell::default(),
            reveal: Cell::default(),
            settings: Cell::default(),
            columns: Cell::default(),
            callbacks,
            items: RefCell::default(),
            waiting: RefCell::default(),
            building_waiting: Cell::new(false),
            list_view: OnceCell::new(),
            selected: RefCell::default(),
            selection_mode: Cell::new(false),
            has_depots: Cell::new(false),
            selection_bar: OnceCell::new(),
            warmup: RefCell::default(),
            building: RefCell::new(None),
            deferred: RefCell::new(None),
            last_deferred: Cell::new(0),
        });

        let selection_model = gtk::NoSelection::new(Some(state.model.clone()));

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
        // The rows fit any window (see `kontofux_app::row_columns`); only huge
        // amounts in large text in the least one don't. Then the list can
        // be scrolled sideways: the breakpoint bin around it would cut the
        // amounts off without a sign.
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .child(&list_view)
            .build();
        let empty = adw::StatusPage::builder().icon_name("system-search-symbolic").vexpand(true).build();
        let content = gtk::Stack::new();
        content.add_named(&follow_width(&state, &scrolled), Some("list"));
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
            content,
            empty,
            search_bar,
            search_entry,
            selection_banner,
            actions,
            add,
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
        view.state.model.connect_items_changed(move |_, _, _, _| {
            if let Some(view) = weak.upgrade() {
                view.update_empty_state();
            }
        });
        view.update_empty_state();
        view
    }

    /// What the "+" button offers for the accounts shown.
    pub(crate) fn set_add_options(&self, options: AddOptions) {
        self.add.set_options(options);
    }

    /// The widget to put on the Transactions tab.
    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// Catches up with what changed in `source` since the rows were made
    /// (see `kontofux_app::row_list::Pending`), changing only the rows that
    /// differ. `to_top` after a different account selection (which reloads
    /// them all): the list starts at its top; the position is kept
    /// otherwise.
    pub(crate) fn catch_up(&self, catch_up: CatchUp, source: &Source<'_>, to_top: bool) {
        let names = RowNames::of(source.database);
        // Rows show amounts in the number format and their details dates in
        // the date format; colours follow the CSS. Their menus offer
        // recording as purchases once there is a securities account.
        let shown = self.state.settings.replace(source.settings);
        let mut reformat = shown.number_format() != source.settings.number_format()
            || shown.date_style != source.settings.date_style
            || self.state.has_depots.replace(names.has_depots) != names.has_depots;
        let mut to_top = to_top;
        // Other accounts' rows replace all.
        let mut catch_up = if to_top { CatchUp::Reload } else { catch_up };
        // A reload waiting for search texts would show what was there when
        // it was asked for: after any change, reload what is there now.
        if let Some(deferred) = self.state.cancel_deferred_reload() {
            reformat |= deferred.reformat;
            to_top |= deferred.to_top;
            catch_up = CatchUp::Reload;
        }
        let in_scope =
            |tx: &kontofux_core::Transaction| source.account_ids.is_none_or(|ids| ids.contains(&tx.account_id));
        let model = &self.state.model;
        // The details of the rows a change touched, of all after a reload.
        let refresh: Option<Option<HashSet<u64>>> = match &catch_up {
            CatchUp::Nothing => None,
            CatchUp::Reload => Some(None),
            CatchUp::Update { rows, .. } => Some(Some(rows.clone())),
        };
        let reload = match catch_up {
            CatchUp::Nothing => false,
            CatchUp::Reload => true,
            CatchUp::Update { relabel, rows } => {
                if relabel {
                    model.change(|list| (list.relabel(names.clone(), source.analysis()), ()));
                }
                model.change(|list| {
                    match list.update(source.database, in_scope, &rows, names.clone(), source.analysis()) {
                        Ok(splices) => (splices, false),
                        Err(_) => (Vec::new(), true),
                    }
                })
            }
        };
        if reload {
            let transactions = source.database.transactions_newest_first(source.account_ids);
            let (searching, lacking) = {
                let list = self.state.list.borrow();
                let searching = list.filter().has_search();
                // Only looked for while a search needs them.
                (searching, if searching { list.lacking_search_texts(&transactions) } else { Vec::new() })
            };
            if search_warmup::defers_reload(searching, lacking.len()) {
                let deferred = |job, cancelled| DeferredReload {
                    job,
                    cancelled,
                    transactions: transactions.iter().map(|tx| Arc::clone(tx)).collect(),
                    names,
                    analysis: source.analysis.cloned(),
                    reformat,
                    to_top,
                };
                self.state.defer_reload(deferred, lacking);
                return;
            }
            self.state.replace_rows(to_top, |list| list.reload(&transactions, names, source.analysis()));
        }
        self.state.caught_up(reformat);
        if let Some(only) = refresh {
            self.state.refresh_details(if reload { None } else { only.as_ref() });
        }
    }

    /// Shows `balances`, the balance of the accounts shown at the end of each
    /// day it is known for (`Database::balances_per_day`), in the days'
    /// headings. Kept beside the rows: one new transaction changes the
    /// balance of many days, but only the headings on screen are filled in
    /// again. Call it when a balance or the accounts change, before
    /// [`Self::catch_up`]; a search or filter changes none.
    pub(crate) fn set_balances(&self, balances: Vec<(kontofux_core::Date, kontofux_core::Money)>) {
        self.state.balances.replace(balances.into_iter().collect());
        self.state.bind_again_if(|row| matches!(row, Row::Day(_)));
    }

    /// Shows transaction `id` in the list (once it is loaded, if it isn't
    /// yet): its month opened, the row expanded, scrolled to and focused. A
    /// search that hides it is cleared.
    pub(crate) fn reveal(&self, id: u64) {
        // A search typed (also one still waiting for the rows' search texts)
        // may hide it.
        let hidden = !self.search_entry.text().is_empty() && self.state.list.borrow().position_of(id).is_none();
        if hidden {
            self.search_entry.set_text("");
            self.state.change_filter(|filter| filter.set_search(""));
        }
        self.state.reveal.set(Some(id));
        self.state.reveal_waiting();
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
        let selection = selection.map(|selection| Rc::new(selection.ids));
        self.state.change_filter(|filter| filter.selection = selection);
    }

    /// Forgets everything shown (the database locked).
    pub(crate) fn clear(&self) {
        self.state.set_selection_mode(false);
        self.set_selection(None);
        self.search_bar.set_search_mode(false);
        self.search_entry.set_text("");
        for name in ["unreviewed", "pending"] {
            if let Some(action) = self.actions.lookup_action(name) {
                action.change_state(&false.to_variant());
            }
        }
        self.state.expanded.borrow_mut().clear();
        self.state.model.change(|list| (list.clear(), ()));
        self.state.cancel_deferred_reload();
        let steps = self.state.warmup.borrow_mut().reset();
        self.state.take_steps(steps);
        self.state.headings.clear();
        self.state.balances.take();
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
        let (empty, no_rows) = {
            let list = self.state.list.borrow();
            (list.is_empty(), list.has_no_rows())
        };
        if empty {
            if no_rows {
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
                let text = entry.text();
                state.change_filter(|filter| filter.set_search(&text));
            }
        });
        let entry = self.search_entry.downgrade();
        let weak = Rc::downgrade(&self.state);
        self.search_bar.connect_search_mode_enabled_notify(move |bar| {
            let open = bar.is_search_mode();
            if !open {
                if let Some(entry) = entry.upgrade() {
                    entry.set_text("");
                }
            }
            if let Some(state) = weak.upgrade() {
                state.set_search_open(open);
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
                state.set_all_collapsed(true);
            }
        });
        let expand_all = gtk::Button::with_mnemonic(&gettext("_Expand All"));
        expand_all.add_css_class("flat");
        expand_all.set_can_shrink(true);
        let weak = Rc::downgrade(&self.state);
        expand_all.connect_clicked(move |_| {
            if let Some(state) = weak.upgrade() {
                state.set_all_collapsed(false);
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
                state.change_filter(|filter| set(filter, on));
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
            if view.state.list.borrow().order() != order {
                view.state.replace_rows(true, |list| list.set_order(order));
                view.state.rows_changed();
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

/// Wraps the list (`child`) so that its columns follow the room it has.
fn follow_width(state: &Rc<State>, child: &impl IsA<gtk::Widget>) -> adw::BreakpointBin {
    // The least size: GNOME's smallest window's content.
    let bin = adw::BreakpointBin::builder().width_request(300).height_request(100).child(child).build();
    let at_most = |width| {
        let condition = adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            width,
            adw::LengthUnit::Sp,
        );
        let breakpoint = adw::Breakpoint::new(condition);
        bin.add_breakpoint(breakpoint.clone());
        breakpoint
    };
    // The last one that matches applies.
    let medium = at_most(row_columns::MEDIUM_MAX_WIDTH);
    let narrow = at_most(row_columns::NARROW_MAX_WIDTH);
    let tight = at_most(row_columns::TIGHT_MAX_WIDTH);
    let weak = Rc::downgrade(state);
    bin.connect_current_breakpoint_notify(move |bin| {
        let Some(state) = weak.upgrade() else { return };
        let width = match bin.current_breakpoint() {
            Some(current) if current == tight => WidthClass::Tight,
            Some(current) if current == narrow => WidthClass::Narrow,
            Some(current) if current == medium => WidthClass::Medium,
            _ => WidthClass::Wide,
        };
        state.set_columns(Columns { width, ..state.columns.get() });
    });
    bin
}

/// The factory of the list's rows: widgets per recycled list item, built
/// for its first row and filled in on bind.
fn row_factory(state: &Rc<State>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        // Every row's own click affordance (the month header's button, an
        // expander row's header) gives the feedback; the list item itself
        // is neither selectable nor activatable.
        item.set_selectable(false);
        item.set_activatable(false);
    });
    let weak = Rc::downgrade(state);
    factory.connect_bind(move |_, item| {
        let (Some(state), Some(item)) = (weak.upgrade(), item.downcast_ref::<gtk::ListItem>()) else {
            return;
        };
        let Some(row) = item.item().as_ref().and_then(RowModel::row_of) else {
            return;
        };
        state.describe(item, &row);
        if state.may_wait(item) {
            state.wait(item, &row);
        } else {
            state.widgets_of(item).bind(row, &state);
        }
    });
    // The row goes with its item: a recycled widget keeps no transaction.
    let weak = Rc::downgrade(state);
    factory.connect_unbind(move |_, item| {
        let (Some(state), Some(item)) = (weak.upgrade(), item.downcast_ref::<gtk::ListItem>()) else {
            return;
        };
        state.waiting.borrow_mut().remove(item);
        // It may name a balance.
        item.set_accessible_label("");
        let widgets = state.items.borrow().get(item).cloned();
        if let Some(widgets) = widgets {
            widgets.unbind();
        }
    });
    let weak = Rc::downgrade(state);
    factory.connect_teardown(move |_, item| {
        if let (Some(state), Some(item)) = (weak.upgrade(), item.downcast_ref::<gtk::ListItem>()) {
            state.waiting.borrow_mut().remove(item);
            state.items.borrow_mut().remove(item);
        }
    });
    factory
}

/// Where the payees start in a row: after its margin, the dot's slot and
/// the spacings around it.
const PAYEE_START: i32 = 34;
/// Where the amounts end in a row with a menu button's column: before it, the
/// row's arrow and the spacings around them. A day's balance ends there.
const AMOUNT_END: i32 = 79;
/// The same without that column.
const AMOUNT_END_TIGHT: i32 = 39;

/// The widgets of one list item: one of each row kind, the bound one shown.
struct ItemWidgets {
    stack: RowStack,
    month: gtk::Button,
    month_label: gtk::Label,
    chevron: gtk::Image,
    /// A day's heading: the date, and the balance at its end.
    day_heading: gtk::Box,
    day: gtk::Label,
    day_balance: gtk::Label,
    transaction: adw::ExpanderRow,
    /// Shown in the selection mode.
    select: gtk::CheckButton,
    /// The accent-coloured dot of an unreviewed transaction.
    unreviewed: gtk::Box,
    /// The columns after the payee: the category's, the amount's and the
    /// menu button's, as far as the list has room for them (see
    /// [`Self::set_columns`]).
    trailing: gtk::Box,
    /// The transfer icon's slot and the category.
    category_box: gtk::Box,
    category: gtk::Label,
    /// Before `category`; its icon shows for a transfer between the user's
    /// accounts.
    icon_slot: gtk::Box,
    transfer_icon: gtk::Image,
    /// The amount, and what is under it.
    amount_box: gtk::Box,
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
    details: RefCell<Vec<gtk::ListBoxRow>>,
    /// What `details` show of the database (`None`: none shown).
    shown_details: RefCell<Option<TransactionDetails>>,
    /// The row currently shown.
    bound: RefCell<Option<Row>>,
}

impl ItemWidgets {
    fn new(state: &Rc<State>) -> Rc<Self> {
        // The headings' texts start where the payees do, and the chevron
        // is in the column of the rows' arrows (the button's padding is in
        // `style.rs`).
        let month_label = gtk::Label::builder()
            .halign(gtk::Align::Start)
            .hexpand(true)
            .wrap(true)
            .xalign(0.0)
            .margin_start(PAYEE_START - style::MONTH_HEADER_PADDING)
            .build();
        // Scrolling past a month boundary should be obvious at a glance.
        month_label.add_css_class("title-4");
        let chevron = gtk::Image::from_icon_name(chevron_icon_name(false));
        let month_inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        month_inner.append(&month_label);
        month_inner.append(&chevron);
        let month = gtk::Button::builder().child(&month_inner).margin_top(12).margin_bottom(4).build();
        month.add_css_class("flat");
        month.add_css_class("kontofux-month-header");

        let day = gtk::Label::builder().halign(gtk::Align::Start).wrap(true).xalign(0.0).build();
        // As discreet as the date, also below zero: no figure to mistake for
        // a transaction's.
        let day_balance = gtk::Label::builder().wrap(true).xalign(1.0).visible(false).build();
        for label in [&day, &day_balance] {
            label.add_css_class("caption-heading");
            label.add_css_class("dim-label");
        }
        day_balance.add_css_class("numeric");
        set_tooltip_of_new(&day_balance, &gettext("Balance at the end of this day"));
        // The list item says both (`State::describe`).
        for label in [&day, &day_balance] {
            label.set_accessible_role(gtk::AccessibleRole::Presentation);
        }
        // Where both don't fit in a line, the balance is below the date.
        let day_heading = side_by_side(&[day.upcast_ref(), day_balance.upcast_ref()]);
        day_heading.set_margin_start(PAYEE_START);
        day_heading.set_margin_end(AMOUNT_END);
        day_heading.set_margin_top(12);
        day_heading.set_margin_bottom(2);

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
            .build();
        set_tooltip_of_new(&unreviewed, &gettext("Unreviewed"));
        unreviewed.add_css_class("kontofux-unreviewed-dot");
        unreviewed.update_property(&[gtk::accessible::Property::Label(&gettext("Unreviewed"))]);
        let dot_slot = gtk::Box::builder().width_request(8).valign(gtk::Align::Center).build();
        dot_slot.append(&unreviewed);
        transaction.add_prefix(&dot_slot);
        let category = gtk::Label::builder().ellipsize(gtk::pango::EllipsizeMode::End).xalign(0.0).build();
        category.add_css_class("caption");
        let transfer_icon = gtk::Image::builder()
            .icon_name("transfer-symbolic")
            .accessible_role(gtk::AccessibleRole::Presentation)
            .visible(false)
            .build();
        transfer_icon.add_css_class("dim-label");
        let icon_slot = gtk::Box::builder().width_request(16).valign(gtk::Align::Center).build();
        icon_slot.append(&transfer_icon);
        let category_box = gtk::Box::builder().spacing(6).valign(gtk::Align::Center).has_tooltip(true).build();
        category_box.append(&icon_slot);
        category_box.append(&category);
        let amount = gtk::Label::builder().xalign(1.0).build();
        amount.add_css_class("numeric");
        // Under the amount, where it takes no column of its own; never
        // wider than the amount column.
        let pending = gtk::Label::builder()
            .xalign(1.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(Columns::default().amount_chars)
            .visible(false)
            .build();
        pending.add_css_class("caption");
        pending.add_css_class("dim-label");
        let amount_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
        amount_box.append(&amount);
        amount_box.append(&pending);
        let trailing = gtk::Box::builder().spacing(6).build();
        trailing.append(&category_box);
        trailing.append(&amount_box);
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
        trailing.append(&menu_button);
        // One suffix: the row puts the arrow after it, and would put a
        // second one before the first.
        transaction.add_suffix(&trailing);

        let stack = RowStack::new(&[month.upcast_ref(), day_heading.upcast_ref(), transaction.upcast_ref()]);

        let widgets = Rc::new(ItemWidgets {
            stack,
            month,
            month_label,
            chevron,
            day_heading,
            day,
            day_balance,
            transaction,
            select,
            unreviewed,
            trailing,
            category_box,
            category,
            icon_slot,
            transfer_icon,
            amount_box,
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
            shown_details: RefCell::default(),
            bound: RefCell::default(),
        });
        widgets.set_columns(state.columns.get());
        widgets.connect(state);
        widgets
    }

    /// Sizes and places the row's columns, the same in every row.
    fn set_columns(&self, columns: Columns) {
        self.day_heading.set_margin_end(if columns.menu_column() { AMOUNT_END } else { AMOUNT_END_TIGHT });
        self.amount.set_width_chars(columns.amount_chars);
        let place: &gtk::Box = match columns.category_chars() {
            Some(chars) => {
                self.category.set_width_chars(chars);
                self.category.set_max_width_chars(chars);
                self.category_box.set_halign(gtk::Align::Fill);
                &self.trailing
            }
            None => {
                // As much as fits under the amount, its icon (about three
                // characters wide) included.
                self.category.set_width_chars(-1);
                self.category.set_max_width_chars(columns.amount_chars - 3);
                self.category_box.set_halign(gtk::Align::End);
                &self.amount_box
            }
        };
        if self.category_box.parent().as_ref() != Some(place.upcast_ref()) {
            if let Some(old) = self.category_box.parent().and_downcast::<gtk::Box>() {
                old.remove(&self.category_box);
            }
            // Before the amount in the row, or under it.
            if columns.category_chars().is_some() {
                place.prepend(&self.category_box);
            } else {
                place.append(&self.category_box);
            }
        }
        // After the amount in the row, or last under it.
        let (place, align) = if columns.menu_column() {
            (&self.trailing, gtk::Align::Fill)
        } else {
            (&self.amount_box, gtk::Align::End)
        };
        self.menu_button.set_halign(align);
        if let Some(old) = self.menu_button.parent().and_downcast::<gtk::Box>().filter(|old| old != place) {
            old.remove(&self.menu_button);
            place.append(&self.menu_button);
        }
        self.show_category_parts(columns, !self.category.label().is_empty(), self.transfer_icon.get_visible());
    }

    /// Shows the parts of the category `columns` have room for.
    fn show_category_parts(&self, columns: Columns, has_category: bool, is_transfer: bool) {
        let parts = columns.category_parts(has_category, is_transfer);
        self.category_box.set_visible(parts.category);
        self.icon_slot.set_visible(parts.icon_slot);
    }

    /// Shows the transaction's category, dimmed unless the user chose it.
    fn show_category(&self, category: Option<&CategoryText>, columns: Columns) {
        let is_transfer = category.is_some_and(|category| category.is_transfer);
        self.category.set_label(category.map_or("", |category| &category.text));
        set_class(&self.category, "dim-label", category.is_some_and(|category| category.reason.is_some()));
        self.transfer_icon.set_visible(is_transfer);
        self.show_category_parts(columns, category.is_some(), is_transfer);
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
        self.details.borrow().iter().any(|detail| {
            let row: &gtk::Widget = detail.upcast_ref();
            widget == row || widget.is_ancestor(row)
        })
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
            let collapse = !state.list.borrow().is_collapsed(key);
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

        // Asked for only when the pointer rests on the category: set on
        // every bind, tooltips made up most of the cost of scrolling.
        let (this, shared) = (Rc::downgrade(self), Rc::downgrade(state));
        self.category_box.connect_query_tooltip(move |_, _, _, _, tooltip| {
            let (Some(this), Some(state)) = (this.upgrade(), shared.upgrade()) else {
                return false;
            };
            let Some(Row::Transaction(row)) = this.bound.borrow().clone() else { return false };
            let cut = this.category.layout().is_ellipsized();
            let text = row.texts(state.settings.get()).category.as_ref().and_then(|category| category.tooltip(cut));
            tooltip.set_text(text.as_deref());
            text.is_some()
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
        let requests: [(&str, Request); 9] = [
            ("edit", |callbacks, id| (callbacks.on_edit_requested)(id)),
            ("category", |callbacks, id| (callbacks.on_category_requested)(id)),
            ("recurring", |callbacks, id| (callbacks.on_recurring_requested)(id)),
            ("suggestion-yes", |callbacks, id| (callbacks.on_suggestion_answered)(id, true)),
            ("suggestion-no", |callbacks, id| (callbacks.on_suggestion_answered)(id, false)),
            ("delete", |callbacks, id| (callbacks.on_delete_requested)(id)),
            ("record-depot", |callbacks, id| (callbacks.on_depot_record_requested)(id)),
            ("save-payee", |callbacks, id| (callbacks.on_save_payee_requested)(id)),
            ("return-debit", |callbacks, id| (callbacks.on_return_debit_requested)(id)),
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
            this.stack.grab_focus();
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
                KeyCommand::MarkRow => (state.callbacks.on_reviewed_changed)(row.id, !row.reviewed()),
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
    fn extend_to_neighbour(&self, state: &Rc<State>, id: u64, forward: bool) {
        let Some(next) = state.with_shown(|rows, shown| neighbour(rows, shown, id, forward)) else { return };
        state.change_selection(|selection, rows, shown| selection.extend_to(rows, shown, Some(id), next, false));
        state.focus_transaction(next);
    }

    fn bind(&self, row: Row, state: &State) {
        self.bound.replace(Some(row.clone()));
        match row {
            Row::Month((year, month)) => {
                self.month_label.set_label(&state.headings.month((year, month)));
                let collapsed = state.list.borrow().is_collapsed((year, month));
                self.chevron.set_icon_name(Some(chevron_icon_name(collapsed)));
                self.stack.show(&self.month);
            }
            Row::Day(date) => {
                self.day.set_label(&state.headings.day(date));
                let balance = state.day_heading(date).balance;
                self.day_balance.set_visible(balance.is_some());
                self.day_balance.set_label(balance.as_deref().unwrap_or_default());
                self.stack.show(&self.day_heading);
            }
            Row::Transaction(row) => {
                self.clear_details();
                let (tx, labels) = (&*row.tx, &row.labels);
                // Made once per row, not on every bind while scrolling.
                let texts = row.texts(state.settings.get());
                self.transaction.set_title(row_title(tx));
                match texts.possible_duplicate {
                    // Rare: the mark in front, made only for such rows.
                    Some(_) => self.transaction.set_subtitle(&row_subtitle(&texts, row.summary())),
                    None => self.transaction.set_subtitle(row.summary()),
                }
                self.amount.set_label(&texts.amount);
                style::mark_negative(&self.amount, tx.amount.is_negative());
                self.show_category(texts.category.as_ref(), state.columns.get());
                self.transfer_action.set_state(&labels.transfer.is_some().to_variant());
                let record = record_kind(state.has_depots.get(), tx.amount, labels.transfer.as_ref());
                if self.record_kind.replace(record) != record {
                    self.record_section.remove_all();
                    if let Some(record) = record {
                        self.record_section.append(Some(&record_label(record)), Some("row.record-depot"));
                    }
                }
                let provisional = texts.provisional.as_deref();
                self.pending.set_visible(provisional.is_some());
                self.pending.set_label(provisional.unwrap_or_default());
                set_class(&self.transaction, "kontofux-pending-transaction", provisional.is_some());
                self.unreviewed.set_visible(!tx.checkmark);
                self.reviewed_action.set_state(&tx.checkmark.to_variant());
                self.transaction.update_property(&[gtk::accessible::Property::Description(&texts.states)]);
                self.select.update_property(&[gtk::accessible::Property::Label(&texts.select)]);
                let expanded = state.expanded.borrow().contains(&row.id);
                self.transaction.set_expanded(expanded);
                self.show_expansion(row.id, state);
                self.show_selection(state);
                self.stack.show(&self.transaction);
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
        // A long payee is cut off in the collapsed row only (0: all lines).
        self.transaction.set_title_lines(if expanded { 0 } else { 1 });
        if !expanded || !self.details.borrow().is_empty() {
            return;
        }
        let labels = match &*self.bound.borrow() {
            Some(Row::Transaction(row)) => Some(row.labels.clone()),
            _ => None,
        };
        let RowLabels { category, transfer, recurring, suggested } = labels.unwrap_or_default();
        let recurring = recurring.map(kontofux_app::report_text::series_membership);
        let shown = (state.callbacks.details)(id);
        let TransactionDetails { payment, batch, more, returnable } = shown.clone();
        self.shown_details.replace(Some(shown));
        let mut details: Vec<gtk::ListBoxRow> = payment.iter().map(|texts| detail(texts, None)).collect();
        details.extend(section(batch));
        details.extend(returnable.then(return_detail));
        details.extend([
            category_detail(category.as_ref()),
            transfer_detail(transfer.as_ref()),
            match &suggested {
                Some(name) => suggestion_detail(name),
                None => recurring_detail(recurring.as_deref()),
            },
        ]);
        details.extend(section(more));
        for detail in &details {
            self.transaction.add_row(detail);
        }
        self.details.replace(details);
    }

    /// Lets go of the bound row (its texts stay until the next bind).
    fn unbind(&self) {
        self.bound.replace(None);
        self.clear_details();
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
        self.day_balance.set_label("");
        // The check box's name holds the counterparty.
        self.select.reset_property(gtk::AccessibleProperty::Label);
    }

    fn clear_details(&self) {
        self.shown_details.replace(None);
        for detail in self.details.take() {
            self.transaction.remove(&detail);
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

/// The category row of a transaction's details, with "Change…".
fn category_detail(category: Option<&CategoryLabel>) -> gtk::ListBoxRow {
    let value = match category {
        None => gettext("Without category"),
        Some(category) => match category.source {
            CategorySource::Manual => category.name.shown().to_owned(),
            // Translators: a category chosen by Kontofux, e.g. "Groceries
            // (automatic)".
            _ => gettext("{category} (automatic)").replace("{category}", &category.name),
        },
    };
    let change =
        gtk::Button::builder().label(gettext("C_hange…")).use_underline(true).action_name("row.category").build();
    let note = category.and_then(|category| source_text(category.source));
    detail(&DetailTexts::new(gettext("Category"), &value).with_note(note), Some(&change))
}

/// The row of a direct debit's details that offers to return it.
fn return_detail() -> gtk::ListBoxRow {
    let button =
        gtk::Button::builder().label(gettext("_Return…")).use_underline(true).action_name("row.return-debit").build();
    button.update_property(&[gtk::accessible::Property::Label(&gettext("Return Direct Debit…"))]);
    let texts = DetailTexts::new(gettext("Direct Debit"), &gettext("You can ask your bank to take the money back."));
    detail(&texts, Some(&button))
}

/// The transfer row of a transaction's details: its other account and how
/// Kontofux knows (`None`: no transfer), with a button saying the
/// opposite.
fn transfer_detail(transfer: Option<&TransferLabel>) -> gtk::ListBoxRow {
    let value = transfer.map_or_else(
        || gettext("No"),
        |transfer| {
            kontofux_app::report_text::transfer_text(
                transfer.account.as_deref().map(SharedName::shown),
                transfer.incoming,
            )
        },
    );
    let (label, name) = if transfer.is_some() {
        (gettext("_Not a Transfer"), gettext("Not a Transfer Between My Accounts"))
    } else {
        (gettext("Mark as _Transfer"), gettext("Mark as Transfer Between My Accounts"))
    };
    let button = gtk::Button::builder().label(label).use_underline(true).action_name("row.transfer").build();
    button.update_property(&[gtk::accessible::Property::Label(&name)]);
    let note = transfer.map(|transfer| kontofux_app::report_text::transfer_found_text(transfer.found));
    let texts = DetailTexts::new(gettext("Transfer Between Your Accounts"), &value).with_note(note);
    detail(&texts, Some(&button))
}

/// The recurring payment row of a transaction's details: the series it
/// belongs to (`None`: none), with "Mark…" or "Edit…".
fn recurring_detail(series: Option<&str>) -> gtk::ListBoxRow {
    let value = series.map_or_else(|| gettext("No"), str::to_owned);
    let (label, name) = if series.is_some() {
        (gettext("Ed_it…"), gettext("Edit Recurring Payment…"))
    } else {
        (gettext("_Mark…"), gettext("Mark as Recurring…"))
    };
    let button = gtk::Button::builder().label(label).use_underline(true).action_name("row.recurring").build();
    button.update_property(&[gtk::accessible::Property::Label(&name)]);
    detail(&DetailTexts::new(gettext("Recurring Payment"), &value), Some(&button))
}

/// That row of a payment that may belong to the recurring payment `name`, with
/// the question and its answers. "Mark as Recurring…" is in the menu.
fn suggestion_detail(name: &str) -> gtk::ListBoxRow {
    let [yes, no] = suggestion_buttons(name);
    yes.set_action_name(Some("row.suggestion-yes"));
    no.set_action_name(Some("row.suggestion-no"));
    let row = detail_row(&kontofux_app::report_text::suggested_series(name), &[&yes, &no]);
    row.add_css_class("property");
    keep_in_view(&row);
    row
}

/// "Yes" and "No" to whether a payment belongs to the recurring payment `name`.
pub(crate) fn suggestion_buttons(name: &str) -> [gtk::Button; 2] {
    let names = kontofux_app::report_text::suggested_answers(name);
    let buttons = [gettext("Yes"), gettext("No")].map(|label| gtk::Button::with_label(&label));
    for (button, name) in buttons.iter().zip(&names) {
        button.update_property(&[gtk::accessible::Property::Label(name)]);
    }
    buttons
}

/// How many rows a section of the details shows before "Show More": a batch
/// may have a thousand payments.
const SECTION_ROWS: usize = 20;

/// How many rows each "Show More" of a section adds: rows are made and
/// measured on the main thread (980 took about 400 ms), again at each width.
const MORE_ROWS: usize = 100;

/// `section` as a row that opens to its rows, which are made then; `None`
/// if it has none.
fn section(section: Section) -> Option<gtk::ListBoxRow> {
    let Section { title, subtitle, rows } = section;
    if rows.is_empty() {
        return None;
    }
    let expander = plain_text::expander_row(&title, &subtitle);
    keep_in_view(&expander);
    let rows = RefCell::new(rows);
    expander.connect_expanded_notify(move |expander| {
        let mut rows = rows.take();
        // A few more than fit are shown at once rather than behind a button.
        let later =
            if rows.len() > SECTION_ROWS + SECTION_ROWS / 2 { rows.split_off(SECTION_ROWS) } else { Vec::new() };
        rows.iter().for_each(|texts| expander.add_row(&detail(texts, None)));
        if !later.is_empty() {
            expander.add_row(&show_all_row(expander, later));
        }
    });
    Some(expander.upcast())
}

/// The last row of the section `expander`, which adds the rows of `later`
/// before itself, [`MORE_ROWS`] at a time, and goes with the last of them.
fn show_all_row(expander: &adw::ExpanderRow, later: Vec<DetailTexts>) -> adw::ButtonRow {
    let row = plain_text::button_row(&show_more_text(later.len()));
    keep_in_view(&row);
    let (expander, later) = (expander.downgrade(), RefCell::new(later));
    row.connect_activated(move |row| {
        let Some(expander) = expander.upgrade() else { return };
        let mut rest = later.take();
        let next: Vec<DetailTexts> = rest.drain(..rest.len().min(MORE_ROWS)).collect();
        // Rows are added at the end: the button goes and, if more are
        // left, comes back after them.
        expander.remove(row);
        let added: Vec<gtk::ListBoxRow> = next.iter().map(|texts| detail(texts, None)).collect();
        added.iter().for_each(|added| expander.add_row(added));
        if !rest.is_empty() {
            row.set_title(&show_more_text(rest.len()));
            expander.add_row(row);
            later.replace(rest);
        }
        // The focus was on the button: the first row added gets it.
        if let Some(first) = added.first() {
            first.grab_focus();
        }
    });
    row
}

/// "Show 100 More": what the next "Show More" of `left` rows adds.
fn show_more_text(left: usize) -> String {
    let count = left.min(MORE_ROWS);
    // Translators: shows the next {n} rows of a list.
    ngettext("Show {n} More", "Show {n} More", to_u32(count)).replace("{n}", &count.to_string())
}

/// Scrolls the list to `widget` when the keyboard focus goes into it. The
/// list view scrolls to its items only, and the item of an expanded
/// transaction can be much higher than the window: its rows and those of
/// its opened sections would go out of sight.
fn keep_in_view(widget: &impl IsA<gtk::Widget>) {
    let focus = gtk::EventControllerFocus::new();
    focus.connect_enter(|controller| {
        let Some(widget) = controller.widget() else { return };
        let Some(list) = widget.ancestor(gtk::ListView::static_type()).and_downcast::<gtk::ListView>() else {
            return;
        };
        let Some(adjustment) = list.vadjustment() else { return };
        // Within a row higher than the list, the widget with the focus.
        let focused = widget.root().and_then(|root| root.focus()).filter(|focus| focus.is_ancestor(&widget));
        let shown = focused.as_ref().unwrap_or(&widget);
        let Some(bounds) = shown.compute_bounds(&list) else { return };
        let top = adjustment.value() + f64::from(bounds.y());
        adjustment.clamp_page(top, top + f64::from(bounds.height()));
    });
    widget.add_controller(focus);
}

/// A row of a transaction's expanded details, with `button` if it offers to
/// change something.
///
/// Nothing in it may need more room than the rows of the list have: the
/// list is as wide as its widest row needs, so one long value would push
/// every row's amount out of the window (see [`detail_row`]).
fn detail(texts: &DetailTexts, button: Option<&gtk::Button>) -> gtk::ListBoxRow {
    let row = detail_row(texts, &Vec::from_iter(button));
    row.add_css_class("property");
    keep_in_view(&row);
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_app::row_columns::AmountRange;
    use kontofux_app::transaction_rows::row_states;
    use kontofux_core::reports::TransferFound;
    use kontofux_core::test_support::{big_database, BigDatabase};
    use kontofux_core::{BookingStatus, Currency, DecimalSeparator, Money, Transaction};

    const CTRL: gdk::ModifierType = gdk::ModifierType::CONTROL_MASK;
    const SHIFT: gdk::ModifierType = gdk::ModifierType::SHIFT_MASK;
    const NONE: gdk::ModifierType = gdk::ModifierType::empty();

    #[test]
    fn a_provisional_entry_says_what_the_bank_announced() {
        assert_eq!(row_states(true, BookingStatus::Booked), "");
        assert_eq!(row_states(false, BookingStatus::Pending), "Unreviewed, Pending");
        assert_eq!(row_states(true, BookingStatus::Future), "Future");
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

    /// A view whose callbacks do nothing.
    fn view() -> Rc<TransactionsView> {
        view_with_details(TransactionDetails::default)
    }

    /// A view with the given details in every expanded row.
    fn view_with_details(details: fn() -> TransactionDetails) -> Rc<TransactionsView> {
        TransactionsView::new(TransactionsCallbacks {
            on_create_requested: Box::new(|| {}),
            transfer_targets: Rc::new(|_| Default::default()),
            on_edit_requested: Box::new(|_| {}),
            on_delete_requested: Box::new(|_| {}),
            on_reviewed_changed: Box::new(|_, _| {}),
            on_batch_edit: Box::new(|_, _| {}),
            on_category_requested: Box::new(|_| {}),
            on_recurring_requested: Box::new(|_| {}),
            on_suggestion_answered: Box::new(|_, _| {}),
            on_transfer_changed: Box::new(|_, _| {}),
            on_depot_record_requested: Box::new(|_| {}),
            on_return_debit_requested: Box::new(|id| RETURN_ASKED.store(id, Ordering::SeqCst)),
            offers_payee: Box::new(|_| false),
            on_save_payee_requested: Box::new(|_| {}),
            on_selection_cleared: Box::new(|| {}),
            details: Box::new(move |_| details()),
        })
    }

    /// The first widget in `widget` with the style class `class`, shown.
    fn find(widget: &gtk::Widget, class: &str) -> Option<gtk::Widget> {
        if widget.is_visible() && widget.has_css_class(class) {
            return Some(widget.clone());
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            if let Some(found) = find(&widget, class) {
                return Some(found);
            }
            child = widget.next_sibling();
        }
        None
    }

    /// Transaction rows as different as they come: amounts from cents to
    /// millions, with and without category, transfers, pending ones, long
    /// and missing texts.
    fn mixed_rows() -> Vec<Row> {
        let category = |name: &str, source| CategoryLabel { name: Rc::new(SharedName::new(name)), source };
        let transfer = |name: Option<&str>| TransferLabel {
            account: name.map(|name| Rc::new(SharedName::new(name))),
            incoming: false,
            found: TransferFound::Marked,
        };
        let long = "Groceries and everything else the household needs › Supermarket around the corner";
        let chf = Currency::new("CHF").unwrap();
        let rows = [
            (-254, Currency::EUR, "REWE", "Card payment", None, None, BookingStatus::Booked),
            (
                -123_456,
                Currency::EUR,
                "",
                "",
                Some(category("Rent", CategorySource::Manual)),
                None,
                BookingStatus::Pending,
            ),
            (
                123_456_789,
                Currency::EUR,
                "A company whose name is so long that no list has enough room to show all of it in a single line",
                "A purpose that also goes on and on, over more than one line whatever room there is for it in a row, \
                 and then some more",
                Some(category(long, CategorySource::Automatic)),
                None,
                BookingStatus::Future,
            ),
            (-8_888_888, chf, "Savings", "Transfer", None, Some(transfer(Some(long))), BookingStatus::Booked),
            (-100, Currency::EUR, "Savings", "", None, Some(transfer(None)), BookingStatus::Pending),
        ];
        rows.into_iter()
            .zip(1..)
            .map(|((minor, currency, counterparty, purpose, category, transfer, status), id)| {
                let tx = Transaction {
                    id,
                    amount: Money::from_minor(minor, currency),
                    counterparty: counterparty.into(),
                    purpose: purpose.into(),
                    status,
                    checkmark: id % 2 == 0,
                    ..Transaction::default()
                };
                let labels = RowLabels { category, transfer, recurring: None, suggested: None };
                Row::Transaction(Rc::new(TransactionRow::new(&Arc::new(tx), labels)))
            })
            .collect()
    }

    /// Lays `widgets` out in a list `width` wide.
    fn lay_out(widgets: &ItemWidgets, width: i32) {
        let (_, height, _, _) = widgets.stack.measure(gtk::Orientation::Vertical, width);
        widgets.stack.allocate(width, height, -1, None);
    }

    /// Where `widget` starts and ends in its row.
    fn span(widgets: &ItemWidgets, widget: &impl IsA<gtk::Widget>) -> (f32, f32) {
        let bounds = widget.compute_bounds(&widgets.stack).expect("laid out in the row");
        (bounds.x(), bounds.x() + bounds.width())
    }

    /// Details as long as they come, with spaces and without.
    fn long_details() -> TransactionDetails {
        let details = details_of(Transaction {
            counterparty_iban: Some("MT84 MALT 0110 0001 2345 MTLC AST0 01S".into()),
            counterparty_bic: Some("MALTMTMTXXX".into()),
            comment: Some("Paid for everybody, they give it back at the end of the month ".repeat(5)),
            mandate_reference: Some("MANDATE-2026-0815-4711-ABCDEFGHIJKL".into()),
            end_to_end_reference: Some("W".repeat(140)),
            return_reason: Some("AC04".into()),
            booking_text: Some("Donaudampfschifffahrtsgesellschaftskapitän".into()),
            extras: kontofux_app::bank_details::samples::everything(),
            ..Transaction::default()
        });
        let ibans = details.payment.iter().filter(|texts| texts.value.iban.is_some()).count();
        assert_eq!(ibans, 1, "shown in the wider IBAN font");
        assert!(details.batch.rows.len() > 3, "with the payments of a batch");
        details
    }

    /// What the app shows of `tx`, in a list of one account.
    fn details_of(tx: Transaction) -> TransactionDetails {
        kontofux_app::transaction_details::transaction_details(&Database::empty(), &tx, Default::default())
    }

    /// The rooms lists of each width have at least with text `scale` times
    /// its normal size: in the least window (360 pixels) and from each
    /// breakpoint on, less the list's margins.
    fn least_rooms(scale: f64) -> Vec<(WidthClass, i32)> {
        let sides = [
            (WidthClass::Tight, 0.0, row_columns::TIGHT_MAX_WIDTH),
            (WidthClass::Narrow, row_columns::TIGHT_MAX_WIDTH, row_columns::NARROW_MAX_WIDTH),
            (WidthClass::Medium, row_columns::NARROW_MAX_WIDTH, row_columns::MEDIUM_MAX_WIDTH),
            (WidthClass::Wide, row_columns::MEDIUM_MAX_WIDTH, f64::INFINITY),
        ];
        sides
            .into_iter()
            .filter(|(_, _, most)| most * scale >= 360.0)
            .map(|(width, least, _)| (width, ((least * scale) as i32 + 1).max(360) - 2 * 16))
            .collect()
    }

    /// The button in `widget` with the action `name`.
    fn find_action(widget: &gtk::Widget, name: &str) -> Option<gtk::Button> {
        if let Some(button) = widget.downcast_ref::<gtk::Button>().filter(|b| b.action_name().as_deref() == Some(name))
        {
            return Some(button.clone());
        }
        std::iter::successors(widget.first_child(), gtk::Widget::next_sibling)
            .find_map(|child| find_action(&child, name))
    }

    /// The list is as wide as its widest row needs, so a single one that
    /// needs more than there is cuts off the amounts of all.
    #[test]
    fn no_expanded_row_is_wider_than_the_list() {
        crate::display_test::with_gtk(|| {
            let view = view_with_details(long_details);
            let state = &view.state;
            let rows = mixed_rows();
            state.expanded.borrow_mut().extend(rows.iter().filter_map(Row::transaction).map(|row| row.id));
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                // What opens further down is the same in every row and width.
                let opened = section(long_details().more).and_downcast::<adw::ExpanderRow>().unwrap();
                opened.set_expanded(true);
                let least = opened.measure(gtk::Orientation::Horizontal, -1).0;
                assert!(
                    crate::display_test::labels(opened.upcast_ref()).len() > 40 && least <= 328,
                    "{scale}: {least}"
                );
                for (width, room) in least_rooms(scale) {
                    // Expanded in a list of another width before.
                    for before in [width, WidthClass::Tight, WidthClass::Wide] {
                        for selecting in [false, true] {
                            state.selection_mode.set(selecting);
                            state.set_columns(Columns { width: before, ..Columns::default() });
                            for row in &rows {
                                let widgets = ItemWidgets::new(state);
                                widgets.bind(row.clone(), state);
                                assert!(widgets.details.borrow().len() > 10, "not expanded");
                                // As long as their German texts.
                                let item = widgets.stack.upcast_ref();
                                for (name, text) in [
                                    ("row.transfer", "Als Umbuchung markieren"),
                                    ("row.category", "Ändern …"),
                                    ("row.recurring", "Bearbeiten …"),
                                ] {
                                    let button = find_action(item, name).expect("an expanded row has its buttons");
                                    button.set_label(text);
                                }
                                widgets.set_columns(Columns { width, ..Columns::default() });
                                for detail in widgets.details.borrow().iter() {
                                    let least = detail.measure(gtk::Orientation::Horizontal, -1).0;
                                    assert!(
                                        least <= room,
                                        "{scale} {width:?} {}: {least}",
                                        crate::display_test::labels(detail.upcast_ref())[0].label()
                                    );
                                }
                                widgets.unbind();
                            }
                        }
                    }
                }
            }
        });
    }

    #[test]
    fn every_text_of_the_details_can_be_read_and_selected() {
        crate::display_test::with_gtk(|| {
            let value = "a value with many words ".repeat(20);
            let texts = DetailTexts::new("Transfer", &value).with_note(Some("marked by you".into()));
            let button = gtk::Button::with_label("Mark as a transfer between accounts");
            button.set_action_name(Some("row.test"));
            for (detail, buttons) in [(detail(&texts, None), 0), (detail(&texts, Some(&button)), 1)] {
                let row = detail.upcast_ref::<gtk::Widget>();
                row.measure(gtk::Orientation::Horizontal, -1);
                let (_, height, _, _) = row.measure(gtk::Orientation::Vertical, 328);
                row.allocate(328, height, -1, None);
                let inside = |widget: &gtk::Widget| {
                    let bounds = widget.compute_bounds(row).unwrap();
                    assert!(bounds.x() >= 0.0 && bounds.x() + bounds.width() <= 328.0, "{bounds:?}");
                    assert!(bounds.y() >= 0.0 && bounds.y() + bounds.height() <= height as f32, "{bounds:?}");
                };
                for class in ["title", "subtitle", "caption"] {
                    let label = crate::display_test::labels(row).into_iter().find(|label| label.has_css_class(class));
                    let label = label.unwrap();
                    assert!(!label.layout().is_ellipsized(), "{class}");
                    assert_eq!(label.is_selectable(), class == "subtitle", "{class}");
                    inside(label.upcast_ref());
                }
                let shown: Vec<_> = crate::display_test::labels(row).iter().map(|label| label.text()).collect();
                assert!(shown.iter().any(|text| *text == value));
                let found = find_action(row, "row.test");
                assert_eq!(found.iter().count(), buttons);
                found.iter().for_each(|button| inside(button.upcast_ref()));
            }
        });
    }

    /// Every value banks send, as long as they usually are, for money out and
    /// in and with notes.
    fn everyday_details() -> Vec<DetailTexts> {
        let text = |text: &str| Some(text.to_owned());
        let out = Transaction {
            amount: Money::from_minor(-100, Currency::EUR),
            counterparty: "Hausverwaltung Schmidt".into(),
            purpose: "Miete Dezember\nMusterstr. 12".into(),
            booking_date: kontofux_core::Date::new(2026, 12, 11).unwrap(),
            value_date: kontofux_core::Date::new(2026, 12, 14),
            counterparty_iban: text("DE02120300000000202051"),
            counterparty_bic: text("BYLADEM1001"),
            comment: text("Geteilt mit Erika"),
            mandate_reference: text("M-2026-0815"),
            creditor_id: text("DE98ZZZ09999999999"),
            end_to_end_reference: text("KFX2026121108154711ABCDEF"),
            customer_reference: text("NSCT2634500012345000000001"),
            purpose_code: text("SALA"),
            transaction_code: text("116"),
            booking_key: text("NTRF"),
            booking_text: text("Überweisungsauftrag"),
            text_key_extension: text("992"),
            primanota_number: text("9310"),
            batch_reference: text("SAMMLER-2026-12-11"),
            provenance: kontofux_core::TransactionProvenance {
                source: kontofux_core::TransactionSource::BankSync { connection_id: 1 },
                bank_ref: text("2026345001234567"),
                ..Default::default()
            },
            extras: kontofux_app::bank_details::samples::everything(),
            ..Transaction::default()
        };
        // The rows of what the bank says more are the same: once is enough.
        let plain = Transaction { extras: Default::default(), ..out.clone() };
        let returned = Transaction { return_reason: text("AC04"), checkmark: true, ..plain.clone() };
        let pending = Transaction {
            amount: Money::from_minor(100, Currency::EUR),
            status: BookingStatus::Pending,
            mandate_reference: None,
            creditor_id: None,
            ..plain
        };
        let mut details: Vec<DetailTexts> = [out, returned, pending]
            .into_iter()
            .map(details_of)
            .inspect(|details| assert!(details.payment.len() > 5))
            .flat_map(|details| [details.payment, details.batch.rows, details.more.rows].concat())
            .collect();
        assert!(details.iter().any(|texts| texts.amount.is_some()), "with the payments of a batch");
        details.push(
            DetailTexts::new("Recipient IBAN", "DE02120300000000202051").with_note(Some("From your transfer".into())),
        );
        let account = [
            kontofux_app::iban_text::Piece::Text("Main Account".into()),
            kontofux_app::iban_text::Piece::Iban("DE02120300000000202051".into()),
        ];
        details.push(DetailTexts::of("Your Account", kontofux_app::iban_text::IbanText::join(account, " · ")));
        details
    }

    #[test]
    fn a_detail_wraps_only_where_it_has_no_room() {
        crate::display_test::with_gtk(|| {
            let mut needless = Vec::new();
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                for language in ["English", "German"] {
                    let mut details: Vec<gtk::ListBoxRow> =
                        everyday_details().iter().map(|texts| detail(texts, None)).collect();
                    let transfer = |account: Option<&str>| TransferLabel {
                        account: account.map(|name| Rc::new(SharedName::new(name))),
                        incoming: false,
                        found: TransferFound::Pair,
                    };
                    let more =
                        details_of(Transaction { purpose_code: Some("SALA".into()), ..Transaction::default() }).more;
                    details.extend(section(Section { title: "Payments in This Batch".into(), ..more.clone() }));
                    details.extend(section(more));
                    details.extend([
                        category_detail(None),
                        category_detail(Some(&CategoryLabel {
                            name: Rc::new(SharedName::new("Groceries")),
                            source: CategorySource::Automatic,
                        })),
                        transfer_detail(None),
                        transfer_detail(Some(&transfer(Some("Emergency Fund")))),
                        transfer_detail(Some(&transfer(None))),
                        recurring_detail(None),
                        suggestion_detail("Hausverwaltung Musterstadt GmbH"),
                        recurring_detail(Some("Monthly · found automatically")),
                    ]);
                    for detail in &details {
                        if language == "German" {
                            crate::display_test::show_german(detail.upcast_ref());
                        }
                        for room in [328, 420, 600, 900] {
                            let found = crate::display_test::needless_breaks(detail, room);
                            let title = crate::display_test::labels(detail.upcast_ref())[0].label();
                            needless.extend(
                                found.into_iter().map(|found| format!("{language} {scale} {room} {title}: {found}")),
                            );
                        }
                    }
                }
            }
            assert!(needless.is_empty(), "{} needless breaks:\n{}", needless.len(), needless.join("\n"));
        });
    }

    /// A batch may have a thousand payments: nothing is made of them before
    /// they are asked for, and then not all at once.
    #[test]
    fn a_section_makes_its_rows_when_it_is_opened() {
        crate::display_test::with_gtk(|| {
            let rows = |count: usize| {
                let rows = (1..=count).map(|n| DetailTexts::new(format!("Payment {n}"), "1,00 €")).collect();
                let row = section(Section { title: "Payments".into(), subtitle: "many".into(), rows }).unwrap();
                row.downcast::<adw::ExpanderRow>().unwrap()
            };
            // The title and subtitle, then a title and a value per row.
            let shown = |row: &adw::ExpanderRow| (crate::display_test::labels(row.upcast_ref()).len() - 2) / 2;
            let batch = rows(1_000);
            assert_eq!(shown(&batch), 0);
            batch.set_expanded(true);
            assert_eq!(shown(&batch), SECTION_ROWS);
            // A hundred at a time, the last ones fewer.
            for (before, title) in [(SECTION_ROWS, "Show 100 More"), (920, "Show 80 More")] {
                let more = find(batch.upcast_ref(), "button").and_downcast::<adw::ButtonRow>().expect("Show More");
                assert_eq!((shown(&batch), more.title().as_str()), (before, title));
                while find(batch.upcast_ref(), "button").is_some() && shown(&batch) < 920 {
                    more.emit_by_name::<()>("activated", &[]);
                }
            }
            find(batch.upcast_ref(), "button")
                .and_downcast::<adw::ButtonRow>()
                .unwrap()
                .emit_by_name::<()>("activated", &[]);
            assert_eq!(shown(&batch), 1_000);
            assert!(find(batch.upcast_ref(), "button").is_none());
            // Closed and opened again.
            batch.set_expanded(false);
            batch.set_expanded(true);
            assert_eq!(shown(&batch), 1_000);

            let few = rows(SECTION_ROWS + 1);
            few.set_expanded(true);
            assert_eq!(shown(&few), SECTION_ROWS + 1, "no button for a single row");
            assert!(section(Section::default()).is_none(), "no section without rows");
        });
    }

    #[test]
    fn headings_fit_the_least_window_with_large_text() {
        crate::display_test::with_gtk(|| {
            let view = view();
            for scale in [1.0, 1.5, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                let widgets = ItemWidgets::new(&view.state);
                // As long as in other languages.
                let texts = [
                    (&widgets.month_label, "Septiembre de 2026"),
                    (&widgets.day, "Donnerstag, 24. September 2026"),
                    (&widgets.day_balance, "-1.234.567,89 €"),
                ];
                for (heading, text) in texts {
                    heading.set_label(text);
                }
                widgets.day_balance.set_visible(true);
                for heading in [widgets.month.upcast_ref::<gtk::Widget>(), widgets.day_heading.upcast_ref()] {
                    let least = heading.measure(gtk::Orientation::Horizontal, -1).0;
                    assert!(least <= 360 - 2 * 16, "{scale}: {least}");
                    for room in [360 - 2 * 16, 600, 900] {
                        let needless = crate::display_test::needless_breaks(heading, room);
                        assert!(needless.is_empty(), "{scale}, {room}: {needless:?}");
                    }
                }
            }
        });
    }

    /// The balances of the days are beside the rows: other ones reach the
    /// headings on screen, their list items' names and nothing else.
    #[test]
    fn the_days_show_their_balances_discreetly() {
        crate::display_test::with_gtk(|| {
            let database = big_database(BigDatabase { accounts: 1, years: 1, per_month: 2 });
            let (view, _, window) = unopened_view();
            let today = kontofux_core::Date::new(2026, 12, 31).unwrap();
            let source =
                Source { database: &database, account_ids: None, analysis: None, settings: Settings::default() };
            let days = || {
                let items = view.state.items.borrow();
                let days = items.iter().filter(|(_, widgets)| matches!(*widgets.bound.borrow(), Some(Row::Day(_))));
                let mut days: Vec<(u32, String, bool, String, String)> = days
                    .map(|(item, widgets)| {
                        let balance = &widgets.day_balance;
                        let shown = (balance.get_visible(), balance.label().into());
                        (item.position(), widgets.day.label().into(), shown.0, shown.1, item.accessible_label().into())
                    })
                    .collect();
                days.sort_unstable();
                days
            };
            view.catch_up(CatchUp::Reload, &source, false);
            assert!(!days().is_empty());
            for (_, date, shown, balance, name) in days() {
                assert_eq!((shown, balance.as_str(), &name), (false, "", &date), "not known");
            }

            let balances = database.balances_per_day(None, today);
            view.set_balances(balances.clone());

            let headings: HashSet<(String, DayHeading)> = balances
                .iter()
                .map(|&(day, balance)| {
                    let date = dates::format_long_date(day);
                    (date.clone(), DayHeading::of(&date, Some(balance), Settings::default()))
                })
                .collect();
            let all_right = || {
                days().into_iter().all(|(_, date, shown, balance, spoken)| {
                    headings.contains(&(date, DayHeading { balance: shown.then_some(balance), spoken }))
                })
            };
            assert!(all_right(), "{:?}", days());
            // A filter hides days, but changes no balance.
            let before = view.state.model.n_items();
            view.state.change_filter(|filter| filter.unreviewed_only = true);
            assert!(view.state.model.n_items() < before && !days().is_empty() && all_right(), "{:?}", days());
            // Never the red of a negative amount: not to be mistaken for one.
            let negative = balances.iter().map(|(day, _)| (*day, Money::from_minor(-1, Currency::EUR))).collect();
            view.set_balances(negative);
            let items = view.state.items.borrow();
            for widgets in items.values().filter(|widgets| widgets.day_balance.get_visible()) {
                assert_eq!(widgets.day_balance.css_classes(), {
                    let mut classes = widgets.day.css_classes();
                    classes.push("numeric".into());
                    classes
                });
            }
            drop(items);
            view.clear();
            assert!(view.state.balances.borrow().is_empty());
            window.destroy();
        });
    }

    /// With text twice as large, amounts in millions don't fit the least
    /// window in any way.
    #[test]
    fn a_list_wider_than_its_window_can_be_scrolled() {
        crate::display_test::with_gtk(|| {
            let view = view();
            assert_ne!(scrolled(&view).hscrollbar_policy(), gtk::PolicyType::Never);
            assert_ne!(scrolled(&view).hscrollbar_policy(), gtk::PolicyType::External);
        });
    }

    /// [`mixed_rows`] with amounts of up to 11 characters.
    fn everyday_rows() -> Vec<Row> {
        let amounts = [-254, -123_456, 250_000, 100, -99_999];
        let row = |(row, minor): (Row, i64)| {
            let row = row.transaction().unwrap();
            let tx = Transaction { amount: Money::from_minor(minor, Currency::EUR), ..Transaction::clone(&row.tx) };
            Row::Transaction(Rc::new(TransactionRow::new(&Arc::new(tx), row.labels.clone())))
        };
        mixed_rows().into_iter().zip(amounts).map(row).collect()
    }

    /// Lays `rows` out in the least room of each width at text `scale`
    /// times its normal size and checks that they fit, with their columns in
    /// the same place in all of them.
    fn check_columns(rows: &[Row], scale: f64, selection_modes: &[bool]) {
        let _scaled = crate::display_test::text_scale(scale);
        let view = view();
        let state = &view.state;
        let amounts = AmountRange::of(rows.iter().filter_map(Row::transaction).map(|row| row.tx.amount));
        // One recycled item and one per row: what a row showed before must
        // not matter.
        let recycled = ItemWidgets::new(state);
        let rooms = least_rooms(scale);
        // Wider and narrower again, as the window is resized.
        for &(width, room) in rooms.iter().chain(rooms.iter().rev()) {
            let case = format!("{width:?} at {scale}");
            state.set_columns(Columns { width, amount_chars: amounts.chars(Settings::default()) });
            recycled.set_columns(state.columns.get());
            let mut places = Vec::new();
            for &selecting in selection_modes {
                state.selection_mode.set(selecting);
                for row in rows {
                    let fresh = ItemWidgets::new(state);
                    for widgets in [&fresh, &recycled] {
                        widgets.bind(row.clone(), state);
                        let (least, _, _, _) = widgets.stack.measure(gtk::Orientation::Horizontal, -1);
                        assert!(least <= room, "{case}: {least} of {room}");
                        lay_out(widgets, room);
                        let arrow = find(widgets.stack.upcast_ref(), "expander-row-arrow").unwrap();
                        let in_column = state.columns.get().category_chars().is_some();
                        let category = in_column.then(|| span(widgets, &widgets.category));
                        let amount = span(widgets, &widgets.amount);
                        places.push((category, amount, span(widgets, &widgets.menu_button), span(widgets, &arrow)));
                        widgets.unbind();
                    }
                }
            }
            assert!(places.iter().all(|place| *place == places[0]), "{case}: {places:#?}");
            let (category, amount, menu, arrow) = places[0];
            assert_eq!(category.is_some(), matches!(width, WidthClass::Wide | WidthClass::Medium), "{case}");
            assert!(category.is_none_or(|(_, end)| end < amount.0), "{case}: {places:?}");
            assert!(menu.1 < arrow.0 && arrow.1 < room as f32, "{case}: {places:?}");
            if width == WidthClass::Tight {
                assert_eq!(menu.1, amount.1, "{case}: the menu button is under the amount");
            } else {
                assert!(amount.1 < menu.0, "{case}: {places:?}");
            }
        }
    }

    /// The mark of a possible duplicate is never cut off (review of slice
    /// 5, 5): it starts the subtitle, whole within its two lines in every
    /// width with large text, in English and with a German-length text;
    /// "Pending" stays below the amount.
    #[test]
    fn the_mark_of_a_possible_duplicate_is_shown_whole() {
        crate::display_test::with_gtk(|| {
            let mut extras = kontofux_core::BankExtras::builder();
            extras.mark(kontofux_core::extras::keys::POSSIBLE_DUPLICATE, true);
            let tx = Transaction {
                id: 1,
                amount: Money::from_minor(-5_410, Currency::EUR),
                counterparty: "REWE Markt GmbH".into(),
                purpose: "Kartenzahlung girocard REWE SAGT DANKE 12345678 Musterstadt".into(),
                status: BookingStatus::Pending,
                extras: extras.build(),
                ..Transaction::default()
            };
            let labels = RowLabels { category: None, transfer: None, recurring: None, suggested: None };
            let row = Row::Transaction(Rc::new(TransactionRow::new(&Arc::new(tx), labels)));
            let german = crate::display_test::german("Possible duplicate").unwrap_or("Mögliches Duplikat");
            for scale in [1.0, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                let view = view();
                let state = &view.state;
                let amounts = AmountRange::of(row.transaction().map(|row| row.tx.amount).into_iter());
                for (width, room) in least_rooms(scale) {
                    state.set_columns(Columns { width, amount_chars: amounts.chars(Settings::default()) });
                    let widgets = ItemWidgets::new(state);
                    widgets.bind(row.clone(), state);
                    let subtitle =
                        find(widgets.transaction.upcast_ref(), "subtitle").and_downcast::<gtk::Label>().unwrap();
                    let english = subtitle.text().to_string();
                    for mark in ["Possible duplicate", german] {
                        let text = english.replacen("Possible duplicate", mark, 1);
                        subtitle.set_text(&text);
                        lay_out(&widgets, room);
                        // The subtitle shows two lines: the mark lies
                        // within them, whole (a narrow row may wrap it).
                        let layout = subtitle.layout();
                        let lines = layout.line_count().min(2);
                        let last = layout.line_readonly(lines - 1).expect("a line");
                        let shown = &text[..(last.start_index() + last.length()) as usize];
                        assert!(shown.starts_with(mark), "{scale}, {width:?}, {mark}: shown is {shown:?}");
                    }
                    assert!(widgets.pending.is_visible() && widgets.pending.label() == "Pending");
                }
            }
        });
    }

    #[test]
    fn every_row_has_its_columns_in_the_same_place() {
        crate::display_test::with_gtk(|| {
            for scale in [1.0, 1.1, 1.25] {
                check_columns(&mixed_rows(), scale, &[false, true]);
            }
            check_columns(&everyday_rows(), 1.5, &[false, true]);
            check_columns(&everyday_rows(), 2.0, &[false]);
        });
    }

    #[test]
    fn headings_line_up_with_the_rows_below_them() {
        crate::display_test::with_gtk(|| {
            let view = view();
            let state = &view.state;
            let widgets = ItemWidgets::new(state);
            let bound = |row: Row| {
                widgets.bind(row, state);
                lay_out(&widgets, 800);
            };
            bound(mixed_rows().swap_remove(0));
            let payee = span(&widgets, &find(widgets.transaction.upcast_ref(), "title").unwrap()).0;
            let arrow = span(&widgets, &find(widgets.transaction.upcast_ref(), "expander-row-arrow").unwrap());
            let amount = span(&widgets, &widgets.amount).1;

            let day = kontofux_core::Date::new(2026, 5, 1).unwrap();
            view.set_balances(vec![(day, Money::from_minor(-123_456, Currency::EUR))]);
            bound(Row::Day(day));
            assert_eq!(span(&widgets, &widgets.day).0, payee);
            assert_eq!(span(&widgets, &widgets.day_balance).1, amount, "a day's balance ends where the amounts do");
            for width in [WidthClass::Tight, WidthClass::Narrow, WidthClass::Medium] {
                state.set_columns(Columns { width, ..state.columns.get() });
                widgets.set_columns(state.columns.get());
                bound(mixed_rows().swap_remove(0));
                let amount = span(&widgets, &widgets.amount).1;
                bound(Row::Day(day));
                assert_eq!(span(&widgets, &widgets.day_balance).1, amount, "{width:?}");
            }
            bound(Row::Month((2026, 5)));
            assert_eq!(span(&widgets, &widgets.month_label).0, payee);
            assert_eq!(span(&widgets, &widgets.chevron), arrow);
        });
    }

    #[test]
    fn the_columns_follow_the_room_of_the_list() {
        crate::display_test::with_gtk(|| {
            let view = view();
            let bin = scrolled(&view).parent().and_downcast::<adw::BreakpointBin>().unwrap();
            for (width, class) in [
                (900, WidthClass::Wide),
                (700, WidthClass::Medium),
                (360, WidthClass::Narrow),
                (330, WidthClass::Tight),
                (900, WidthClass::Wide),
            ] {
                bin.measure(gtk::Orientation::Horizontal, -1);
                bin.allocate(width, 400, -1, None);
                assert_eq!(view.state.columns.get().width, class, "{width}");
            }
        });
    }

    /// All of `widget`'s descendants and itself.
    fn with_descendants(widget: &gtk::Widget) -> Vec<gtk::Widget> {
        let children = std::iter::successors(widget.first_child(), gtk::Widget::next_sibling);
        std::iter::once(widget.clone()).chain(children.flat_map(|child| with_descendants(&child))).collect()
    }

    /// Each tooltip set costs a round trip to the X server: set on every
    /// bind they cost several times the rest of it.
    #[test]
    fn binding_a_recycled_row_sets_no_tooltips() {
        crate::display_test::with_gtk(|| {
            let view = view();
            let widgets = ItemWidgets::new(&view.state);
            let set = Rc::new(Cell::new(0));
            for widget in with_descendants(widgets.stack.upcast_ref()) {
                for property in ["tooltip-text", "tooltip-markup", "has-tooltip"] {
                    let set = Rc::clone(&set);
                    widget.connect_notify_local(Some(property), move |_, _| set.set(set.get() + 1));
                }
            }
            for row in mixed_rows() {
                widgets.bind(row, &view.state);
                widgets.unbind();
            }
            assert_eq!(set.get(), 0);

            widgets.amount.set_tooltip_text(Some("seen"));
            assert!(set.get() > 0, "the test would see one");
        });
    }

    /// What scrolling costs per row that comes into view: binding it to a
    /// recycled widget and laying that out. (Before the rows had fixed
    /// columns: 210 µs and 790 µs; with them 37 µs and 375 µs.) Not in the
    /// default suite: how long it takes depends on the machine and what
    /// else it does. Run it with
    /// `cargo test -p kontofux-gnome recycled_row_is_cheap -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn binding_a_recycled_row_is_cheap() {
        crate::display_test::with_gtk(|| {
            let view = view();
            let state = &view.state;
            let rows = mixed_rows();
            let items: Vec<Rc<ItemWidgets>> = (0..100).map(|_| ItemWidgets::new(state)).collect();
            let pass = |n: usize| {
                let (mut bind, mut layout) = (Duration::ZERO, Duration::ZERO);
                for (i, widgets) in items.iter().enumerate() {
                    let started = Instant::now();
                    widgets.unbind();
                    widgets.bind(rows[(i + n) % rows.len()].clone(), state);
                    bind += started.elapsed();
                    let started = Instant::now();
                    lay_out(widgets, 800);
                    layout += started.elapsed();
                }
                (bind / 100, layout / 100)
            };
            pass(0);
            // The best of some passes: the machine may be busy.
            let passes: Vec<(Duration, Duration)> = (1..10).map(pass).collect();
            let bind = passes.iter().map(|(bind, _)| *bind).min().unwrap();
            let layout = passes.iter().map(|(_, layout)| *layout).min().unwrap();
            eprintln!("per row: bind {bind:?}, layout {layout:?}");
            assert!(bind < Duration::from_micros(200), "{bind:?}");
            assert!(layout < Duration::from_millis(1), "{layout:?}");
        });
    }

    /// A view as before its tab is first shown: not laid out yet, in the
    /// content (800 pixels high) of a window, which is never shown itself
    /// and to be destroyed.
    fn unopened_view() -> (Rc<TransactionsView>, adw::ViewStack, adw::Window) {
        unopened_view_with_details(TransactionDetails::default)
    }

    fn unopened_view_with_details(
        details: fn() -> TransactionDetails,
    ) -> (Rc<TransactionsView>, adw::ViewStack, adw::Window) {
        let view = view_with_details(details);
        let pages = adw::ViewStack::new();
        pages.add_named(&gtk::Label::new(None), Some("other"));
        pages.add_named(view.widget(), Some("transactions"));
        // A list view has rows only in a window.
        let window = adw::Window::builder().content(&pages).build();
        lay_out_pages(&pages);
        (view, pages, window)
    }

    fn lay_out_pages(pages: &adw::ViewStack) {
        pages.measure(gtk::Orientation::Horizontal, -1);
        pages.measure(gtk::Orientation::Vertical, 900);
        pages.allocate(900, 800, -1, None);
    }

    fn scrolled(view: &TransactionsView) -> gtk::ScrolledWindow {
        let list_view = view.state.list_view.get().and_then(glib::WeakRef::upgrade).unwrap();
        list_view.parent().and_downcast().unwrap()
    }

    /// How far `view`'s list is scrolled down.
    fn position_of(view: &TransactionsView) -> gtk::Adjustment {
        scrolled(view).vadjustment()
    }

    /// The rows `view`'s items with widgets show, by position.
    fn built(view: &TransactionsView) -> Vec<(u32, Row)> {
        let items = view.state.items.borrow();
        let mut rows: Vec<(u32, Row)> = items
            .iter()
            .filter_map(|(item, widgets)| Some((item.position(), widgets.bound.borrow().clone()?)))
            .collect();
        rows.sort_unstable_by_key(|(position, _)| *position);
        rows
    }

    /// Building the widgets of every row GTK asks for (about 200) made
    /// opening the tab slow.
    #[test]
    fn only_the_first_screens_rows_get_widgets_at_once_and_the_others_soon() {
        crate::display_test::with_gtk(|| {
            let database = big_database(BigDatabase { accounts: 2, years: 2, per_month: 10 });
            let settings = Settings::default();
            let source = |account_ids| Source { database: &database, account_ids, analysis: None, settings };
            let (view, pages, window) = unopened_view();
            let state = &view.state;
            let on_screen = 800 / first_screen::LEAST_ROW_HEIGHT as usize;
            let in_order = |rows: &[(u32, Row)]| {
                let list = state.list.borrow();
                rows.iter().zip(0..).all(|((position, row), i)| *position == i && list.shown(i as usize) == Some(row))
            };

            pages.set_visible_child_name("transactions");
            view.catch_up(CatchUp::Reload, &source(None), false);
            let asked_for = state.items.borrow().len() + state.waiting.borrow().len();
            assert!(asked_for > 2 * on_screen, "nothing waits: {asked_for}");
            assert_eq!(built(&view).len(), on_screen);
            assert!(in_order(&built(&view)));

            // The first frame builds no others; scrolled down a little, it
            // builds those that come into view.
            lay_out_pages(&pages);
            state.build_waiting(Some(Duration::ZERO));
            assert_eq!(built(&view).len(), on_screen);
            position_of(&view).set_value(400.0);
            state.build_waiting(Some(Duration::ZERO));
            assert_eq!(built(&view).len(), on_screen + 400 / first_screen::LEAST_ROW_HEIGHT as usize);
            assert!(in_order(&built(&view)));

            state.build_waiting(None);
            assert!(state.waiting.borrow().is_empty());
            assert_eq!(built(&view).len(), asked_for);
            assert!(in_order(&built(&view)));

            // Another account, shown from its top wherever the list was.
            view.catch_up(CatchUp::Reload, &source(Some(&[1])), true);
            assert_eq!(position_of(&view).value(), 0.0);
            assert!(!state.waiting.borrow().is_empty());
            assert_eq!(built(&view).len(), on_screen);
            assert!(in_order(&built(&view)));

            // Nothing is left to build once the database locks.
            view.clear();
            assert!(state.waiting.borrow().is_empty() && state.items.borrow().is_empty());
            window.destroy();
        });
    }

    /// Scrolls `view`'s laid-out list far down, where every row has its
    /// widgets.
    fn scroll_far_down(view: &TransactionsView, pages: &adw::ViewStack) {
        let position = position_of(view);
        position.set_value(position.upper() / 2.0);
        for _ in 0..2 {
            lay_out_pages(pages);
            view.state.build_waiting(None);
        }
        assert!(position.value() > 10.0 * position.page_size(), "{}", position.value());
    }

    /// Checks that `view` got new rows, shown from the top, of which only
    /// those of the first screen have widgets before the next frames.
    fn assert_starts_at_the_top(view: &TransactionsView, pages: &adw::ViewStack, case: &str) {
        let first_screen: Vec<u32> = (0..800 / first_screen::LEAST_ROW_HEIGHT as u32).collect();
        for _ in 0..2 {
            let positions: Vec<u32> = built(view).iter().map(|(position, _)| *position).collect();
            assert_eq!(positions, first_screen, "{case}");
            assert!(!view.state.waiting.borrow().is_empty(), "{case}");
            lay_out_pages(pages);
            assert_eq!(position_of(view).value(), 0.0, "{case}");
            view.state.build_waiting(Some(Duration::ZERO));
        }
        view.state.build_waiting(None);
        lay_out_pages(pages);
        assert_eq!(position_of(view).value(), 0.0, "{case}");
    }

    /// Other rows used to start at their end when the first one was
    /// another (rows have no height before they are laid out), and all
    /// about 200 rows GTK asks for got their widgets at once.
    #[test]
    fn a_revealed_transaction_is_shown_expanded_and_focused_even_before_it_is_loaded() {
        crate::display_test::with_gtk(|| {
            let database = big_database(BigDatabase { accounts: 1, years: 3, per_month: 10 });
            // An old one, far down the list, in a month collapsed below.
            let old = database.transactions.iter().min_by_key(|tx| (tx.booking_date, tx.id)).unwrap().id;
            let (view, pages, window) = unopened_view();
            pages.set_visible_child_name("transactions");
            // Asked for before the rows are there: shown once they are.
            view.reveal(old);
            assert_eq!(view.state.reveal.get(), Some(old));
            let source =
                Source { database: &database, account_ids: None, analysis: None, settings: Settings::default() };
            view.catch_up(CatchUp::Reload, &source, true);
            lay_out_pages(&pages);
            assert_eq!(view.state.reveal.get(), None);
            assert!(view.state.list.borrow().position_of(old).is_some());
            assert!(view.state.expanded.borrow().contains(&old));

            // Again, with its month collapsed and a search hiding it.
            view.state.expanded.borrow_mut().clear();
            let month = view.state.list.borrow().month_of(old).unwrap();
            view.state.set_collapsed(month, true);
            view.search_entry.set_text("no such text");
            view.state.change_filter(|filter| filter.set_search("no such text"));
            view.reveal(old);
            lay_out_pages(&pages);
            assert!(!view.state.list.borrow().is_collapsed(month));
            assert!(view.state.list.borrow().position_of(old).is_some(), "the search is cleared");
            assert_eq!(view.search_entry.text(), "");
            assert!(view.state.expanded.borrow().contains(&old));
            let list_view = view.state.list_view.get().and_then(glib::WeakRef::upgrade).unwrap();
            assert!(position_of(&view).value() > 0.0, "scrolled down to it");
            assert!(list_view.focus_child().is_some(), "a row has the focus");
            window.destroy();
        });
    }

    #[test]
    fn other_rows_start_at_the_top_however_far_down_the_list_was() {
        crate::display_test::with_gtk(|| {
            let mut database = big_database(BigDatabase { accounts: 3, years: 4, per_month: 10 });
            // The newest month of account 2 is another, that of 3 the same.
            let end = kontofux_core::Date::new(2026, 6, 1).unwrap();
            database.transactions.retain(|tx| tx.account_id != 2 || tx.booking_date < end);
            let (view, pages, window) = unopened_view();
            let show = |account: u64, to_top| {
                let source = Source {
                    database: &database,
                    account_ids: Some(&[account]),
                    analysis: None,
                    settings: Settings::default(),
                };
                view.catch_up(CatchUp::Reload, &source, to_top);
            };
            pages.set_visible_child_name("transactions");
            show(1, false);
            lay_out_pages(&pages);

            for (case, account) in [("another newest month", 2), ("back", 1), ("the same newest month", 3)] {
                scroll_far_down(&view, &pages);
                show(account, true);
                assert_starts_at_the_top(&view, &pages, case);
            }
            for order in ["oldest", "newest"] {
                scroll_far_down(&view, &pages);
                view.actions.activate_action("sort", Some(&order.to_variant()));
                assert_starts_at_the_top(&view, &pages, order);
            }

            // Leaving a figure's transactions for another account changes
            // the rows twice before they are laid out.
            let ids = database.transactions.iter().filter(|tx| tx.booking_date.year() < 2026).map(|tx| tx.id).collect();
            view.set_selection(Some(TransactionSelection { label: String::new(), ids }));
            lay_out_pages(&pages);
            scroll_far_down(&view, &pages);
            view.set_selection(None);
            show(2, true);
            assert_starts_at_the_top(&view, &pages, "without the selection");

            // From a list that has nothing to show.
            scroll_far_down(&view, &pages);
            view.set_selection(Some(TransactionSelection { label: String::new(), ids: HashSet::new() }));
            lay_out_pages(&pages);
            view.set_selection(None);
            show(1, true);
            assert_starts_at_the_top(&view, &pages, "from an empty list");
            window.destroy();
        });
    }

    /// With a search, another account's rows come once their search texts
    /// are built on a worker thread.
    #[test]
    fn rows_that_waited_for_their_search_texts_start_at_the_top() {
        crate::display_test::with_gtk(|| {
            let mut database = big_database(BigDatabase { accounts: 2, years: 10, per_month: 20 });
            let end = kontofux_core::Date::new(2026, 6, 1).unwrap();
            database.transactions.retain(|tx| tx.account_id != 2 || tx.booking_date < end);
            let (view, pages, window) = unopened_view();
            let show = |account: u64, to_top| {
                let source = Source {
                    database: &database,
                    account_ids: Some(&[account]),
                    analysis: None,
                    settings: Settings::default(),
                };
                view.catch_up(CatchUp::Reload, &source, to_top);
            };
            let wait_for = |done: &dyn Fn() -> bool| {
                let started = Instant::now();
                while !done() {
                    assert!(started.elapsed() < Duration::from_secs(60), "the worker never finished");
                    glib::MainContext::default().iteration(false);
                }
            };
            pages.set_visible_child_name("transactions");
            show(1, false);
            view.state.change_filter(|filter| filter.set_search("sagt danke"));
            wait_for(&|| view.state.list.borrow().filter().has_search());
            lay_out_pages(&pages);
            scroll_far_down(&view, &pages);
            let before = position_of(&view).value();

            show(2, true);
            assert!(view.state.deferred.borrow().is_some(), "nothing to wait for");
            assert_eq!(position_of(&view).value(), before, "the old rows stay until then");
            wait_for(&|| view.state.deferred.borrow().is_none());

            assert!(view.state.list.borrow().rows().iter().all(|row| match row {
                Row::Transaction(row) => row.tx.account_id == 2,
                _ => true,
            }));
            assert_starts_at_the_top(&view, &pages, "after waiting");
            window.destroy();
        });
    }

    #[test]
    fn a_reload_of_the_same_accounts_keeps_the_scroll_position() {
        crate::display_test::with_gtk(|| {
            let mut database = big_database(BigDatabase { accounts: 1, years: 4, per_month: 10 });
            let (view, pages, window) = unopened_view();
            pages.set_visible_child_name("transactions");
            let reload = |database: &Database| {
                let source = Source { database, account_ids: None, analysis: None, settings: Settings::default() };
                view.catch_up(CatchUp::Reload, &source, false);
                lay_out_pages(&pages);
            };
            reload(&database);
            scroll_far_down(&view, &pages);
            let position = position_of(&view);
            let before = position.value();

            reload(&database);
            assert_eq!(position.value(), before);
            // A new transaction at the top.
            let mut new = Transaction::clone(&database.transactions[0]);
            new.id = 1_000_000;
            new.booking_date = kontofux_core::Date::new(2026, 12, 31).unwrap();
            database.transactions.push(new);
            reload(&database);
            assert!((position.value() - before).abs() < position.page_size(), "{} {before}", position.value());
            window.destroy();
        });
    }

    /// Runs what `view`'s list binds to `key`, as for a key pressed on a
    /// heading, and lays the list out. Returns the position of the row with
    /// the keyboard focus then.
    fn run_binding(view: &TransactionsView, pages: &adw::ViewStack, key: gdk::Key) -> Option<u32> {
        let list_view = view.state.list_view.get().and_then(glib::WeakRef::upgrade).unwrap();
        let shortcut = crate::display_test::shortcuts(&list_view)
            .into_iter()
            .find(|shortcut| {
                let trigger = shortcut.trigger().and_downcast::<gtk::KeyvalTrigger>();
                trigger.is_some_and(|trigger| trigger.keyval() == key && trigger.modifiers().is_empty())
            })
            .expect("a list view moves by this key");
        let action = shortcut.action().unwrap();
        action.activate(gtk::ShortcutActionFlags::empty(), &list_view, shortcut.arguments().as_ref());
        lay_out_pages(pages);
        focused(view)
    }

    /// The arrow keys, Tab and the Page keys stop before a row that can't
    /// take the focus.
    #[test]
    fn every_row_can_take_the_keyboard_focus() {
        crate::display_test::with_gtk(|| {
            let database = big_database(BigDatabase { accounts: 1, years: 1, per_month: 2 });
            let (view, _, window) = unopened_view();
            let source =
                Source { database: &database, account_ids: None, analysis: None, settings: Settings::default() };
            view.catch_up(CatchUp::Reload, &source, false);
            view.state.build_waiting(None);
            let items: Vec<gtk::Widget> =
                view.state.items.borrow().values().filter_map(|widgets| widgets.stack.parent()).collect();
            assert_eq!(items.len(), view.state.model.n_items() as usize);
            for item in items {
                assert!(item.grab_focus());
                assert!(focused(&view).is_some());
            }
            window.destroy();
        });
    }

    /// Going backwards, the row with the focus used to take it again.
    #[test]
    fn the_keyboard_focus_moves_through_every_row_in_both_directions() {
        crate::display_test::with_gtk(|| {
            let database = big_database(BigDatabase { accounts: 1, years: 1, per_month: 2 });
            let (view, _, window) = unopened_view_with_details(long_details);
            let source =
                Source { database: &database, account_ids: None, analysis: None, settings: Settings::default() };
            view.catch_up(CatchUp::Reload, &source, false);
            view.state.build_waiting(None);
            let list_view = view.state.list_view.get().and_then(glib::WeakRef::upgrade).unwrap();
            let last = view.state.model.n_items() - 1;
            let expanded = built(&view).into_iter().find_map(|(_, row)| match row {
                Row::Transaction(row) => Some(row.id),
                _ => None,
            });

            for (expand, selecting) in [(false, false), (true, false), (false, true), (true, true)] {
                for widgets in view.state.items.borrow().values() {
                    let id = widgets.bound_transaction();
                    widgets.transaction.set_expanded(expand && id.is_some() && id == expanded);
                }
                view.state.set_selection_mode(selecting);
                for (direction, rows) in [
                    (gtk::DirectionType::TabForward, (0..=last).collect::<Vec<_>>()),
                    (gtk::DirectionType::Down, (0..=last).collect()),
                    (gtk::DirectionType::TabBackward, (0..=last).rev().collect()),
                    (gtk::DirectionType::Up, (0..=last).rev().collect()),
                ] {
                    let case = format!("{direction:?}, expanded: {expand}, selecting: {selecting}");
                    let row_at = |position| {
                        let items = view.state.items.borrow();
                        let (_, widgets) = items.iter().find(|(item, _)| item.position() == position).unwrap();
                        Rc::clone(widgets)
                    };
                    row_at(rows[0]).stack.parent().unwrap().grab_focus();
                    let mut passed = vec![focused(&view).expect("the first row takes the focus")];
                    // In a window that isn't shown only the rows take the
                    // focus, not what else is in them.
                    while passed.len() < rows.len() && list_view.child_focus(direction) {
                        passed.push(focused(&view).expect("a row takes the focus"));
                    }
                    assert_eq!(passed, rows, "{case}");
                    let transaction = (0..=last).map(row_at).find(|row| row.bound_transaction().is_some()).unwrap();
                    transaction.stack.grab_focus();
                    assert!(!transaction.stack.child_focus(direction), "{case}: the row keeps the focus");
                }
            }
            window.destroy();
        });
    }

    /// The item widgets of `view` bound to a transaction, first by position.
    fn first_transaction(view: &TransactionsView) -> Rc<ItemWidgets> {
        let items = view.state.items.borrow();
        let mut transactions: Vec<(u32, Rc<ItemWidgets>)> = items
            .iter()
            .filter(|(_, widgets)| widgets.bound_transaction().is_some())
            .map(|(item, widgets)| (item.position(), Rc::clone(widgets)))
            .collect();
        transactions.sort_unstable_by_key(|(position, _)| *position);
        transactions.into_iter().next().expect("a transaction is shown").1
    }

    /// The list view scrolls to its items only: the rows of an expanded
    /// one far below the window's edge stayed out of sight with the focus.
    #[test]
    fn the_list_follows_the_keyboard_focus_into_an_expanded_row() {
        crate::display_test::with_gtk(|| {
            let database = big_database(BigDatabase { accounts: 1, years: 1, per_month: 2 });
            let (view, pages, window) = unopened_view_with_details(long_details);
            let source =
                Source { database: &database, account_ids: None, analysis: None, settings: Settings::default() };
            pages.set_visible_child_name("transactions");
            view.catch_up(CatchUp::Reload, &source, false);
            view.state.build_waiting(None);
            lay_out_pages(&pages);
            let widgets = first_transaction(&view);
            widgets.transaction.set_expanded(true);
            lay_out_pages(&pages);
            let list_view = view.state.list_view.get().and_then(glib::WeakRef::upgrade).unwrap();
            let last = widgets.details.borrow().last().cloned().expect("details");
            let below = last.compute_bounds(&list_view).unwrap();
            let page = position_of(&view).page_size();
            assert!(f64::from(below.y()) > page, "far below the window: {} of {page}", below.y());

            assert!(last.grab_focus());
            lay_out_pages(&pages);

            assert!(position_of(&view).value() > 0.0);
            let shown = last.compute_bounds(&list_view).unwrap();
            assert!(shown.y() >= 0.0 && f64::from(shown.y() + shown.height()) <= page, "{shown:?} in {page}");
            window.destroy();
        });
    }

    /// The details a row shows now: read when it was expanded, and again
    /// after a change that touched it.
    static CHANGED_DETAILS: AtomicBool = AtomicBool::new(false);

    fn changing_details() -> TransactionDetails {
        let sent = CHANGED_DETAILS.load(Ordering::SeqCst).then(|| DetailTexts::new("Sent With Kontofux", "Transfer"));
        TransactionDetails {
            payment: std::iter::once(DetailTexts::new("Purpose", "Rent")).chain(sent).collect(),
            ..TransactionDetails::default()
        }
    }

    /// The transaction a test's view asked to return.
    static RETURN_ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn returnable_details() -> TransactionDetails {
        TransactionDetails { returnable: true, ..TransactionDetails::default() }
    }

    /// Only a direct debit that can be returned has the button, and it asks
    /// for the return of that transaction.
    #[test]
    fn a_direct_debit_offers_its_return_in_its_details() {
        crate::display_test::with_gtk(|| {
            let database = big_database(BigDatabase { accounts: 1, years: 1, per_month: 2 });
            let source =
                Source { database: &database, account_ids: None, analysis: None, settings: Settings::default() };
            let rows = |details| {
                let (view, _, window) = unopened_view_with_details(details);
                view.catch_up(CatchUp::Reload, &source, false);
                view.state.build_waiting(None);
                let widgets = first_transaction(&view);
                widgets.transaction.set_expanded(true);
                let count = widgets.details.borrow().len();
                (view, widgets, window, count)
            };
            let (_plain_view, _, plain_window, plain) = rows(TransactionDetails::default);
            let (_view, widgets, window, returnable) = rows(returnable_details);
            assert_eq!(returnable, plain + 1);
            gtk::prelude::WidgetExt::activate_action(&widgets.transaction, "row.return-debit", None).unwrap();
            assert_eq!(Some(RETURN_ASKED.load(Ordering::SeqCst)), widgets.bound_transaction());
            plain_window.destroy();
            window.destroy();
        });
    }

    /// Removing a sent order changes no transaction the bank named the payee
    /// of, so its row isn't bound again: its open details still said "Sent
    /// With Kontofux".
    #[test]
    fn open_details_follow_a_change_that_leaves_the_row() {
        crate::display_test::with_gtk(|| {
            let database = big_database(BigDatabase { accounts: 1, years: 1, per_month: 2 });
            let (view, _, window) = unopened_view_with_details(changing_details);
            let source =
                Source { database: &database, account_ids: None, analysis: None, settings: Settings::default() };
            let details = |widgets: &ItemWidgets| widgets.details.borrow().len();
            CHANGED_DETAILS.store(true, Ordering::SeqCst);
            view.catch_up(CatchUp::Reload, &source, false);
            view.state.build_waiting(None);
            let widgets = first_transaction(&view);
            let id = widgets.bound_transaction().unwrap();
            widgets.transaction.set_expanded(true);
            let with_order = details(&widgets);

            CHANGED_DETAILS.store(false, Ordering::SeqCst);
            let other = CatchUp::Update { relabel: false, rows: HashSet::from([id + 1_000_000]) };
            view.catch_up(other, &source, false);
            assert_eq!(details(&widgets), with_order, "another transaction changed");
            view.catch_up(CatchUp::Update { relabel: false, rows: HashSet::from([id]) }, &source, false);
            assert_eq!(details(&widgets), with_order - 1);

            CHANGED_DETAILS.store(true, Ordering::SeqCst);
            view.catch_up(CatchUp::Reload, &source, false);
            assert_eq!(details(&widgets), with_order, "an account edited, say");
            window.destroy();
        });
    }

    /// The button the focus was on goes: the first row it added gets the
    /// focus. A thousand rows at once took long on the main thread.
    #[test]
    fn show_more_adds_a_hundred_rows_and_gives_the_first_the_focus() {
        crate::display_test::with_gtk(|| {
            let rows = (1..=250).map(|n| DetailTexts::new(format!("Payment {n}"), "1,00 €")).collect();
            let opened = section(Section { title: "Payments in This Batch".into(), subtitle: String::new(), rows })
                .and_downcast::<adw::ExpanderRow>()
                .unwrap();
            let list = gtk::ListBox::new();
            list.append(&opened);
            let window = adw::Window::builder().content(&list).build();
            opened.set_expanded(true);
            // In a window, which isn't shown: what is shown in it.
            fn texts(widget: &gtk::Widget) -> Vec<String> {
                if !widget.get_visible() {
                    return Vec::new();
                }
                if let Some(label) = widget.downcast_ref::<gtk::Label>() {
                    return vec![label.text().to_string()];
                }
                std::iter::successors(widget.first_child(), gtk::Widget::next_sibling).flat_map(|c| texts(&c)).collect()
            }
            let titles = || -> Vec<String> {
                let texts = texts(opened.upcast_ref());
                texts.into_iter().filter(|text| text.starts_with("Payment ") || text.starts_with("Show ")).collect()
            };
            fn button_in(widget: &gtk::Widget) -> Option<adw::ButtonRow> {
                if let Some(button) = widget.downcast_ref::<adw::ButtonRow>() {
                    return Some(button.clone());
                }
                std::iter::successors(widget.first_child(), gtk::Widget::next_sibling).find_map(|c| button_in(&c))
            }
            let button = || button_in(opened.upcast_ref());
            assert_eq!(titles().len(), SECTION_ROWS + 1);
            assert_eq!(titles().last().map(String::as_str), Some("Show 100 More"));

            button().expect("more to show").emit_by_name::<()>("activated", &[]);
            let shown = titles();
            assert_eq!(
                (shown.len(), shown.last().map(String::as_str)),
                (SECTION_ROWS + MORE_ROWS + 1, Some("Show 100 More"))
            );
            let focus = gtk::prelude::RootExt::focus(&window).expect("the focus stays in the list");
            let first_added = focus.ancestor(gtk::ListBoxRow::static_type()).unwrap_or(focus);
            assert!(texts(&first_added).iter().any(|text| text == "Payment 21"), "{:?}", texts(&first_added));

            button().unwrap().emit_by_name::<()>("activated", &[]);
            assert_eq!(titles().last().map(String::as_str), Some("Show 30 More"));
            button().unwrap().emit_by_name::<()>("activated", &[]);
            assert_eq!(titles().len(), 250);
            assert!(button().is_none());
            window.destroy();
        });
    }

    /// The position of the row of `view` with the keyboard focus.
    fn focused(view: &TransactionsView) -> Option<u32> {
        let focus = view.root.root().and_then(|root| root.focus())?;
        let items = view.state.items.borrow();
        // In the row, or (a day's heading) on the list item around it.
        let has_focus = |widgets: &ItemWidgets| {
            focus.is_ancestor(&widgets.stack) || widgets.stack.parent().is_some_and(|item| item == focus)
        };
        items.iter().find(|(_, widgets)| has_focus(widgets)).map(|(item, _)| item.position())
    }

    /// GTK gives the focus to a far row by asking for its widgets and
    /// focusing them at once; without any the key did nothing.
    #[test]
    fn the_end_key_reaches_the_last_row_at_once() {
        crate::display_test::with_gtk(|| {
            // Fewer rows than GTK asks for at once, and many more.
            for (per_month, years) in [(2, 1), (10, 5)] {
                let database = big_database(BigDatabase { accounts: 1, years, per_month });
                // Right after the list was filled, and later.
                for later in [false, true] {
                    let (view, pages, window) = unopened_view();
                    let source = Source {
                        database: &database,
                        account_ids: None,
                        analysis: None,
                        settings: Settings::default(),
                    };
                    pages.set_visible_child_name("transactions");
                    view.catch_up(CatchUp::Reload, &source, false);
                    lay_out_pages(&pages);
                    assert!(!view.state.waiting.borrow().is_empty());
                    if later {
                        view.state.build_waiting(None);
                        lay_out_pages(&pages);
                    }
                    let last = view.state.model.n_items() - 1;
                    let case = format!("{} rows, later: {later}", last + 1);

                    assert_eq!(run_binding(&view, &pages, gdk::Key::Home), Some(0), "{case}");
                    assert_eq!(run_binding(&view, &pages, gdk::Key::End), Some(last), "{case}");
                    let position = position_of(&view);
                    assert!(position.value() > 0.0, "{case}");
                    assert_eq!(run_binding(&view, &pages, gdk::Key::Home), Some(0), "{case}");
                    assert_eq!(position.value(), 0.0, "{case}");
                    window.destroy();
                }
            }
        });
    }

    #[test]
    fn the_page_keys_move_as_if_every_row_had_its_widgets() {
        crate::display_test::with_gtk(|| {
            let database = big_database(BigDatabase { accounts: 1, years: 3, per_month: 10 });
            let moves = |later: bool| {
                let (view, pages, window) = unopened_view();
                let source =
                    Source { database: &database, account_ids: None, analysis: None, settings: Settings::default() };
                pages.set_visible_child_name("transactions");
                view.catch_up(CatchUp::Reload, &source, false);
                lay_out_pages(&pages);
                if later {
                    view.state.build_waiting(None);
                    lay_out_pages(&pages);
                }
                let keys = [
                    gdk::Key::Home,
                    gdk::Key::Page_Down,
                    gdk::Key::Page_Down,
                    gdk::Key::End,
                    gdk::Key::Page_Up,
                    gdk::Key::Page_Up,
                ];
                let positions = keys.map(|key| {
                    let position = run_binding(&view, &pages, key);
                    // A frame passes between two keys.
                    view.state.build_waiting(Some(first_screen::FRAME_BUDGET));
                    position
                });
                window.destroy();
                positions
            };
            let positions = moves(false);
            assert_eq!(positions, moves(true));
            let [home, down, further, end, up, higher] =
                positions.map(|position| position.expect("a row has the focus"));
            assert!(
                home == 0 && home < down && down < further && further < up && higher < up && up < end,
                "{positions:?}"
            );
        });
    }

    #[test]
    fn rows_are_as_high_as_expected_before_they_are_built() {
        crate::display_test::with_gtk(|| {
            let view = view();
            let widgets = ItemWidgets::new(&view.state);
            let height = |row: Row| {
                widgets.bind(row, &view.state);
                widgets.stack.measure(gtk::Orientation::Vertical, 800).0
            };
            let month = height(Row::Month((2026, 5)));
            let day = height(Row::Day(kontofux_core::Date::new(2026, 5, 1).unwrap()));
            let least = mixed_rows().into_iter().map(height).min().unwrap();
            eprintln!("month {month}, day {day}, transaction {least}");
            assert!(month >= first_screen::LEAST_ROW_HEIGHT, "{month}");
            assert!(day + least >= 2 * first_screen::LEAST_ROW_HEIGHT, "{day} + {least}");
        });
    }

    /// Opening the tab for the first time used to build every row twice:
    /// for its transactions, then for the number format.
    #[test]
    fn another_number_format_fills_in_the_same_widgets_again() {
        crate::display_test::with_gtk(|| {
            let database = big_database(BigDatabase { accounts: 1, years: 1, per_month: 2 });
            let (view, _, window) = unopened_view();
            let show = |decimal_separator| {
                let settings = Settings { decimal_separator, ..Settings::default() };
                let source = Source { database: &database, account_ids: None, analysis: None, settings };
                view.catch_up(CatchUp::Reload, &source, false);
                let items = view.state.items.borrow();
                let transactions = items.iter().filter(|(_, widgets)| widgets.bound_transaction().is_some());
                let mut shown: Vec<(u32, *const ItemWidgets, String)> = transactions
                    .map(|(item, widgets)| (item.position(), Rc::as_ptr(widgets), widgets.amount.label().into()))
                    .collect();
                shown.sort_unstable();
                shown
            };
            let comma = show(DecimalSeparator::Comma);
            let period = show(DecimalSeparator::Period);

            assert!(!comma.is_empty());
            assert_eq!(comma.len(), period.len());
            for ((_, widgets, comma), (_, same, period)) in comma.iter().zip(&period) {
                assert_eq!(widgets, same);
                assert_eq!(*period, comma.replace('.', "'").replace(',', ".").replace('\'', ","));
            }
            window.destroy();
        });
    }
}
