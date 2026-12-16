/* salary_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The rules of "Choose Salary" (the GNOME app's `salary_dialog` is the
// dialog): which payers it offers and preselects, and what a pick stores.
// Choosing a payer confirms it and switches to salary periods; "None of
// These" rejects the detected one and switches to calendar months.
// Confirming what the dialog opened with never rejects a payer.

use kontofux_core::reports::{PayerKey, PeriodMode, SalaryAnalysis, SalaryChoice};
use kontofux_core::Settings;

use crate::i18n::gettext;
use crate::report_text::{money_text, pay_day_text};

/// Most payers the dialog offers.
pub const MAX_CANDIDATES: usize = 8;

/// What the user picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SalaryPick {
    Payer(PayerKey),
    /// No salary: calendar months.
    None,
}

/// The payers to offer: the anchor first, then the likeliest others not
/// rejected, at most [`MAX_CANDIDATES`]; as indices into the candidates.
pub fn offered(salary: &SalaryAnalysis) -> Vec<usize> {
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
pub fn choice_for(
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
pub fn preselected(salary: &SalaryAnalysis, offered: &[usize]) -> Option<usize> {
    let anchor = salary.anchor.as_ref()?.candidate;
    offered.iter().position(|&index| index == anchor)
}

/// A candidate's subtitle: amount, pay day and latest date.
pub fn candidate_subtitle(salary: &SalaryAnalysis, index: usize, settings: Settings) -> String {
    let candidate = &salary.candidates[index];
    // Translators: {amount} e.g. "2.950,00 €", {pay_day} e.g. "on the last
    // banking day of the month", {date} the latest payment's date.
    gettext("About {amount}, usually {pay_day}; last on {date}")
        .replace("{amount}", &money_text(settings, candidate.typical_amount))
        .replace("{pay_day}", &pay_day_text(candidate.pay_day))
        .replace("{date}", &crate::dates::format_date(candidate.last_date))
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
