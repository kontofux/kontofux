/* recurring_dialog.rs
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

// "Mark as Recurring…" (design: docs/architecture.md, "Reports in the GNOME app"): marks
// transactions of one payee as a recurring payment, or changes one marked
// or detected before, or lets them continue another recurring payment
// ("Belongs To"). The user picks the cadence and confirms the
// expected amount and the next payment; the series counts as reliable at
// once (`ManualRecurring`). Saving can be undone. Its checks are
// `kontofux_app::recurring_dialog`.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gettextrs::gettext;
use kontofux_core::reports::{Analysis, Cadence, RecurringProposal, RecurringSeries, SeriesKey};
use kontofux_core::Transaction;

use crate::amount_entry::connect_amount_formatting;
use crate::date_row::DateRow;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::widgets;
use crate::window::KontofuxWindow;
use kontofux_app::amount_entry::{amount_error_message, parse_amount_text};
use kontofux_app::change::Change;
use kontofux_app::date_row::DateRules;
use kontofux_app::dates;
use kontofux_app::recurring_dialog::{
    belongs_to_entries, cadence_position, description, next_date_problem, proposal_error_message, MAX_DAYS_AHEAD,
};
use kontofux_app::report_text;

/// Opens "Mark as Recurring" for the transactions `ids` (one payee's).
pub(crate) fn present(window: &KontofuxWindow, ids: &[u64]) {
    let app = window.app();
    let Some(analysis) = app.analysis() else {
        window.show_toast(&gettext("Kontofux is still analysing your transactions"));
        return;
    };
    let ids: HashSet<u64> = ids.iter().copied().collect();
    let proposal = app.with_database(|database| {
        let transactions: Vec<&Transaction> = database.transactions_with_ids(&ids).collect();
        analysis.recurring_proposal(&transactions)
    });
    let Some(proposal) = proposal else { return };
    match proposal {
        Ok(proposal) => show(window, &analysis, proposal),
        Err(error) => window.show_toast(&proposal_error_message(error)),
    }
}

/// Opens the dialog for the recurring payment `key` stands for (from the
/// fixed costs).
pub(crate) fn present_series(window: &KontofuxWindow, key: &SeriesKey) {
    let app = window.app();
    let Some(analysis) = app.analysis() else { return };
    match analysis.series_transactions(key).last() {
        Some(&latest) => present(window, &[latest]),
        None => window.show_toast(&gettext("This recurring payment no longer exists.")),
    }
}

/// The dialog itself, started with `proposal` of `analysis`.
fn show(window: &KontofuxWindow, analysis: &Arc<Analysis>, proposal: RecurringProposal) {
    let app = window.app();
    let settings = app.settings();
    let format = settings.number_format();
    let today = dates::today();
    let currency = proposal.key.amount.currency();
    let candidates: Vec<RecurringSeries> = analysis.recurring_candidates(&proposal).into_iter().cloned().collect();
    let editing = proposal.existing.is_some();
    let belongs_row = plain_text::combo_row(&gettext("Belongs To"));
    let account_name = |id| app.with_database(|database| database.account(id).map(|account| account.name.clone()))?;
    let entries = belongs_to_entries(proposal.is_series(), &candidates, account_name, settings);
    belongs_row.set_model(Some(&gtk::StringList::new(&entries.iter().map(String::as_str).collect::<Vec<_>>())));
    if entries.len() > 10 {
        belongs_row.set_expression(Some(widgets::string_expression()));
        belongs_row.set_enable_search(true);
    }

    let names: Vec<String> = Cadence::ALL.iter().map(|&cadence| report_text::cadence_text(cadence)).collect();
    let cadence_row = plain_text::combo_row(&gettext("Repeats"));
    cadence_row.set_model(Some(&gtk::StringList::new(&names.iter().map(String::as_str).collect::<Vec<_>>())));
    cadence_row.set_selected(cadence_position(proposal.cadence));
    let amount_row = plain_text::entry_row(
        // Translators: {currency} e.g. "€".
        &gettext("Expected Amount ({currency})")
            .replace("{currency}", &kontofux_app::i18n::currency_symbol(currency.as_str())),
    );
    amount_row.set_input_purpose(gtk::InputPurpose::Number);
    connect_amount_formatting(&amount_row, format, move || Some(currency));
    amount_row.set_text(&format.format_amount(proposal.key.amount));
    amount_row.connect_changed(|row| row.remove_css_class("error"));
    let too_late = gettext("The next payment must lie within the next four years.");
    let rules = DateRules::new(&gettext("Next payment")).until(|today| today.add_days(MAX_DAYS_AHEAD), &too_late);
    let next = DateRow::new(&gettext("Next Payment"), rules, "");
    next.set_date(Some(proposal.proposed_next(proposal.cadence, today)));

    let group = adw::PreferencesGroup::new();
    group.set_plain_description(&description(&proposal, Some(proposal.key.amount), settings));
    let may_belong = !candidates.is_empty();
    if may_belong {
        group.add(&belongs_row);
    }
    group.add(&cadence_row);
    group.add(&amount_row);
    next.add_to(&group);
    let page = adw::PreferencesPage::new();
    page.add(&group);

    // The next date follows the cadence until the user enters another one.
    let proposed = Rc::new(Cell::new(proposal.proposed_next(proposal.cadence, today)));
    // What is saved: the proposal, joined with the recurring payment chosen.
    let chosen = Rc::new(RefCell::new(proposal.clone()));
    {
        let (chosen, proposed) = (Rc::clone(&chosen), Rc::clone(&proposed));
        let next = Rc::downgrade(&next);
        cadence_row.connect_selected_notify(move |row| {
            let (Some(next), Some(&cadence)) = (next.upgrade(), Cadence::ALL.get(row.selected() as usize)) else {
                return;
            };
            if next.date() == Some(proposed.get()) {
                proposed.set(chosen.borrow().proposed_next(cadence, today));
                next.set_date(Some(proposed.get()));
            }
        });
    }
    {
        let chosen = Rc::clone(&chosen);
        let group = group.downgrade();
        amount_row.connect_changed(move |row| {
            let Some(group) = group.upgrade() else { return };
            let amount = parse_amount_text(format, &row.text(), currency).ok().filter(|amount| amount.minor() > 0);
            group.set_plain_description(&description(&chosen.borrow(), amount, settings));
        });
    }
    {
        let (chosen, analysis) = (Rc::clone(&chosen), Arc::clone(analysis));
        let (next, group) = (Rc::downgrade(&next), group.downgrade());
        let (cadence_row, amount_row) = (cadence_row.downgrade(), amount_row.downgrade());
        belongs_row.connect_selected_notify(move |row| {
            let (Some(next), Some(group), Some(cadence_row), Some(amount_row)) =
                (next.upgrade(), group.upgrade(), cadence_row.upgrade(), amount_row.upgrade())
            else {
                return;
            };
            let candidate = (row.selected() as usize).checked_sub(1).and_then(|index| candidates.get(index));
            let joined = candidate.and_then(|series| analysis.joined(&proposal, series));
            let now = joined.unwrap_or_else(|| proposal.clone());
            chosen.replace(now.clone());
            // All of it is proposed anew, and can be changed again.
            cadence_row.set_selected(cadence_position(now.cadence));
            amount_row.set_text(&format.format_amount(now.key.amount));
            proposed.set(now.proposed_next(now.cadence, today));
            next.set_date(Some(proposed.get()));
            group.set_plain_description(&description(&now, Some(now.key.amount), settings));
        });
    }

    let cancel = gtk::Button::with_mnemonic(&gettext("_Cancel"));
    let save = gtk::Button::with_mnemonic(&if editing { gettext("_Save") } else { gettext("_Mark") });
    save.add_css_class("suggested-action");
    let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
    header.pack_start(&cancel);
    header.pack_end(&save);
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&page));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&toasts));
    let title = if editing { gettext("Recurring Payment") } else { gettext("Mark as Recurring") };
    let dialog = adw::Dialog::builder().title(title).content_width(460).content_height(480).child(&toolbar).build();
    dialog.set_default_widget(Some(&save));

    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let focus = if may_belong { belongs_row } else { cadence_row.clone() };
    let weak_dialog = dialog.downgrade();
    let weak_window = window.downgrade();
    save.connect_clicked(move |_| {
        let (Some(dialog), Some(window)) = (weak_dialog.upgrade(), weak_window.upgrade()) else { return };
        let Some(&cadence) = Cadence::ALL.get(cadence_row.selected() as usize) else { return };
        let fail = |row: &adw::EntryRow, message: &str| {
            row.add_css_class("error");
            toasts.add_toast(plain_text::toast(message));
        };
        let amount = match parse_amount_text(format, &amount_row.text(), currency) {
            Ok(amount) if amount.minor() > 0 => amount,
            Ok(_) => return fail(&amount_row, &gettext("Please enter an amount above zero.")),
            Err(error) => {
                // Translators: {example} e.g. "12,99".
                let not_a_number = gettext("Enter the amount as a number, for example {example}.");
                return fail(&amount_row, &amount_error_message(error, &not_a_number, format, currency));
            }
        };
        let next_date = match next.read_required() {
            Ok(date) => date,
            Err(problem) => return toasts.add_toast(plain_text::toast(&problem)),
        };
        let proposal = chosen.borrow().clone();
        if let Some(problem) = next_date_problem(next_date, proposal.last_date, today) {
            return fail(&next.row, &problem);
        }
        let manual = proposal.manual(cadence, amount, next_date);
        let result =
            window.app().core().mutate_with_undo(Change::ReportSettings, |db| db.save_recurring(&proposal, manual));
        match result {
            Some(Ok(((), token))) => {
                dialog.close();
                let known = editing || proposal.continued().is_some();
                // Translators: {payee} e.g. "Spotify AB".
                let message =
                    if known { gettext("“{payee}” saved") } else { gettext("“{payee}” marked as recurring") };
                window.show_undo_toast(&message.replace("{payee}", &proposal.name), token);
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

/// Removes the recurring payment the user marked with `key`, with a toast
/// to undo it; detection treats its payments as before.
pub(crate) fn remove(window: &KontofuxWindow, key: &SeriesKey, name: &str) {
    let result = window.app().core().mutate_with_undo(Change::ReportSettings, |db| {
        if db.remove_manual_recurring(key) {
            Ok(())
        } else {
            Err(kontofux_core::reports::ReportDataError::UnknownSeries)
        }
    });
    match result {
        Some(Ok(((), token))) => {
            // Translators: {payee} e.g. "Spotify AB".
            let message = gettext("“{payee}” is no longer marked as recurring").replace("{payee}", name);
            window.show_undo_toast(&message, token);
        }
        Some(Err(error)) => window.show_toast(&kontofux_app::reports::report_error_message(error)),
        None => {}
    }
}
