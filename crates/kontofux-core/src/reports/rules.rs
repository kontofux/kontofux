/* rules.rs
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

// Categorisation: which category a transaction counts under. The first
// that applies:
//
// 1. the user's own choice (`Transaction::category_id`, if that category
//    still exists);
// 2. a transfer between the user's own accounts (see `reports::transfers`)
//    -> "Own Accounts";
// 3. the user's enabled rules, the most specific first (identifiers weigh
//    more than texts, texts more than direction, amount or account), the
//    newer rule on a tie;
// 4. the built-in rules not switched off whose category still exists;
// 5. none.
//
// Results are computed, never stored, so past and future transactions
// always agree with the current rules.
//
// `Categoriser::new` compiles the rules once: identifiers into hash maps,
// every text into one Aho-Corasick automaton. Each rule is indexed under
// one identifying condition (every rule has one), so a transaction only
// meets the rules whose key it contains, and categorising costs
// O(text length) whatever the number of rules. Candidates are then checked
// against all their conditions in rank order.

use std::collections::{HashMap, HashSet};

use aho_corasick::{AhoCorasick, MatchKind};

use super::builtin::{builtin_rules, BuiltinMatcher};
use super::model::{BuiltinCategory, CategoryRule, Direction, RuleCondition};
use super::text::{
    is_valid_creditor_id, is_whole_words, normalize_capped, normalize_identifier, normalize_text,
    MAX_TRANSACTION_TEXT_LEN,
};
use super::transfers::{transfer_of, OwnIbans, Transfer};
use super::{MAX_CONDITIONS, MAX_RULES, MAX_RULE_TEXT_CHARS, MIN_RULE_TEXT_CHARS};
use crate::sepa::{normalize_iban, validate_any_iban};
use crate::{AccountType, Currency, Database, Transaction};

/// The category a transaction counts under, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Assignment {
    /// `None` when nothing applies, or the category that would apply was
    /// deleted (an own transfer without an "Own Accounts" category).
    pub category_id: Option<u64>,
    pub source: AssignmentSource,
    /// It moved money between the user's own accounts: reports count it
    /// as such whatever its category.
    pub transfer: Option<Transfer>,
}

/// Why a transaction has its [`Assignment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignmentSource {
    /// The user chose the category.
    Manual {
        /// What the rules would give without the user's choice (what
        /// "Automatic" goes back to).
        automatic: Option<u64>,
    },
    /// Money moved between two of the user's accounts (see
    /// [`Assignment::transfer`]).
    OwnTransfer,
    /// The user's rule with this id.
    Rule(u64),
    /// The built-in rule with this id (see [`builtin_rules`]).
    Builtin(&'static str),
    /// Its text speaks of a purchase or sale of securities and there is a
    /// securities account: "Savings & Investments" (only `Analysis` looks
    /// for this).
    SecuritiesTrade,
    /// Nothing applies.
    Uncategorised,
}

/// Compiled categorisation rules of one database state (see the module
/// documentation). Holds no reference to the database.
#[derive(Debug)]
pub struct Categoriser {
    categories: HashSet<u64>,
    own_ibans: OwnIbans,
    own_accounts_category: Option<u64>,
    rules: RuleSet,
}

impl Categoriser {
    /// Compiles `database`'s categories, rules and report settings.
    pub fn new(database: &Database) -> Self {
        let categories: HashSet<u64> = database.categories.iter().map(|c| c.id).collect();
        let builtin_targets = builtin_targets(database);

        let user_rules = database
            .category_rules
            .iter()
            .filter(|rule| rule.enabled && categories.contains(&rule.category_id))
            .take(MAX_RULES)
            .filter_map(|rule| {
                let conditions = compile_user_conditions(&rule.conditions)?;
                Some(PendingRule { category_id: rule.category_id, source: RuleSource::User(rule.id), conditions })
            })
            .collect::<Vec<_>>();

        let disabled: HashSet<&str> =
            database.report_settings.disabled_builtin_rules.iter().map(String::as_str).collect();
        let has_credit_card = database.accounts().any(|account| account.account_type == AccountType::CreditCard);
        let builtins = builtin_rules().iter().enumerate().filter_map(|(index, rule)| {
            let category_id = *builtin_targets.get(&rule.target)?;
            if disabled.contains(rule.id)
                || (matches!(rule.matcher, BuiltinMatcher::CardStatement(_)) && !has_credit_card)
            {
                return None;
            }
            Some(PendingRule {
                category_id,
                source: RuleSource::Builtin { id: rule.id, index },
                conditions: compile_builtin(rule.matcher, rule.direction),
            })
        });

        Categoriser {
            categories,
            own_ibans: OwnIbans::new(database),
            own_accounts_category: builtin_targets.get(&BuiltinCategory::OwnAccounts).copied(),
            rules: RuleSet::compile(user_rules.into_iter().chain(builtins)),
        }
    }

    /// Which category `tx` counts under (see the module documentation),
    /// and whether it is a transfer by the user's mark or its counterparty
    /// IBAN (pair matching needs all transactions: see `Analysis`).
    pub fn categorise(&self, tx: &Transaction) -> Assignment {
        let transfer = transfer_of(tx, &self.own_ibans);
        let automatic = self.automatic(tx, transfer.is_some());
        let assignment = match tx.category_id.filter(|id| self.categories.contains(id)) {
            Some(id) => Assignment {
                category_id: Some(id),
                source: AssignmentSource::Manual { automatic: automatic.0 },
                transfer: None,
            },
            None => Assignment { category_id: automatic.0, source: automatic.1, transfer: None },
        };
        Assignment { transfer, ..assignment }
    }

    /// `assignment` for a transaction found to be `transfer` later (by
    /// pair matching): "Own Accounts" unless the user chose a category.
    pub(super) fn as_transfer(&self, assignment: Assignment, transfer: Transfer) -> Assignment {
        let own = (self.own_accounts_category, AssignmentSource::OwnTransfer);
        match assignment.source {
            AssignmentSource::Manual { .. } => Assignment {
                source: AssignmentSource::Manual { automatic: own.0 },
                transfer: Some(transfer),
                ..assignment
            },
            _ => Assignment { category_id: own.0, source: own.1, transfer: Some(transfer) },
        }
    }

    /// The IBANs of the user's accounts.
    pub(super) fn own_ibans(&self) -> &OwnIbans {
        &self.own_ibans
    }

    /// What `tx` counts under without the user's choice of category.
    fn automatic(&self, tx: &Transaction, transfer: bool) -> (Option<u64>, AssignmentSource) {
        if transfer {
            return (self.own_accounts_category, AssignmentSource::OwnTransfer);
        }
        match self.rules.first_match(&TransactionView::new(tx, &self.rules)) {
            Some(rule) => (
                Some(rule.category_id),
                match rule.source {
                    RuleSource::User(id) => AssignmentSource::Rule(id),
                    RuleSource::Builtin { id, .. } => AssignmentSource::Builtin(id),
                },
            ),
            None => (None, AssignmentSource::Uncategorised),
        }
    }
}

impl Database {
    /// How many transactions without a choice of the user's (and that
    /// aren't own transfers by mark or IBAN) `rule` would match, for previewing a rule
    /// before saving it. Its category, id and switch don't matter; a rule
    /// without an identifying condition matches nothing.
    pub fn matching_count(&self, rule: &CategoryRule) -> usize {
        let Some(conditions) = compile_user_conditions(&rule.conditions) else {
            return 0;
        };
        let rules = RuleSet::compile(std::iter::once(PendingRule {
            category_id: rule.category_id,
            source: RuleSource::User(rule.id),
            conditions,
        }));
        let categories: HashSet<u64> = self.categories.iter().map(|c| c.id).collect();
        let own_ibans = OwnIbans::new(self);
        self.transactions
            .iter()
            .filter(|tx| !tx.category_id.is_some_and(|id| categories.contains(&id)))
            .filter(|tx| transfer_of(tx, &own_ibans).is_none())
            .filter(|tx| rules.first_match(&TransactionView::new(tx, &rules)).is_some())
            .count()
    }
}

/// A rule the user could save after choosing `category_id` for `tx` by
/// hand ("Always…"), keyed on the strongest identifier `tx` has: creditor
/// id and mandate together (a payment service shares one creditor id
/// among all its users, so the mandate is needed), else the counterparty
/// IBAN, else the counterparty's name. `None` if it has none of them. The
/// rule has id 0 and is enabled; it passes `Database::add_rule`'s checks.
pub fn suggest_rule(tx: &Transaction, category_id: u64) -> Option<CategoryRule> {
    let rule = |conditions| Some(CategoryRule { id: 0, category_id, conditions, enabled: true });
    let creditor = tx.creditor_id.as_deref().map(normalize_identifier).filter(|id| is_valid_creditor_id(id));
    let mandate =
        tx.mandate_reference.as_deref().map(normalize_identifier).filter(|m| super::edit::is_valid_mandate(m));
    if let (Some(creditor), Some(mandate)) = (creditor, mandate) {
        return rule(vec![RuleCondition::CreditorId(creditor), RuleCondition::MandateReference(mandate)]);
    }
    if let Some(iban) = tx.counterparty_iban.as_deref().and_then(|iban| validate_any_iban(iban).ok()) {
        return rule(vec![RuleCondition::CounterpartyIban(iban)]);
    }
    let name = tx.counterparty.trim();
    let normalized_chars = normalize_text(name).chars().count();
    if (MIN_RULE_TEXT_CHARS..=MAX_RULE_TEXT_CHARS).contains(&normalized_chars)
        && name.chars().count() <= MAX_RULE_TEXT_CHARS
    {
        return rule(vec![RuleCondition::CounterpartyIs(name.to_string())]);
    }
    None
}

/// What a rule [`suggest_rule`] builds matches transactions on: equal for
/// two such rules exactly when they match the same transactions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum RuleKey {
    Mandate { creditor: String, mandate: String },
    Iban(String),
    Counterparty(String),
}

impl RuleKey {
    /// The key of a rule with `conditions` as [`suggest_rule`] builds them;
    /// `None` for other conditions.
    pub(super) fn of_rule(conditions: &[RuleCondition]) -> Option<RuleKey> {
        Some(match conditions {
            [RuleCondition::CreditorId(creditor), RuleCondition::MandateReference(mandate)] => {
                RuleKey::Mandate { creditor: normalize_identifier(creditor), mandate: normalize_identifier(mandate) }
            }
            [RuleCondition::CounterpartyIban(iban)] => RuleKey::Iban(normalize_iban(iban)),
            [RuleCondition::CounterpartyIs(name)] => RuleKey::Counterparty(normalize_text(name)),
            _ => return None,
        })
    }

    /// Every key on which such a rule would match `tx`, normalised as
    /// rules see transactions.
    pub(super) fn of_transaction(tx: &Transaction) -> Vec<RuleKey> {
        let mut keys = Vec::with_capacity(3);
        if let (Some(creditor), Some(mandate)) = (&tx.creditor_id, &tx.mandate_reference) {
            let (creditor, mandate) = (normalize_identifier(creditor), normalize_identifier(mandate));
            if !creditor.is_empty() && !mandate.is_empty() {
                keys.push(RuleKey::Mandate { creditor, mandate });
            }
        }
        if let Some(iban) = tx.counterparty_iban.as_deref().map(normalize_iban).filter(|iban| !iban.is_empty()) {
            keys.push(RuleKey::Iban(iban));
        }
        let name = normalize_capped(&tx.counterparty, MAX_TRANSACTION_TEXT_LEN);
        if !name.is_empty() {
            keys.push(RuleKey::Counterparty(name));
        }
        keys
    }

    /// How specific a rule on this key is (see [`user_rule_specificity`]).
    pub(super) fn specificity(&self) -> u32 {
        let weight = |condition: Condition| condition.weight();
        match self {
            RuleKey::Mandate { .. } => {
                weight(Condition::CreditorId(String::new())) + weight(Condition::Mandate(String::new()))
            }
            RuleKey::Iban(_) => weight(Condition::Iban(String::new())),
            RuleKey::Counterparty(_) => weight(Condition::CounterpartyIs(String::new())),
        }
    }
}

/// How specific a user rule with `conditions` is: among user rules the
/// more specific one applies, the newer one on a tie. 0 for a rule that
/// never applies.
pub(super) fn user_rule_specificity(conditions: &[RuleCondition]) -> u32 {
    compile_user_conditions(conditions).map_or(0, |conditions| conditions.iter().map(Condition::weight).sum())
}

/// The category with each built-in key (the first, should a file hold
/// several).
fn builtin_targets(database: &Database) -> HashMap<BuiltinCategory, u64> {
    let mut targets = HashMap::new();
    for category in &database.categories {
        if let Some(key) = category.builtin {
            targets.entry(key).or_insert(category.id);
        }
    }
    targets
}

/// Which text fields a "contains" condition looks in (bit set).
type Fields = u8;
const COUNTERPARTY: Fields = 1;
const PURPOSE: Fields = 2;
const BOOKING_TEXT: Fields = 4;

/// A condition ready to be checked: identifiers and texts normalised.
#[derive(Debug)]
enum Condition {
    Iban(String),
    CreditorId(String),
    Mandate(String),
    TransactionCode(String),
    PurposeCode(String),
    CounterpartyIs(String),
    Contains { text: String, fields: Fields },
    Direction(Direction),
    AmountBetween { min: i64, max: i64, currency: Currency },
    Account(u64),
}

impl Condition {
    /// How much the condition narrows a rule down (see the module
    /// documentation).
    fn weight(&self) -> u32 {
        match self {
            Condition::Iban(_) | Condition::CreditorId(_) | Condition::Mandate(_) => 100,
            Condition::CounterpartyIs(_) => 50,
            Condition::TransactionCode(_) | Condition::PurposeCode(_) | Condition::Contains { .. } => 20,
            Condition::Direction(_) | Condition::AmountBetween { .. } | Condition::Account(_) => 10,
        }
    }

    fn is_identifying(&self) -> bool {
        !matches!(self, Condition::Direction(_) | Condition::AmountBetween { .. } | Condition::Account(_))
    }
}

/// A user rule's conditions, normalised; `None` for a rule that can't be
/// indexed or is out of bounds (a file the mutators didn't write): it
/// never applies.
fn compile_user_conditions(conditions: &[RuleCondition]) -> Option<Vec<Condition>> {
    if conditions.len() > MAX_CONDITIONS {
        return None;
    }
    let text = |text: &str, fields| {
        let text = normalize_text(text);
        (MIN_RULE_TEXT_CHARS..=MAX_RULE_TEXT_CHARS)
            .contains(&text.chars().count())
            .then_some(Condition::Contains { text, fields })
    };
    let compiled = conditions
        .iter()
        .map(|condition| {
            Some(match condition {
                RuleCondition::CounterpartyIban(iban) => Condition::Iban(normalize_iban(iban)),
                RuleCondition::CreditorId(id) => Condition::CreditorId(normalize_identifier(id)),
                RuleCondition::MandateReference(mandate) => Condition::Mandate(normalize_identifier(mandate)),
                RuleCondition::TransactionCode(code) => Condition::TransactionCode(normalize_identifier(code)),
                RuleCondition::CounterpartyIs(name) => {
                    let name = normalize_text(name);
                    if !(MIN_RULE_TEXT_CHARS..=MAX_RULE_TEXT_CHARS).contains(&name.chars().count()) {
                        return None;
                    }
                    Condition::CounterpartyIs(name)
                }
                RuleCondition::CounterpartyContains(needle) => text(needle, COUNTERPARTY)?,
                RuleCondition::PurposeContains(needle) => text(needle, PURPOSE)?,
                RuleCondition::TextContains(needle) => text(needle, COUNTERPARTY | PURPOSE | BOOKING_TEXT)?,
                RuleCondition::Direction(direction) => Condition::Direction(*direction),
                RuleCondition::AmountBetween { min, max } => {
                    if min.currency() != max.currency() {
                        return None;
                    }
                    Condition::AmountBetween { min: min.minor(), max: max.minor(), currency: min.currency() }
                }
                RuleCondition::Account(id) => Condition::Account(*id),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    compiled.iter().any(Condition::is_identifying).then_some(compiled)
}

fn compile_builtin(matcher: BuiltinMatcher, direction: Option<Direction>) -> Vec<Condition> {
    let contains = |needle, fields| Condition::Contains { text: normalize_text(needle), fields };
    let mut conditions = vec![match matcher {
        BuiltinMatcher::Text(needle) => contains(needle, COUNTERPARTY | PURPOSE),
        BuiltinMatcher::Counterparty(needle) => contains(needle, COUNTERPARTY),
        BuiltinMatcher::CounterpartyIs(name) => Condition::CounterpartyIs(normalize_text(name)),
        BuiltinMatcher::BookingText(needle) => contains(needle, PURPOSE | BOOKING_TEXT),
        BuiltinMatcher::CardStatement(needle) => contains(needle, COUNTERPARTY | PURPOSE | BOOKING_TEXT),
        BuiltinMatcher::TransactionCode(code) => Condition::TransactionCode(code.to_string()),
        BuiltinMatcher::PurposeCode(code) => Condition::PurposeCode(code.to_string()),
    }];
    conditions.extend(direction.map(Condition::Direction));
    conditions
}

#[derive(Debug, Clone, Copy)]
enum RuleSource {
    User(u64),
    /// `index` in the built-in table, the last tie-breaker.
    Builtin {
        id: &'static str,
        index: usize,
    },
}

struct PendingRule {
    category_id: u64,
    source: RuleSource,
    conditions: Vec<Condition>,
}

/// A rule's conditions as checked against a transaction; texts refer to
/// patterns of the [`RuleSet`]'s automaton.
#[derive(Debug)]
struct CompiledRule {
    category_id: u64,
    source: RuleSource,
    checks: Vec<Check>,
}

#[derive(Debug)]
enum Check {
    Condition(Condition),
    /// A "contains" condition: pattern `pattern` found in one of `fields`.
    Pattern {
        pattern: u32,
        fields: Fields,
    },
}

/// Rules in rank order (index 0 wins), indexed by one identifying
/// condition each.
#[derive(Debug, Default)]
struct RuleSet {
    rules: Vec<CompiledRule>,
    by_iban: HashMap<String, Vec<u32>>,
    by_creditor: HashMap<String, Vec<u32>>,
    by_mandate: HashMap<String, Vec<u32>>,
    by_code: HashMap<String, Vec<u32>>,
    by_purpose_code: HashMap<String, Vec<u32>>,
    by_counterparty: HashMap<String, Vec<u32>>,
    /// Per automaton pattern: the rules indexed under it, with the fields
    /// it must be found in.
    by_pattern: Vec<Vec<(Fields, u32)>>,
    /// Over every text of every rule; `None` without texts.
    automaton: Option<AhoCorasick>,
}

impl RuleSet {
    fn compile(pending: impl Iterator<Item = PendingRule>) -> Self {
        let mut pending: Vec<PendingRule> = pending.collect();
        // User rules first (more specific, then newer), then built-ins
        // (more specific, then longer texts, then table order).
        pending.sort_by_cached_key(|rule| {
            let specificity = rule.conditions.iter().map(Condition::weight).sum::<u32>();
            match rule.source {
                RuleSource::User(id) => (0, std::cmp::Reverse(specificity), std::cmp::Reverse(id), 0, 0),
                RuleSource::Builtin { index, .. } => {
                    let text_len = rule
                        .conditions
                        .iter()
                        .map(|c| if let Condition::Contains { text, .. } = c { text.len() } else { 0 })
                        .sum::<usize>();
                    (1, std::cmp::Reverse(specificity), std::cmp::Reverse(0), usize::MAX - text_len, index)
                }
            }
        });

        let mut set = RuleSet::default();
        let mut patterns: Vec<String> = Vec::new();
        let mut pattern_ids: HashMap<String, u32> = HashMap::new();
        for (rank, rule) in pending.into_iter().enumerate() {
            let Ok(rank) = u32::try_from(rank) else { break };
            let checks: Vec<Check> = rule
                .conditions
                .into_iter()
                .map(|condition| match condition {
                    Condition::Contains { text, fields } => {
                        let next = u32::try_from(patterns.len()).unwrap_or(u32::MAX);
                        let pattern = *pattern_ids.entry(text.clone()).or_insert_with(|| {
                            patterns.push(text);
                            next
                        });
                        Check::Pattern { pattern, fields }
                    }
                    other => Check::Condition(other),
                })
                .collect();
            set.index(rank, &checks, &patterns);
            set.rules.push(CompiledRule { category_id: rule.category_id, source: rule.source, checks });
        }
        set.by_pattern.resize(patterns.len(), Vec::new());
        for (rank, rule) in set.rules.iter().enumerate() {
            if let Some(Check::Pattern { pattern, fields }) = primary(&rule.checks, &patterns) {
                set.by_pattern[*pattern as usize].push((*fields, rank as u32));
            }
        }
        // Can't fail for the bounded number and length of texts compiled
        // here; should it, text conditions simply never match.
        set.automaton = (!patterns.is_empty())
            .then(|| AhoCorasick::builder().match_kind(MatchKind::Standard).build(&patterns).ok())
            .flatten();
        set
    }

    /// Indexes rule `rank` under its primary condition, unless that is a
    /// text (indexed once all patterns are known).
    fn index(&mut self, rank: u32, checks: &[Check], patterns: &[String]) {
        let map = match primary(checks, patterns) {
            Some(Check::Condition(Condition::Iban(key))) => (&mut self.by_iban, key),
            Some(Check::Condition(Condition::CreditorId(key))) => (&mut self.by_creditor, key),
            Some(Check::Condition(Condition::Mandate(key))) => (&mut self.by_mandate, key),
            Some(Check::Condition(Condition::TransactionCode(key))) => (&mut self.by_code, key),
            Some(Check::Condition(Condition::PurposeCode(key))) => (&mut self.by_purpose_code, key),
            Some(Check::Condition(Condition::CounterpartyIs(key))) => (&mut self.by_counterparty, key),
            _ => return,
        };
        map.0.entry(map.1.clone()).or_default().push(rank);
    }

    /// The best-ranked rule all of whose conditions `tx` meets.
    fn first_match(&self, tx: &TransactionView<'_>) -> Option<&CompiledRule> {
        let mut candidates: Vec<u32> = Vec::new();
        let mut add = |map: &HashMap<String, Vec<u32>>, key: Option<&str>| {
            if let Some(ranks) = key.and_then(|key| map.get(key)) {
                candidates.extend_from_slice(ranks);
            }
        };
        add(&self.by_iban, tx.iban.as_deref());
        add(&self.by_creditor, tx.creditor.as_deref());
        add(&self.by_mandate, tx.mandate.as_deref());
        add(&self.by_code, tx.code.as_deref());
        add(&self.by_purpose_code, tx.purpose_code.as_deref());
        add(&self.by_counterparty, Some(&tx.counterparty));
        for &(pattern, found_in) in &tx.found {
            for &(fields, rank) in &self.by_pattern[pattern as usize] {
                if fields & found_in != 0 {
                    candidates.push(rank);
                }
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        candidates.into_iter().map(|rank| &self.rules[rank as usize]).find(|rule| tx.meets(rule))
    }
}

/// The condition a rule is indexed under: its most selective identifying
/// one (the heaviest, the longest text among texts).
fn primary<'a>(checks: &'a [Check], patterns: &[String]) -> Option<&'a Check> {
    checks
        .iter()
        .filter(|check| match check {
            Check::Condition(condition) => condition.is_identifying(),
            Check::Pattern { .. } => true,
        })
        .max_by_key(|check| match check {
            Check::Condition(condition) => (condition.weight(), 0),
            Check::Pattern { pattern, .. } => (20, patterns.get(*pattern as usize).map_or(0, String::len)),
        })
}

/// What rules look at in one transaction, normalised.
struct TransactionView<'a> {
    tx: &'a Transaction,
    iban: Option<String>,
    creditor: Option<String>,
    mandate: Option<String>,
    code: Option<String>,
    purpose_code: Option<String>,
    counterparty: String,
    /// (pattern, field) pairs found as whole words, without duplicates.
    found: Vec<(u32, Fields)>,
}

impl<'a> TransactionView<'a> {
    fn new(tx: &'a Transaction, rules: &RuleSet) -> Self {
        let identifier = |value: &Option<String>| value.as_deref().map(normalize_identifier);
        let counterparty = normalize_capped(&tx.counterparty, MAX_TRANSACTION_TEXT_LEN);
        let mut found = Vec::new();
        if let Some(automaton) = &rules.automaton {
            let mut scan = |text: &str, field: Fields| {
                for hit in automaton.find_overlapping_iter(text) {
                    if is_whole_words(text.as_bytes(), hit.start(), hit.end()) {
                        found.push((hit.pattern().as_u32(), field));
                    }
                }
            };
            scan(&counterparty, COUNTERPARTY);
            scan(&normalize_capped(&tx.purpose, MAX_TRANSACTION_TEXT_LEN), PURPOSE);
            if let Some(booking_text) = &tx.booking_text {
                scan(&normalize_capped(booking_text, MAX_TRANSACTION_TEXT_LEN), BOOKING_TEXT);
            }
            found.sort_unstable();
            found.dedup();
        }
        TransactionView {
            tx,
            iban: tx.counterparty_iban.as_deref().map(normalize_iban),
            creditor: identifier(&tx.creditor_id),
            mandate: identifier(&tx.mandate_reference),
            code: identifier(&tx.transaction_code),
            purpose_code: identifier(&tx.purpose_code),
            counterparty,
            found,
        }
    }

    fn meets(&self, rule: &CompiledRule) -> bool {
        rule.checks.iter().all(|check| match check {
            Check::Pattern { pattern, fields } => {
                self.found.iter().any(|(found, field)| found == pattern && field & fields != 0)
            }
            Check::Condition(condition) => self.meets_condition(condition),
        })
    }

    fn meets_condition(&self, condition: &Condition) -> bool {
        let amount = self.tx.amount;
        match condition {
            Condition::Iban(iban) => self.iban.as_ref() == Some(iban),
            Condition::CreditorId(id) => self.creditor.as_ref() == Some(id),
            Condition::Mandate(mandate) => self.mandate.as_ref() == Some(mandate),
            Condition::TransactionCode(code) => self.code.as_ref() == Some(code),
            Condition::PurposeCode(code) => self.purpose_code.as_ref() == Some(code),
            Condition::CounterpartyIs(name) => self.counterparty == *name,
            // Found through the automaton (see `Check::Pattern`).
            Condition::Contains { .. } => false,
            Condition::Direction(Direction::In) => amount.minor() > 0,
            Condition::Direction(Direction::Out) => amount.minor() < 0,
            Condition::AmountBetween { min, max, currency } => {
                let magnitude = amount.minor().unsigned_abs();
                amount.currency() == *currency
                    && i128::from(magnitude) >= i128::from(*min)
                    && i128::from(magnitude) <= i128::from(*max)
            }
            Condition::Account(id) => self.tx.account_id == *id,
        }
    }
}

#[cfg(test)]
mod tests;
