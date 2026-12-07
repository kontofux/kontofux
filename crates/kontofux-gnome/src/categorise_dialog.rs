/* categorise_dialog.rs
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

// "Categorise Transactions": the transactions without a category in the
// sidebar's scope, grouped by payee (`Analysis::uncategorised_groups`), the
// largest groups first. Choosing a category for a group saves a rule for
// it (so future ones are categorised too) with a toast to undo it; the
// group leaves the list. A group whose rule would also take over other
// transactions (`UncategorisedGroup::others`) opens the rule editor
// instead, so the user sees what it applies to and can narrow it. Rules
// can be changed later under "Categories and Rules".
//
// The groups are computed on a worker; the list shows at most
// `MAX_GROUPS` of them. Each new analysis (after a rule was saved here or
// elsewhere, or undone) recomputes them, so no group shows a stale count
// or one that is categorised by now; a request counter drops answers to
// superseded requests.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_core::reports::{Analysis, ReportScope, UncategorisedGroup, UncategorisedGroups};
use kontofux_core::{MoneyError, Settings};

use crate::change::Change;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::report_text::money_text;
use crate::window::KontofuxWindow;

/// Most groups listed.
const MAX_GROUPS: usize = 200;

/// A group's subtitle: how many, how much, how recent, e.g. "12
/// transactions · -234,56 € · latest 3 Nov 2026", and how many others a
/// rule for it would take over.
pub(crate) fn group_subtitle(group: &UncategorisedGroup, settings: Settings) -> String {
    let count = u32::try_from(group.count).unwrap_or(u32::MAX);
    let mut parts = vec![
        ngettext("{n} transaction", "{n} transactions", count).replace("{n}", &group.count.to_string()),
        money_text(settings, group.total),
        // Translators: {date} the newest transaction's date.
        gettext("latest {date}").replace("{date}", &crate::dates::format_date(group.latest)),
    ];
    if group.others > 0 {
        parts.push(
            ngettext(
                "a rule would also apply to {n} other transaction",
                "a rule would also apply to {n} other transactions",
                u32::try_from(group.others).unwrap_or(u32::MAX),
            )
            .replace("{n}", &group.others.to_string()),
        );
    }
    parts.join(" · ")
}

/// The line under the list: groups not shown and transactions without a
/// payee to group them by.
pub(crate) fn remainder_text(groups: &UncategorisedGroups) -> Option<String> {
    let mut parts = Vec::new();
    let hidden = groups.total_groups.saturating_sub(groups.groups.len());
    if hidden > 0 {
        parts.push(
            ngettext(
                "{n} smaller group isn’t listed; categorise some of these first.",
                "{n} smaller groups aren’t listed; categorise some of these first.",
                u32::try_from(hidden).unwrap_or(u32::MAX),
            )
            .replace("{n}", &hidden.to_string()),
        );
    }
    if groups.ungrouped > 0 {
        parts.push(
            ngettext(
                "{n} transaction names no payee; choose its category in the transaction list.",
                "{n} transactions name no payee; choose their categories in the transaction list.",
                u32::try_from(groups.ungrouped).unwrap_or(u32::MAX),
            )
            .replace("{n}", &groups.ungrouped.to_string()),
        );
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// The dialog's widgets and state.
pub(crate) struct Categorise {
    window: glib::WeakRef<KontofuxWindow>,
    dialog: adw::Dialog,
    toasts: adw::ToastOverlay,
    stack: gtk::Stack,
    group: adw::PreferencesGroup,
    remainder: gtk::Label,
    /// The group rows shown.
    rows: RefCell<Vec<adw::ActionRow>>,
    /// Counts loads; only the newest one's answer is shown.
    request: Cell<u64>,
}

/// Refreshes the window's open "Categorise Transactions" dialog, if any,
/// from the newest analysis.
pub(crate) fn analysis_changed(window: &KontofuxWindow) {
    let categorise = window.imp().categorise.borrow().upgrade();
    if let Some(categorise) = categorise {
        categorise.load();
    }
}

impl Categorise {
    /// Groups the uncategorised transactions of the newest analysis in the
    /// window's scope on a worker and lists them.
    fn load(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else { return };
        let app = window.app();
        let Some(analysis) = app.analysis() else { return };
        let scope = window.selected_report_scope();
        let settings = app.settings();
        let request = self.request.get() + 1;
        self.request.set(request);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let groups = gio::spawn_blocking(move || group(&analysis, scope)).await;
            let Some(categorise) = weak.upgrade() else { return };
            if categorise.request.get() != request {
                return;
            }
            match groups {
                Ok(Ok(groups)) => categorise.show(groups, settings),
                Ok(Err(error)) => {
                    log::error!("Grouping uncategorised transactions failed: {error}");
                    categorise.stack.set_visible_child_name("done");
                }
                Err(_) => {
                    log::error!("Grouping uncategorised transactions failed: the worker thread panicked");
                    categorise.stack.set_visible_child_name("done");
                }
            }
        });
    }

    /// Lists `groups` instead of what the list showed, keeping the
    /// keyboard focus at the same position.
    fn show(self: &Rc<Self>, groups: UncategorisedGroups, settings: Settings) {
        let focused =
            self.rows.borrow().iter().position(|row| row.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN));
        for row in self.rows.take() {
            self.group.remove(&row);
        }
        if groups.groups.is_empty() && groups.ungrouped == 0 {
            self.stack.set_visible_child_name("done");
            return;
        }
        let rows: Vec<adw::ActionRow> =
            groups.groups.iter().map(|group| self.group_row(group.clone(), settings)).collect();
        for row in &rows {
            self.group.add(row);
        }
        match remainder_text(&groups) {
            Some(text) => {
                self.remainder.set_label(&text);
                self.remainder.set_visible(true);
            }
            None => self.remainder.set_visible(false),
        }
        self.stack.set_visible_child_name("list");
        if let Some(row) = focused.and_then(|index| rows.get(index).or(rows.last())) {
            row.grab_focus();
        }
        self.rows.replace(rows);
    }

    fn group_row(self: &Rc<Self>, group: UncategorisedGroup, settings: Settings) -> adw::ActionRow {
        let row = plain_text::action_row(&group.name, &group_subtitle(&group, settings));
        row.set_activatable(true);
        row.set_tooltip_text(Some(&gettext("Choose Category")));
        let arrow = gtk::Image::from_icon_name("go-next-symbolic");
        arrow.set_accessible_role(gtk::AccessibleRole::Presentation);
        row.add_suffix(&arrow);
        let weak = Rc::downgrade(self);
        let group = Rc::new(group);
        row.connect_activated(move |row| {
            if let Some(categorise) = weak.upgrade() {
                categorise.choose(row, Rc::clone(&group));
            }
        });
        row
    }

    /// Asks for `group`'s category and saves the rule.
    fn choose(self: &Rc<Self>, row: &adw::ActionRow, group: Rc<UncategorisedGroup>) {
        let Some(window) = self.window.upgrade() else { return };
        let entries = {
            let app = window.app();
            let session = app.session();
            let Some(session) = session.as_ref() else { return };
            crate::category_picker::category_entries(session.database.categories(), None)
        };
        let weak = Rc::downgrade(self);
        let row = row.downgrade();
        crate::category_picker::present_entries(&self.dialog, &gettext("Choose Category"), entries, move |entry| {
            let (Some(categorise), Some(row), Some(category)) = (weak.upgrade(), row.upgrade(), entry.choice) else {
                return;
            };
            if group.others > 0 {
                categorise.edit(&row, &group, category);
            } else {
                categorise.save(&row, &group, category, &entry.title);
            }
        });
    }

    /// Opens the rule editor with `group`'s rule, which would also take
    /// over other transactions; the group leaves the list once it is saved
    /// (and the next analysis lists the rest anew).
    fn edit(&self, row: &adw::ActionRow, group: &UncategorisedGroup, category: u64) {
        let Some(window) = self.window.upgrade() else { return };
        let row = row.downgrade();
        crate::rule_dialog::present_with(&window, group.rule(category), move || {
            if let Some(row) = row.upgrade() {
                row.set_visible(false);
            }
        });
    }

    fn save(self: &Rc<Self>, row: &adw::ActionRow, group: &UncategorisedGroup, category: u64, category_name: &str) {
        let Some(window) = self.window.upgrade() else { return };
        let rule = group.rule(category);
        // Without others, the rule files exactly the group (the row's count
        // is the scope's).
        let count = group.count;
        let result = window.app().mutate_with_undo(Change::Categorisation, |db| db.add_rule(rule.clone()));
        let (_, token) = match result {
            Some(Ok(saved)) => saved,
            Some(Err(error)) => {
                self.toasts.add_toast(plain_text::toast(&crate::reports::report_error_message(error)));
                return;
            }
            None => return,
        };
        // Until the next analysis lists the groups anew.
        row.set_visible(false);
        // Translators: {payee} e.g. "Bäckerei Schmidt", {category} e.g.
        // "Groceries"; a rule now files {n} transactions there.
        let message = ngettext(
            "“{payee}” goes to “{category}” now ({n} transaction)",
            "“{payee}” goes to “{category}” now ({n} transactions)",
            u32::try_from(count).unwrap_or(u32::MAX),
        )
        .replace("{payee}", &group.name)
        .replace("{category}", category_name)
        .replace("{n}", &count.to_string());
        // Undoing it publishes a new analysis, which lists the group again.
        self.toasts.add_toast(window.undo_toast(&message, token));
    }
}

/// The uncategorised transactions of `analysis` in `scope`, grouped.
fn group(analysis: &Arc<Analysis>, scope: ReportScope) -> Result<UncategorisedGroups, MoneyError> {
    analysis.uncategorised_groups(scope, MAX_GROUPS)
}

/// Opens "Categorise Transactions" on `window`.
pub(crate) fn present(window: &KontofuxWindow) {
    if window.app().analysis().is_none() {
        window.show_toast(&gettext("Kontofux is still analysing your transactions"));
        return;
    }

    let group = plain_text::preferences_group(
        "",
        &gettext(
            "These transactions have no category. Choose one for a payee and Kontofux saves a rule, so their future transactions get it too.",
        ),
    );
    let remainder = gtk::Label::builder().wrap(true).xalign(0.0).margin_top(12).build();
    remainder.add_css_class("dim-label");
    remainder.add_css_class("caption");
    let page = adw::PreferencesPage::new();
    page.add(&group);
    let footer = adw::PreferencesGroup::new();
    footer.add(&remainder);
    page.add(&footer);

    let spinner = adw::Spinner::builder()
        .width_request(32)
        .height_request(32)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    let done = adw::StatusPage::builder()
        .icon_name("object-select-symbolic")
        .title(gettext("Everything Has a Category"))
        .build();
    done.set_plain_description(&gettext("Transactions without a category show up here."));
    let stack = gtk::Stack::new();
    stack.add_named(&spinner, Some("loading"));
    stack.add_named(&page, Some("list"));
    stack.add_named(&done, Some("done"));
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&stack));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&toasts));
    let dialog = adw::Dialog::builder()
        .title(gettext("Categorise Transactions"))
        .content_width(520)
        .content_height(640)
        .child(&toolbar)
        .build();

    let categorise = Rc::new(Categorise {
        window: window.downgrade(),
        dialog: dialog.clone(),
        toasts,
        stack,
        group,
        remainder,
        rows: RefCell::default(),
        request: Cell::new(0),
    });
    categorise.load();
    window.imp().categorise.replace(Rc::downgrade(&categorise));
    let keep = RefCell::new(Some(categorise));
    dialog.connect_closed(move |_| {
        keep.take();
    });
    dialog.present(Some(window));
}

#[cfg(test)]
mod tests {
    use kontofux_core::reports::RuleCondition;
    use kontofux_core::{Currency, Date, Money};

    use super::*;

    fn group(count: usize, minor: i64) -> UncategorisedGroup {
        UncategorisedGroup {
            name: "Bäckerei Schmidt".into(),
            conditions: vec![RuleCondition::CounterpartyIs("Bäckerei Schmidt".into())],
            count,
            total: Money::from_minor(minor, Currency::EUR),
            latest: Date::new(2026, 11, 3).unwrap(),
            others: 0,
        }
    }

    #[test]
    fn a_group_says_how_many_how_much_and_how_recent() {
        let subtitle = group_subtitle(&group(12, -23_456), Settings::default());
        assert!(subtitle.starts_with("12 transactions · -234,56 € · latest "), "{subtitle}");
        assert!(group_subtitle(&group(1, 100), Settings::default()).starts_with("1 transaction · "));
        let wider = UncategorisedGroup { others: 3, ..group(1, 100) };
        let subtitle = group_subtitle(&wider, Settings::default());
        assert!(subtitle.ends_with(" · a rule would also apply to 3 other transactions"), "{subtitle}");
    }

    #[test]
    fn what_isnt_listed_is_named() {
        let groups = |shown: usize, total_groups, ungrouped| UncategorisedGroups {
            groups: vec![group(1, 1); shown],
            total_groups,
            ungrouped,
        };
        assert_eq!(remainder_text(&groups(2, 2, 0)), None);
        assert_eq!(
            remainder_text(&groups(2, 5, 0)).as_deref(),
            Some("3 smaller groups aren’t listed; categorise some of these first.")
        );
        assert_eq!(
            remainder_text(&groups(0, 0, 1)).as_deref(),
            Some("1 transaction names no payee; choose its category in the transaction list.")
        );
    }
}
