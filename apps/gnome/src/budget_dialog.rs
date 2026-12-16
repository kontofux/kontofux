/* budget_dialog.rs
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

// "Budget": a spending limit per report period for a category (and its
// subcategories). The user picks a spending category, the amount
// (prefilled with the budget's current amount, else with what they
// usually spent: `Analysis::budget_suggestion`) and whether what is left
// carries over. A new amount applies from the current period on
// (`Database::set_budget`); earlier periods keep theirs.
// The choices it offers are `kontofux_app::budget_dialog`.

use adw::prelude::*;
use gettextrs::gettext;

use crate::amount_entry::connect_amount_formatting;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::window::KontofuxWindow;
use kontofux_app::amount_entry::{amount_error_message, parse_amount_text};
use kontofux_app::budget_dialog::{initial_choice, prefill, spending_choices};
use kontofux_app::change::Change;

/// Opens "Budget" on `window`, for `category` if given.
pub(crate) fn present(window: &KontofuxWindow, category: Option<u64>) {
    let app = window.app();
    let Some(analysis) = app.analysis() else {
        window.show_toast(&gettext("Kontofux is still analysing your transactions"));
        return;
    };
    let (choices, budgets, scope) = {
        let session = app.session();
        let Some(session) = session.as_ref() else { return };
        let database = &session.database;
        (spending_choices(database.categories()), database.budgets().to_vec(), window.selected_report_scope())
    };
    if choices.is_empty() {
        window.show_toast(&gettext("Budgets are for categories that count as spending."));
        return;
    }
    let settings = app.settings();
    let format = settings.number_format();
    let currency = analysis.report_currency(scope);
    let from = analysis.periods(scope)[analysis.current_period(scope)].start;

    let names: Vec<&str> = choices.iter().map(|(_, name)| name.as_str()).collect();
    let category_row = plain_text::combo_row(&gettext("Category"));
    category_row.set_model(Some(&gtk::StringList::new(&names)));
    category_row.set_enable_search(true);
    category_row.set_expression(Some(crate::widgets::string_expression()));
    let amount_row = plain_text::entry_row(
        // Translators: {currency} e.g. "€".
        &gettext("Amount per Period ({currency})")
            .replace("{currency}", &kontofux_app::i18n::currency_symbol(currency.as_str())),
    );
    amount_row.set_input_purpose(gtk::InputPurpose::Number);
    connect_amount_formatting(&amount_row, format, move || Some(currency));
    let rollover_row = plain_text::switch_row(&gettext("Carry Over"));
    rollover_row.set_subtitle(&gettext(
        "What is left of a period is added to the next one, and overspending is taken from it.",
    ));
    let group = adw::PreferencesGroup::new();
    group.add(&category_row);
    group.add(&amount_row);
    group.add(&rollover_row);
    let page = adw::PreferencesPage::new();
    page.add(&group);

    let cancel = gtk::Button::with_mnemonic(&gettext("_Cancel"));
    let save = gtk::Button::with_mnemonic(&gettext("_Save"));
    save.add_css_class("suggested-action");
    let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
    header.pack_start(&cancel);
    header.pack_end(&save);
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&page));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&toasts));
    let dialog =
        adw::Dialog::builder().title(gettext("Budget")).content_width(460).content_height(460).child(&toolbar).build();
    dialog.set_default_widget(Some(&save));

    // Prefills the fields for the chosen category.
    let fill = {
        let analysis = analysis.clone();
        let budgets = budgets.clone();
        let choices = choices.clone();
        // Weak: the category row holding this handler is inside the group.
        let (amount_row, rollover_row, group) = (amount_row.downgrade(), rollover_row.downgrade(), group.downgrade());
        move |position: u32| {
            let (Some(amount_row), Some(rollover_row), Some(group)) =
                (amount_row.upgrade(), rollover_row.upgrade(), group.upgrade())
            else {
                return;
            };
            let Some(&(category, _)) = choices.get(position as usize) else { return };
            let budget = budgets.iter().find(|budget| budget.category_id == category);
            let (amount, rollover, hint) = prefill(&analysis, scope, budget, category, currency, settings);
            amount_row.set_text(&amount.map_or_else(String::new, |amount| format.format_amount(amount)));
            amount_row.remove_css_class("error");
            rollover_row.set_active(rollover);
            let base = gettext("The amount applies from the current period on; earlier periods keep theirs.");
            group.set_plain_description(&if hint.is_empty() { base } else { format!("{hint} {base}") });
        }
    };
    let initial = initial_choice(&choices, category, &budgets) as u32;
    category_row.set_selected(initial);
    fill(initial);
    category_row.connect_selected_notify(move |row| fill(row.selected()));

    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let focus = amount_row.clone();
    let weak_dialog = dialog.downgrade();
    let weak_window = window.downgrade();
    save.connect_clicked(move |_| {
        let (Some(dialog), Some(window)) = (weak_dialog.upgrade(), weak_window.upgrade()) else { return };
        let Some(&(category, _)) = choices.get(category_row.selected() as usize) else { return };
        let amount = match parse_amount_text(format, &amount_row.text(), currency) {
            Ok(amount) if amount.minor() > 0 => amount,
            Ok(_) => {
                amount_row.add_css_class("error");
                toasts.add_toast(plain_text::toast(&gettext("Please enter an amount above zero.")));
                return;
            }
            Err(error) => {
                amount_row.add_css_class("error");
                // Translators: {example} e.g. "1.234,56".
                let not_a_number = gettext("Enter the amount as a number, for example {example}.");
                toasts.add_toast(plain_text::toast(&amount_error_message(error, &not_a_number, format, currency)));
                return;
            }
        };
        let rollover = rollover_row.is_active();
        match window
            .app()
            .core()
            .try_mutate(Change::ReportSettings, |db| db.set_budget(category, amount, from, rollover))
        {
            Some(Ok(_)) => {
                dialog.close();
                window.show_toast(&gettext("Budget saved"));
            }
            Some(Err(error)) => {
                toasts.add_toast(plain_text::toast(&kontofux_app::reports::report_error_message(error)))
            }
            None => {
                dialog.close();
            }
        }
    });
    dialog.present(Some(window));
    focus.grab_focus();
}
