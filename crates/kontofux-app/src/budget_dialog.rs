/* budget_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The choices of the budget dialog (the GNOME app's `budget_dialog` is the
// dialog): the categories a budget can be for, the one it starts with,
// and what a category's budget starts with.

use kontofux_core::reports::{Analysis, Budget, CategoryRole, ReportScope};
use kontofux_core::{Category, Currency, Money, Settings};

use crate::i18n::gettext;
use crate::report_text::money_text;

/// The categories a budget can be for: those counting as spending, in tree
/// order with their full names.
pub fn spending_choices(categories: &[Category]) -> Vec<(u64, String)> {
    let roles: std::collections::HashMap<u64, CategoryRole> = categories.iter().map(|c| (c.id, c.role)).collect();
    crate::reports::trend_choices(categories)
        .into_iter()
        .filter(|(id, _)| roles.get(id) == Some(&CategoryRole::Spending))
        .collect()
}

/// Which choice the dialog starts with: `wanted` if it is one, else the
/// first category without a budget, else the first.
pub fn initial_choice(choices: &[(u64, String)], wanted: Option<u64>, budgets: &[Budget]) -> usize {
    wanted
        .and_then(|id| choices.iter().position(|(choice, _)| *choice == id))
        .or_else(|| choices.iter().position(|(id, _)| !budgets.iter().any(|b| b.category_id == *id)))
        .unwrap_or(0)
}

/// The amount `budget` has now in `currency`: its newest limit there.
fn current_amount(budget: &Budget, currency: Currency) -> Option<Money> {
    budget
        .limits
        .iter()
        .filter(|limit| limit.amount.currency() == currency)
        .max_by_key(|limit| limit.from)
        .map(|l| l.amount)
}

/// What a category's budget starts with: its current amount, else the
/// suggestion, else nothing; whether it rolls over; and the hint under the
/// fields.
pub fn prefill(
    analysis: &Analysis,
    scope: ReportScope,
    budget: Option<&Budget>,
    category: u64,
    currency: Currency,
    settings: Settings,
) -> (Option<Money>, bool, String) {
    let suggestion = analysis.budget_suggestion(scope, category).unwrap_or_else(|error| {
        log::error!("Suggesting a budget failed: {error}");
        None
    });
    let hint = suggestion.map_or_else(String::new, |suggestion| {
        // Translators: {amount} e.g. "312,00 €", {n} a number from 3 on.
        gettext("You usually spent about {amount} per period here (last {n} periods).")
            .replace("{amount}", &money_text(settings, suggestion.typical))
            .replace("{n}", &suggestion.periods.to_string())
    });
    let amount = budget.and_then(|budget| current_amount(budget, currency)).or(suggestion.map(|s| s.amount));
    (amount, budget.is_some_and(|budget| budget.rollover), hint)
}

#[cfg(test)]
mod tests {
    use kontofux_core::reports::{BudgetLimit, BuiltinCategory, CategoryColor};
    use kontofux_core::Date;

    use super::*;

    fn category(id: u64, parent_id: Option<u64>, role: CategoryRole, key: BuiltinCategory) -> Category {
        Category { id, parent_id, builtin: Some(key), name: None, role, color: CategoryColor::Blue }
    }

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    fn budget(category_id: u64, limits: &[(u32, Money)]) -> Budget {
        Budget {
            id: 1,
            category_id,
            limits: limits
                .iter()
                .map(|&(month, amount)| BudgetLimit { from: Date::new(2026, month, 1).unwrap(), amount })
                .collect(),
            rollover: false,
        }
    }

    #[test]
    fn only_spending_categories_can_have_a_budget() {
        let categories = [
            category(1, None, CategoryRole::Income, BuiltinCategory::Income),
            category(2, Some(1), CategoryRole::Income, BuiltinCategory::Salary),
            category(3, None, CategoryRole::Spending, BuiltinCategory::Groceries),
            category(4, Some(3), CategoryRole::Spending, BuiltinCategory::Supermarket),
            category(5, None, CategoryRole::Saving, BuiltinCategory::SavingsInvestments),
        ];
        let ids: Vec<u64> = spending_choices(&categories).iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, [3, 4]);
        assert_eq!(spending_choices(&categories)[1].1, "Groceries › Supermarket");
    }

    #[test]
    fn the_dialog_starts_with_the_wanted_category_or_one_without_a_budget() {
        let choices = vec![(3, "A".to_string()), (4, "B".to_string()), (5, "C".to_string())];
        let budgets = [budget(3, &[(1, eur(100))])];
        assert_eq!(initial_choice(&choices, Some(5), &budgets), 2);
        assert_eq!(initial_choice(&choices, None, &budgets), 1, "the first without a budget");
        assert_eq!(initial_choice(&choices, Some(99), &[]), 0);
        let all = [budget(3, &[]), budget(4, &[]), budget(5, &[])];
        assert_eq!(initial_choice(&choices, None, &all), 0);
    }

    #[test]
    fn a_budgets_amount_is_its_newest_in_the_currency() {
        let usd = Money::from_minor(500, Currency::new("USD").unwrap());
        let budget = budget(3, &[(1, eur(100)), (3, eur(300)), (4, usd)]);
        assert_eq!(current_amount(&budget, Currency::EUR), Some(eur(300)));
        assert_eq!(current_amount(&budget, Currency::new("CHF").unwrap()), None);
    }
}
