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
// dialog opened with never rejects a payer.

use adw::prelude::*;
use gettextrs::gettext;
use kontofux_core::reports::{PayerKey, PeriodMode, SalaryAnalysis, SalaryChoice};
use kontofux_core::Settings;

use crate::change::Change;
use crate::plain_text;
use crate::report_text::{money_text, pay_day_text};
use crate::window::KontofuxWindow;

/// Most payers the dialog offers.
const MAX_CANDIDATES: usize = 8;

/// What the user picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SalaryPick {
    Payer(PayerKey),
    /// No salary: calendar months.
    None,
}

/// The payers to offer: the anchor first, then the likeliest others not
/// rejected, at most [`MAX_CANDIDATES`]; as indices into the candidates.
pub(crate) fn offered(salary: &SalaryAnalysis) -> Vec<usize> {
    let anchor = salary.anchor.as_ref().map(|anchor| anchor.candidate);
    anchor
        .into_iter()
        .chain(
            (0..salary.candidates.len()).filter(|&index| Some(index) != anchor && !salary.candidates[index].rejected),
        )
        .take(MAX_CANDIDATES)
        .collect()
}

/// The settings to store for `pick`, given the current choice and the
/// detected anchor: a payer is confirmed (salary periods); "none" rejects
/// the detected payer and switches to calendar months.
pub(crate) fn choice_for(
    pick: &SalaryPick,
    current: &SalaryChoice,
    detected: Option<&PayerKey>,
) -> (SalaryChoice, PeriodMode) {
    match pick {
        SalaryPick::Payer(key) => (SalaryChoice::Confirmed(key.clone()), PeriodMode::Salary),
        SalaryPick::None => {
            let mut rejected = match current {
                SalaryChoice::Automatic { rejected } => rejected.clone(),
                SalaryChoice::Confirmed(_) => Vec::new(),
            };
            let confirmed = match current {
                SalaryChoice::Confirmed(key) => Some(key),
                SalaryChoice::Automatic { .. } => None,
            };
            for key in detected.into_iter().chain(confirmed) {
                if !rejected.contains(key) {
                    rejected.push(key.clone());
                }
            }
            (SalaryChoice::Automatic { rejected }, PeriodMode::CalendarMonth)
        }
    }
}

/// The offered payer to preselect (as an index into `offered`): the
/// detected or confirmed one, whatever the period mode; `None` without
/// one, so that nothing is chosen until the user picks.
pub(crate) fn preselected(salary: &SalaryAnalysis, offered: &[usize]) -> Option<usize> {
    let anchor = salary.anchor.as_ref()?.candidate;
    offered.iter().position(|&index| index == anchor)
}

/// A candidate's subtitle: amount, pay day and latest date.
fn candidate_subtitle(salary: &SalaryAnalysis, index: usize, settings: Settings) -> String {
    let candidate = &salary.candidates[index];
    // Translators: {amount} e.g. "2.950,00 €", {pay_day} e.g. "on the last
    // banking day of the month", {date} the latest payment's date.
    gettext("About {amount}, usually {pay_day}; last on {date}")
        .replace("{amount}", &money_text(settings, candidate.typical_amount))
        .replace("{pay_day}", &pay_day_text(candidate.pay_day))
        .replace("{date}", &crate::dates::format_date(candidate.last_date))
}

/// Opens "Choose Salary" on `window`.
pub(crate) fn present(window: &KontofuxWindow) {
    let app = window.app();
    let Some(analysis) = app.analysis() else {
        window.show_toast(&gettext("Kontofux is still analysing your transactions"));
        return;
    };
    let current = {
        let session = app.session();
        let Some(session) = session.as_ref() else { return };
        session.database.report_settings().salary.clone()
    };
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
        let result = window.app().try_mutate(Change::ReportSettings, |db| {
            db.set_salary_choice(choice)?;
            crate::reports::follow_period_mode(db, scope, mode)
        });
        match result {
            Some(Err(error)) => window.show_toast(&crate::reports::report_error_message(error)),
            Some(Ok(())) | None => {
                dialog.close();
            }
        }
    });
    dialog.present(Some(window));
}

#[cfg(test)]
mod tests {
    use kontofux_core::reports::{PayDay, SalaryAnchor, SalaryCandidate};
    use kontofux_core::{Currency, Date, Money};

    use super::*;

    fn candidate(name: &str, rejected: bool) -> SalaryCandidate {
        SalaryCandidate {
            key: PayerKey::new(None, name).unwrap(),
            name: name.into(),
            typical_amount: Money::from_minor(300_000, Currency::EUR),
            pay_day: PayDay::BusinessDayBeforeEnd(1),
            last_date: Date::new(2026, 10, 30).unwrap(),
            payments: 12,
            regular: true,
            stable: true,
            active: true,
            eligible: true,
            rejected,
            score: 5,
        }
    }

    fn salary() -> SalaryAnalysis {
        SalaryAnalysis {
            candidates: vec![candidate("Pension Fund", false), candidate("ACME", false), candidate("Landlord", true)],
            anchor: Some(SalaryAnchor { candidate: 1, confirmed: false, payments: Vec::new() }),
            confirmed_missing: false,
        }
    }

    #[test]
    fn the_anchor_is_offered_first_and_rejected_payers_not_at_all() {
        assert_eq!(offered(&salary()), [1, 0]);
        assert_eq!(offered(&SalaryAnalysis::default()), Vec::<usize>::new());
    }

    #[test]
    fn the_detected_payer_is_preselected_in_every_mode_and_else_nothing() {
        let salary = salary();
        assert_eq!(preselected(&salary, &offered(&salary)), Some(0), "the anchor, offered first");
        let none = SalaryAnalysis { anchor: None, ..salary.clone() };
        assert_eq!(preselected(&none, &offered(&none)), None);
        assert_eq!(preselected(&salary, &[0]), None, "not offered");
    }

    #[test]
    fn choosing_a_payer_confirms_it_and_none_rejects_the_detected_one() {
        let acme = PayerKey::new(None, "ACME").unwrap();
        let pension = PayerKey::new(None, "Pension Fund").unwrap();
        let automatic = SalaryChoice::Automatic { rejected: vec![pension.clone()] };

        assert_eq!(
            choice_for(&SalaryPick::Payer(acme.clone()), &automatic, Some(&acme)),
            (SalaryChoice::Confirmed(acme.clone()), PeriodMode::Salary)
        );
        assert_eq!(
            choice_for(&SalaryPick::None, &automatic, Some(&acme)),
            (SalaryChoice::Automatic { rejected: vec![pension.clone(), acme.clone()] }, PeriodMode::CalendarMonth)
        );
        assert_eq!(
            choice_for(&SalaryPick::None, &SalaryChoice::Confirmed(acme.clone()), Some(&acme)),
            (SalaryChoice::Automatic { rejected: vec![acme.clone()] }, PeriodMode::CalendarMonth),
            "a confirmed payer is rejected once"
        );
        assert_eq!(
            choice_for(&SalaryPick::None, &SalaryChoice::default(), None),
            (SalaryChoice::default(), PeriodMode::CalendarMonth)
        );
    }
}
