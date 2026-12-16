/* rule_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the category rule editor offers and says (the GNOME app's
// `rule_dialog` is the editor): the kinds of condition it edits, a rule
// in words, why a condition was refused, and the preview's count.

use kontofux_core::reports::{CategoryRule, ConditionError, Direction, RuleCondition};
use kontofux_core::Settings;

use crate::i18n::{gettext, ngettext};
use crate::report_text::money_text;

/// The kinds of condition the dialog can add.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionKind {
    CounterpartyIs,
    CounterpartyContains,
    PurposeContains,
    TextContains,
    CounterpartyIban,
    CreditorId,
    MandateReference,
    TransactionCode,
    Direction,
}

impl ConditionKind {
    /// Every kind, in the "Add Condition" menu's order.
    pub const ALL: [ConditionKind; 9] = [
        ConditionKind::CounterpartyIs,
        ConditionKind::CounterpartyContains,
        ConditionKind::PurposeContains,
        ConditionKind::TextContains,
        ConditionKind::CounterpartyIban,
        ConditionKind::CreditorId,
        ConditionKind::MandateReference,
        ConditionKind::TransactionCode,
        ConditionKind::Direction,
    ];

    /// The name in the menu's action target.
    pub fn id(self) -> &'static str {
        match self {
            ConditionKind::CounterpartyIs => "counterparty-is",
            ConditionKind::CounterpartyContains => "counterparty-contains",
            ConditionKind::PurposeContains => "purpose-contains",
            ConditionKind::TextContains => "text-contains",
            ConditionKind::CounterpartyIban => "iban",
            ConditionKind::CreditorId => "creditor-id",
            ConditionKind::MandateReference => "mandate",
            ConditionKind::TransactionCode => "transaction-code",
            ConditionKind::Direction => "direction",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }

    /// The row title of a condition of this kind.
    pub fn title(self) -> String {
        match self {
            ConditionKind::CounterpartyIs => gettext("Counterparty Is"),
            ConditionKind::CounterpartyContains => gettext("Counterparty Contains"),
            ConditionKind::PurposeContains => gettext("Purpose Contains"),
            ConditionKind::TextContains => gettext("Counterparty, Purpose or Booking Text Contains"),
            ConditionKind::CounterpartyIban => gettext("Counterparty IBAN"),
            ConditionKind::CreditorId => gettext("Creditor ID"),
            ConditionKind::MandateReference => gettext("Mandate Reference"),
            ConditionKind::TransactionCode => gettext("Transaction Code"),
            ConditionKind::Direction => gettext("Direction"),
        }
    }

    /// The kind of `condition` and its text, if the dialog edits it.
    pub fn of(condition: &RuleCondition) -> Option<(ConditionKind, String)> {
        Some(match condition {
            RuleCondition::CounterpartyIs(text) => (ConditionKind::CounterpartyIs, text.clone()),
            RuleCondition::CounterpartyContains(text) => (ConditionKind::CounterpartyContains, text.clone()),
            RuleCondition::PurposeContains(text) => (ConditionKind::PurposeContains, text.clone()),
            RuleCondition::TextContains(text) => (ConditionKind::TextContains, text.clone()),
            RuleCondition::CounterpartyIban(text) => (ConditionKind::CounterpartyIban, text.clone()),
            RuleCondition::CreditorId(text) => (ConditionKind::CreditorId, text.clone()),
            RuleCondition::MandateReference(text) => (ConditionKind::MandateReference, text.clone()),
            RuleCondition::TransactionCode(text) => (ConditionKind::TransactionCode, text.clone()),
            RuleCondition::Direction(_) | RuleCondition::AmountBetween { .. } | RuleCondition::Account(_) => {
                return None
            }
        })
    }

    /// A condition of this kind with `text` (not for `Direction`).
    pub fn condition(self, text: &str) -> RuleCondition {
        let text = text.trim().to_owned();
        match self {
            ConditionKind::CounterpartyIs => RuleCondition::CounterpartyIs(text),
            ConditionKind::CounterpartyContains => RuleCondition::CounterpartyContains(text),
            ConditionKind::PurposeContains => RuleCondition::PurposeContains(text),
            ConditionKind::TextContains => RuleCondition::TextContains(text),
            ConditionKind::CounterpartyIban => RuleCondition::CounterpartyIban(text),
            ConditionKind::CreditorId => RuleCondition::CreditorId(text),
            ConditionKind::MandateReference => RuleCondition::MandateReference(text),
            ConditionKind::TransactionCode => RuleCondition::TransactionCode(text),
            ConditionKind::Direction => RuleCondition::Direction(Direction::Out),
        }
    }
}

/// A condition in words, e.g. "Counterparty is “REWE Markt”";
/// `account_name` names an account by id.
pub fn condition_summary(
    condition: &RuleCondition,
    settings: Settings,
    account_name: &dyn Fn(u64) -> Option<String>,
) -> String {
    let quoted = |pattern: String, text: &str| pattern.replace("{text}", text);
    match condition {
        // Translators: {text} is what the rule looks for.
        RuleCondition::CounterpartyIs(text) => quoted(gettext("Counterparty is “{text}”"), text),
        RuleCondition::CounterpartyContains(text) => quoted(gettext("Counterparty contains “{text}”"), text),
        RuleCondition::PurposeContains(text) => quoted(gettext("Purpose contains “{text}”"), text),
        RuleCondition::TextContains(text) => quoted(gettext("Text contains “{text}”"), text),
        RuleCondition::CounterpartyIban(text) => quoted(gettext("IBAN {text}"), text),
        RuleCondition::CreditorId(text) => quoted(gettext("Creditor ID {text}"), text),
        RuleCondition::MandateReference(text) => quoted(gettext("Mandate {text}"), text),
        RuleCondition::TransactionCode(text) => quoted(gettext("Transaction code {text}"), text),
        RuleCondition::Direction(Direction::In) => gettext("Money in"),
        RuleCondition::Direction(Direction::Out) => gettext("Money out"),
        RuleCondition::AmountBetween { min, max } => {
            // Translators: {min} and {max} are amounts.
            gettext("Amount from {min} to {max}")
                .replace("{min}", &money_text(settings, *min))
                .replace("{max}", &money_text(settings, *max))
        }
        RuleCondition::Account(id) => {
            // Translators: {account} is an account's name.
            gettext("On account “{account}”")
                .replace("{account}", &account_name(*id).unwrap_or_else(|| gettext("Deleted account")))
        }
    }
}

/// A rule's conditions in words, joined.
pub fn rule_summary(rule: &CategoryRule, settings: Settings, account_name: &dyn Fn(u64) -> Option<String>) -> String {
    let parts: Vec<String> =
        rule.conditions.iter().map(|condition| condition_summary(condition, settings, account_name)).collect();
    // Translators: joins the conditions of a rule, e.g. "Money out and
    // Counterparty is “REWE”".
    parts.join(&gettext(" and "))
}

/// What is wrong with a condition, as a sentence.
pub fn condition_error_message(problem: ConditionError) -> String {
    match problem {
        ConditionError::TextTooShort => gettext("Enter at least two letters or digits."),
        ConditionError::TextTooLong => gettext("This text is too long."),
        ConditionError::InvalidIban => gettext("This is not a valid IBAN."),
        ConditionError::InvalidCreditorId => gettext("This is not a valid creditor ID."),
        ConditionError::InvalidMandate => gettext("This is not a valid mandate reference."),
        ConditionError::InvalidTransactionCode => gettext("A transaction code has three digits."),
        ConditionError::InvalidAmountRange => gettext("This amount range is not valid."),
        ConditionError::UnknownAccount => gettext("This account no longer exists."),
    }
}

/// How the preview says how many transactions a rule would categorise.
pub fn preview_text(count: usize) -> String {
    if count == 0 {
        gettext("Applies to no other transaction yet.")
    } else {
        ngettext(
            "Also applies to {n} transaction.",
            "Also applies to {n} transactions.",
            u32::try_from(count).unwrap_or(u32::MAX),
        )
        .replace("{n}", &count.to_string())
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::{Currency, Money};

    use super::*;

    #[test]
    fn every_editable_condition_comes_back_from_its_kind_and_text() {
        let conditions = [
            RuleCondition::CounterpartyIs("REWE Markt".into()),
            RuleCondition::CounterpartyContains("rewe".into()),
            RuleCondition::PurposeContains("Miete".into()),
            RuleCondition::TextContains("Netflix".into()),
            RuleCondition::CounterpartyIban("DE89370400440532013000".into()),
            RuleCondition::CreditorId("DE98ZZZ09999999999".into()),
            RuleCondition::MandateReference("M-1".into()),
            RuleCondition::TransactionCode("153".into()),
        ];
        for condition in conditions {
            let (kind, text) = ConditionKind::of(&condition).unwrap();
            assert_eq!(kind.condition(&format!("  {text} ")), condition, "trimmed");
            assert_eq!(ConditionKind::from_id(kind.id()), Some(kind));
        }
        assert_eq!(ConditionKind::of(&RuleCondition::Direction(Direction::In)), None, "edited as a choice");
        assert_eq!(ConditionKind::from_id("unknown"), None);
    }

    #[test]
    fn rules_read_as_sentences() {
        let rule = CategoryRule {
            id: 1,
            category_id: 2,
            conditions: vec![
                RuleCondition::Direction(Direction::Out),
                RuleCondition::CounterpartyIs("REWE".into()),
                RuleCondition::AmountBetween {
                    min: Money::from_minor(100, Currency::EUR),
                    max: Money::from_minor(2_000, Currency::EUR),
                },
                RuleCondition::Account(7),
            ],
            enabled: true,
        };
        let names = |id: u64| (id == 7).then(|| "Giro".to_string());

        assert_eq!(
            rule_summary(&rule, Settings::default(), &names),
            "Money out and Counterparty is “REWE” and Amount from 1,00 € to 20,00 € and On account “Giro”"
        );
        assert_eq!(
            condition_summary(&RuleCondition::Account(8), Settings::default(), &names),
            "On account “Deleted account”"
        );
    }

    #[test]
    fn the_preview_counts_other_transactions() {
        assert_eq!(preview_text(0), "Applies to no other transaction yet.");
        assert_eq!(preview_text(1), "Also applies to 1 transaction.");
        assert_eq!(preview_text(23), "Also applies to 23 transactions.");
    }
}
