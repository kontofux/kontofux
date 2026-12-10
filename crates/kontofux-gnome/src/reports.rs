/* reports.rs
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

// The Reports tab of `KontofuxWindow`: what it shows when, its actions
// (period navigation, period mode, salary choice, categories, budgets,
// categorising transactions in bulk, decisions about recurring payments),
// showing a figure's transactions on the Transactions tab, and changing a
// transaction's category from the list ("Always…" rules).
//
// The tab shows the application's published analysis (`crate::analysis`)
// in the sidebar's scope. Like the Transactions tab it catches up only
// while visible; a new analysis or scope marks it out of date.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_core::reports::{
    suggest_rule, Analysis, AssignmentSource, Period, PeriodMode, PeriodSource, RecurringDecision, ReportDataError,
    ReportScope, SalaryChoice, TransferMark,
};
use kontofux_core::Database;

use crate::change::{Change, Touched};
use crate::plain_text;
use crate::reports_view::{
    CategoryDisplay, DrillDown, DrillTarget, RecurringChoice, ReportInput, ReportsCallbacks, SeriesEdit,
};
use crate::transactions::TransactionSelection;
use crate::window::KontofuxWindow;

/// The `win.report-period` state of a period mode.
pub(crate) fn period_mode_name(mode: PeriodMode) -> &'static str {
    match mode {
        PeriodMode::Salary => "salary",
        PeriodMode::CalendarMonth => "calendar",
        PeriodMode::FixedDay(_) => "fixed",
    }
}

/// The `win.report-period` state of a scope following another's cycle.
const INHERIT: &str = "inherit";

/// What the period section of the Reports menu shows for a scope: whose
/// cycle it sets, the item to follow another's again (not for all
/// accounts) and the radio state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PeriodMenu {
    pub(crate) title: String,
    pub(crate) inherit: Option<String>,
    pub(crate) state: &'static str,
}

/// The period section of the Reports menu for `scope`.
pub(crate) fn period_menu(database: &Database, scope: ReportScope) -> PeriodMenu {
    let resolved = database.scope_period_mode(scope);
    let state = if resolved.source == PeriodSource::Own { period_mode_name(resolved.mode) } else { INHERIT };
    let group_name = |id: u64| database.account_groups.iter().find(|g| g.id == id).map(|g| g.name.clone());
    let all_accounts = || gettext("Sa_me as All Accounts");
    // Translators: {name} is an account group's name. The underscore marks
    // the access key, which must differ from those of "From Salary to
    // Salary", "Calendar Months", "Starting on a Fixed Day…", "Choose
    // Salary…", "Categories and Rules…", "Categorise Transactions…" and
    // "Transfers Between Your Accounts…".
    // A name's own underscores are no access keys.
    let same_as_group =
        |name: &str| gettext("Sa_me as “{name}”").replace("{name}", &crate::plain_text::without_mnemonics(name));
    let (title, inherit) = match scope {
        ReportScope::All => (gettext("Periods of All Accounts"), None),
        ReportScope::Group(id) => {
            // Translators: {name} is an account group's or an account's name.
            let title = gettext("Periods of “{name}”").replace("{name}", &group_name(id).unwrap_or_default());
            (title, Some(all_accounts()))
        }
        ReportScope::Account(id) => {
            let name = database.account(id).map(|a| a.name.clone()).unwrap_or_default();
            // An account follows its group if the group has a cycle of
            // its own, else all accounts.
            let group = database
                .account_groups
                .iter()
                .find(|g| g.accounts.iter().any(|a| a.id == id))
                .filter(|g| database.scope_period_mode(ReportScope::Group(g.id)).source == PeriodSource::Own);
            let inherit = group.map_or_else(all_accounts, |g| same_as_group(&g.name));
            (gettext("Periods of “{name}”").replace("{name}", &name), Some(inherit))
        }
    };
    PeriodMenu { title, inherit, state }
}

/// The period section of the Reports menu: `menu`'s items with a radio
/// item per cycle.
pub(crate) fn period_menu_section(menu: &PeriodMenu) -> gio::Menu {
    let section = gio::Menu::new();
    let item = |label: &str, target: &str| {
        let item = gio::MenuItem::new(Some(label), None);
        item.set_action_and_target_value(Some("win.report-period"), Some(&target.to_variant()));
        section.append_item(&item);
    };
    if let Some(inherit) = &menu.inherit {
        item(inherit, INHERIT);
    }
    item(&gettext("From _Salary to Salary"), "salary");
    item(&gettext("_Calendar Months"), "calendar");
    item(&gettext("Starting on a _Fixed Day…"), "fixed");
    section
}

/// Sets `mode` as the report cycle of `scope`, its own.
fn set_scope_mode(db: &mut Database, scope: ReportScope, mode: PeriodMode) -> Result<(), ReportDataError> {
    match scope.owner() {
        None => db.set_period_mode(mode),
        Some(owner) => db.set_scope_period_mode(owner, Some(mode)),
    }
}

/// Makes `scope` follow `mode`, keeping it following another's cycle if
/// that already is `mode` (choosing a salary switches the scope shown to
/// salary periods, and no more).
pub(crate) fn follow_period_mode(
    db: &mut Database,
    scope: ReportScope,
    mode: PeriodMode,
) -> Result<(), ReportDataError> {
    if db.scope_period_mode(scope).mode == mode {
        return Ok(());
    }
    set_scope_mode(db, scope, mode)
}

impl KontofuxWindow {
    /// Wires the Reports tab and its actions once.
    pub(crate) fn setup_reports(&self) {
        let weak = self.downgrade();
        let on_drill_down = Box::new(move |drill_down| {
            if let Some(win) = weak.upgrade() {
                win.show_drill_down(drill_down);
            }
        });
        let weak = self.downgrade();
        let on_period_changed = Box::new(move || {
            if let Some(win) = weak.upgrade() {
                win.update_period_actions();
            }
        });
        let weak = self.downgrade();
        let on_recurring = Box::new(move |choice| {
            if let Some(win) = weak.upgrade() {
                win.decide_recurring(choice);
            }
        });
        let weak = self.downgrade();
        let on_series_edit = Box::new(move |edit| {
            let Some(win) = weak.upgrade() else { return };
            match edit {
                SeriesEdit::Change(key) => crate::recurring_dialog::present_series(&win, &key),
                SeriesEdit::Unmark { key, name } => crate::recurring_dialog::remove(&win, &key, &name),
            }
        });
        self.imp().reports_view.set_callbacks(ReportsCallbacks {
            on_drill_down,
            on_period_changed,
            on_recurring,
            on_series_edit,
        });

        let previous = gio::ActionEntry::builder("previous-period")
            .activate(|win: &Self, _, _| win.imp().reports_view.step(-1))
            .build();
        let next = gio::ActionEntry::builder("next-period")
            .activate(|win: &Self, _, _| win.imp().reports_view.step(1))
            .build();
        let period = gio::ActionEntry::builder("report-period")
            .parameter_type(Some(glib::VariantTy::STRING))
            .state("salary".to_variant())
            .activate(|win: &Self, _, value| {
                if let Some(value) = value.and_then(String::from_variant) {
                    win.choose_period_mode(&value);
                }
            })
            .build();
        let choose_salary = gio::ActionEntry::builder("choose-salary")
            .activate(|win: &Self, _, _| crate::salary_dialog::present(win))
            .build();
        let confirm_salary =
            gio::ActionEntry::builder("confirm-salary").activate(|win: &Self, _, _| win.confirm_salary()).build();
        let categories = gio::ActionEntry::builder("categories")
            .activate(|win: &Self, _, _| crate::categories_dialog::present(win))
            .build();
        let categorise = gio::ActionEntry::builder("categorise")
            .activate(|win: &Self, _, _| crate::categorise_dialog::present(win))
            .build();
        let transfers = gio::ActionEntry::builder("transfers")
            .activate(|win: &Self, _, _| crate::transfers_dialog::present(win))
            .build();
        let add_budget = gio::ActionEntry::builder("add-budget")
            .activate(|win: &Self, _, _| crate::budget_dialog::present(win, None))
            .build();
        let edit_budget = gio::ActionEntry::builder("edit-budget")
            .parameter_type(Some(glib::VariantTy::UINT64))
            .activate(|win: &Self, _, value| {
                if let Some(category) = value.and_then(u64::from_variant) {
                    crate::budget_dialog::present(win, Some(category));
                }
            })
            .build();
        let remove_budget = gio::ActionEntry::builder("remove-budget")
            .parameter_type(Some(glib::VariantTy::UINT64))
            .activate(|win: &Self, _, value| {
                if let Some(id) = value.and_then(u64::from_variant) {
                    win.remove_budget(id);
                }
            })
            .build();
        self.add_action_entries([
            previous,
            next,
            period,
            choose_salary,
            confirm_salary,
            categories,
            categorise,
            transfers,
            add_budget,
            edit_budget,
            remove_budget,
        ]);
        self.update_period_actions();
    }

    /// Enables "previous/next period" only while the Reports tab shows
    /// and has such a period.
    pub(crate) fn update_period_actions(&self) {
        let imp = self.imp();
        let showing = imp.view_stack.visible_child_name().as_deref() == Some("reports")
            && imp.stack.visible_child_name().as_deref() == Some("main");
        for (name, delta) in [("previous-period", -1), ("next-period", 1)] {
            if let Some(action) = self.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                action.set_enabled(showing && imp.reports_view.can_step(delta));
            }
        }
    }

    /// A new analysis was published that changed `touched`: the views
    /// showing categories and figures catch up.
    pub(crate) fn analysis_changed(&self, touched: &Touched) {
        let imp = self.imp();
        imp.transactions_pending.borrow_mut().analysis_changed(touched);
        self.apply_drill_down();
        self.update_transactions_if_needed();
        imp.reports_dirty.set(true);
        self.update_reports_if_needed();
        crate::categorise_dialog::analysis_changed(self);
        crate::transfers_dialog::analysis_changed(self);
    }

    /// Brings the Reports tab up to date, if it is stale and visible.
    pub(crate) fn update_reports_if_needed(&self) {
        let imp = self.imp();
        if imp.view_stack.visible_child_name().as_deref() != Some("reports") {
            return;
        }
        let app = self.app();
        // Also when nothing changed: the app may have stayed open past
        // midnight, and "today" moves the current period.
        app.analysis_service().refresh_if_outdated(&app, crate::dates::today());
        if !imp.reports_dirty.get() {
            return;
        }
        let Some(analysis) = app.analysis() else {
            // Shown once the first analysis of the session is published.
            imp.reports_view.show_loading();
            return;
        };
        let input = {
            let session = app.session();
            let Some(session) = session.as_ref() else { return };
            let database = &session.database;
            let scope = self.selected_report_scope();
            self.sync_period_menu(&period_menu(database, scope));
            ReportInput {
                analysis,
                scope,
                categories: Rc::new(category_displays(database.categories())),
                trend_choices: Rc::new(trend_choices(database.categories())),
                budgeted: Rc::new(database.budgets().iter().map(|budget| budget.category_id).collect()),
                accounts: Rc::new(crate::report_text::account_names(database)),
                settings: app.settings(),
            }
        };
        imp.reports_dirty.set(false);
        imp.reports_view.show(input);
        self.update_period_actions();
    }

    /// Shows the period section of the Reports menu for the scope shown.
    fn sync_period_menu(&self, menu: &PeriodMenu) {
        self.imp().reports_view.set_period_menu(menu);
        if let Some(action) = self.lookup_action("report-period").and_downcast::<gio::SimpleAction>() {
            action.set_state(&menu.state.to_variant());
        }
    }

    /// The period section for the scope shown, if the database is open.
    fn current_period_menu(&self) -> Option<PeriodMenu> {
        let app = self.app();
        let session = app.session();
        Some(period_menu(&session.as_ref()?.database, self.selected_report_scope()))
    }

    /// Shows the transactions `ids` alone on the Transactions tab, under
    /// `label`.
    pub(crate) fn show_transactions(&self, label: &str, ids: Vec<u64>) {
        self.show_drill_down(DrillDown { target: DrillTarget::Transactions(ids), label: label.to_string() });
    }

    /// Shows the transactions behind a figure on the Transactions tab.
    fn show_drill_down(&self, drill_down: DrillDown) {
        self.imp().drill_down.replace(Some(drill_down));
        self.apply_drill_down();
        self.imp().view_stack.set_visible_child_name("transactions");
    }

    /// Narrows the Transactions tab to the drill-down's transactions in the
    /// current analysis and scope (or shows all without one).
    pub(crate) fn apply_drill_down(&self) {
        let imp = self.imp();
        let Some(drill_down) = imp.drill_down.borrow().clone() else {
            return;
        };
        let app = self.app();
        let Some(analysis) = app.analysis() else { return };
        let ids: Option<HashSet<u64>> = match &drill_down.target {
            DrillTarget::Period { period, selection } => {
                let scope = self.selected_report_scope();
                period_index(&analysis, scope, period)
                    .map(|index| analysis.drill_down(scope, index, *selection).into_iter().collect())
            }
            DrillTarget::Series(key) => {
                let ids = analysis.series_transactions(key);
                (!ids.is_empty()).then(|| ids.into_iter().collect())
            }
            DrillTarget::Transactions(ids) => Some(ids.iter().copied().collect()),
        };
        let Some(ids) = ids else {
            // The period or payment no longer exists (or the database
            // locked meanwhile).
            imp.drill_down.take();
            self.transactions_view().set_selection(None);
            return;
        };
        self.transactions_view().set_selection(Some(TransactionSelection { label: drill_down.label, ids }));
    }

    /// The period-mode menu sets the cycle of the scope shown: salary and
    /// calendar months apply at once, a fixed day asks for the day first,
    /// "Same as …" lets it follow its group's or all accounts' again.
    fn choose_period_mode(&self, name: &str) {
        let scope = self.selected_report_scope();
        let mode = match name {
            "salary" => PeriodMode::Salary,
            "calendar" => PeriodMode::CalendarMonth,
            "fixed" => {
                self.ask_fixed_day(scope);
                return;
            }
            INHERIT => {
                if let Some(owner) = scope.owner() {
                    self.change_period_mode(|db| db.set_scope_period_mode(owner, None));
                }
                return;
            }
            _ => return,
        };
        self.change_period_mode(|db| set_scope_mode(db, scope, mode));
    }

    fn change_period_mode(&self, change: impl FnOnce(&mut Database) -> Result<(), ReportDataError>) {
        let result = self.app().try_mutate(Change::ReportSettings, change);
        if let Some(Err(error)) = result {
            self.show_toast(&report_error_message(error));
        }
        // The radio state follows what is stored (also when refused).
        if let Some(menu) = self.current_period_menu() {
            self.sync_period_menu(&menu);
        }
    }

    /// Asks on which day of the month periods of `scope` start.
    fn ask_fixed_day(&self, scope: ReportScope) {
        let current = {
            let app = self.app();
            let session = app.session();
            match session.as_ref().map(|s| s.database.scope_period_mode(scope).mode) {
                Some(PeriodMode::FixedDay(day)) => day,
                Some(_) => 1,
                None => return,
            }
        };
        let spin = plain_text::spin_row(&gettext("Day of the Month"), 1.0, 28.0, 1.0);
        spin.set_value(f64::from(current));
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        list.append(&spin);
        let dialog = adw::AlertDialog::new(
            Some(&gettext("Periods Starting on a Fixed Day")),
            Some(&gettext("Each period starts on this day of the month, for example the day your rent is due.")),
        );
        dialog.set_extra_child(Some(&list));
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("apply", &gettext("_Apply"));
        dialog.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("apply"));
        dialog.set_close_response("cancel");
        let weak = self.downgrade();
        dialog.connect_response(None, move |_, response| {
            let Some(win) = weak.upgrade() else { return };
            if response == "apply" {
                let day = spin.value().round().clamp(1.0, 28.0) as u8;
                win.change_period_mode(|db| set_scope_mode(db, scope, PeriodMode::FixedDay(day)));
            } else if let Some(menu) = win.current_period_menu() {
                // Cancelled: the radio item goes back to what is stored.
                win.sync_period_menu(&menu);
            }
        });
        dialog.present(Some(self));
    }

    /// Confirms the detected salary ("Confirm" on the salary hint).
    fn confirm_salary(&self) {
        let Some(key) = self.app().analysis().and_then(|a| a.salary().anchor_candidate().map(|c| c.key.clone())) else {
            return;
        };
        let result =
            self.app().try_mutate(Change::ReportSettings, |db| db.set_salary_choice(SalaryChoice::Confirmed(key)));
        match result {
            Some(Ok(())) => self.show_toast(&gettext("Salary confirmed")),
            Some(Err(error)) => self.show_toast(&report_error_message(error)),
            None => {}
        }
    }

    /// Removes budget `id`, with a toast to undo it.
    fn remove_budget(&self, id: u64) {
        let app = self.app();
        let name = {
            let session = app.session();
            let Some(session) = session.as_ref() else { return };
            let database = &session.database;
            database
                .budgets()
                .iter()
                .find(|budget| budget.id == id)
                .and_then(|budget| database.category(budget.category_id))
                .map(crate::categories::display_name)
        };
        let result = app.mutate_with_undo(Change::ReportSettings, |db| {
            if db.remove_budget(id) {
                Ok(())
            } else {
                Err(ReportDataError::UnknownBudget)
            }
        });
        match result {
            Some(Ok(((), token))) => {
                // Translators: {category} e.g. "Groceries".
                let message = name.map_or_else(
                    || gettext("Budget removed"),
                    |name| gettext("Budget for “{category}” removed").replace("{category}", &name),
                );
                self.show_undo_toast(&message, token);
            }
            Some(Err(error)) => self.show_toast(&report_error_message(error)),
            None => {}
        }
    }

    /// Records the user's decision about a recurring payment, with a toast
    /// to undo it.
    fn decide_recurring(&self, choice: RecurringChoice) {
        let RecurringChoice { key, decision, name } = choice;
        let result = self.app().mutate_with_undo(Change::ReportSettings, |db| db.set_recurring_override(key, decision));
        match result {
            Some(Ok(((), token))) => {
                let message = match decision {
                    // Translators: {payee} e.g. "Spotify AB".
                    Some(RecurringDecision::NotRecurring) => gettext("“{payee}” isn’t treated as recurring any more"),
                    Some(RecurringDecision::Ended { .. }) => gettext("“{payee}” marked as ended"),
                    None => gettext("“{payee}” counts as active again"),
                }
                .replace("{payee}", &name);
                self.show_undo_toast(&message, token);
            }
            Some(Err(error)) => self.show_toast(&report_error_message(error)),
            None => {}
        }
    }

    /// Sets the user's category for transaction `id` (`None`: automatic).
    /// Offers a rule ("Always…") when the choice differs from what the
    /// rules would give and the transaction has a key for one.
    pub(crate) fn set_transaction_category(&self, id: u64, category: Option<u64>) {
        let app = self.app();
        let (automatic, transaction) = {
            let session = app.session();
            let Some(session) = session.as_ref() else { return };
            let Some(tx) = session.database.transaction(id).cloned() else { return };
            (automatic_category(app.analysis().as_deref(), id), tx)
        };
        let result = app.try_mutate(Change::Categorisation.on([id]), |db| db.set_transaction_category(id, category));
        match result {
            Some(Ok(())) => {}
            Some(Err(error)) => {
                self.show_toast(&report_error_message(error));
                return;
            }
            None => return,
        }
        let Some(category) = category else { return };
        let name = {
            let session = app.session();
            session
                .as_ref()
                .and_then(|session| crate::categories::full_names(session.database.categories()).remove(&category))
                .unwrap_or_default()
        };
        // Translators: {category} e.g. "Groceries".
        let message = gettext("Categorised as “{category}”").replace("{category}", &name);
        let rule = (automatic != Some(category)).then(|| suggest_rule(&transaction, category)).flatten();
        match rule {
            Some(rule) => {
                let toast =
                    plain_text::toast_builder().title(message).button_label(gettext("_Always…")).timeout(8).build();
                let weak = self.downgrade();
                toast.connect_button_clicked(move |_| {
                    if let Some(win) = weak.upgrade() {
                        crate::rule_dialog::present(&win, rule.clone());
                    }
                });
                self.add_toast(toast);
            }
            None => self.show_toast(&message),
        }
    }
}

impl KontofuxWindow {
    /// Sets the user's category for the transactions `ids` at once
    /// (`None`: automatic), as one change the user can undo.
    pub(crate) fn set_transactions_category(&self, ids: &std::collections::HashSet<u64>, category: Option<u64>) {
        let app = self.app();
        let change = Change::Categorisation.on(ids.iter().copied());
        let result = app.mutate_with_undo(change, |db| db.set_transactions_category(ids, category));
        let (changed, token) = match result {
            Some(Ok(done)) => done,
            Some(Err(error)) => {
                self.show_toast(&report_error_message(error));
                return;
            }
            None => return,
        };
        let n = u32::try_from(changed).unwrap_or(u32::MAX);
        let count = changed.to_string();
        let message = match category {
            Some(category) => {
                let name = {
                    let session = app.session();
                    session
                        .as_ref()
                        .and_then(|session| {
                            crate::categories::full_names(session.database.categories()).remove(&category)
                        })
                        .unwrap_or_default()
                };
                // Translators: {category} e.g. "Groceries".
                ngettext(
                    "{n} transaction categorised as “{category}”",
                    "{n} transactions categorised as “{category}”",
                    n,
                )
                .replace("{n}", &count)
                .replace("{category}", &name)
            }
            None => ngettext("{n} transaction left to the rules again", "{n} transactions left to the rules again", n)
                .replace("{n}", &count),
        };
        self.show_undo_toast(&message, token);
    }
}

impl KontofuxWindow {
    /// Marks the transactions `ids` as transfers between the user's
    /// accounts (`transfer`) or as none, as one change the user can undo.
    /// Marking one transaction to or from an IBAN that isn't the user's yet
    /// offers instead to add it as an account outside Kontofux
    /// ("Always…", like a category's rule), so future ones are found too;
    /// its menu takes the mark back.
    pub(crate) fn set_transfer_marks(&self, ids: HashSet<u64>, transfer: bool) {
        let app = self.app();
        let mark = if transfer { TransferMark::Transfer } else { TransferMark::NotTransfer };
        let (always, would_change, change) = {
            let session = app.session();
            let Some(session) = session.as_ref() else { return };
            let database = &session.database;
            let would_change = database.transactions.iter().any(|tx| ids.contains(&tx.id) && tx.transfer != Some(mark));
            let single = ids.len() == 1;
            let change = Change::of_transfer_marks(crate::transaction_rows::RowNames::has_depots(database));
            ((transfer && single).then(|| always_account(database, &ids)).flatten(), would_change, change)
        };
        // Nothing to change: no copy of the database, no undo point.
        if !would_change {
            self.show_toast(&if transfer {
                gettext("The selected transactions are already marked as transfers")
            } else {
                gettext("The selected transactions are already marked as no transfers")
            });
            return;
        }
        let change = change.on(ids.iter().copied());
        let mark_them = |db: &mut Database| Ok::<_, std::convert::Infallible>(db.set_transfer_marks(&ids, Some(mark)));
        let message = |changed: usize| {
            let n = u32::try_from(changed).unwrap_or(u32::MAX);
            if transfer {
                ngettext(
                    "{n} transaction marked as a transfer between your accounts",
                    "{n} transactions marked as transfers between your accounts",
                    n,
                )
            } else {
                ngettext("{n} transaction marked as no transfer", "{n} transactions marked as no transfer", n)
            }
            .replace("{n}", &changed.to_string())
        };
        match always {
            // The toast offers "Always…" instead of "Undo" (the menu takes
            // the mark back): no undo point to keep.
            Some((name, iban)) => {
                let Some(Ok(changed)) = app.try_mutate(change, mark_them) else { return };
                let toast = plain_text::toast_builder()
                    .title(message(changed))
                    .button_label(gettext("_Always…"))
                    .timeout(8)
                    .build();
                let weak = self.downgrade();
                toast.connect_button_clicked(move |_| {
                    if let Some(win) = weak.upgrade() {
                        let prefill = Some((name.clone(), iban.clone()));
                        crate::transfers_dialog::present_other_account(&win, &win, None, prefill, || {});
                    }
                });
                self.add_toast(toast);
            }
            None => {
                let Some(Ok((changed, token))) = app.mutate_with_undo(change, mark_them) else { return };
                self.show_undo_toast(&message(changed), token);
            }
        }
    }
}

/// The counterparty name and IBAN to offer as an account outside
/// Kontofux for the transactions `ids`: the one valid IBAN they all name,
/// if it isn't the user's yet.
pub(crate) fn always_account(database: &Database, ids: &HashSet<u64>) -> Option<(String, String)> {
    let mut found: Option<(String, String)> = None;
    for tx in database.transactions.iter().filter(|tx| ids.contains(&tx.id)) {
        let iban = kontofux_core::sepa::validate_any_iban(tx.counterparty_iban.as_deref()?).ok()?;
        match &found {
            Some((_, known)) if *known != iban => return None,
            Some(_) => {}
            None => found = Some((tx.counterparty.trim().to_string(), iban)),
        }
    }
    found.filter(|(_, iban)| !database.is_own_iban(iban))
}

/// The index of `period` among the periods of `scope` in `analysis`: the
/// period that starts on the same day (its end may have moved, e.g. when
/// the next salary arrived). `None` once periods start elsewhere (another
/// period mode).
pub(crate) fn period_index(analysis: &Analysis, scope: ReportScope, period: &Period) -> Option<usize> {
    analysis
        .period_containing(scope, period.start)
        .filter(|&index| analysis.periods(scope)[index].start == period.start)
}

/// The category the rules give transaction `id` as `analysis` found it,
/// also when the user chose another one.
pub(crate) fn automatic_category(analysis: Option<&Analysis>, id: u64) -> Option<u64> {
    let assignment = analysis?.assignment(id)?;
    match assignment.source {
        AssignmentSource::Manual { automatic } => automatic,
        _ => assignment.category_id,
    }
}

/// How each category shows on the Reports tab, by id.
pub(crate) fn category_displays(categories: &[kontofux_core::Category]) -> HashMap<u64, CategoryDisplay> {
    categories
        .iter()
        .map(|category| {
            let display = CategoryDisplay {
                name: crate::categories::display_name(category),
                color: category.color,
                role: category.role,
            };
            (category.id, display)
        })
        .collect()
}

/// Every category in tree order with its full name ("Groceries ›
/// Supermarket"), for choosing one.
pub(crate) fn trend_choices(categories: &[kontofux_core::Category]) -> Vec<(u64, String)> {
    let mut names = crate::categories::full_names(categories);
    crate::categories::tree_order(categories)
        .into_iter()
        .map(|category| (category.id, names.remove(&category.id).unwrap_or_default()))
        .collect()
}

/// Why a change to categories, rules or report settings was refused.
pub(crate) fn report_error_message(error: ReportDataError) -> String {
    match error {
        ReportDataError::UnknownCategory => gettext("This category no longer exists."),
        ReportDataError::UnknownRule => gettext("This rule no longer exists."),
        ReportDataError::UnknownTransaction => gettext("This transaction no longer exists."),
        ReportDataError::UnknownBuiltinRule => gettext("This built-in rule no longer exists."),
        ReportDataError::NameEmpty => gettext("Please enter a name."),
        ReportDataError::NameTooLong => gettext("This name is too long."),
        ReportDataError::NameInvalid => gettext("This name contains characters that can’t be used."),
        ReportDataError::NameTaken => gettext("Another category here already has this name."),
        ReportDataError::TooDeep => gettext("Subcategories can’t have subcategories of their own."),
        ReportDataError::NotTopLevel => gettext("A subcategory always counts like its parent category."),
        ReportDataError::TooManyCategories => gettext("There are too many categories."),
        ReportDataError::TooManyRules => gettext("There are too many rules."),
        ReportDataError::NoConditions | ReportDataError::NoIdentifyingCondition => {
            gettext("A rule needs a counterparty, text, code or identifier to look for.")
        }
        ReportDataError::TooManyConditions => gettext("A rule can have at most 8 conditions."),
        ReportDataError::Condition { problem, .. } => crate::rule_dialog::condition_error_message(problem),
        ReportDataError::InvalidReassignment => gettext("Transactions can’t move to a category being deleted."),
        ReportDataError::InvalidPeriodDay => gettext("Periods can start on day 1 to 28 of a month."),
        ReportDataError::InvalidPayer => gettext("This payer can’t be chosen as your salary."),
        ReportDataError::TooManyRejectedPayers => gettext("Too many payers were marked as not your salary."),
        ReportDataError::UnknownBudget => gettext("This budget no longer exists."),
        ReportDataError::TooManyBudgets => gettext("There are too many budgets."),
        ReportDataError::TooManyBudgetLimits => gettext("This budget’s amount was changed too often."),
        ReportDataError::InvalidBudgetAmount => gettext("Please enter an amount above zero."),
        ReportDataError::NotSpendingCategory => gettext("Budgets are for categories that count as spending."),
        ReportDataError::InvalidSeries => gettext("This recurring payment can’t be changed."),
        ReportDataError::TooManyRecurringOverrides => {
            gettext("Too many recurring payments were marked as ended or not recurring.")
        }
        ReportDataError::UnknownSeries => gettext("This recurring payment is no longer marked."),
        ReportDataError::TooManyManualRecurring => gettext("Too many payments were marked as recurring."),
        ReportDataError::UnknownAccount => gettext("This account no longer exists."),
        ReportDataError::UnknownGroup => gettext("This account group no longer exists."),
        ReportDataError::UnknownOtherAccount => gettext("This account no longer exists."),
        ReportDataError::InvalidIban => gettext("Please enter a valid IBAN."),
        ReportDataError::IbanTaken => gettext("One of your accounts already has this IBAN."),
        ReportDataError::TooManyOtherAccounts => gettext("There are too many accounts outside Kontofux."),
        ReportDataError::InvalidPayee => gettext("This suggestion can’t be changed."),
        ReportDataError::TooManyRejectedTransfers => gettext("Too many suggestions were rejected."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_automatic_category_is_known_also_for_a_transaction_the_user_categorised() {
        use kontofux_core::reports::BuiltinCategory;
        use kontofux_core::{AccountType, Currency, Database, Date, Money, Transaction};

        let mut database = Database::empty();
        let category =
            |database: &Database, key| database.categories().iter().find(|c| c.builtin == Some(key)).map(|c| c.id);
        let supermarket = category(&database, BuiltinCategory::Supermarket).unwrap();
        let travel = category(&database, BuiltinCategory::Travel).unwrap();
        let account = database.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let rewe = Transaction {
            counterparty: "REWE Markt".into(),
            booking_date: Date::new(2026, 3, 20).unwrap(),
            amount: Money::from_minor(-1_000, Currency::EUR),
            status: kontofux_core::BookingStatus::Booked,
            ..Transaction::default()
        };
        let automatic = database.add_transaction(account, rewe.clone()).unwrap();
        let manual = database.add_transaction(account, Transaction { category_id: Some(travel), ..rewe }).unwrap();
        let analysis = Analysis::build(&database, Date::new(2026, 3, 21).unwrap());

        assert_eq!(automatic_category(Some(&analysis), automatic), Some(supermarket));
        assert_eq!(automatic_category(Some(&analysis), manual), Some(supermarket), "what “Automatic” goes back to");
        assert_eq!(automatic_category(None, manual), None);
    }

    #[test]
    fn the_period_menu_sets_the_cycle_of_the_scope_shown() {
        use kontofux_core::reports::PeriodOwner;
        use kontofux_core::{AccountType, Currency, Money};

        let mut database = Database::empty();
        let zero = Money::zero(Currency::EUR);
        let giro = database.add_account("Bank", "Giro".into(), AccountType::Checking, zero);
        let card = database.add_account("Cards", "Visa".into(), AccountType::CreditCard, zero);
        let cards = database.account_groups.iter().find(|g| g.name == "Cards").unwrap().id;

        let all = period_menu(&database, ReportScope::All);
        assert_eq!((all.title.as_str(), all.inherit, all.state), ("Periods of All Accounts", None, "salary"));
        let account = period_menu(&database, ReportScope::Account(giro));
        assert_eq!(account.title, "Periods of “Giro”");
        assert_eq!((account.inherit.as_deref(), account.state), (Some("Sa_me as All Accounts"), INHERIT));

        database.set_scope_period_mode(PeriodOwner::Group(cards), Some(PeriodMode::CalendarMonth)).unwrap();
        let group = period_menu(&database, ReportScope::Group(cards));
        assert_eq!((group.title.as_str(), group.state), ("Periods of “Cards”", "calendar"));
        let card_menu = period_menu(&database, ReportScope::Account(card));
        assert_eq!((card_menu.inherit.as_deref(), card_menu.state), (Some("Sa_me as “Cards”"), INHERIT));
        // A group's name is no access key.
        database.rename_group(cards, "Cards_2026").unwrap();
        let card_menu = period_menu(&database, ReportScope::Account(card));
        assert_eq!(card_menu.inherit.as_deref(), Some("Sa_me as “Cards__2026”"));

        // The salary dialog keeps a scope following another's cycle when
        // that already is the one chosen, and sets the scope's own else.
        follow_period_mode(&mut database, ReportScope::Account(giro), PeriodMode::Salary).unwrap();
        assert_eq!(period_menu(&database, ReportScope::Account(giro)).state, INHERIT);
        follow_period_mode(&mut database, ReportScope::Account(card), PeriodMode::Salary).unwrap();
        assert_eq!(period_menu(&database, ReportScope::Account(card)).state, "salary");
        assert_eq!(database.report_settings().period, PeriodMode::Salary, "all accounts unchanged");
    }

    #[test]
    fn every_period_mode_has_a_menu_state() {
        assert_eq!(period_mode_name(PeriodMode::Salary), "salary");
        assert_eq!(period_mode_name(PeriodMode::CalendarMonth), "calendar");
        assert_eq!(period_mode_name(PeriodMode::FixedDay(15)), "fixed");
    }

    #[test]
    fn a_drill_down_keeps_its_period_only_while_periods_start_on_the_same_day() {
        use kontofux_core::{AccountType, Currency, Database, Date, Money, Transaction};

        let mut database = Database::default();
        let account = database.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let spending = Transaction {
            counterparty: "Shop".into(),
            booking_date: Date::new(2026, 3, 20).unwrap(),
            amount: Money::from_minor(-1_000, Currency::EUR),
            status: kontofux_core::BookingStatus::Booked,
            ..Transaction::default()
        };
        let earlier = Transaction { booking_date: Date::new(2026, 1, 5).unwrap(), ..spending.clone() };
        database.add_transaction(account, spending).unwrap();
        database.add_transaction(account, earlier).unwrap();
        database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
        let today = Date::new(2026, 5, 10).unwrap();
        let calendar = Analysis::build(&database, today);
        let all = ReportScope::All;
        let march = calendar.periods(all)[calendar.period_containing(all, Date::new(2026, 3, 20).unwrap()).unwrap()];

        assert_eq!(period_index(&calendar, all, &march).map(|index| calendar.periods(all)[index]), Some(march));
        database.set_period_mode(PeriodMode::FixedDay(15)).unwrap();
        let fixed = Analysis::build(&database, today);
        assert!(fixed.period_containing(all, march.start).is_some(), "15 Feb – 14 Mar");
        assert_eq!(period_index(&fixed, all, &march), None, "periods start on the 15th now");
    }

    #[test]
    fn always_offers_the_one_iban_that_isnt_the_users_yet() {
        use kontofux_core::{AccountType, Currency, Money, Transaction};

        let mut database = Database::default();
        let giro = database.add_account("Bank", "Giro".into(), AccountType::Checking, Money::zero(Currency::EUR));
        database.account_mut(giro).unwrap().iban = Some("DE89370400440532013000".into());
        let mut add = |counterparty: &str, iban: Option<&str>| {
            let tx = Transaction {
                counterparty: counterparty.into(),
                counterparty_iban: iban.map(str::to_owned),
                booking_date: kontofux_core::Date::new(2026, 5, 3).unwrap(),
                ..Transaction::default()
            };
            database.add_transaction(giro, tx).unwrap()
        };
        let depot = add(" Depot ", Some("de02 1203 0000 0000 2020 51"));
        let again = add("Depot Bank", Some("DE02120300000000202051"));
        let other = add("Joint", Some("DE02500105170137075030"));
        let none = add("Cash", None);
        let own = add("Me", Some("DE89370400440532013000"));

        let offered = always_account(&database, &[depot, again].into());
        assert_eq!(offered, Some(("Depot".to_string(), "DE02120300000000202051".to_string())));
        assert_eq!(always_account(&database, &[depot, other].into()), None, "two IBANs");
        assert_eq!(always_account(&database, &[depot, none].into()), None, "one without");
        assert_eq!(always_account(&database, &[own].into()), None, "already the user's");
    }
}
