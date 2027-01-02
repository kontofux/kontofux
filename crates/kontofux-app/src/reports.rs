/* reports.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the Reports tab decides without widgets (the GNOME app's `reports`
// connects the tab to the window): which cycle a scope follows, which
// account outside Kontofux "Always…" offers, which period a drill-down
// keeps, the category the rules give, the categories to choose from, and
// why a change was refused.

use std::collections::HashSet;

use kontofux_core::reports::{Analysis, AssignmentSource, Period, PeriodMode, ReportDataError, ReportScope};
use kontofux_core::Database;

use crate::account_groups::Undoable;
use crate::application::App;
use crate::change::Change;
use crate::i18n::gettext;
use crate::report_text::suggestion_answered;

/// Whether the Reports tab shows the figures about everyday money for a
/// selection of `accounts`: the savings rate, "more spent than received",
/// the pace, what needs attention, budgets and salary hints. Only with an
/// everyday account (checking, credit card or cash, as the forecast and the
/// Overview count them): for a savings group 7,60 € interest and no
/// spending would be a savings rate of 100 %, and limits are for everyday
/// spending.
pub fn everyday_figures(accounts: &[kontofux_core::AccountType]) -> bool {
    crate::overview::Selection::of(accounts, false).everyday
}

impl App {
    /// Records whether `transaction` belongs to the recurring payment it is
    /// suggested for. `None` if it is for none (any more: it was answered, or
    /// the payment came), or while locked.
    pub fn answer_suggestion(&self, transaction: u64, belongs: bool) -> Option<Result<Undoable, ReportDataError>> {
        let analysis = self.analysis()?;
        let name = analysis.suggested_for(transaction)?.name.clone();
        // A second click, before the new analysis is there.
        if self.with_database(|db| db.is_suggestion_answered(&analysis, transaction))? {
            return None;
        }
        let answered = self.mutate_with_undo(Change::ReportSettings, |db| match belongs {
            true => db.accept_suggested(&analysis, transaction),
            false => db.reject_suggested(&analysis, transaction),
        })?;
        Some(answered.map(|((), undo)| Undoable { message: suggestion_answered(&name, belongs), undo }))
    }
}

/// Sets `mode` as the report cycle of `scope`, its own.
pub fn set_scope_mode(db: &mut Database, scope: ReportScope, mode: PeriodMode) -> Result<(), ReportDataError> {
    match scope.owner() {
        None => db.set_period_mode(mode),
        Some(owner) => db.set_scope_period_mode(owner, Some(mode)),
    }
}

/// Makes `scope` follow `mode`, keeping it following another's cycle if
/// that already is `mode` (choosing a salary switches the scope shown to
/// salary periods, and no more).
pub fn follow_period_mode(db: &mut Database, scope: ReportScope, mode: PeriodMode) -> Result<(), ReportDataError> {
    if db.scope_period_mode(scope).mode == mode {
        return Ok(());
    }
    set_scope_mode(db, scope, mode)
}

/// The counterparty name and IBAN to offer as an account outside
/// Kontofux for the transactions `ids`: the one valid IBAN they all name,
/// if it isn't the user's yet.
pub fn always_account(database: &Database, ids: &HashSet<u64>) -> Option<(String, String)> {
    let mut found: Option<(String, String)> = None;
    for tx in database.transactions_with_ids(ids) {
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
pub fn period_index(analysis: &Analysis, scope: ReportScope, period: &Period) -> Option<usize> {
    analysis
        .period_containing(scope, period.start)
        .filter(|&index| analysis.periods(scope)[index].start == period.start)
}

/// The category the rules give transaction `id` as `analysis` found it,
/// also when the user chose another one.
pub fn automatic_category(analysis: Option<&Analysis>, id: u64) -> Option<u64> {
    let assignment = analysis?.assignment(id)?;
    match assignment.source {
        AssignmentSource::Manual { automatic } => automatic,
        _ => assignment.category_id,
    }
}

/// Every category in tree order with its full name ("Groceries ›
/// Supermarket"), for choosing one.
pub fn trend_choices(categories: &[kontofux_core::Category]) -> Vec<(u64, String)> {
    let mut names = crate::categories::full_names(categories);
    crate::categories::tree_order(categories)
        .into_iter()
        .map(|category| (category.id, names.remove(&category.id).unwrap_or_default()))
        .collect()
}

/// Why a change to categories, rules or report settings was refused.
pub fn report_error_message(error: ReportDataError) -> String {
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
    fn only_a_selection_with_an_everyday_account_shows_the_everyday_figures() {
        use kontofux_core::AccountType::{Cash, Checking, CreditCard, Depot, Investment, Loan, Savings};
        for everyday in [Checking, CreditCard, Cash] {
            assert!(everyday_figures(&[Savings, Depot, everyday]), "{everyday:?}");
        }
        assert!(!everyday_figures(&[Savings, Depot]), "a savings group");
        assert!(!everyday_figures(&[Savings]));
        assert!(!everyday_figures(&[Loan, Investment]));
    }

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
