/* rule_dialog.rs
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

// Creating or editing a categorisation rule: its category and one row per
// condition, with a live preview of how many transactions it would
// categorise. Opened prefilled from "Always…" after the user chose a
// category by hand, and from the Categories and Rules dialog.
//
// The database checks and normalises the rule when it is saved
// (`Database::add_rule`/`update_rule`); a refusal is shown on the
// offending condition. The preview counts on a worker thread from a
// snapshot of the database, after a short pause in typing.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_core::reports::{CategoryRule, ConditionError, Direction, ReportDataError, RuleCondition};
use kontofux_core::Settings;

use crate::plain_text;
use crate::window::KontofuxWindow;
use kontofux_app::change::Change;
use kontofux_app::report_text::money_text;

/// How long typing pauses before the preview is counted again.
const PREVIEW_DELAY: Duration = Duration::from_millis(300);

/// The kinds of condition the dialog can add.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConditionKind {
    CounterpartyIs,
    CounterpartyContains,
    PurposeContains,
    TextContains,
    CounterpartyIban,
    CreditorId,
    MandateReference,
    TransactionCode,
    Direction,
}

impl ConditionKind {
    /// Every kind, in the "Add Condition" menu's order.
    pub(crate) const ALL: [ConditionKind; 9] = [
        ConditionKind::CounterpartyIs,
        ConditionKind::CounterpartyContains,
        ConditionKind::PurposeContains,
        ConditionKind::TextContains,
        ConditionKind::CounterpartyIban,
        ConditionKind::CreditorId,
        ConditionKind::MandateReference,
        ConditionKind::TransactionCode,
        ConditionKind::Direction,
    ];

    /// The name in the menu's action target.
    fn id(self) -> &'static str {
        match self {
            ConditionKind::CounterpartyIs => "counterparty-is",
            ConditionKind::CounterpartyContains => "counterparty-contains",
            ConditionKind::PurposeContains => "purpose-contains",
            ConditionKind::TextContains => "text-contains",
            ConditionKind::CounterpartyIban => "iban",
            ConditionKind::CreditorId => "creditor-id",
            ConditionKind::MandateReference => "mandate",
            ConditionKind::TransactionCode => "transaction-code",
            ConditionKind::Direction => "direction",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }

    /// The row title of a condition of this kind.
    pub(crate) fn title(self) -> String {
        match self {
            ConditionKind::CounterpartyIs => gettext("Counterparty Is"),
            ConditionKind::CounterpartyContains => gettext("Counterparty Contains"),
            ConditionKind::PurposeContains => gettext("Purpose Contains"),
            ConditionKind::TextContains => gettext("Counterparty, Purpose or Booking Text Contains"),
            ConditionKind::CounterpartyIban => gettext("Counterparty IBAN"),
            ConditionKind::CreditorId => gettext("Creditor ID"),
            ConditionKind::MandateReference => gettext("Mandate Reference"),
            ConditionKind::TransactionCode => gettext("Transaction Code"),
            ConditionKind::Direction => gettext("Direction"),
        }
    }

    /// The kind of `condition` and its text, if the dialog edits it.
    pub(crate) fn of(condition: &RuleCondition) -> Option<(ConditionKind, String)> {
        Some(match condition {
            RuleCondition::CounterpartyIs(text) => (ConditionKind::CounterpartyIs, text.clone()),
            RuleCondition::CounterpartyContains(text) => (ConditionKind::CounterpartyContains, text.clone()),
            RuleCondition::PurposeContains(text) => (ConditionKind::PurposeContains, text.clone()),
            RuleCondition::TextContains(text) => (ConditionKind::TextContains, text.clone()),
            RuleCondition::CounterpartyIban(text) => (ConditionKind::CounterpartyIban, text.clone()),
            RuleCondition::CreditorId(text) => (ConditionKind::CreditorId, text.clone()),
            RuleCondition::MandateReference(text) => (ConditionKind::MandateReference, text.clone()),
            RuleCondition::TransactionCode(text) => (ConditionKind::TransactionCode, text.clone()),
            RuleCondition::Direction(_) | RuleCondition::AmountBetween { .. } | RuleCondition::Account(_) => {
                return None
            }
        })
    }

    /// A condition of this kind with `text` (not for `Direction`).
    pub(crate) fn condition(self, text: &str) -> RuleCondition {
        let text = text.trim().to_owned();
        match self {
            ConditionKind::CounterpartyIs => RuleCondition::CounterpartyIs(text),
            ConditionKind::CounterpartyContains => RuleCondition::CounterpartyContains(text),
            ConditionKind::PurposeContains => RuleCondition::PurposeContains(text),
            ConditionKind::TextContains => RuleCondition::TextContains(text),
            ConditionKind::CounterpartyIban => RuleCondition::CounterpartyIban(text),
            ConditionKind::CreditorId => RuleCondition::CreditorId(text),
            ConditionKind::MandateReference => RuleCondition::MandateReference(text),
            ConditionKind::TransactionCode => RuleCondition::TransactionCode(text),
            ConditionKind::Direction => RuleCondition::Direction(Direction::Out),
        }
    }
}

/// A condition in words, e.g. "Counterparty is “REWE Markt”";
/// `account_name` names an account by id.
pub(crate) fn condition_summary(
    condition: &RuleCondition,
    settings: Settings,
    account_name: &dyn Fn(u64) -> Option<String>,
) -> String {
    let quoted = |pattern: String, text: &str| pattern.replace("{text}", text);
    match condition {
        // Translators: {text} is what the rule looks for.
        RuleCondition::CounterpartyIs(text) => quoted(gettext("Counterparty is “{text}”"), text),
        RuleCondition::CounterpartyContains(text) => quoted(gettext("Counterparty contains “{text}”"), text),
        RuleCondition::PurposeContains(text) => quoted(gettext("Purpose contains “{text}”"), text),
        RuleCondition::TextContains(text) => quoted(gettext("Text contains “{text}”"), text),
        RuleCondition::CounterpartyIban(text) => quoted(gettext("IBAN {text}"), text),
        RuleCondition::CreditorId(text) => quoted(gettext("Creditor ID {text}"), text),
        RuleCondition::MandateReference(text) => quoted(gettext("Mandate {text}"), text),
        RuleCondition::TransactionCode(text) => quoted(gettext("Transaction code {text}"), text),
        RuleCondition::Direction(Direction::In) => gettext("Money in"),
        RuleCondition::Direction(Direction::Out) => gettext("Money out"),
        RuleCondition::AmountBetween { min, max } => {
            // Translators: {min} and {max} are amounts.
            gettext("Amount from {min} to {max}")
                .replace("{min}", &money_text(settings, *min))
                .replace("{max}", &money_text(settings, *max))
        }
        RuleCondition::Account(id) => {
            // Translators: {account} is an account's name.
            gettext("On account “{account}”")
                .replace("{account}", &account_name(*id).unwrap_or_else(|| gettext("Deleted account")))
        }
    }
}

/// A rule's conditions in words, joined.
pub(crate) fn rule_summary(
    rule: &CategoryRule,
    settings: Settings,
    account_name: &dyn Fn(u64) -> Option<String>,
) -> String {
    let parts: Vec<String> =
        rule.conditions.iter().map(|condition| condition_summary(condition, settings, account_name)).collect();
    // Translators: joins the conditions of a rule, e.g. "Money out and
    // Counterparty is “REWE”".
    parts.join(&gettext(" and "))
}

/// What is wrong with a condition, as a sentence.
pub(crate) fn condition_error_message(problem: ConditionError) -> String {
    match problem {
        ConditionError::TextTooShort => gettext("Enter at least two letters or digits."),
        ConditionError::TextTooLong => gettext("This text is too long."),
        ConditionError::InvalidIban => gettext("This is not a valid IBAN."),
        ConditionError::InvalidCreditorId => gettext("This is not a valid creditor ID."),
        ConditionError::InvalidMandate => gettext("This is not a valid mandate reference."),
        ConditionError::InvalidTransactionCode => gettext("A transaction code has three digits."),
        ConditionError::InvalidAmountRange => gettext("This amount range is not valid."),
        ConditionError::UnknownAccount => gettext("This account no longer exists."),
    }
}

/// How the preview says how many transactions a rule would categorise.
pub(crate) fn preview_text(count: usize) -> String {
    if count == 0 {
        gettext("Applies to no other transaction yet.")
    } else {
        ngettext(
            "Also applies to {n} transaction.",
            "Also applies to {n} transactions.",
            u32::try_from(count).unwrap_or(u32::MAX),
        )
        .replace("{n}", &count.to_string())
    }
}

/// One condition row.
struct ConditionRow {
    row: gtk::Widget,
    value: ConditionValue,
}

enum ConditionValue {
    Text(ConditionKind, adw::EntryRow),
    Direction(adw::ComboRow),
    /// Kept as it is (amount ranges and accounts aren't edited here).
    Fixed(RuleCondition),
}

impl ConditionRow {
    fn condition(&self) -> RuleCondition {
        match &self.value {
            ConditionValue::Text(kind, entry) => kind.condition(&entry.text()),
            ConditionValue::Direction(combo) => {
                RuleCondition::Direction(if combo.selected() == 0 { Direction::Out } else { Direction::In })
            }
            ConditionValue::Fixed(condition) => condition.clone(),
        }
    }
}

/// The dialog's state.
struct Editor {
    window: glib::WeakRef<KontofuxWindow>,
    dialog: adw::Dialog,
    rule_id: u64,
    enabled: bool,
    /// Category ids in the combo's order.
    category_ids: Vec<u64>,
    category: adw::ComboRow,
    group: adw::PreferencesGroup,
    rows: RefCell<Vec<ConditionRow>>,
    preview: gtk::Label,
    error: gtk::Label,
    preview_timer: RefCell<Option<glib::SourceId>>,
    preview_request: Cell<u64>,
    on_saved: Box<dyn Fn()>,
}

impl Editor {
    fn rule(&self) -> CategoryRule {
        let category_id = self.category_ids.get(self.category.selected() as usize).copied().unwrap_or_default();
        CategoryRule {
            id: self.rule_id,
            category_id,
            conditions: self.rows.borrow().iter().map(ConditionRow::condition).collect(),
            enabled: self.enabled,
        }
    }

    fn add_row(self: &Rc<Self>, condition: &RuleCondition) {
        let settings = self.window.upgrade().map(|window| window.app().settings()).unwrap_or_default();
        let (row, value): (gtk::Widget, ConditionValue) = match condition {
            RuleCondition::Direction(direction) => {
                let combo = plain_text::combo_row(&ConditionKind::Direction.title());
                combo.set_model(Some(&gtk::StringList::new(&[&gettext("Money Out"), &gettext("Money In")])));
                combo.set_selected(u32::from(*direction == Direction::In));
                let weak = Rc::downgrade(self);
                combo.connect_selected_notify(move |_| {
                    if let Some(editor) = weak.upgrade() {
                        editor.changed();
                    }
                });
                (combo.clone().upcast(), ConditionValue::Direction(combo))
            }
            other => match ConditionKind::of(other) {
                Some((kind, text)) => {
                    let entry = plain_text::entry_row(&kind.title());
                    entry.set_text(&text);
                    let weak = Rc::downgrade(self);
                    entry.connect_changed(move |entry| {
                        crate::widgets::mark_invalid(entry, false);
                        if let Some(editor) = weak.upgrade() {
                            editor.changed();
                        }
                    });
                    (entry.clone().upcast(), ConditionValue::Text(kind, entry))
                }
                None => {
                    let row = plain_text::action_row(&condition_summary(other, settings, &|_| None), "");
                    (row.upcast(), ConditionValue::Fixed(other.clone()))
                }
            },
        };
        let remove = gtk::Button::builder()
            .icon_name("list-remove-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text(gettext("Remove Condition"))
            .build();
        remove.add_css_class("flat");
        remove.update_property(&[gtk::accessible::Property::Label(&gettext("Remove Condition"))]);
        match &value {
            ConditionValue::Text(_, entry) => entry.add_suffix(&remove),
            ConditionValue::Direction(combo) => combo.add_suffix(&remove),
            ConditionValue::Fixed(_) => {
                if let Some(row) = row.downcast_ref::<adw::ActionRow>() {
                    row.add_suffix(&remove);
                }
            }
        }
        let weak = Rc::downgrade(self);
        let target = row.clone();
        remove.connect_clicked(move |_| {
            if let Some(editor) = weak.upgrade() {
                editor.group.remove(&target);
                editor.rows.borrow_mut().retain(|row| row.row != target);
                editor.changed();
            }
        });
        self.group.add(&row);
        self.rows.borrow_mut().push(ConditionRow { row, value });
    }

    /// Something changed: hides an old error and counts again soon.
    fn changed(self: &Rc<Self>) {
        self.error.set_visible(false);
        if let Some(timer) = self.preview_timer.take() {
            timer.remove();
        }
        let weak = Rc::downgrade(self);
        let timer = glib::timeout_add_local_once(PREVIEW_DELAY, move || {
            if let Some(editor) = weak.upgrade() {
                editor.preview_timer.take();
                editor.count();
            }
        });
        self.preview_timer.replace(Some(timer));
    }

    /// Counts what the rule would categorise, on a worker.
    fn count(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else { return };
        let Some(database) = window.app().session().as_ref().map(|session| Arc::clone(&session.database)) else {
            return;
        };
        let rule = self.rule();
        let request = self.preview_request.get() + 1;
        self.preview_request.set(request);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let count = gio::spawn_blocking(move || database.matching_count(&rule)).await;
            let Some(editor) = weak.upgrade() else { return };
            if editor.preview_request.get() != request {
                return;
            }
            match count {
                Ok(count) => editor.preview.set_label(&preview_text(count)),
                Err(_) => editor.preview.set_label(""),
            }
        });
    }

    fn save(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else { return };
        let rule = self.rule();
        let new = rule.id == 0;
        let result = window.app().try_mutate(Change::Categorisation, |db| {
            if new {
                db.add_rule(rule).map(|_| ())
            } else {
                db.update_rule(rule)
            }
        });
        match result {
            Some(Ok(())) => {
                let _ = self.dialog.close();
                window.show_toast(&gettext("Rule saved"));
                (self.on_saved)();
            }
            Some(Err(error)) => self.show_error(error),
            None => {
                self.dialog.close();
            }
        }
    }

    fn show_error(&self, error: ReportDataError) {
        self.error.set_label(&crate::reports::report_error_message(error));
        self.error.set_visible(true);
        if let ReportDataError::Condition { index, .. } = error {
            if let Some(row) = self.rows.borrow().get(index) {
                crate::widgets::mark_invalid(&row.row, true);
                row.row.grab_focus();
            }
        }
    }
}

/// Opens the rule editor for `rule` (id 0: a new rule) on `window`;
/// `on_saved` runs after it was saved.
pub(crate) fn present(window: &KontofuxWindow, rule: CategoryRule) {
    present_with(window, rule, || {});
}

/// [`present`], with something to do after saving.
pub(crate) fn present_with(window: &KontofuxWindow, rule: CategoryRule, on_saved: impl Fn() + 'static) {
    let app = window.app();
    let categories = app.with_database(|database| {
        let categories = database.categories();
        let full_names = kontofux_app::categories::full_names(categories);
        let ordered = kontofux_app::categories::tree_order(categories);
        let ids: Vec<u64> = ordered.iter().map(|c| c.id).collect();
        let names: Vec<String> = ids.iter().map(|id| full_names.get(id).cloned().unwrap_or_default()).collect();
        (ids, names)
    });
    let Some((category_ids, names)) = categories else { return };
    let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let category = plain_text::combo_row(&gettext("Category"));
    category.set_model(Some(&gtk::StringList::new(&name_refs)));
    category.set_enable_search(true);
    category.set_expression(Some(crate::widgets::string_expression()));
    if let Some(index) = category_ids.iter().position(|&id| id == rule.category_id) {
        category.set_selected(index as u32);
    }
    let category_group = adw::PreferencesGroup::new();
    category_group.add(&category);

    let group = plain_text::preferences_group(
        &gettext("Conditions"),
        &gettext("Transactions that meet every condition get the category, unless you chose one yourself."),
    );
    let add_menu = gio::Menu::new();
    for kind in ConditionKind::ALL {
        add_menu.append(Some(&kind.title()), Some(&format!("rule.add::{}", kind.id())));
    }
    let add_button = gtk::MenuButton::builder()
        .icon_name("list-add-symbolic")
        .menu_model(&add_menu)
        .valign(gtk::Align::Center)
        .tooltip_text(gettext("Add Condition"))
        .build();
    add_button.add_css_class("flat");
    add_button.update_property(&[gtk::accessible::Property::Label(&gettext("Add Condition"))]);
    group.set_header_suffix(Some(&add_button));

    let preview = gtk::Label::builder().xalign(0.0).wrap(true).build();
    preview.add_css_class("dim-label");
    let error = gtk::Label::builder().xalign(0.0).wrap(true).visible(false).build();
    error.add_css_class("error");
    let footer = adw::PreferencesGroup::new();
    let footer_box = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).build();
    footer_box.append(&preview);
    footer_box.append(&error);
    footer.add(&footer_box);

    let page = adw::PreferencesPage::new();
    page.add(&category_group);
    page.add(&group);
    page.add(&footer);

    let cancel = gtk::Button::with_mnemonic(&gettext("_Cancel"));
    let save = gtk::Button::with_mnemonic(&gettext("_Save"));
    save.add_css_class("suggested-action");
    let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
    header.pack_start(&cancel);
    header.pack_end(&save);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&page));
    let dialog = adw::Dialog::builder()
        .title(if rule.id == 0 { gettext("New Rule") } else { gettext("Edit Rule") })
        .content_width(520)
        .content_height(640)
        .child(&toolbar)
        .build();
    dialog.set_default_widget(Some(&save));

    let editor = Rc::new(Editor {
        window: window.downgrade(),
        dialog: dialog.clone(),
        rule_id: rule.id,
        enabled: rule.enabled,
        category_ids,
        category: category.clone(),
        group,
        rows: RefCell::default(),
        preview,
        error,
        preview_timer: RefCell::default(),
        preview_request: Cell::new(0),
        on_saved: Box::new(on_saved),
    });
    for condition in &rule.conditions {
        editor.add_row(condition);
    }

    let actions = gio::SimpleActionGroup::new();
    let add = gio::SimpleAction::new("add", Some(glib::VariantTy::STRING));
    let weak = Rc::downgrade(&editor);
    add.connect_activate(move |_, value| {
        let (Some(editor), Some(kind)) =
            (weak.upgrade(), value.and_then(String::from_variant).and_then(|id| ConditionKind::from_id(&id)))
        else {
            return;
        };
        editor.add_row(&kind.condition(""));
        editor.changed();
    });
    actions.add_action(&add);
    dialog.insert_action_group("rule", Some(&actions));

    let weak = Rc::downgrade(&editor);
    category.connect_selected_notify(move |_| {
        if let Some(editor) = weak.upgrade() {
            editor.changed();
        }
    });
    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let weak = Rc::downgrade(&editor);
    save.connect_clicked(move |_| {
        if let Some(editor) = weak.upgrade() {
            editor.save();
        }
    });
    // The dialog keeps its editor; dropped once closed.
    let keep = RefCell::new(Some(Rc::clone(&editor)));
    dialog.connect_closed(move |_| {
        if let Some(editor) = keep.take() {
            if let Some(timer) = editor.preview_timer.take() {
                timer.remove();
            }
        }
    });
    editor.count();
    dialog.present(Some(window));
}

#[cfg(test)]
mod tests {
    use kontofux_core::{Currency, Money};

    use super::*;

    #[test]
    fn every_editable_condition_comes_back_from_its_kind_and_text() {
        let conditions = [
            RuleCondition::CounterpartyIs("REWE Markt".into()),
            RuleCondition::CounterpartyContains("rewe".into()),
            RuleCondition::PurposeContains("Miete".into()),
            RuleCondition::TextContains("Netflix".into()),
            RuleCondition::CounterpartyIban("DE89370400440532013000".into()),
            RuleCondition::CreditorId("DE98ZZZ09999999999".into()),
            RuleCondition::MandateReference("M-1".into()),
            RuleCondition::TransactionCode("153".into()),
        ];
        for condition in conditions {
            let (kind, text) = ConditionKind::of(&condition).unwrap();
            assert_eq!(kind.condition(&format!("  {text} ")), condition, "trimmed");
            assert_eq!(ConditionKind::from_id(kind.id()), Some(kind));
        }
        assert_eq!(ConditionKind::of(&RuleCondition::Direction(Direction::In)), None, "edited as a choice");
        assert_eq!(ConditionKind::from_id("unknown"), None);
    }

    #[test]
    fn rules_read_as_sentences() {
        let rule = CategoryRule {
            id: 1,
            category_id: 2,
            conditions: vec![
                RuleCondition::Direction(Direction::Out),
                RuleCondition::CounterpartyIs("REWE".into()),
                RuleCondition::AmountBetween {
                    min: Money::from_minor(100, Currency::EUR),
                    max: Money::from_minor(2_000, Currency::EUR),
                },
                RuleCondition::Account(7),
            ],
            enabled: true,
        };
        let names = |id: u64| (id == 7).then(|| "Giro".to_string());

        assert_eq!(
            rule_summary(&rule, Settings::default(), &names),
            "Money out and Counterparty is “REWE” and Amount from 1,00 € to 20,00 € and On account “Giro”"
        );
        assert_eq!(
            condition_summary(&RuleCondition::Account(8), Settings::default(), &names),
            "On account “Deleted account”"
        );
    }

    #[test]
    fn the_preview_counts_other_transactions() {
        assert_eq!(preview_text(0), "Applies to no other transaction yet.");
        assert_eq!(preview_text(1), "Also applies to 1 transaction.");
        assert_eq!(preview_text(23), "Also applies to 23 transactions.");
    }
}
