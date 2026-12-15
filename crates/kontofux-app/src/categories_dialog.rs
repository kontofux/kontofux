/* categories_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What "Categories and Rules" shows and says (the GNOME app's
// `categories_dialog` is the dialog): the roles and colours in words and
// as menu ids, what deleting a category takes with it, the categories
// page's groups and when it changes in place, the built-in rules in
// words, and the bounded matches of a rule page's search.

use kontofux_core::reports::{BuiltinMatcher, BuiltinRule, CategoryColor, CategoryDeletion, CategoryRole};
use kontofux_core::Category;

use crate::i18n::{gettext, ngettext};

/// Most rules a rule page lists at once.
pub const MAX_SHOWN: usize = 200;

/// What a top-level category's amounts count as, in words.
pub fn role_label(role: CategoryRole) -> String {
    match role {
        CategoryRole::Spending => gettext("Counts as spending"),
        CategoryRole::Income => gettext("Counts as income"),
        CategoryRole::Saving => gettext("Counts as savings"),
        CategoryRole::Excluded => gettext("Not counted in reports"),
    }
}

/// The name of a role in menus.
pub fn role_choice(role: CategoryRole) -> String {
    match role {
        CategoryRole::Spending => gettext("Spending"),
        CategoryRole::Income => gettext("Income"),
        CategoryRole::Saving => gettext("Savings"),
        CategoryRole::Excluded => gettext("Not Counted"),
    }
}

pub const ROLES: [CategoryRole; 4] =
    [CategoryRole::Spending, CategoryRole::Income, CategoryRole::Saving, CategoryRole::Excluded];

pub fn role_id(role: CategoryRole) -> &'static str {
    match role {
        CategoryRole::Spending => "spending",
        CategoryRole::Income => "income",
        CategoryRole::Saving => "saving",
        CategoryRole::Excluded => "excluded",
    }
}

pub fn role_from_id(id: &str) -> Option<CategoryRole> {
    ROLES.into_iter().find(|&role| role_id(role) == id)
}

/// A colour's name in menus.
pub fn color_label(color: CategoryColor) -> String {
    match color {
        CategoryColor::Blue => gettext("Blue"),
        CategoryColor::Teal => gettext("Teal"),
        CategoryColor::Green => gettext("Green"),
        CategoryColor::Yellow => gettext("Yellow"),
        CategoryColor::Orange => gettext("Orange"),
        CategoryColor::Red => gettext("Red"),
        CategoryColor::Pink => gettext("Pink"),
        CategoryColor::Purple => gettext("Purple"),
        CategoryColor::Brown => gettext("Brown"),
        CategoryColor::Slate => gettext("Slate"),
    }
}

pub fn color_id(color: CategoryColor) -> String {
    format!("{color:?}").to_lowercase()
}

pub fn color_from_id(id: &str) -> Option<CategoryColor> {
    CategoryColor::ALL.into_iter().find(|&color| color_id(color) == id)
}

/// What deleting a category takes with it, as the question's body.
pub fn deletion_text(name: &str, deletion: &CategoryDeletion) -> String {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let mut parts = Vec::new();
    if deletion.categories > 1 {
        let n = deletion.categories - 1;
        parts.push(ngettext("its {n} subcategory", "its {n} subcategories", count(n)).replace("{n}", &n.to_string()));
    }
    if deletion.rules > 0 {
        parts
            .push(ngettext("{n} rule", "{n} rules", count(deletion.rules)).replace("{n}", &deletion.rules.to_string()));
    }
    if deletion.budgets > 0 {
        parts.push(
            ngettext("{n} budget", "{n} budgets", count(deletion.budgets))
                .replace("{n}", &deletion.budgets.to_string()),
        );
    }
    let mut text = if parts.is_empty() {
        gettext("“{name}” will be deleted.").replace("{name}", name)
    } else {
        // Translators: {list} e.g. "its 2 subcategories and 3 rules".
        gettext("“{name}” will be deleted together with {list}.")
            .replace("{name}", name)
            .replace("{list}", &join_list(&parts))
    };
    if deletion.transactions > 0 {
        let n = deletion.transactions;
        let moved = ngettext(
            "{n} transaction you categorised moves to the category chosen below.",
            "{n} transactions you categorised move to the category chosen below.",
            count(n),
        );
        text.push(' ');
        text.push_str(&moved.replace("{n}", &n.to_string()));
    }
    text
}

/// "a", "a and b", "a, b and c".
fn join_list(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => {
            // Translators: the separator in a list such as "its 2
            // subcategories, 3 rules and 1 budget".
            let separator = gettext(", ");
            format!("{}{}{last}", rest.join(&separator), gettext(" and "))
        }
    }
}

/// How one category row shows on the categories page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowSpec {
    pub id: u64,
    pub name: String,
    pub color: CategoryColor,
    /// Shown for top-level categories only.
    pub role: CategoryRole,
    /// A subcategory (indented, its parent's role).
    pub child: bool,
}

/// The categories page's groups: one per top-level category (keyed by
/// its id), holding its row and then its children's, in tree order.
pub fn category_layout(categories: &[Category]) -> Vec<(u64, Vec<RowSpec>)> {
    let ids: std::collections::HashSet<u64> = categories.iter().map(|c| c.id).collect();
    let mut groups: Vec<(u64, Vec<RowSpec>)> = Vec::new();
    for category in crate::categories::tree_order(categories) {
        let child = category.parent_id.is_some_and(|parent| ids.contains(&parent));
        let spec = RowSpec {
            id: category.id,
            name: crate::categories::display_name(category),
            color: category.color,
            role: category.role,
            child,
        };
        match groups.last_mut() {
            Some((_, rows)) if child => rows.push(spec),
            _ => groups.push((category.id, vec![spec])),
        }
    }
    groups
}

/// Whether `new` keeps `old`'s order: `old` without the ids no longer in
/// `new` starts `new` (what is left was only removed from or appended to).
/// Then the page changes in place; else it is rebuilt.
pub fn keeps_order(old: &[u64], new: &[u64]) -> bool {
    let present: std::collections::HashSet<u64> = new.iter().copied().collect();
    let kept: Vec<u64> = old.iter().copied().filter(|id| present.contains(id)).collect();
    new.starts_with(&kept)
}

/// What a built-in rule looks for, in words.
pub fn builtin_title(rule: &BuiltinRule) -> String {
    let needle = rule.matcher.needle();
    match rule.matcher {
        BuiltinMatcher::Text(_) => gettext("Text contains “{text}”").replace("{text}", needle),
        BuiltinMatcher::Counterparty(_) => gettext("Counterparty contains “{text}”").replace("{text}", needle),
        BuiltinMatcher::CounterpartyIs(_) => gettext("Counterparty is “{text}”").replace("{text}", needle),
        BuiltinMatcher::BookingText(_) => gettext("Booking text contains “{text}”").replace("{text}", needle),
        BuiltinMatcher::TransactionCode(_) => gettext("Transaction code {text}").replace("{text}", needle),
        BuiltinMatcher::PurposeCode(_) => gettext("Purpose code {text}").replace("{text}", needle),
        BuiltinMatcher::CardStatement(_) => gettext("Credit card statement “{text}”").replace("{text}", needle),
    }
}

/// The first [`MAX_SHOWN`] of `items` whose text contains the lower-case
/// `needle`, and how many match in all.
pub fn first_matches<T>(items: impl Iterator<Item = (T, String)>, needle: &str) -> (Vec<T>, usize) {
    let mut shown = Vec::new();
    let mut total = 0;
    for (item, text) in items {
        if needle.is_empty() || text.to_lowercase().contains(needle) {
            total += 1;
            if shown.len() < MAX_SHOWN {
                shown.push(item);
            }
        }
    }
    (shown, total)
}

#[cfg(test)]
mod tests {
    use kontofux_core::reports::builtin_rules;

    use super::*;

    #[test]
    fn roles_and_colours_survive_their_menu_ids() {
        for role in ROLES {
            assert_eq!(role_from_id(role_id(role)), Some(role));
        }
        for color in CategoryColor::ALL {
            assert_eq!(color_from_id(&color_id(color)), Some(color));
        }
        assert_eq!(role_from_id("nothing"), None);
        assert_eq!(color_from_id("beige"), None);
    }

    #[test]
    fn deleting_names_what_goes_and_where_choices_move() {
        let everything = CategoryDeletion { categories: 3, transactions: 34, rules: 2, budgets: 1 };
        assert_eq!(
            deletion_text("Groceries", &everything),
            "“Groceries” will be deleted together with its 2 subcategories, 2 rules and 1 budget. 34 transactions you categorised move to the category chosen below."
        );
        let rules = CategoryDeletion { categories: 1, transactions: 0, rules: 3, budgets: 2 };
        assert_eq!(deletion_text("Car", &rules), "“Car” will be deleted together with 3 rules and 2 budgets.");
        let child = CategoryDeletion { categories: 1, transactions: 1, rules: 0, budgets: 0 };
        assert_eq!(
            deletion_text("Supermarket", &child),
            "“Supermarket” will be deleted. 1 transaction you categorised moves to the category chosen below."
        );
        assert_eq!(deletion_text("Empty", &CategoryDeletion::default()), "“Empty” will be deleted.");
    }

    fn category(id: u64, parent_id: Option<u64>, name: &str) -> Category {
        Category {
            id,
            parent_id,
            builtin: None,
            name: Some(name.to_string()),
            role: CategoryRole::Spending,
            color: CategoryColor::Blue,
        }
    }

    #[test]
    fn the_page_has_a_group_per_top_level_category() {
        let categories = [category(1, None, "Food"), category(2, None, "Car"), category(3, Some(1), "Bakery")];
        let layout = category_layout(&categories);
        let shape: Vec<(u64, Vec<(u64, bool)>)> =
            layout.iter().map(|(key, rows)| (*key, rows.iter().map(|row| (row.id, row.child)).collect())).collect();
        assert_eq!(shape, [(1, vec![(1, false), (3, true)]), (2, vec![(2, false)])]);
        assert_eq!(layout[0].1[1].name, "Bakery");
    }

    #[test]
    fn the_page_changes_in_place_while_categories_are_only_removed_or_appended() {
        assert!(keeps_order(&[1, 2, 3], &[1, 2, 3]));
        assert!(keeps_order(&[1, 2, 3], &[1, 3, 4]), "2 removed, 4 appended");
        assert!(keeps_order(&[], &[5]));
        assert!(keeps_order(&[1, 2], &[]));
        assert!(!keeps_order(&[1, 2, 3], &[1, 4, 3]), "4 inserted before 3");
        assert!(!keeps_order(&[1, 2], &[2, 1]));
    }

    #[test]
    fn lists_read_naturally() {
        let parts = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(join_list(&parts(&["a"])), "a");
        assert_eq!(join_list(&parts(&["a", "b"])), "a and b");
        assert_eq!(join_list(&parts(&["a", "b", "c"])), "a, b and c");
    }

    #[test]
    fn rule_lists_show_a_bounded_number_of_matches() {
        let items = (0..500).map(|n| (n, format!("Rule {n}")));
        let (shown, total) = first_matches(items, "rule 1");
        assert_eq!(total, 111, "1, 10–19, 100–199");
        assert_eq!(shown.len(), 111);

        let (shown, total) = first_matches((0..500).map(|n| (n, String::new())), "");
        assert_eq!((shown.len(), total), (MAX_SHOWN, 500));
    }

    #[test]
    fn every_builtin_rule_reads_as_words() {
        for rule in builtin_rules() {
            let title = builtin_title(rule);
            assert!(title.contains(rule.matcher.needle()), "{title}");
        }
    }
}
