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
// or detected before. The user picks the cadence and confirms the
// expected amount and the next payment; the series counts as reliable at
// once (`ManualRecurring`). Saving can be undone.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use kontofux_core::reports::{Cadence, Direction, ProposalError, RecurringProposal, SeriesKey};
use kontofux_core::{Date, Transaction};

use crate::amount_entry::connect_amount_formatting;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::window::KontofuxWindow;
use kontofux_app::amount_entry::{amount_error_message, parse_amount_text};
use kontofux_app::change::Change;
use kontofux_app::dates;
use kontofux_app::report_text;

/// The next payment may lie at most this many days ahead.
const MAX_DAYS_AHEAD: i64 = 4 * 366;

/// The position of `cadence` in the "Repeats" list ([`Cadence::ALL`]).
fn cadence_position(cadence: Cadence) -> u32 {
    Cadence::ALL.iter().position(|&c| c == cadence).unwrap_or(2) as u32
}

/// Why transactions can't be marked as one recurring payment, in words.
fn proposal_error_message(error: ProposalError) -> String {
    match error {
        ProposalError::NoPayee => gettext("This transaction names no counterparty to recognise its payments by."),
        ProposalError::Mixed => {
            gettext("Only payments of one counterparty in one direction can be marked as one recurring payment.")
        }
    }
}

/// What is wrong with the next date `next`, if anything: it must follow
/// the latest payment `last` and lie at most four years after `today`.
fn next_date_problem(next: Date, last: Date, today: Date) -> Option<String> {
    if next <= last {
        // Translators: {date} e.g. "3 Nov 2026".
        Some(
            gettext("The next payment must come after the latest one on {date}.")
                .replace("{date}", &dates::format_date(last)),
        )
    } else if next > today.add_days(MAX_DAYS_AHEAD) {
        Some(gettext("The next payment must lie within the next four years."))
    } else {
        None
    }
}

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
        Ok(proposal) => show(window, proposal),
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

/// The dialog itself, started with `proposal`.
fn show(window: &KontofuxWindow, proposal: RecurringProposal) {
    let app = window.app();
    let format = app.settings().number_format();
    let today = dates::today();
    let currency = proposal.key.amount.currency();
    let proposal = Rc::new(proposal);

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
    let next_row = plain_text::entry_row(&gettext("Next Payment"));
    next_row.set_text(&dates::format_date(proposal.proposed_next(proposal.cadence, today)));

    let description = match proposal.key.direction {
        // Translators: {payee} e.g. "Spotify AB".
        Direction::Out => gettext(
            "Payments to “{payee}” of about this amount count as this recurring payment. The forecast and the fixed costs expect the next one at once.",
        ),
        Direction::In => gettext(
            "Payments from “{payee}” of about this amount count as this recurring payment. The forecast expects the next one at once.",
        ),
    }
    .replace("{payee}", &proposal.name);
    let group = adw::PreferencesGroup::new();
    group.set_plain_description(&description);
    group.add(&cadence_row);
    group.add(&amount_row);
    group.add(&next_row);
    let page = adw::PreferencesPage::new();
    page.add(&group);

    // The next date follows the cadence until the user types one.
    let typed = Rc::new(Cell::new(false));
    let filling = Rc::new(Cell::new(false));
    {
        let (typed, filling) = (Rc::clone(&typed), Rc::clone(&filling));
        next_row.connect_changed(move |row| {
            row.remove_css_class("error");
            if !filling.get() {
                typed.set(true);
            }
        });
    }
    {
        let (proposal, typed, filling) = (Rc::clone(&proposal), Rc::clone(&typed), Rc::clone(&filling));
        let next_row = next_row.downgrade();
        cadence_row.connect_selected_notify(move |row| {
            let (Some(next_row), Some(&cadence)) = (next_row.upgrade(), Cadence::ALL.get(row.selected() as usize))
            else {
                return;
            };
            if !typed.get() {
                filling.set(true);
                next_row.set_text(&dates::format_date(proposal.proposed_next(cadence, today)));
                filling.set(false);
            }
        });
    }

    let editing = proposal.existing.is_some();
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
    let dialog = adw::Dialog::builder().title(title).content_width(460).content_height(420).child(&toolbar).build();
    dialog.set_default_widget(Some(&save));

    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let focus = cadence_row.clone();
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
        let next = match dates::parse_entry(&next_row.text(), today.add_days(MAX_DAYS_AHEAD)) {
            Ok(next) => next,
            Err(error) => {
                let field = gettext("Next payment");
                let too_late = gettext("The next payment must lie within the next four years.");
                return fail(&next_row, &dates::entry_error_message(error, &field, &too_late, today));
            }
        };
        if let Some(problem) = next_date_problem(next, proposal.last_date, today) {
            return fail(&next_row, &problem);
        }
        let manual = proposal.manual(cadence, amount, next);
        let previous = proposal.existing.as_ref().map(|existing| existing.key.clone());
        let result = window
            .app()
            .mutate_with_undo(Change::ReportSettings, |db| db.set_manual_recurring(previous.as_ref(), manual));
        match result {
            Some(Ok(((), token))) => {
                dialog.close();
                // Translators: {payee} e.g. "Spotify AB".
                let message =
                    if editing { gettext("“{payee}” saved") } else { gettext("“{payee}” marked as recurring") };
                window.show_undo_toast(&message.replace("{payee}", &proposal.name), token);
            }
            Some(Err(error)) => toasts.add_toast(plain_text::toast(&crate::reports::report_error_message(error))),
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
    let result = window.app().mutate_with_undo(Change::ReportSettings, |db| {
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
        Some(Err(error)) => window.show_toast(&crate::reports::report_error_message(error)),
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    #[test]
    fn every_cadence_has_its_place_in_the_list() {
        for (index, &cadence) in Cadence::ALL.iter().enumerate() {
            assert_eq!(cadence_position(cadence) as usize, index);
        }
    }

    #[test]
    fn the_next_payment_follows_the_latest_and_lies_within_four_years() {
        let (last, today) = (date(2026, 10, 3), date(2026, 11, 17));
        assert!(next_date_problem(date(2026, 10, 3), last, today).is_some(), "not on the latest");
        assert!(next_date_problem(date(2026, 9, 1), last, today).is_some(), "not before it");
        assert_eq!(next_date_problem(date(2026, 11, 3), last, today), None, "also in the past");
        assert_eq!(next_date_problem(date(2030, 11, 17), last, today), None);
        assert!(next_date_problem(date(2031, 1, 1), last, today).is_some());
    }

    #[test]
    fn every_reason_a_proposal_fails_has_a_message() {
        for error in [ProposalError::NoPayee, ProposalError::Mixed] {
            assert!(!proposal_error_message(error).is_empty());
        }
    }
}
