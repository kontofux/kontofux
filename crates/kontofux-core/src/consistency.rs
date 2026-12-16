/* consistency.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Whether a database holds together: every id unique within its kind,
//! every counter of new ids above the ids in use, and every reference that
//! the deletions keep up to date pointing at something that exists (an
//! account's transactions, a deleted transaction's documents, a deleted
//! category's rules, …).
//!
//! For tests and the mutation tests, which assert a clean report after
//! every change, and for the log when a database or a backup is opened
//! (kinds and counts only, never names or amounts). Never fatal: Kontofux
//! copes with each of these, the report only tells that something wrote a
//! database it should not have.
//!
//! Not checked, on purpose: what keeps history (a transaction fetched
//! through a connection deleted since), and what the reports keep by
//! other keys than ids (recurring payments, scope periods).

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use crate::depot::PaymentLink;
use crate::reports::RuleCondition;
use crate::Database;

/// A kind of entity with its own ids (and its own counter, see
/// [`crate::IdCounters`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Entity {
    Group,
    Account,
    Transaction,
    Attachment,
    PaymentOrder,
    BankConnection,
    Category,
    CategoryRule,
    Budget,
    OtherAccount,
    Security,
    SecurityEntry,
    Contact,
}

/// A field that refers to another entity by its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reference {
    /// A transaction's account.
    TransactionAccount,
    /// A transaction's category.
    TransactionCategory,
    /// The account a transaction was moved from.
    TransactionOrigin,
    /// An account's reference account.
    AccountReference,
    /// The account of a link to the bank.
    LinkAccount,
    /// The connection of a link to the bank.
    LinkConnection,
    /// The account a document belongs to.
    AttachmentAccount,
    /// The transaction a document belongs to.
    AttachmentTransaction,
    /// A payment order's account.
    PaymentOrderAccount,
    /// The transaction a payment order was matched with.
    PaymentOrderMatch,
    /// A category's parent.
    CategoryParent,
    /// A rule's category.
    RuleCategory,
    /// The account a rule's condition names.
    RuleAccount,
    /// A budget's category.
    BudgetCategory,
    /// The account of a deleted booking that is kept from coming back.
    DismissedAccount,
    /// The account of a statement's record.
    StatementAccount,
    /// The account of a depot's settings.
    DepotSettingsAccount,
    /// A dividend's transaction.
    DividendTransaction,
    /// A dividend's security.
    DividendSecurity,
    /// A payment the user said pays for nothing in the depot.
    RejectedPayment,
    /// A depot snapshot's account.
    SnapshotAccount,
    /// A position's security in a depot snapshot.
    SnapshotSecurity,
    /// A security entry's depot account.
    SecurityEntryAccount,
    /// A security entry's security.
    SecurityEntrySecurity,
    /// The transaction that paid for a security entry.
    SecurityEntryPayment,
}

/// One way a database does not hold together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Inconsistency {
    /// Two entities of this kind share an id.
    DuplicateId(Entity),
    /// The counter of this kind's new ids is not above every id in use.
    CounterBehind(Entity),
    /// This field refers to an entity that does not exist.
    Dangling(Reference),
}

/// What [`Database::consistency_report`] found: how often each
/// inconsistency occurs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConsistencyReport {
    found: BTreeMap<Inconsistency, usize>,
}

impl ConsistencyReport {
    /// Whether nothing was found.
    pub fn is_clean(&self) -> bool {
        self.found.is_empty()
    }

    /// How often `inconsistency` occurs.
    pub fn count(&self, inconsistency: Inconsistency) -> usize {
        self.found.get(&inconsistency).copied().unwrap_or(0)
    }

    /// How many inconsistencies there are in all.
    pub fn total(&self) -> usize {
        self.found.values().sum()
    }

    /// Each inconsistency found, with how often it occurs.
    pub fn iter(&self) -> impl Iterator<Item = (Inconsistency, usize)> + '_ {
        self.found.iter().map(|(&inconsistency, &count)| (inconsistency, count))
    }

    fn add(&mut self, inconsistency: Inconsistency, count: usize) {
        if count > 0 {
            *self.found.entry(inconsistency).or_default() += count;
        }
    }
}

/// Kinds and counts only: safe to log.
impl fmt::Display for ConsistencyReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_clean() {
            return f.write_str("consistent");
        }
        for (i, (inconsistency, count)) in self.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{inconsistency:?} ×{count}")?;
        }
        Ok(())
    }
}

/// The ids of one kind in use, with how many of them were duplicates.
struct Ids {
    ids: HashSet<u64>,
    duplicates: usize,
}

impl Ids {
    fn of(ids: impl IntoIterator<Item = u64>) -> Self {
        let mut set = HashSet::new();
        let duplicates = ids.into_iter().filter(|&id| !set.insert(id)).count();
        Ids { ids: set, duplicates }
    }

    fn contains(&self, id: u64) -> bool {
        self.ids.contains(&id)
    }

    /// How many of `references` point at no id in use.
    fn missing(&self, references: impl IntoIterator<Item = u64>) -> usize {
        references.into_iter().filter(|&id| !self.contains(id)).count()
    }
}

impl Database {
    /// Checks that the database holds together (see the module
    /// documentation). One pass over each collection; for a long history
    /// some milliseconds.
    pub fn consistency_report(&self) -> ConsistencyReport {
        let mut report = ConsistencyReport::default();
        let accounts = Ids::of(self.accounts().map(|account| account.id));
        let transactions = Ids::of(self.transactions.iter().map(|tx| tx.id));
        let categories = Ids::of(self.categories.iter().map(|category| category.id));
        let connections = Ids::of(self.bank_connections.iter().map(|connection| connection.id));
        let securities = Ids::of(self.securities.iter().map(|security| security.id));
        let counters = self.next_ids;
        let kinds = [
            (Entity::Group, Ids::of(self.account_groups.iter().map(|group| group.id)), counters.group),
            (Entity::Attachment, Ids::of(self.attachments.iter().map(|a| a.id)), counters.attachment),
            (Entity::PaymentOrder, Ids::of(self.payment_orders.iter().map(|o| o.id())), counters.payment_order),
            (Entity::CategoryRule, Ids::of(self.category_rules.iter().map(|rule| rule.id)), counters.rule),
            (Entity::Budget, Ids::of(self.budgets.iter().map(|budget| budget.id)), counters.budget),
            (
                Entity::OtherAccount,
                Ids::of(self.report_settings.other_accounts.iter().map(|other| other.id)),
                counters.other_account,
            ),
            (Entity::SecurityEntry, Ids::of(self.security_entries.iter().map(|e| e.id)), counters.security_entry),
            (Entity::Contact, Ids::of(self.contacts.iter().map(|contact| contact.id)), counters.contact),
        ];
        let shared = [
            (Entity::Account, &accounts, counters.account),
            (Entity::Transaction, &transactions, counters.transaction),
            (Entity::Category, &categories, counters.category),
            (Entity::BankConnection, &connections, counters.bank_connection),
            (Entity::Security, &securities, counters.security),
        ];
        for (entity, ids, counter) in kinds.iter().map(|(entity, ids, counter)| (*entity, ids, *counter)).chain(shared)
        {
            report.add(Inconsistency::DuplicateId(entity), ids.duplicates);
            let behind = ids.ids.iter().max().is_some_and(|&max| counter <= max);
            report.add(Inconsistency::CounterBehind(entity), usize::from(behind));
        }

        let mut dangling = |reference, count| report.add(Inconsistency::Dangling(reference), count);
        dangling(Reference::TransactionAccount, accounts.missing(self.transactions.iter().map(|tx| tx.account_id)));
        dangling(
            Reference::TransactionCategory,
            categories.missing(self.transactions.iter().filter_map(|tx| tx.category_id)),
        );
        dangling(
            Reference::TransactionOrigin,
            accounts.missing(self.transactions.iter().filter_map(|tx| tx.provenance.origin_account_id)),
        );
        dangling(
            Reference::AccountReference,
            accounts.missing(self.accounts().filter_map(|account| account.reference_account_id())),
        );
        dangling(Reference::LinkAccount, accounts.missing(self.account_links.iter().map(|link| link.account_id)));
        dangling(
            Reference::LinkConnection,
            connections.missing(self.account_links.iter().map(|link| link.connection_id)),
        );
        dangling(
            Reference::AttachmentAccount,
            accounts.missing(self.attachments.iter().filter_map(|attachment| attachment.account_id)),
        );
        dangling(
            Reference::AttachmentTransaction,
            transactions.missing(self.attachments.iter().filter_map(|attachment| attachment.transaction_id)),
        );
        dangling(
            Reference::PaymentOrderAccount,
            accounts.missing(self.payment_orders.iter().map(|order| order.account_id())),
        );
        dangling(
            Reference::PaymentOrderMatch,
            transactions.missing(self.payment_orders.iter().filter_map(|order| order.matched_transaction_id())),
        );
        dangling(
            Reference::CategoryParent,
            categories.missing(self.categories.iter().filter_map(|category| category.parent_id)),
        );
        dangling(Reference::RuleCategory, categories.missing(self.category_rules.iter().map(|rule| rule.category_id)));
        dangling(
            Reference::RuleAccount,
            accounts.missing(self.category_rules.iter().flat_map(|rule| &rule.conditions).filter_map(|condition| {
                match condition {
                    RuleCondition::Account(id) => Some(*id),
                    _ => None,
                }
            })),
        );
        dangling(Reference::BudgetCategory, categories.missing(self.budgets.iter().map(|budget| budget.category_id)));
        dangling(
            Reference::DismissedAccount,
            accounts.missing(self.dismissed_bookings.iter().map(|dismissed| dismissed.account_id)),
        );
        dangling(
            Reference::StatementAccount,
            accounts.missing(self.statement_records.iter().map(|record| record.account_id)),
        );
        dangling(
            Reference::DepotSettingsAccount,
            accounts.missing(self.depot_settings.iter().map(|settings| settings.account_id)),
        );
        let dividends = || self.depot_settings.iter().flat_map(|settings| &settings.dividends);
        dangling(Reference::DividendTransaction, transactions.missing(dividends().map(|d| d.transaction_id)));
        dangling(Reference::DividendSecurity, securities.missing(dividends().map(|d| d.security_id)));
        dangling(
            Reference::RejectedPayment,
            transactions
                .missing(self.depot_settings.iter().flat_map(|settings| settings.rejected_payments.iter().copied())),
        );
        dangling(
            Reference::SnapshotAccount,
            accounts.missing(self.depot_snapshots.iter().map(|snapshot| snapshot.account_id)),
        );
        dangling(
            Reference::SnapshotSecurity,
            securities
                .missing(self.depot_snapshots.iter().flat_map(|snapshot| &snapshot.positions).map(|p| p.security_id)),
        );
        dangling(
            Reference::SecurityEntryAccount,
            accounts.missing(self.security_entries.iter().map(|entry| entry.account_id)),
        );
        dangling(
            Reference::SecurityEntrySecurity,
            securities.missing(self.security_entries.iter().map(|entry| entry.security_id)),
        );
        dangling(
            Reference::SecurityEntryPayment,
            transactions.missing(self.security_entries.iter().filter_map(|entry| match entry.payment {
                PaymentLink::Matched(id) | PaymentLink::Chosen(id) => Some(id),
                PaymentLink::Open | PaymentLink::Removed => None,
            })),
        );
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::tests::sample_database;
    use crate::test_util::DEMO_DAY;
    use crate::PaymentOrder;

    /// The format guard's sample of every field. Its payment orders were
    /// added by hand, past the counter it had then (fixed in the committed
    /// fixture file, so only here): every other part holds together.
    fn sample() -> Database {
        let mut database = sample_database();
        assert_eq!(database.consistency_report(), only(Inconsistency::CounterBehind(Entity::PaymentOrder), 1));
        database.next_ids.payment_order = database.payment_orders.iter().map(|order| order.id() + 1).max().unwrap();
        database
    }

    /// The sample of every field and the demo data hold together.
    #[test]
    fn the_sample_and_the_demo_data_are_consistent() {
        assert_eq!(sample().consistency_report(), ConsistencyReport::default());
        assert!(Database::seeded(DEMO_DAY).consistency_report().is_clean());
        assert!(Database::default().consistency_report().is_clean());
    }

    /// The sample with one change that breaks it, and what that must be
    /// reported as.
    fn reported(change: impl FnOnce(&mut Database)) -> ConsistencyReport {
        let mut database = sample();
        change(&mut database);
        database.consistency_report()
    }

    fn only(inconsistency: Inconsistency, count: usize) -> ConsistencyReport {
        let mut report = ConsistencyReport::default();
        report.add(inconsistency, count);
        report
    }

    const NOWHERE: u64 = 9_999;

    #[test]
    fn duplicate_ids_are_reported_per_kind() {
        let report = reported(|db| {
            let first = db.account_groups[0].accounts[0].clone();
            db.account_groups[0].accounts.push(first);
        });
        assert_eq!(report, only(Inconsistency::DuplicateId(Entity::Account), 1));

        let report = reported(|db| {
            let contact = db.contacts[0].clone();
            db.contacts.push(contact);
        });
        assert_eq!(report, only(Inconsistency::DuplicateId(Entity::Contact), 1));
    }

    #[test]
    fn a_counter_at_or_below_an_id_in_use_is_reported() {
        let in_use = |db: &Database| db.accounts().map(|account| account.id).max().unwrap();
        let report = reported(|db| db.next_ids.account = in_use(db));
        assert_eq!(report, only(Inconsistency::CounterBehind(Entity::Account), 1));
        assert!(reported(|db| db.next_ids.account = in_use(db) + 1).is_clean(), "one above is right");
        assert!(reported(|db| db.next_ids.account = u64::MAX).is_clean(), "far above too");
    }

    /// One case per reference: the change that makes it dangle.
    #[test]
    fn every_dangling_reference_is_reported_as_what_it_is() {
        type Change = fn(&mut Database);
        let cases: [(Reference, Change); 25] = [
            (Reference::TransactionAccount, |db| db.transactions.make_mut(0).account_id = NOWHERE),
            (Reference::TransactionCategory, |db| db.transactions.make_mut(0).category_id = Some(NOWHERE)),
            (Reference::TransactionOrigin, |db| {
                db.transactions.make_mut(0).provenance.origin_account_id = Some(NOWHERE)
            }),
            (Reference::AccountReference, |db| {
                let account = db.account_groups[0].accounts.first_mut().unwrap();
                account.reference = crate::model::ReferenceChoice::Account(NOWHERE);
            }),
            (Reference::LinkAccount, |db| db.account_links[0].account_id = NOWHERE),
            (Reference::LinkConnection, |db| db.account_links[0].connection_id = NOWHERE),
            (Reference::AttachmentAccount, |db| {
                let attachment = db.attachments.iter_mut().find(|a| a.account_id.is_some()).unwrap();
                attachment.account_id = Some(NOWHERE);
            }),
            (Reference::AttachmentTransaction, |db| {
                let attachment = db.attachments.iter_mut().find(|a| a.transaction_id.is_some()).unwrap();
                attachment.transaction_id = Some(NOWHERE);
            }),
            (Reference::PaymentOrderAccount, |db| db.payment_orders[0].set_account_for_tests(NOWHERE)),
            (Reference::PaymentOrderMatch, |db| db.payment_orders[0].set_matched_for_tests(Some(NOWHERE))),
            (Reference::CategoryParent, |db| {
                db.categories.iter_mut().find(|c| c.parent_id.is_some()).unwrap().parent_id = Some(NOWHERE)
            }),
            (Reference::RuleCategory, |db| db.category_rules[0].category_id = NOWHERE),
            (Reference::RuleAccount, |db| db.category_rules[0].conditions.push(RuleCondition::Account(NOWHERE))),
            (Reference::BudgetCategory, |db| db.budgets[0].category_id = NOWHERE),
            (Reference::DismissedAccount, |db| db.dismissed_bookings[0].account_id = NOWHERE),
            (Reference::StatementAccount, |db| db.statement_records[0].account_id = NOWHERE),
            (Reference::DepotSettingsAccount, |db| db.depot_settings[0].account_id = NOWHERE),
            (Reference::DividendTransaction, |db| db.depot_settings[0].dividends[0].transaction_id = NOWHERE),
            (Reference::DividendSecurity, |db| db.depot_settings[0].dividends[0].security_id = NOWHERE),
            (Reference::RejectedPayment, |db| db.depot_settings[0].rejected_payments.push(NOWHERE)),
            (Reference::SnapshotAccount, |db| db.depot_snapshots[0].account_id = NOWHERE),
            (Reference::SnapshotSecurity, |db| db.depot_snapshots[0].positions[0].security_id = NOWHERE),
            (Reference::SecurityEntryAccount, |db| db.security_entries[0].account_id = NOWHERE),
            (Reference::SecurityEntrySecurity, |db| db.security_entries[0].security_id = NOWHERE),
            (Reference::SecurityEntryPayment, |db| db.security_entries[0].payment = PaymentLink::Chosen(NOWHERE)),
        ];
        for (reference, change) in cases {
            assert_eq!(reported(change), only(Inconsistency::Dangling(reference), 1), "{reference:?}");
        }
    }

    /// The deletions keep up every reference the report checks: each one
    /// applied to the sample (which refers to everything) leaves it clean.
    #[test]
    fn deletions_leave_the_database_consistent() {
        let mut database = sample();
        let referenced = |db: &Database| {
            let ids = [
                db.attachments.iter().filter_map(|a| a.transaction_id).next(),
                db.payment_orders.iter().filter_map(PaymentOrder::matched_transaction_id).next(),
                db.depot_settings.iter().flat_map(|s| &s.dividends).map(|d| d.transaction_id).next(),
                db.security_entries.iter().find_map(|entry| entry.payment.transaction()),
            ];
            ids.into_iter().flatten().collect::<Vec<_>>()
        };
        for id in referenced(&database) {
            database.remove_transaction(id).unwrap();
            assert_eq!(database.consistency_report(), ConsistencyReport::default(), "transaction {id}");
        }
        let parent = database.categories.iter().find_map(|category| category.parent_id).unwrap();
        database.delete_category(parent, None).unwrap();
        assert_eq!(database.consistency_report(), ConsistencyReport::default(), "category {parent}");
        let connection = database.account_links[0].connection_id;
        database.remove_bank_connection(connection).unwrap();
        assert_eq!(database.consistency_report(), ConsistencyReport::default(), "connection {connection}");
        let accounts: Vec<u64> = database.accounts().map(|account| account.id).collect();
        for id in accounts {
            database.remove_account(id);
            assert_eq!(database.consistency_report(), ConsistencyReport::default(), "account {id}");
        }
    }

    #[test]
    fn the_report_logs_kinds_and_counts_only() {
        let mut report = only(Inconsistency::Dangling(Reference::TransactionAccount), 3);
        report.add(Inconsistency::DuplicateId(Entity::Account), 1);

        assert_eq!(report.to_string(), "DuplicateId(Account) ×1, Dangling(TransactionAccount) ×3");
        assert_eq!(report.total(), 4);
        assert_eq!(ConsistencyReport::default().to_string(), "consistent");
    }
}
