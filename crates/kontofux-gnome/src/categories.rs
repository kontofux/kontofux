/* categories.rs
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

// How categories are named and ordered in the user interface. Default
// categories carry a built-in key instead of a name until the user renames
// them; core has no translations, so their names come from here.

use std::collections::HashMap;

use gettextrs::pgettext;
use kontofux_core::reports::BuiltinCategory;
use kontofux_core::Category;

/// The translated name of a default category.
///
/// Every msgid equals `BuiltinCategory::label` (a test checks it); the
/// context keeps short ones like "Cash" or "Other" apart from the same
/// words elsewhere in the app. It has to be a literal at every call:
/// `xgettext` only extracts what it can read statically.
pub(crate) fn builtin_label(key: BuiltinCategory) -> String {
    use BuiltinCategory::*;
    match key {
        Income => pgettext("category", "Income"),
        Salary => pgettext("category", "Salary"),
        Benefits => pgettext("category", "Benefits"),
        InterestDividends => pgettext("category", "Interest & Dividends"),
        Refunds => pgettext("category", "Refunds"),
        OtherIncome => pgettext("category", "Other Income"),
        Housing => pgettext("category", "Housing"),
        RentMortgage => pgettext("category", "Rent & Mortgage"),
        EnergyUtilities => pgettext("category", "Energy & Utilities"),
        InternetPhone => pgettext("category", "Internet & Phone"),
        BroadcastingFee => pgettext("category", "Broadcasting Fee"),
        Household => pgettext("category", "Household"),
        Groceries => pgettext("category", "Groceries"),
        Supermarket => pgettext("category", "Supermarket"),
        Drugstore => pgettext("category", "Drugstore"),
        EatingOut => pgettext("category", "Eating Out"),
        Mobility => pgettext("category", "Mobility"),
        FuelCharging => pgettext("category", "Fuel & Charging"),
        PublicTransport => pgettext("category", "Public Transport"),
        Car => pgettext("category", "Car"),
        TaxiSharing => pgettext("category", "Taxi & Sharing"),
        Insurance => pgettext("category", "Insurance"),
        Health => pgettext("category", "Health"),
        Pharmacy => pgettext("category", "Pharmacy"),
        Doctors => pgettext("category", "Doctors"),
        Shopping => pgettext("category", "Shopping"),
        Clothing => pgettext("category", "Clothing"),
        Electronics => pgettext("category", "Electronics"),
        OnlineShopping => pgettext("category", "Online Shopping"),
        Subscriptions => pgettext("category", "Subscriptions & Media"),
        Leisure => pgettext("category", "Leisure"),
        SportHobbies => pgettext("category", "Sport & Hobbies"),
        Travel => pgettext("category", "Travel"),
        CultureEvents => pgettext("category", "Culture & Events"),
        ChildrenFamily => pgettext("category", "Children & Family"),
        Education => pgettext("category", "Education"),
        Cash => pgettext("category", "Cash"),
        GiftsDonations => pgettext("category", "Gifts & Donations"),
        TaxesFees => pgettext("category", "Taxes & Fees"),
        Taxes => pgettext("category", "Taxes"),
        BankFees => pgettext("category", "Bank Fees"),
        SavingsInvestments => pgettext("category", "Savings & Investments"),
        Other => pgettext("category", "Other"),
        Transfers => pgettext("category", "Transfers"),
        OwnAccounts => pgettext("category", "Own Accounts"),
        CreditCardStatement => pgettext("category", "Credit Card Statement"),
    }
}

/// The name a category shows: the user's, else the translated default.
pub(crate) fn display_name(category: &Category) -> String {
    match (&category.name, category.builtin) {
        (Some(name), _) => name.clone(),
        (None, Some(key)) => builtin_label(key),
        // Never written by Kontofux (the database refuses it), only
        // possible in a hand-made file.
        (None, None) => pgettext("category", "Unnamed"),
    }
}

/// `categories` in tree order: each top-level category followed by its
/// children, both in stored order. A child whose parent is missing, and
/// one nested deeper or in a cycle (only in a hand-made file), comes last,
/// like a top-level category: every category is listed once.
pub(crate) fn tree_order(categories: &[Category]) -> Vec<&Category> {
    let ids: std::collections::HashSet<u64> = categories.iter().map(|c| c.id).collect();
    let mut children: HashMap<u64, Vec<&Category>> = HashMap::new();
    for category in categories {
        if let Some(parent) = category.parent_id.filter(|parent| ids.contains(parent)) {
            children.entry(parent).or_default().push(category);
        }
    }
    let is_root = |c: &&Category| c.parent_id.is_none_or(|parent| !ids.contains(&parent));
    let (roots, orphans): (Vec<&Category>, Vec<&Category>) =
        categories.iter().filter(is_root).partition(|c| c.parent_id.is_none());
    let mut ordered = Vec::with_capacity(categories.len());
    for root in roots.into_iter().chain(orphans) {
        ordered.push(root);
        ordered.extend(children.remove(&root.id).unwrap_or_default());
    }
    if ordered.len() < categories.len() {
        let listed: std::collections::HashSet<u64> = ordered.iter().map(|c| c.id).collect();
        ordered.extend(categories.iter().filter(|c| !listed.contains(&c.id)));
    }
    ordered
}

/// Every category's full name ("Groceries › Supermarket" for a child),
/// by id: what lists, details and the search show.
pub(crate) fn full_names(categories: &[Category]) -> HashMap<u64, String> {
    let names: HashMap<u64, String> = categories.iter().map(|c| (c.id, display_name(c))).collect();
    categories
        .iter()
        .map(|category| {
            let own = &names[&category.id];
            let full = match category.parent_id.and_then(|parent| names.get(&parent)) {
                Some(parent) => format!("{parent} › {own}"),
                None => own.clone(),
            };
            (category.id, full)
        })
        .collect()
}

/// The full name of the category `id` (see [`full_names`]), without
/// naming every other category; `None` if there is none.
pub(crate) fn full_name(categories: &[Category], id: u64) -> Option<String> {
    let find = |id: u64| categories.iter().find(|category| category.id == id);
    let category = find(id)?;
    let own = display_name(category);
    Some(match category.parent_id.and_then(find) {
        Some(parent) => format!("{} › {own}", display_name(parent)),
        None => own,
    })
}

#[cfg(test)]
mod tests {
    use kontofux_core::reports::{CategoryColor, CategoryRole};

    use super::*;

    fn category(id: u64, parent_id: Option<u64>, builtin: Option<BuiltinCategory>, name: Option<&str>) -> Category {
        Category {
            id,
            parent_id,
            builtin,
            name: name.map(str::to_owned),
            role: CategoryRole::Spending,
            color: CategoryColor::Blue,
        }
    }

    #[test]
    fn builtin_labels_use_the_cores_msgids() {
        // Without a loaded translation, gettext returns the msgid.
        for &key in BuiltinCategory::ALL {
            assert_eq!(builtin_label(key), key.label(), "{key:?}");
        }
    }

    #[test]
    fn renamed_defaults_show_the_users_name() {
        let groceries = category(1, None, Some(BuiltinCategory::Groceries), None);
        let renamed = category(2, None, Some(BuiltinCategory::Groceries), Some("Food"));
        let unnamed = category(3, None, None, None);
        assert_eq!(display_name(&groceries), "Groceries");
        assert_eq!(display_name(&renamed), "Food");
        assert_eq!(display_name(&unnamed), "Unnamed");
    }

    #[test]
    fn children_follow_their_parent_and_orphans_come_last() {
        let categories = [
            category(1, None, None, Some("A")),
            category(2, None, None, Some("B")),
            category(3, Some(1), None, Some("A1")),
            category(4, Some(99), None, Some("Orphan")),
            category(5, Some(2), None, Some("B1")),
            category(6, Some(1), None, Some("A2")),
        ];
        let order: Vec<u64> = tree_order(&categories).iter().map(|c| c.id).collect();
        assert_eq!(order, [1, 3, 6, 2, 5, 4]);
    }

    #[test]
    fn categories_nested_too_deep_or_in_a_cycle_are_still_listed() {
        let categories = [
            category(1, None, None, Some("A")),
            category(2, Some(1), None, Some("A1")),
            category(3, Some(2), None, Some("Too deep")),
            category(4, Some(5), None, Some("Cycle 1")),
            category(5, Some(4), None, Some("Cycle 2")),
        ];
        let order: Vec<u64> = tree_order(&categories).iter().map(|c| c.id).collect();
        assert_eq!(order, [1, 2, 3, 4, 5]);
    }

    #[test]
    fn full_names_include_the_parent() {
        let categories = [
            category(1, None, Some(BuiltinCategory::Groceries), None),
            category(2, Some(1), Some(BuiltinCategory::Supermarket), None),
            category(3, Some(99), None, Some("Orphan")),
        ];
        let names = full_names(&categories);
        assert_eq!(names[&1], "Groceries");
        assert_eq!(names[&2], "Groceries › Supermarket");
        assert_eq!(names[&3], "Orphan");
        for category in &categories {
            assert_eq!(full_name(&categories, category.id).as_ref(), names.get(&category.id), "{}", category.id);
        }
        assert_eq!(full_name(&categories, 99), None);
    }
}
