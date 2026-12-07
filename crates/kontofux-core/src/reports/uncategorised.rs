/* uncategorised.rs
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

// Transactions without a category, grouped by who they are from or to, so
// that one rule per group categorises them all ("Categorise
// Transactions", design: docs/architecture.md, "Reports engine").
//
// The key is the one `suggest_rule` would build a rule on: creditor id and
// mandate, else the counterparty IBAN, else the counterparty's name
// (compared normalised). A group's rule therefore matches every
// transaction in it. It can match more: an IBAN or a name is also on
// transactions keyed on something stronger (another group) and on ones
// categorised by a built-in or a less specific rule, which the new rule
// would take over. Each group counts those (`others`), so the dialog can
// let the user check such a rule first. Transactions without a key can't
// be grouped and are only counted. Groups are collected while the
// analysis is built; a query filters them by scope and orders them, the
// largest first.

use std::collections::HashMap;

use super::aggregate::money;
use super::analysis::Analysis;
use super::model::{CategoryRule, RuleCondition};
use super::rules::{suggest_rule, RuleKey};
use super::scope::ReportScope;
use crate::{Currency, Date, Money, MoneyError, Transaction};

/// Transactions without a category from or to one payee.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncategorisedGroup {
    /// The counterparty as the newest of them names it (or the identifier
    /// the group is keyed on, if that is empty).
    pub name: String,
    /// The conditions a rule for the group needs (see [`Self::rule`]).
    pub conditions: Vec<RuleCondition>,
    /// How many there are in the scope.
    pub count: usize,
    /// Their net amount (money in positive).
    pub total: Money,
    /// The newest one's day.
    pub latest: Date,
    /// Transactions outside the group (in any account and currency) its
    /// rule would also file under its category: in another group, or
    /// categorised by a built-in rule or a rule of the user's that is no
    /// more specific. Choices of the user's and own transfers never count.
    pub others: usize,
}

impl UncategorisedGroup {
    /// The rule filing the group's transactions under `category_id`; it
    /// passes `Database::add_rule`'s checks.
    pub fn rule(&self, category_id: u64) -> CategoryRule {
        CategoryRule { id: 0, category_id, conditions: self.conditions.clone(), enabled: true }
    }
}

/// The result of [`Analysis::uncategorised_groups`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UncategorisedGroups {
    /// The largest groups first (by count, then amount, then name).
    pub groups: Vec<UncategorisedGroup>,
    /// How many groups there are in all (more than `groups` holds when
    /// the limit cut them).
    pub total_groups: usize,
    /// Transactions without a category nor a payee to group them by.
    pub ungrouped: usize,
}

/// One transaction of a group.
#[derive(Debug, Clone, Copy)]
pub(super) struct Member {
    /// Index into `Analysis::accounts`.
    account: u32,
    amount: i64,
    currency: Currency,
    day: Date,
}

/// A group as collected while building the analysis.
#[derive(Debug, Clone)]
pub(super) struct Collected {
    name: String,
    conditions: Vec<RuleCondition>,
    /// The day and id of the transaction `name` and `conditions` are from:
    /// the newest.
    newest: (Date, u64),
    members: Vec<Member>,
    /// See [`UncategorisedGroup::others`].
    others: usize,
}

/// Collects the uncategorised transactions while the analysis is built.
#[derive(Debug, Default)]
pub(super) struct Collector<'a> {
    by_key: HashMap<RuleKey, usize>,
    groups: Vec<Collected>,
    ungrouped: Vec<Member>,
    /// Transactions a new rule could take over, each with the least
    /// specificity such a rule needs (see [`Collector::add_automatic`]).
    automatic: Vec<(&'a Transaction, u32)>,
}

impl<'a> Collector<'a> {
    /// Adds `tx` (booked on account index `account`, counted on `day`),
    /// which has no category. Transactions of zero are left out.
    pub(super) fn add(&mut self, tx: &Transaction, account: u32, day: Date) {
        if tx.amount.is_zero() {
            return;
        }
        let member = Member { account, amount: tx.amount.minor(), currency: tx.amount.currency(), day };
        let Some(rule) = suggest_rule(tx, 0) else {
            self.ungrouped.push(member);
            return;
        };
        let Some(key) = RuleKey::of_rule(&rule.conditions) else {
            self.ungrouped.push(member);
            return;
        };
        let newest = (day, tx.id);
        match self.by_key.get(&key) {
            Some(&index) => {
                let group = &mut self.groups[index];
                // The newest transaction names the group and its rule.
                if newest > group.newest {
                    group.name = display_name(tx, &rule.conditions);
                    group.conditions = rule.conditions;
                    group.newest = newest;
                }
                group.members.push(member);
            }
            None => {
                self.by_key.insert(key, self.groups.len());
                self.groups.push(Collected {
                    name: display_name(tx, &rule.conditions),
                    conditions: rule.conditions,
                    newest,
                    members: vec![member],
                    others: 0,
                });
            }
        }
    }

    /// Notes `tx`, which isn't the user's choice nor an own transfer: a
    /// new rule of the user's at least `specificity` specific (0: any)
    /// would take it over.
    pub(super) fn add_automatic(&mut self, tx: &'a Transaction, specificity: u32) {
        if !tx.amount.is_zero() {
            self.automatic.push((tx, specificity));
        }
    }

    pub(super) fn finish(mut self) -> (Vec<Collected>, Vec<Member>) {
        if !self.by_key.is_empty() {
            for (tx, needed) in &self.automatic {
                for key in RuleKey::of_transaction(tx) {
                    if key.specificity() >= *needed {
                        if let Some(&index) = self.by_key.get(&key) {
                            self.groups[index].others += 1;
                        }
                    }
                }
            }
        }
        for group in &mut self.groups {
            // The group's own transactions were among them.
            group.others = group.others.saturating_sub(group.members.len());
        }
        (self.groups, self.ungrouped)
    }
}

/// The counterparty, else the identifier the group is keyed on.
fn display_name(tx: &Transaction, conditions: &[RuleCondition]) -> String {
    let name = tx.counterparty.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    conditions
        .iter()
        .find_map(|condition| match condition {
            RuleCondition::CounterpartyIban(text) | RuleCondition::CreditorId(text) => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

impl Analysis {
    /// The transactions without a category in `scope` (in its report
    /// currency), grouped by payee: the largest `limit` groups.
    pub fn uncategorised_groups(&self, scope: ReportScope, limit: usize) -> Result<UncategorisedGroups, MoneyError> {
        let filter = self.filter(scope);
        let counts = |member: &Member| filter.mask[member.account as usize] && member.currency == filter.currency;
        let mut groups = Vec::new();
        for group in &self.uncategorised {
            let mut count = 0;
            let mut total = 0i128;
            let mut latest = None;
            for member in group.members.iter().filter(|m| counts(m)) {
                count += 1;
                total += i128::from(member.amount);
                latest = latest.max(Some(member.day));
            }
            let Some(latest) = latest else { continue };
            groups.push(UncategorisedGroup {
                name: group.name.clone(),
                conditions: group.conditions.clone(),
                count,
                total: money(total, filter.currency)?,
                latest,
                others: group.others,
            });
        }
        groups.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| b.total.minor().unsigned_abs().cmp(&a.total.minor().unsigned_abs()))
                .then_with(|| a.name.cmp(&b.name))
        });
        let total_groups = groups.len();
        groups.truncate(limit);
        Ok(UncategorisedGroups {
            groups,
            total_groups,
            ungrouped: self.uncategorised_ungrouped.iter().filter(|m| counts(m)).count(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reports::{AssignmentSource, BuiltinCategory, Direction, PeriodMode};
    use crate::{AccountType, Database};

    const GIRO: u64 = 1;
    const OTHER: u64 = 2;

    fn eur(minor: i64) -> Money {
        Money::from_minor(minor, Currency::EUR)
    }

    fn date(month: u32, day: u32) -> Date {
        Date::new(2026, month, day).unwrap()
    }

    fn database() -> Database {
        let mut database = Database::empty();
        assert_eq!(database.add_account("Bank", "Giro".to_string(), AccountType::Checking, eur(0)), GIRO);
        assert_eq!(database.add_account("Bank", "Other".to_string(), AccountType::Checking, eur(0)), OTHER);
        database.set_period_mode(PeriodMode::CalendarMonth).unwrap();
        database
    }

    fn push(database: &mut Database, tx: Transaction) {
        let id = database.transactions.len() as u64 + 1;
        database.transactions.push(Transaction { id, ..tx });
    }

    fn payment(account_id: u64, counterparty: &str, minor: i64, day: Date) -> Transaction {
        Transaction {
            account_id,
            counterparty: counterparty.to_string(),
            amount: eur(minor),
            booking_date: day,
            ..Transaction::default()
        }
    }

    fn names(groups: &UncategorisedGroups) -> Vec<(&str, usize, i64)> {
        groups.groups.iter().map(|g| (g.name.as_str(), g.count, g.total.minor())).collect()
    }

    #[test]
    fn transactions_without_a_category_are_grouped_by_payee_the_largest_first() {
        let mut database = database();
        push(&mut database, payment(GIRO, "Bäckerei Schmidt", -350, date(3, 2)));
        push(&mut database, payment(GIRO, "BAECKEREI SCHMIDT", -420, date(3, 9)));
        push(&mut database, payment(GIRO, "Baeckerei  Schmidt.", -380, date(3, 16)));
        push(&mut database, payment(GIRO, "Tennisclub", -5_000, date(3, 1)));
        push(&mut database, payment(GIRO, "Tennisclub", -5_000, date(4, 1)));
        push(&mut database, payment(GIRO, "Flohmarkt", 2_000, date(3, 7)));
        push(&mut database, payment(GIRO, "Kiosk", -9_000, date(3, 8)));
        push(&mut database, payment(GIRO, "REWE Markt", -2_000, date(3, 8)));
        push(&mut database, payment(GIRO, "", -100, date(3, 8)));
        push(&mut database, Transaction { category_id: Some(1), ..payment(GIRO, "Kiosk", -10, date(3, 9)) });
        push(&mut database, payment(GIRO, "Nobody", 0, date(3, 9)));
        let analysis = Analysis::build(&database, date(4, 10));

        let groups = analysis.uncategorised_groups(ReportScope::All, 100).unwrap();

        assert_eq!(
            names(&groups),
            [
                ("Baeckerei  Schmidt.", 3, -1_150),
                ("Tennisclub", 2, -10_000),
                ("Kiosk", 1, -9_000),
                ("Flohmarkt", 1, 2_000)
            ],
            "spellings merge and the newest names the group; categorised, chosen and zero amounts are left out"
        );
        assert_eq!(groups.groups[0].latest, date(3, 16));
        assert_eq!(groups.groups[0].conditions, [RuleCondition::CounterpartyIs("Baeckerei  Schmidt.".to_string())]);
        assert_eq!((groups.total_groups, groups.ungrouped), (4, 1), "the one without a counterparty");

        let limited = analysis.uncategorised_groups(ReportScope::All, 2).unwrap();
        assert_eq!((limited.groups.len(), limited.total_groups), (2, 4));
    }

    #[test]
    fn groups_follow_the_scope_and_the_report_currency() {
        let mut database = database();
        push(&mut database, payment(GIRO, "Tennisclub", -5_000, date(3, 1)));
        push(&mut database, payment(OTHER, "Tennisclub", -5_000, date(3, 2)));
        push(&mut database, payment(OTHER, "Kiosk", -500, date(3, 2)));
        let usd = Money::from_minor(-700, Currency::new("USD").unwrap());
        push(&mut database, Transaction { amount: usd, ..payment(GIRO, "Kiosk", 0, date(3, 3)) });
        let analysis = Analysis::build(&database, date(4, 10));

        assert_eq!(
            names(&analysis.uncategorised_groups(ReportScope::Account(GIRO), 10).unwrap()),
            [("Tennisclub", 1, -5_000)]
        );
        assert_eq!(
            names(&analysis.uncategorised_groups(ReportScope::All, 10).unwrap()),
            [("Tennisclub", 2, -10_000), ("Kiosk", 1, -500)]
        );
    }

    #[test]
    fn a_groups_rule_categorises_all_of_it() {
        let mut database = database();
        let mandate = |mandate: &str, day| Transaction {
            creditor_id: Some("LU96ZZZ0000000000000000058".to_string()),
            mandate_reference: Some(mandate.to_string()),
            ..payment(GIRO, "PayPal Europe", -1_000, day)
        };
        push(&mut database, mandate("M-SPOTIFY", date(3, 1)));
        push(&mut database, mandate("M-SPOTIFY", date(4, 1)));
        push(&mut database, mandate("M-SHOP", date(3, 5)));
        let iban = |day| Transaction {
            counterparty_iban: Some("DE89 3704 0044 0532 0130 00".to_string()),
            ..payment(GIRO, "", -800, day)
        };
        push(&mut database, iban(date(3, 3)));
        push(&mut database, iban(date(4, 3)));
        let analysis = Analysis::build(&database, date(4, 10));
        let groups = analysis.uncategorised_groups(ReportScope::All, 10).unwrap();
        assert_eq!(
            names(&groups),
            [("PayPal Europe", 2, -2_000), ("DE89370400440532013000", 2, -1_600), ("PayPal Europe", 1, -1_000)]
        );

        assert!(groups.groups.iter().all(|group| group.others == 0), "{groups:?}");

        let leisure = database.categories().iter().find(|c| c.builtin == Some(BuiltinCategory::Leisure)).unwrap().id;
        for group in &groups.groups {
            database.add_rule(group.rule(leisure)).unwrap();
        }
        let after = Analysis::build(&database, date(4, 10));
        assert_eq!(after.uncategorised_groups(ReportScope::All, 10).unwrap(), UncategorisedGroups::default());
    }

    /// How many transactions a group's rule takes over: those it files
    /// under its category once saved.
    fn taken_over(database: &Database, group: &UncategorisedGroup) -> usize {
        let mut database = database.clone();
        let leisure = database.categories().iter().find(|c| c.builtin == Some(BuiltinCategory::Leisure)).unwrap().id;
        let id = database.add_rule(group.rule(leisure)).unwrap();
        let after = Analysis::build(&database, date(4, 10));
        database
            .transactions
            .iter()
            .filter(|tx| after.assignment(tx.id).is_some_and(|a| a.source == AssignmentSource::Rule(id)))
            .count()
    }

    #[test]
    fn a_group_counts_the_others_its_rule_would_take_over() {
        let mut database = database();
        let housing = database.categories().iter().find(|c| c.builtin == Some(BuiltinCategory::Housing)).unwrap().id;
        let landlord = "DE89 3704 0044 0532 0130 00";
        let paypal = "LU96ZZZ0000000000000000058";
        let with_iban = |iban: &str, purpose: &str, minor, day| Transaction {
            counterparty_iban: Some(iban.to_string()),
            purpose: purpose.to_string(),
            ..payment(GIRO, if iban == landlord { "Vermieter" } else { "Tennisclub" }, minor, day)
        };
        // Rent, filed by the user's rule on the purpose; one bill isn't.
        push(&mut database, with_iban(landlord, "Miete Maerz", -80_000, date(3, 1)));
        push(&mut database, with_iban(landlord, "Miete April", -80_000, date(4, 1)));
        push(&mut database, with_iban(landlord, "Abrechnung 2025", -20_000, date(3, 20)));
        // A choice of the user's never counts.
        push(&mut database, Transaction { category_id: Some(housing), ..with_iban(landlord, "", -5_000, date(3, 21)) });
        database
            .add_rule(CategoryRule {
                id: 0,
                category_id: housing,
                conditions: vec![RuleCondition::PurposeContains("Miete".to_string())],
                enabled: true,
            })
            .unwrap();
        // A more specific rule of the user's keeps its transactions.
        let club = "DE02 1203 0000 0000 2020 51";
        push(&mut database, with_iban(club, "Beitrag", -3_000, date(3, 2)));
        push(&mut database, with_iban(club, "Erstattung", 1_000, date(3, 3)));
        database
            .add_rule(CategoryRule {
                id: 0,
                category_id: housing,
                conditions: vec![
                    RuleCondition::CounterpartyIban(club.to_string()),
                    RuleCondition::Direction(Direction::Out),
                ],
                enabled: true,
            })
            .unwrap();
        // A name group whose name the mandate group's transactions share.
        push(
            &mut database,
            Transaction {
                creditor_id: Some(paypal.to_string()),
                mandate_reference: Some("M-SPOTIFY".to_string()),
                ..payment(GIRO, "PayPal Europe", -1_000, date(3, 4))
            },
        );
        push(&mut database, payment(GIRO, "PayPal Europe", -2_500, date(3, 5)));
        let analysis = Analysis::build(&database, date(4, 10));

        let groups = analysis.uncategorised_groups(ReportScope::All, 10).unwrap();

        let others: Vec<(&str, usize, usize)> =
            groups.groups.iter().map(|g| (g.name.as_str(), g.count, g.others)).collect();
        assert_eq!(
            others,
            [("Vermieter", 1, 2), ("PayPal Europe", 1, 1), ("PayPal Europe", 1, 0), ("Tennisclub", 1, 0)],
            "the name catches the mandate's; the IBAN the rent, not the more specific rule's"
        );
        for group in &groups.groups {
            assert_eq!(taken_over(&database, group), group.count + group.others, "{group:?}");
        }
    }
}
