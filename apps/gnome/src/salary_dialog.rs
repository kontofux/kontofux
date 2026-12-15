/* salary_dialog.rs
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

// "Choose Salary": which regular income starts the report periods. The
// candidates salary detection found (payer, typical amount, pay day in
// words, latest date) as radio rows, plus "None of These" for calendar
// months. Choosing a payer confirms it (`SalaryChoice::Confirmed`) and
// switches to salary periods; "None of These" rejects the detected one
// and switches to calendar months. The detected (or confirmed) payer is
// preselected in every period mode, else nothing: confirming what the
// dialog opened with never rejects a payer. These rules are
// `kontofux_app::salary_dialog`.

use adw::prelude::*;
use gettextrs::gettext;

use crate::plain_text;
use crate::window::KontofuxWindow;
use kontofux_app::change::Change;
use kontofux_app::salary_dialog::{candidate_subtitle, choice_for, offered, preselected, SalaryPick};

/// Opens "Choose Salary" on `window`.
pub(crate) fn present(window: &KontofuxWindow) {
    let app = window.app();
    let Some(analysis) = app.analysis() else {
        window.show_toast(&gettext("Kontofux is still analysing your transactions"));
        return;
    };
    let Some(current) = app.with_database(|database| database.report_settings().salary.clone()) else { return };
    let salary = analysis.salary();
    let settings = app.settings();
    let offered = offered(salary);
    let detected = salary.anchor_candidate().map(|candidate| candidate.key.clone());

    let group = plain_text::preferences_group(
        "",
        &gettext("Report periods start when this income arrives. Kontofux found these regular incomes."),
    );
    let mut picks: Vec<(gtk::CheckButton, SalaryPick)> = Vec::new();
    let mut first: Option<gtk::CheckButton> = None;
    let selected = preselected(salary, &offered);
    for (position, index) in offered.into_iter().enumerate() {
        let candidate = &salary.candidates[index];
        let row = plain_text::action_row(&candidate.name, &candidate_subtitle(salary, index, settings));
        let check = gtk::CheckButton::builder().valign(gtk::Align::Center).active(selected == Some(position)).build();
        check.set_group(first.as_ref());
        first.get_or_insert_with(|| check.clone());
        row.add_prefix(&check);
        row.set_activatable_widget(Some(&check));
        group.add(&row);
        picks.push((check, SalaryPick::Payer(candidate.key.clone())));
    }
    let none_row = plain_text::action_row(&gettext("None of These"), &gettext("Periods follow calendar months."));
    let none = gtk::CheckButton::builder().valign(gtk::Align::Center).build();
    none.set_group(first.as_ref());
    none_row.add_prefix(&none);
    none_row.set_activatable_widget(Some(&none));
    group.add(&none_row);
    picks.push((none, SalaryPick::None));

    let page = adw::PreferencesPage::new();
    page.add(&group);
    let cancel = gtk::Button::with_mnemonic(&gettext("_Cancel"));
    let confirm = gtk::Button::with_mnemonic(&gettext("C_onfirm"));
    confirm.add_css_class("suggested-action");
    // Nothing preselected: the user picks first.
    confirm.set_sensitive(selected.is_some());
    for (check, _) in &picks {
        let confirm = confirm.downgrade();
        check.connect_active_notify(move |check| {
            if let (Some(confirm), true) = (confirm.upgrade(), check.is_active()) {
                confirm.set_sensitive(true);
            }
        });
    }
    let header = adw::HeaderBar::builder().show_start_title_buttons(false).show_end_title_buttons(false).build();
    header.pack_start(&cancel);
    header.pack_end(&confirm);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&page));
    let dialog = adw::Dialog::builder()
        .title(gettext("Choose Salary"))
        .content_width(480)
        .content_height(520)
        .child(&toolbar)
        .build();
    dialog.set_default_widget(Some(&confirm));

    let weak = dialog.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let weak_dialog = dialog.downgrade();
    let weak_window = window.downgrade();
    confirm.connect_clicked(move |_| {
        let (Some(dialog), Some(window)) = (weak_dialog.upgrade(), weak_window.upgrade()) else { return };
        let Some(pick) = picks.iter().find(|(check, _)| check.is_active()).map(|(_, pick)| pick.clone()) else {
            return;
        };
        let (choice, mode) = choice_for(&pick, &current, detected.as_ref());
        let scope = window.selected_report_scope();
        let result = window.app().core().try_mutate(Change::ReportSettings, |db| {
            db.set_salary_choice(choice)?;
            kontofux_app::reports::follow_period_mode(db, scope, mode)
        });
        match result {
            Some(Err(error)) => window.show_toast(&kontofux_app::reports::report_error_message(error)),
            Some(Ok(())) | None => {
                dialog.close();
            }
        }
    });
    dialog.present(Some(window));
}
