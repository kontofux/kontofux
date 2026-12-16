/* category_picker.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The entries of the category picker (the GNOME app's `category_picker`
// is the list): "Automatic" on top, which clears the user's choice and
// names what the rules give, then the category tree; the user's current
// choice marked, and the text the search looks in.

use kontofux_core::reports::CategoryColor;
use kontofux_core::Category;

use crate::i18n::gettext;

/// One entry of the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerEntry {
    /// The category; `None` for "Automatic".
    pub choice: Option<u64>,
    pub title: String,
    pub subtitle: Option<String>,
    pub color: Option<CategoryColor>,
    /// A subcategory (indented).
    pub child: bool,
    /// The transaction has it now.
    pub current: bool,
    /// Lower-case text the search looks in.
    search: String,
}

impl PickerEntry {
    /// Whether the entry shows for the lower-case search `needle`.
    pub fn matches(&self, needle: &str) -> bool {
        needle.is_empty() || self.search.contains(needle)
    }
}

/// "Automatic" (naming `automatic`, what the rules give), then every
/// category in tree order; `chosen` is the user's current choice.
pub fn picker_entries(categories: &[Category], chosen: Option<u64>, automatic: Option<&str>) -> Vec<PickerEntry> {
    let ids: std::collections::HashSet<u64> = categories.iter().map(|c| c.id).collect();
    let chosen = chosen.filter(|id| ids.contains(id));
    let automatic_title = gettext("Automatic");
    let mut entries = vec![PickerEntry {
        choice: None,
        search: automatic_title.to_lowercase(),
        title: automatic_title,
        subtitle: Some(automatic.map_or_else(|| gettext("Without category"), str::to_owned)),
        color: None,
        child: false,
        current: chosen.is_none(),
    }];
    entries.extend(category_entries(categories, chosen));
    entries
}

/// Every category in tree order, `chosen` marked as current.
pub fn category_entries(categories: &[Category], chosen: Option<u64>) -> Vec<PickerEntry> {
    let full_names = crate::categories::full_names(categories);
    let ids: std::collections::HashSet<u64> = categories.iter().map(|c| c.id).collect();
    crate::categories::tree_order(categories)
        .into_iter()
        .map(|category| PickerEntry {
            choice: Some(category.id),
            title: crate::categories::display_name(category),
            subtitle: None,
            color: Some(category.color),
            child: category.parent_id.is_some_and(|parent| ids.contains(&parent)),
            current: chosen == Some(category.id),
            search: full_names.get(&category.id).map(|name| name.to_lowercase()).unwrap_or_default(),
        })
        .collect()
}

/// The picker's entries for several transactions: like [`picker_entries`],
/// but "Automatic" says what it does rather than what the rules give one
/// transaction, and only a choice they all share (`common`) is current.
pub fn batch_entries(categories: &[Category], common: Option<Option<u64>>) -> Vec<PickerEntry> {
    let mut entries = picker_entries(categories, common.flatten(), None);
    if let Some(automatic) = entries.first_mut() {
        automatic.subtitle = Some(gettext("Let the rules choose"));
        automatic.current = common == Some(None);
    }
    entries
}

#[cfg(test)]
mod tests {
    use kontofux_core::reports::{BuiltinCategory, CategoryRole};

    use super::*;

    fn category(id: u64, parent_id: Option<u64>, builtin: BuiltinCategory) -> Category {
        Category {
            id,
            parent_id,
            builtin: Some(builtin),
            name: None,
            role: CategoryRole::Spending,
            color: CategoryColor::Green,
        }
    }

    fn categories() -> Vec<Category> {
        vec![
            category(1, None, BuiltinCategory::Groceries),
            category(2, None, BuiltinCategory::Housing),
            category(3, Some(1), BuiltinCategory::Supermarket),
        ]
    }

    #[test]
    fn automatic_comes_first_and_names_what_the_rules_give() {
        let entries = picker_entries(&categories(), None, Some("Groceries › Supermarket"));

        assert_eq!(entries[0].choice, None);
        assert_eq!(entries[0].title, "Automatic");
        assert_eq!(entries[0].subtitle.as_deref(), Some("Groceries › Supermarket"));
        assert!(entries[0].current, "no choice of the user's");
        let order: Vec<Option<u64>> = entries.iter().map(|entry| entry.choice).collect();
        assert_eq!(order, [None, Some(1), Some(3), Some(2)], "children after their parent");
        assert!(entries[2].child && !entries[1].child);
        assert_eq!(
            picker_entries(&categories(), None, None)[0].subtitle.as_deref(),
            Some("Without category"),
            "nothing applies"
        );
    }

    #[test]
    fn the_users_choice_is_marked_and_a_deleted_one_counts_as_automatic() {
        let entries = picker_entries(&categories(), Some(3), None);
        let current: Vec<Option<u64>> =
            entries.iter().filter(|entry| entry.current).map(|entry| entry.choice).collect();
        assert_eq!(current, [Some(3)]);

        let deleted = picker_entries(&categories(), Some(99), None);
        assert!(deleted[0].current);
    }

    #[test]
    fn the_search_looks_at_full_names() {
        let entries = picker_entries(&categories(), None, None);
        let shown = |needle: &str| -> Vec<Option<u64>> {
            entries.iter().filter(|entry| entry.matches(needle)).map(|entry| entry.choice).collect()
        };

        assert_eq!(shown("groc"), [Some(1), Some(3)], "a parent's name finds its children");
        assert_eq!(shown("super"), [Some(3)]);
        assert_eq!(shown("auto"), [None]);
        assert_eq!(shown("").len(), 4);
    }

    #[test]
    fn several_transactions_mark_only_a_shared_choice() {
        let current = |common| -> Vec<Option<u64>> {
            batch_entries(&categories(), common)
                .iter()
                .filter(|entry| entry.current)
                .map(|entry| entry.choice)
                .collect()
        };

        assert_eq!(current(Some(Some(3))), [Some(3)]);
        assert_eq!(current(Some(None)), [None], "none has a choice: automatic");
        assert_eq!(current(None), [], "they differ");
        assert_eq!(batch_entries(&categories(), None)[0].subtitle.as_deref(), Some("Let the rules choose"));
    }
}
