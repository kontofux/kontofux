/* categorise_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What "Categorise Transactions" says about the groups of uncategorised
// transactions (the GNOME app's `categorise_dialog` is the dialog).

use kontofux_core::reports::{UncategorisedGroup, UncategorisedGroups};
use kontofux_core::Settings;

use crate::i18n::{gettext, ngettext};
use crate::report_text::money_text;

/// A group's subtitle: how many, how much, how recent, e.g. "12
/// transactions · -234,56 € · latest 3 Nov 2026", and how many others a
/// rule for it would take over.
pub fn group_subtitle(group: &UncategorisedGroup, settings: Settings) -> String {
    let count = u32::try_from(group.count).unwrap_or(u32::MAX);
    let mut parts = vec![
        ngettext("{n} transaction", "{n} transactions", count).replace("{n}", &group.count.to_string()),
        money_text(settings, group.total),
        // Translators: {date} the newest transaction's date.
        gettext("latest {date}").replace("{date}", &crate::dates::format_date(group.latest)),
    ];
    if group.others > 0 {
        parts.push(
            ngettext(
                "a rule would also apply to {n} other transaction",
                "a rule would also apply to {n} other transactions",
                u32::try_from(group.others).unwrap_or(u32::MAX),
            )
            .replace("{n}", &group.others.to_string()),
        );
    }
    parts.join(" · ")
}

/// The line under the list: groups not shown and transactions without a
/// payee to group them by.
pub fn remainder_text(groups: &UncategorisedGroups) -> Option<String> {
    let mut parts = Vec::new();
    let hidden = groups.total_groups.saturating_sub(groups.groups.len());
    if hidden > 0 {
        parts.push(
            ngettext(
                "{n} smaller group isn’t listed; categorise some of these first.",
                "{n} smaller groups aren’t listed; categorise some of these first.",
                u32::try_from(hidden).unwrap_or(u32::MAX),
            )
            .replace("{n}", &hidden.to_string()),
        );
    }
    if groups.ungrouped > 0 {
        parts.push(
            ngettext(
                "{n} transaction names no payee; choose its category in the transaction list.",
                "{n} transactions name no payee; choose their categories in the transaction list.",
                u32::try_from(groups.ungrouped).unwrap_or(u32::MAX),
            )
            .replace("{n}", &groups.ungrouped.to_string()),
        );
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

#[cfg(test)]
mod tests {
    use kontofux_core::reports::RuleCondition;
    use kontofux_core::{Currency, Date, Money};

    use super::*;

    fn group(count: usize, minor: i64) -> UncategorisedGroup {
        UncategorisedGroup {
            name: "Bäckerei Schmidt".into(),
            conditions: vec![RuleCondition::CounterpartyIs("Bäckerei Schmidt".into())],
            count,
            total: Money::from_minor(minor, Currency::EUR),
            latest: Date::new(2026, 11, 3).unwrap(),
            others: 0,
        }
    }

    #[test]
    fn a_group_says_how_many_how_much_and_how_recent() {
        let subtitle = group_subtitle(&group(12, -23_456), Settings::default());
        assert!(subtitle.starts_with("12 transactions · -234,56 € · latest "), "{subtitle}");
        assert!(group_subtitle(&group(1, 100), Settings::default()).starts_with("1 transaction · "));
        let wider = UncategorisedGroup { others: 3, ..group(1, 100) };
        let subtitle = group_subtitle(&wider, Settings::default());
        assert!(subtitle.ends_with(" · a rule would also apply to 3 other transactions"), "{subtitle}");
    }

    #[test]
    fn what_isnt_listed_is_named() {
        let groups = |shown: usize, total_groups, ungrouped| UncategorisedGroups {
            groups: vec![group(1, 1); shown],
            total_groups,
            ungrouped,
        };
        assert_eq!(remainder_text(&groups(2, 2, 0)), None);
        assert_eq!(
            remainder_text(&groups(2, 5, 0)).as_deref(),
            Some("3 smaller groups aren’t listed; categorise some of these first.")
        );
        assert_eq!(
            remainder_text(&groups(0, 0, 1)).as_deref(),
            Some("1 transaction names no payee; choose its category in the transaction list.")
        );
    }
}
