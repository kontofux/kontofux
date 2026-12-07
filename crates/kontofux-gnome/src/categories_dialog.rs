/* categories_dialog.rs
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

// "Categories and Rules": the category tree (add, rename, colour, what a
// top-level category counts as, delete with its transactions moved
// elsewhere), the user's rules (search, switch on and off, edit, delete)
// and the built-in rules (switch off). Every change goes through
// `KontofuxApplication::try_mutate`; the pages follow the database after
// each one.
//
// Long lists stay cheap: the categories page (up to 1,000) changes only
// the rows that changed (`category_layout`, `keeps_order`), its rows share
// two menu models and create their popovers on first use; the rule pages
// show the first `MAX_SHOWN` matches of their search.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_core::reports::{
    builtin_rules, BuiltinMatcher, BuiltinRule, CategoryColor, CategoryDeletion, CategoryPlacement, CategoryRole,
    CategoryRule, RuleCondition, MAX_CATEGORY_NAME_CHARS,
};
use kontofux_core::{Category, Database};

use crate::change::Change;
use crate::plain_text;
use crate::window::KontofuxWindow;

/// Most rules a rule page lists at once.
const MAX_SHOWN: usize = 200;

/// What a top-level category's amounts count as, in words.
pub(crate) fn role_label(role: CategoryRole) -> String {
    match role {
        CategoryRole::Spending => gettext("Counts as spending"),
        CategoryRole::Income => gettext("Counts as income"),
        CategoryRole::Saving => gettext("Counts as savings"),
        CategoryRole::Excluded => gettext("Not counted in reports"),
    }
}

/// The name of a role in menus.
fn role_choice(role: CategoryRole) -> String {
    match role {
        CategoryRole::Spending => gettext("Spending"),
        CategoryRole::Income => gettext("Income"),
        CategoryRole::Saving => gettext("Savings"),
        CategoryRole::Excluded => gettext("Not Counted"),
    }
}

const ROLES: [CategoryRole; 4] =
    [CategoryRole::Spending, CategoryRole::Income, CategoryRole::Saving, CategoryRole::Excluded];

fn role_id(role: CategoryRole) -> &'static str {
    match role {
        CategoryRole::Spending => "spending",
        CategoryRole::Income => "income",
        CategoryRole::Saving => "saving",
        CategoryRole::Excluded => "excluded",
    }
}

fn role_from_id(id: &str) -> Option<CategoryRole> {
    ROLES.into_iter().find(|&role| role_id(role) == id)
}

/// A colour's name in menus.
pub(crate) fn color_label(color: CategoryColor) -> String {
    match color {
        CategoryColor::Blue => gettext("Blue"),
        CategoryColor::Teal => gettext("Teal"),
        CategoryColor::Green => gettext("Green"),
        CategoryColor::Yellow => gettext("Yellow"),
        CategoryColor::Orange => gettext("Orange"),
        CategoryColor::Red => gettext("Red"),
        CategoryColor::Pink => gettext("Pink"),
        CategoryColor::Purple => gettext("Purple"),
        CategoryColor::Brown => gettext("Brown"),
        CategoryColor::Slate => gettext("Slate"),
    }
}

fn color_id(color: CategoryColor) -> String {
    format!("{color:?}").to_lowercase()
}

fn color_from_id(id: &str) -> Option<CategoryColor> {
    CategoryColor::ALL.into_iter().find(|&color| color_id(color) == id)
}

/// What deleting a category takes with it, as the question's body.
pub(crate) fn deletion_text(name: &str, deletion: &CategoryDeletion) -> String {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let mut parts = Vec::new();
    if deletion.categories > 1 {
        let n = deletion.categories - 1;
        parts.push(ngettext("its {n} subcategory", "its {n} subcategories", count(n)).replace("{n}", &n.to_string()));
    }
    if deletion.rules > 0 {
        parts
            .push(ngettext("{n} rule", "{n} rules", count(deletion.rules)).replace("{n}", &deletion.rules.to_string()));
    }
    if deletion.budgets > 0 {
        parts.push(
            ngettext("{n} budget", "{n} budgets", count(deletion.budgets))
                .replace("{n}", &deletion.budgets.to_string()),
        );
    }
    let mut text = if parts.is_empty() {
        gettext("“{name}” will be deleted.").replace("{name}", name)
    } else {
        // Translators: {list} e.g. "its 2 subcategories and 3 rules".
        gettext("“{name}” will be deleted together with {list}.")
            .replace("{name}", name)
            .replace("{list}", &join_list(&parts))
    };
    if deletion.transactions > 0 {
        let n = deletion.transactions;
        let moved = ngettext(
            "{n} transaction you categorised moves to the category chosen below.",
            "{n} transactions you categorised move to the category chosen below.",
            count(n),
        );
        text.push(' ');
        text.push_str(&moved.replace("{n}", &n.to_string()));
    }
    text
}

/// "a", "a and b", "a, b and c".
fn join_list(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => {
            // Translators: the separator in a list such as "its 2
            // subcategories, 3 rules and 1 budget".
            let separator = gettext(", ");
            format!("{}{}{last}", rest.join(&separator), gettext(" and "))
        }
    }
}

/// How one category row shows on the categories page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RowSpec {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) color: CategoryColor,
    /// Shown for top-level categories only.
    pub(crate) role: CategoryRole,
    /// A subcategory (indented, its parent's role).
    pub(crate) child: bool,
}

/// The categories page's groups: one per top-level category (keyed by
/// its id), holding its row and then its children's, in tree order.
pub(crate) fn category_layout(categories: &[Category]) -> Vec<(u64, Vec<RowSpec>)> {
    let ids: std::collections::HashSet<u64> = categories.iter().map(|c| c.id).collect();
    let mut groups: Vec<(u64, Vec<RowSpec>)> = Vec::new();
    for category in crate::categories::tree_order(categories) {
        let child = category.parent_id.is_some_and(|parent| ids.contains(&parent));
        let spec = RowSpec {
            id: category.id,
            name: crate::categories::display_name(category),
            color: category.color,
            role: category.role,
            child,
        };
        match groups.last_mut() {
            Some((_, rows)) if child => rows.push(spec),
            _ => groups.push((category.id, vec![spec])),
        }
    }
    groups
}

/// Whether `new` keeps `old`'s order: `old` without the ids no longer in
/// `new` starts `new` (what is left was only removed from or appended to).
/// Then the page changes in place; else it is rebuilt.
pub(crate) fn keeps_order(old: &[u64], new: &[u64]) -> bool {
    let present: std::collections::HashSet<u64> = new.iter().copied().collect();
    let kept: Vec<u64> = old.iter().copied().filter(|id| present.contains(id)).collect();
    new.starts_with(&kept)
}

/// A row of the categories page and what changes in place.
struct CategoryRow {
    spec: RowSpec,
    row: adw::ActionRow,
    color: Rc<Cell<CategoryColor>>,
    dot: gtk::DrawingArea,
    color_action: gio::SimpleAction,
    role_action: Option<gio::SimpleAction>,
}

impl CategoryRow {
    /// Shows `spec` (same id and level).
    fn update(&mut self, spec: RowSpec) {
        if spec.name != self.spec.name {
            self.row.set_title(&spec.name);
        }
        if spec.color != self.spec.color {
            self.color.set(spec.color);
            self.dot.queue_draw();
            self.color_action.set_state(&color_id(spec.color).to_variant());
        }
        if spec.role != self.spec.role {
            if let Some(action) = &self.role_action {
                self.row.set_subtitle(&role_label(spec.role));
                action.set_state(&role_id(spec.role).to_variant());
            }
        }
        self.spec = spec;
    }
}

/// One top-level category's group on the categories page.
struct CategoryGroup {
    key: u64,
    group: adw::PreferencesGroup,
    rows: Vec<CategoryRow>,
}

/// The rows' menus, shared: their actions are each row's own.
struct CategoryMenus {
    top: gio::MenuModel,
    child: gio::MenuModel,
}

impl CategoryMenus {
    fn new() -> Self {
        CategoryMenus { top: Self::menu(false).upcast(), child: Self::menu(true).upcast() }
    }

    fn menu(child: bool) -> gio::Menu {
        let menu = gio::Menu::new();
        let edit = gio::Menu::new();
        edit.append(Some(&gettext("_Rename…")), Some("category.rename"));
        if !child {
            edit.append(Some(&gettext("Add _Subcategory…")), Some("category.add-child"));
        }
        menu.append_section(None, &edit);
        let colors = gio::Menu::new();
        for color in CategoryColor::ALL {
            colors.append(Some(&color_label(color)), Some(&format!("category.color::{}", color_id(color))));
        }
        menu.append_submenu(Some(&gettext("_Colour")), &colors);
        if !child {
            let roles = gio::Menu::new();
            for role in ROLES {
                roles.append(Some(&role_choice(role)), Some(&format!("category.role::{}", role_id(role))));
            }
            menu.append_submenu(Some(&gettext("Counts _As")), &roles);
        }
        let delete = gio::Menu::new();
        delete.append(Some(&gettext("_Delete…")), Some("category.delete"));
        menu.append_section(None, &delete);
        menu
    }
}

/// What a built-in rule looks for, in words.
pub(crate) fn builtin_title(rule: &BuiltinRule) -> String {
    let needle = rule.matcher.needle();
    match rule.matcher {
        BuiltinMatcher::Text(_) => gettext("Text contains “{text}”").replace("{text}", needle),
        BuiltinMatcher::Counterparty(_) => gettext("Counterparty contains “{text}”").replace("{text}", needle),
        BuiltinMatcher::CounterpartyIs(_) => gettext("Counterparty is “{text}”").replace("{text}", needle),
        BuiltinMatcher::BookingText(_) => gettext("Booking text contains “{text}”").replace("{text}", needle),
        BuiltinMatcher::TransactionCode(_) => gettext("Transaction code {text}").replace("{text}", needle),
        BuiltinMatcher::PurposeCode(_) => gettext("Purpose code {text}").replace("{text}", needle),
        BuiltinMatcher::CardStatement(_) => gettext("Credit card statement “{text}”").replace("{text}", needle),
    }
}

/// The first [`MAX_SHOWN`] of `items` whose text contains the lower-case
/// `needle`, and how many match in all.
pub(crate) fn first_matches<T>(items: impl Iterator<Item = (T, String)>, needle: &str) -> (Vec<T>, usize) {
    let mut shown = Vec::new();
    let mut total = 0;
    for (item, text) in items {
        if needle.is_empty() || text.to_lowercase().contains(needle) {
            total += 1;
            if shown.len() < MAX_SHOWN {
                shown.push(item);
            }
        }
    }
    (shown, total)
}

/// Asks about one category (rename, add a subcategory, delete).
type Ask = fn(&Rc<Manager>, u64);

/// The dialog's widgets and state.
struct Manager {
    window: glib::WeakRef<KontofuxWindow>,
    toasts: adw::ToastOverlay,
    navigation: adw::NavigationView,
    categories: adw::PreferencesPage,
    category_groups: RefCell<Vec<CategoryGroup>>,
    category_menus: CategoryMenus,
    rules: adw::PreferencesGroup,
    rule_rows: RefCell<Vec<gtk::Widget>>,
    rule_search: gtk::SearchEntry,
    builtins: adw::PreferencesGroup,
    builtin_rows: RefCell<Vec<gtk::Widget>>,
    builtin_search: gtk::SearchEntry,
}

impl Manager {
    fn window(&self) -> Option<KontofuxWindow> {
        self.window.upgrade()
    }

    /// Runs `f` on the database.
    fn read<R>(&self, f: impl FnOnce(&Database) -> R) -> Option<R> {
        let window = self.window()?;
        let app = window.app();
        let session = app.session();
        session.as_ref().map(|session| f(&session.database))
    }

    /// Applies a change; shows why it was refused. Returns whether it
    /// was made.
    fn change<T>(
        self: &Rc<Self>,
        f: impl FnOnce(&mut Database) -> Result<T, kontofux_core::reports::ReportDataError>,
    ) -> bool {
        let Some(window) = self.window() else { return false };
        match window.app().try_mutate(Change::Categorisation, f) {
            Some(Ok(_)) => {
                // Not from inside the handler of a row about to be replaced.
                let weak = Rc::downgrade(self);
                glib::idle_add_local_once(move || {
                    if let Some(manager) = weak.upgrade() {
                        manager.refresh();
                    }
                });
                true
            }
            Some(Err(error)) => {
                self.toast(&crate::reports::report_error_message(error));
                false
            }
            None => false,
        }
    }

    fn toast(&self, message: &str) {
        self.toasts.add_toast(plain_text::toast(message));
    }

    fn refresh(self: &Rc<Self>) {
        self.refresh_categories();
        self.refresh_rules();
        self.refresh_builtins();
    }

    /// Brings the categories page up to date: in place if categories were
    /// only changed, removed or appended, else rebuilt.
    fn refresh_categories(self: &Rc<Self>) {
        let Some(layout) = self.read(|db| category_layout(db.categories())) else { return };
        let mut groups = self.category_groups.borrow_mut();
        let old_keys: Vec<u64> = groups.iter().map(|g| g.key).collect();
        let new_keys: Vec<u64> = layout.iter().map(|(key, _)| *key).collect();
        let new_rows: HashMap<u64, Vec<u64>> =
            layout.iter().map(|(key, specs)| (*key, specs.iter().map(|spec| spec.id).collect())).collect();
        let is_child: HashMap<u64, bool> =
            layout.iter().flat_map(|(_, specs)| specs.iter().map(|spec| (spec.id, spec.child))).collect();
        let in_place = keeps_order(&old_keys, &new_keys)
            && groups.iter().all(|group| {
                let Some(new) = new_rows.get(&group.key) else { return true };
                let old: Vec<u64> = group.rows.iter().map(|row| row.spec.id).collect();
                keeps_order(&old, new)
                    && group
                        .rows
                        .iter()
                        .all(|row| is_child.get(&row.spec.id).is_none_or(|&child| child == row.spec.child))
            });
        if !in_place {
            for group in groups.drain(..) {
                self.categories.remove(&group.group);
            }
        }
        let mut layout = layout.into_iter().peekable();
        let mut kept = Vec::with_capacity(groups.len());
        for mut group in groups.drain(..) {
            // Groups are kept in order, so a surviving one is next.
            let Some((_, specs)) = layout.next_if(|(key, _)| *key == group.key) else {
                self.categories.remove(&group.group);
                continue;
            };
            let mut specs = specs.into_iter().peekable();
            let mut rows = Vec::with_capacity(group.rows.len());
            for mut row in group.rows.drain(..) {
                match specs.next_if(|spec| spec.id == row.spec.id) {
                    Some(spec) => {
                        row.update(spec);
                        rows.push(row);
                    }
                    None => group.group.remove(&row.row),
                }
            }
            for spec in specs {
                let row = self.category_row(spec);
                group.group.add(&row.row);
                rows.push(row);
            }
            group.rows = rows;
            kept.push(group);
        }
        for (key, specs) in layout {
            let group = adw::PreferencesGroup::new();
            let rows: Vec<CategoryRow> = specs.into_iter().map(|spec| self.category_row(spec)).collect();
            for row in &rows {
                group.add(&row.row);
            }
            self.categories.add(&group);
            kept.push(CategoryGroup { key, group, rows });
        }
        *groups = kept;
    }

    fn category_row(self: &Rc<Self>, spec: RowSpec) -> CategoryRow {
        let row = plain_text::action_row(&spec.name, "");
        if spec.child {
            let indent = gtk::Box::builder().width_request(18).build();
            indent.set_accessible_role(gtk::AccessibleRole::Presentation);
            row.add_prefix(&indent);
        } else {
            row.set_subtitle(&role_label(spec.role));
        }
        let color = Rc::new(Cell::new(spec.color));
        let dot = crate::chart_style::variable_color_dot(Rc::clone(&color));
        row.add_prefix(&dot);
        let menu = if spec.child { &self.category_menus.child } else { &self.category_menus.top };
        let button = crate::context_menu::attach(&row, menu, &gettext("Category Actions"));
        row.add_suffix(&button);

        let actions = gio::SimpleActionGroup::new();
        let id = spec.id;
        let asks: [(&str, Ask); 3] = [
            ("rename", |manager, id| manager.ask_rename(id)),
            ("add-child", |manager, id| manager.ask_new(Some(id))),
            ("delete", |manager, id| manager.ask_delete(id)),
        ];
        for (name, ask) in asks {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(manager) = weak.upgrade() {
                    ask(&manager, id);
                }
            });
            actions.add_action(&action);
        }
        let color_action =
            gio::SimpleAction::new_stateful("color", Some(glib::VariantTy::STRING), &color_id(spec.color).to_variant());
        let weak = Rc::downgrade(self);
        color_action.connect_activate(move |_, value| {
            let (Some(manager), Some(color)) =
                (weak.upgrade(), value.and_then(String::from_variant).and_then(|v| color_from_id(&v)))
            else {
                return;
            };
            manager.change(|db| {
                let name = db.category(id).and_then(|c| c.name.clone());
                db.update_category(id, name.as_deref(), color)
            });
        });
        actions.add_action(&color_action);
        let role_action = (!spec.child).then(|| {
            let action = gio::SimpleAction::new_stateful(
                "role",
                Some(glib::VariantTy::STRING),
                &role_id(spec.role).to_variant(),
            );
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, value| {
                let (Some(manager), Some(role)) =
                    (weak.upgrade(), value.and_then(String::from_variant).and_then(|v| role_from_id(&v)))
                else {
                    return;
                };
                manager.change(|db| db.set_category_role(id, role));
            });
            actions.add_action(&action);
            action
        });
        row.insert_action_group("category", Some(&actions));
        CategoryRow { spec, row, color, dot, color_action, role_action }
    }

    /// Asks for a name: a new top-level category (`parent: None`) or a
    /// subcategory.
    fn ask_new(self: &Rc<Self>, parent: Option<u64>) {
        let entry = plain_text::entry_row(&gettext("Name"));
        let role = plain_text::combo_row(&gettext("Counts As"));
        let role_names: Vec<String> = ROLES.iter().map(|&r| role_choice(r)).collect();
        let role_refs: Vec<&str> = role_names.iter().map(String::as_str).collect();
        role.set_model(Some(&gtk::StringList::new(&role_refs)));
        let list = boxed_list();
        list.append(&entry);
        if parent.is_none() {
            list.append(&role);
        }
        let heading = if parent.is_some() { gettext("New Subcategory") } else { gettext("New Category") };
        let dialog = adw::AlertDialog::new(Some(&heading), None);
        dialog.set_extra_child(Some(&list));
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("add", &gettext("_Add"));
        dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("add"));
        dialog.set_close_response("cancel");
        limit_name(&entry);
        let weak = Rc::downgrade(self);
        dialog.connect_response(Some("add"), move |_, _| {
            let Some(manager) = weak.upgrade() else { return };
            let name = entry.text().to_string();
            let chosen_role = ROLES.get(role.selected() as usize).copied().unwrap_or(CategoryRole::Spending);
            manager.change(|db| {
                let (placement, color) = match parent {
                    Some(parent) => {
                        let color = db.category(parent).map_or(CategoryColor::Slate, |c| c.color);
                        (CategoryPlacement::Child(parent), color)
                    }
                    None => {
                        let index = db.categories().iter().filter(|c| c.parent_id.is_none()).count();
                        (CategoryPlacement::TopLevel(chosen_role), CategoryColor::ALL[index % CategoryColor::ALL.len()])
                    }
                };
                db.add_category(placement, &name, color)
            });
        });
        self.present(&dialog);
    }

    fn ask_rename(self: &Rc<Self>, id: u64) {
        let Some(category) = self.read(|db| db.category(id).cloned()).flatten() else { return };
        let entry = plain_text::entry_row(&gettext("Name"));
        entry.set_text(&crate::categories::display_name(&category));
        limit_name(&entry);
        let list = boxed_list();
        list.append(&entry);
        let dialog = adw::AlertDialog::new(Some(&gettext("Rename Category")), None);
        dialog.set_extra_child(Some(&list));
        dialog.add_response("cancel", &gettext("_Cancel"));
        if category.builtin.is_some() && category.name.is_some() {
            dialog.add_response("default", &gettext("Use _Default Name"));
        }
        dialog.add_response("rename", &gettext("_Rename"));
        dialog.set_response_appearance("rename", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("rename"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        let color = category.color;
        dialog.connect_response(None, move |_, response| {
            let Some(manager) = weak.upgrade() else { return };
            match response {
                "rename" => {
                    let name = entry.text().to_string();
                    manager.change(|db| db.update_category(id, Some(&name), color));
                }
                "default" => {
                    manager.change(|db| db.update_category(id, None, color));
                }
                _ => {}
            }
        });
        self.present(&dialog);
    }

    fn ask_delete(self: &Rc<Self>, id: u64) {
        let Some((category, deletion, categories)) = self
            .read(|db| Some((db.category(id)?.clone(), db.category_deletion(id)?, db.categories().to_vec())))
            .flatten()
        else {
            return;
        };
        let name = crate::categories::display_name(&category);
        let full_names = crate::categories::full_names(&categories);
        let parent_name = category.parent_id.and_then(|parent| full_names.get(&parent).cloned());
        // Where the user's choices can move: any category not deleted.
        let targets: Vec<u64> = crate::categories::tree_order(&categories)
            .into_iter()
            .filter(|c| c.id != id && c.parent_id != Some(id))
            .map(|c| c.id)
            .collect();
        let dialog = adw::AlertDialog::new(
            Some(&gettext("Delete “{name}”?").replace("{name}", &name)),
            Some(&deletion_text(&name, &deletion)),
        );
        let target_row = plain_text::combo_row(&gettext("Move Transactions To"));
        target_row.set_enable_search(true);
        target_row.set_expression(Some(crate::widgets::string_expression()));
        if deletion.transactions > 0 {
            let mut labels = vec![parent_name.clone().unwrap_or_else(|| gettext("Automatic"))];
            labels.extend(targets.iter().filter(|t| Some(**t) != category.parent_id).map(|t| full_names[t].clone()));
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            target_row.set_model(Some(&gtk::StringList::new(&refs)));
            let list = boxed_list();
            list.append(&target_row);
            dialog.set_extra_child(Some(&list));
        }
        let choices: Vec<Option<u64>> = std::iter::once(category.parent_id)
            .chain(targets.iter().filter(|t| Some(**t) != category.parent_id).map(|&t| Some(t)))
            .collect();
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("delete", &gettext("_Delete"));
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(Some("delete"), move |_, _| {
            let Some(manager) = weak.upgrade() else { return };
            let reassign = choices.get(target_row.selected() as usize).copied().flatten();
            if manager.change(|db| db.delete_category(id, reassign)) {
                manager.toast(&gettext("“{name}” deleted").replace("{name}", &name));
            }
        });
        self.present(&dialog);
    }

    fn present(&self, dialog: &adw::AlertDialog) {
        dialog.present(Some(&self.toasts));
    }

    fn refresh_rules(self: &Rc<Self>) {
        for row in self.rule_rows.take() {
            self.rules.remove(&row);
        }
        let Some((rules, names, accounts)) = self.read(|db| {
            let accounts: std::collections::HashMap<u64, String> =
                db.account_groups.iter().flat_map(|group| &group.accounts).map(|a| (a.id, a.name.clone())).collect();
            (db.category_rules().to_vec(), crate::categories::full_names(db.categories()), accounts)
        }) else {
            return;
        };
        let settings = self.window().map(|w| w.app().settings()).unwrap_or_default();
        let account_name = |id: u64| accounts.get(&id).cloned();
        let needle = self.rule_search.text().trim().to_lowercase();
        let summaries = rules.iter().rev().map(|rule| -> ((CategoryRule, String, String), String) {
            let summary = crate::rule_dialog::rule_summary(rule, settings, &account_name);
            let category = names.get(&rule.category_id).cloned().unwrap_or_default();
            let text = format!("{summary}\n{category}");
            ((rule.clone(), summary, category), text)
        });
        let (shown, total) = first_matches(summaries, &needle);
        let mut rows: Vec<gtk::Widget> = Vec::new();
        if rules.is_empty() {
            let row = plain_text::action_row(
                &gettext("No rules yet. Choose a transaction’s category and select “Always…” to add one."),
                "",
            );
            row.add_css_class("dim-label");
            rows.push(row.upcast());
        }
        for (rule, summary, category) in shown {
            rows.push(self.rule_row(rule, &summary, &category).upcast());
        }
        if total > MAX_SHOWN {
            let more = plain_text::action_row(
                &ngettext(
                    "{n} more rule; search to find it.",
                    "{n} more rules; search to find them.",
                    u32::try_from(total - MAX_SHOWN).unwrap_or(u32::MAX),
                )
                .replace("{n}", &(total - MAX_SHOWN).to_string()),
                "",
            );
            more.add_css_class("dim-label");
            rows.push(more.upcast());
        }
        for row in &rows {
            self.rules.add(row);
        }
        self.rule_rows.replace(rows);
    }

    fn rule_row(self: &Rc<Self>, rule: CategoryRule, summary: &str, category: &str) -> adw::ActionRow {
        let row = plain_text::action_row(summary, category);
        row.set_activatable(true);
        let switch = gtk::Switch::builder().active(rule.enabled).valign(gtk::Align::Center).build();
        switch.update_property(&[gtk::accessible::Property::Label(&gettext("Rule Enabled"))]);
        let delete = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text(gettext("Delete Rule"))
            .build();
        delete.add_css_class("flat");
        delete.update_property(&[gtk::accessible::Property::Label(&gettext("Delete Rule"))]);
        row.add_suffix(&switch);
        row.add_suffix(&delete);
        let id = rule.id;
        let weak = Rc::downgrade(self);
        switch.connect_active_notify(move |switch| {
            let Some(manager) = weak.upgrade() else { return };
            let enabled = switch.is_active();
            let Some(rule) = manager.rule(id) else { return };
            if rule.enabled == enabled {
                return;
            }
            // The switch already shows the change: no rebuild, so the
            // keyboard focus stays on it.
            let Some(window) = manager.window() else { return };
            let result = window
                .app()
                .try_mutate(Change::Categorisation, |db| db.update_rule(CategoryRule { enabled, ..rule.clone() }));
            if let Some(Err(error)) = result {
                manager.toast(&crate::reports::report_error_message(error));
                switch.set_active(rule.enabled);
            }
        });
        let weak = Rc::downgrade(self);
        delete.connect_clicked(move |_| {
            if let Some(manager) = weak.upgrade() {
                if manager.change(|db| {
                    if db.remove_rule(id) {
                        Ok(())
                    } else {
                        Err(kontofux_core::reports::ReportDataError::UnknownRule)
                    }
                }) {
                    manager.toast(&gettext("Rule deleted"));
                }
            }
        });
        let weak = Rc::downgrade(self);
        row.connect_activated(move |_| {
            // As stored now: its switch may have changed since the row was
            // built.
            let Some(manager) = weak.upgrade() else { return };
            if let Some(rule) = manager.rule(id) {
                manager.edit_rule(rule);
            }
        });
        row
    }

    /// The user's rule `id` as stored now.
    fn rule(&self, id: u64) -> Option<CategoryRule> {
        self.read(|db| db.category_rules().iter().find(|rule| rule.id == id).cloned()).flatten()
    }

    fn edit_rule(self: &Rc<Self>, rule: CategoryRule) {
        let Some(window) = self.window() else { return };
        let weak = Rc::downgrade(self);
        crate::rule_dialog::present_with(&window, rule, move || {
            if let Some(manager) = weak.upgrade() {
                manager.refresh();
            }
        });
    }

    fn new_rule(self: &Rc<Self>) {
        let Some(category_id) = self.read(|db| db.categories().first().map(|c| c.id)).flatten() else {
            return;
        };
        self.edit_rule(CategoryRule {
            id: 0,
            category_id,
            conditions: vec![RuleCondition::CounterpartyContains(String::new())],
            enabled: true,
        });
    }

    fn refresh_builtins(self: &Rc<Self>) {
        for row in self.builtin_rows.take() {
            self.builtins.remove(&row);
        }
        let Some((disabled, labels)) = self.read(|db| {
            let mut names = crate::categories::full_names(db.categories());
            let labels: std::collections::HashMap<_, String> =
                db.categories().iter().filter_map(|c| Some((c.builtin?, names.remove(&c.id)?))).collect();
            (db.report_settings().disabled_builtin_rules.clone(), labels)
        }) else {
            return;
        };
        let needle = self.builtin_search.text().trim().to_lowercase();
        let items = builtin_rules().iter().map(|rule| {
            let title = builtin_title(rule);
            let target = labels.get(&rule.target).cloned();
            let text = format!("{title}\n{}", target.clone().unwrap_or_default());
            ((rule, title, target), text)
        });
        let (shown, total) = first_matches(items, &needle);
        let mut rows: Vec<gtk::Widget> = Vec::new();
        for (rule, title, target) in shown {
            let row = plain_text::switch_row(&title);
            row.set_subtitle(&target.unwrap_or_else(|| gettext("Its category was deleted")));
            row.set_active(!disabled.iter().any(|id| id == rule.id));
            let weak = Rc::downgrade(self);
            let id = rule.id;
            row.connect_active_notify(move |row| {
                if let Some(manager) = weak.upgrade() {
                    let enabled = row.is_active();
                    let Some(window) = manager.window() else { return };
                    let result =
                        window.app().try_mutate(Change::Categorisation, |db| db.set_builtin_rule_enabled(id, enabled));
                    if let Some(Err(error)) = result {
                        manager.toast(&crate::reports::report_error_message(error));
                    }
                }
            });
            rows.push(row.upcast());
        }
        if total > MAX_SHOWN {
            let more = plain_text::action_row(
                &ngettext(
                    "{n} more rule; search to find it.",
                    "{n} more rules; search to find them.",
                    u32::try_from(total - MAX_SHOWN).unwrap_or(u32::MAX),
                )
                .replace("{n}", &(total - MAX_SHOWN).to_string()),
                "",
            );
            more.add_css_class("dim-label");
            rows.push(more.upcast());
        }
        for row in &rows {
            self.builtins.add(row);
        }
        self.builtin_rows.replace(rows);
    }
}

fn boxed_list() -> gtk::ListBox {
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    list
}

/// Keeps a name entry within the allowed length.
fn limit_name(entry: &adw::EntryRow) {
    if let Some(text) = entry.delegate().and_downcast::<gtk::Text>() {
        text.set_max_length(i32::try_from(MAX_CATEGORY_NAME_CHARS).unwrap_or(i32::MAX));
    }
}

/// A page of the navigation view: a header bar, an optional search entry
/// and `content`.
fn navigation_page(
    title: &str,
    tag: &str,
    search: Option<&gtk::SearchEntry>,
    content: &adw::PreferencesPage,
) -> adw::NavigationPage {
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    if let Some(search) = search {
        let clamp = adw::Clamp::builder().child(search).margin_start(12).margin_end(12).margin_bottom(6).build();
        toolbar.add_top_bar(&clamp);
    }
    toolbar.set_content(Some(content));
    adw::NavigationPage::builder().title(title).tag(tag).child(&toolbar).build()
}

/// A row that opens another page.
fn navigation_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = plain_text::action_row(title, subtitle);
    row.set_activatable(true);
    let arrow = gtk::Image::from_icon_name("go-next-symbolic");
    arrow.set_accessible_role(gtk::AccessibleRole::Presentation);
    row.add_suffix(&arrow);
    row
}

/// Opens "Categories and Rules" on `window`.
pub(crate) fn present(window: &KontofuxWindow) {
    if window.app().session().is_none() {
        return;
    }
    let categories = adw::PreferencesPage::new();
    let top = plain_text::preferences_group(
        "",
        &gettext(
            "Kontofux files transactions under these categories automatically. Your own choices and rules always win.",
        ),
    );
    let add_category = plain_text::button_row(&gettext("_Add Category…"));
    add_category.set_use_underline(true);
    add_category.set_start_icon_name(Some("list-add-symbolic"));
    let rules_row = navigation_row(&gettext("Rules"), &gettext("Your rules and the built-in ones"));
    top.add(&add_category);
    top.add(&rules_row);
    categories.add(&top);

    let rules_page = adw::PreferencesPage::new();
    let rules = plain_text::preferences_group(&gettext("Your Rules"), "");
    let add_rule = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .valign(gtk::Align::Center)
        .tooltip_text(gettext("Add Rule"))
        .build();
    add_rule.add_css_class("flat");
    add_rule.update_property(&[gtk::accessible::Property::Label(&gettext("Add Rule"))]);
    rules.set_header_suffix(Some(&add_rule));
    let builtin_group = adw::PreferencesGroup::new();
    let builtin_row =
        navigation_row(&gettext("Built-in Rules"), &gettext("Shops, services and booking codes Kontofux knows"));
    builtin_group.add(&builtin_row);
    rules_page.add(&rules);
    rules_page.add(&builtin_group);
    let rule_search = gtk::SearchEntry::builder().placeholder_text(gettext("Search rules")).hexpand(true).build();

    let builtin_page = adw::PreferencesPage::new();
    let builtins =
        plain_text::preferences_group("", &gettext("Switch off a built-in rule that files transactions wrongly."));
    builtin_page.add(&builtins);
    let builtin_search =
        gtk::SearchEntry::builder().placeholder_text(gettext("Search built-in rules")).hexpand(true).build();

    let navigation = adw::NavigationView::new();
    navigation.add(&navigation_page(&gettext("Categories and Rules"), "categories", None, &categories));
    let rules_navigation = navigation_page(&gettext("Rules"), "rules", Some(&rule_search), &rules_page);
    let builtin_navigation =
        navigation_page(&gettext("Built-in Rules"), "builtin", Some(&builtin_search), &builtin_page);

    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&navigation));
    let dialog = adw::Dialog::builder()
        .title(gettext("Categories and Rules"))
        .content_width(560)
        .content_height(680)
        .child(&toasts)
        .build();

    let manager = Rc::new(Manager {
        window: window.downgrade(),
        toasts,
        navigation: navigation.clone(),
        categories,
        category_groups: RefCell::default(),
        category_menus: CategoryMenus::new(),
        rules,
        rule_rows: RefCell::default(),
        rule_search: rule_search.clone(),
        builtins,
        builtin_rows: RefCell::default(),
        builtin_search: builtin_search.clone(),
    });
    manager.refresh();

    let weak = Rc::downgrade(&manager);
    add_category.connect_activated(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.ask_new(None);
        }
    });
    let weak = Rc::downgrade(&manager);
    rules_row.connect_activated(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.navigation.push(&rules_navigation);
        }
    });
    let weak = Rc::downgrade(&manager);
    builtin_row.connect_activated(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.navigation.push(&builtin_navigation);
        }
    });
    let weak = Rc::downgrade(&manager);
    add_rule.connect_clicked(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.new_rule();
        }
    });
    let weak = Rc::downgrade(&manager);
    rule_search.connect_search_changed(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.refresh_rules();
        }
    });
    let weak = Rc::downgrade(&manager);
    builtin_search.connect_search_changed(move |_| {
        if let Some(manager) = weak.upgrade() {
            manager.refresh_builtins();
        }
    });
    let keep = RefCell::new(Some(manager));
    dialog.connect_closed(move |_| {
        keep.take();
    });
    dialog.present(Some(window));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_and_colours_survive_their_menu_ids() {
        for role in ROLES {
            assert_eq!(role_from_id(role_id(role)), Some(role));
        }
        for color in CategoryColor::ALL {
            assert_eq!(color_from_id(&color_id(color)), Some(color));
        }
        assert_eq!(role_from_id("nothing"), None);
        assert_eq!(color_from_id("beige"), None);
    }

    #[test]
    fn deleting_names_what_goes_and_where_choices_move() {
        let everything = CategoryDeletion { categories: 3, transactions: 34, rules: 2, budgets: 1 };
        assert_eq!(
            deletion_text("Groceries", &everything),
            "“Groceries” will be deleted together with its 2 subcategories, 2 rules and 1 budget. 34 transactions you categorised move to the category chosen below."
        );
        let rules = CategoryDeletion { categories: 1, transactions: 0, rules: 3, budgets: 2 };
        assert_eq!(deletion_text("Car", &rules), "“Car” will be deleted together with 3 rules and 2 budgets.");
        let child = CategoryDeletion { categories: 1, transactions: 1, rules: 0, budgets: 0 };
        assert_eq!(
            deletion_text("Supermarket", &child),
            "“Supermarket” will be deleted. 1 transaction you categorised moves to the category chosen below."
        );
        assert_eq!(deletion_text("Empty", &CategoryDeletion::default()), "“Empty” will be deleted.");
    }

    fn category(id: u64, parent_id: Option<u64>, name: &str) -> Category {
        Category {
            id,
            parent_id,
            builtin: None,
            name: Some(name.to_string()),
            role: CategoryRole::Spending,
            color: CategoryColor::Blue,
        }
    }

    #[test]
    fn the_page_has_a_group_per_top_level_category() {
        let categories = [category(1, None, "Food"), category(2, None, "Car"), category(3, Some(1), "Bakery")];
        let layout = category_layout(&categories);
        let shape: Vec<(u64, Vec<(u64, bool)>)> =
            layout.iter().map(|(key, rows)| (*key, rows.iter().map(|row| (row.id, row.child)).collect())).collect();
        assert_eq!(shape, [(1, vec![(1, false), (3, true)]), (2, vec![(2, false)])]);
        assert_eq!(layout[0].1[1].name, "Bakery");
    }

    #[test]
    fn the_page_changes_in_place_while_categories_are_only_removed_or_appended() {
        assert!(keeps_order(&[1, 2, 3], &[1, 2, 3]));
        assert!(keeps_order(&[1, 2, 3], &[1, 3, 4]), "2 removed, 4 appended");
        assert!(keeps_order(&[], &[5]));
        assert!(keeps_order(&[1, 2], &[]));
        assert!(!keeps_order(&[1, 2, 3], &[1, 4, 3]), "4 inserted before 3");
        assert!(!keeps_order(&[1, 2], &[2, 1]));
    }

    #[test]
    fn lists_read_naturally() {
        let parts = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(join_list(&parts(&["a"])), "a");
        assert_eq!(join_list(&parts(&["a", "b"])), "a and b");
        assert_eq!(join_list(&parts(&["a", "b", "c"])), "a, b and c");
    }

    #[test]
    fn rule_lists_show_a_bounded_number_of_matches() {
        let items = (0..500).map(|n| (n, format!("Rule {n}")));
        let (shown, total) = first_matches(items, "rule 1");
        assert_eq!(total, 111, "1, 10–19, 100–199");
        assert_eq!(shown.len(), 111);

        let (shown, total) = first_matches((0..500).map(|n| (n, String::new())), "");
        assert_eq!((shown.len(), total), (MAX_SHOWN, 500));
    }

    #[test]
    fn every_builtin_rule_reads_as_words() {
        for rule in builtin_rules() {
            let title = builtin_title(rule);
            assert!(title.contains(rule.matcher.needle()), "{title}");
        }
    }
}
