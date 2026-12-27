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
use crate::held_orders::HeldOrders;
use crate::import::ProfileUsed;
use crate::reports::RuleCondition;
use crate::{AccountType, Database, IdCounters, PaymentOrder};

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
    ImportBatch,
    ImportProfile,
}

impl Entity {
    const ALL: [Entity; 15] = [
        Entity::Group,
        Entity::Account,
        Entity::Transaction,
        Entity::Attachment,
        Entity::PaymentOrder,
        Entity::BankConnection,
        Entity::Category,
        Entity::CategoryRule,
        Entity::Budget,
        Entity::OtherAccount,
        Entity::Security,
        Entity::SecurityEntry,
        Entity::Contact,
        Entity::ImportBatch,
        Entity::ImportProfile,
    ];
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
    /// The account an account is a copy of.
    AccountSameAs,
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
    /// An account an import's record names.
    ImportBatchAccount,
    /// The account an import profile preselects.
    ImportProfileAccount,
    /// The account of a list of the orders a bank holds.
    HeldOrdersAccount,
    /// The connection such a list was read through.
    HeldOrdersConnection,
    /// The connection of an order given to a login.
    OrderConnection,
    /// The transaction a payment of a collective order was matched with.
    CollectiveMatch,
    /// The transaction of a direct debit an order returned.
    ReturnedDebit,
    /// A payment the user said doesn't continue a recurring one.
    RejectedContinuation,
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
    /// An account is recorded as a copy of itself or of another copy.
    SameAsChain,
    /// Two lists of the same kind of orders for one account: only the first
    /// is used.
    DuplicateHeldOrders,
    /// An account that is no credit card has settings for paying its bill.
    CardPaymentOnOtherType,
    /// Those settings name a day no month has: treated as not set.
    CardPaymentDay,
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

/// `entity`'s counter in `counters`.
fn counter_mut(counters: &mut IdCounters, entity: Entity) -> &mut u64 {
    match entity {
        Entity::Group => &mut counters.group,
        Entity::Account => &mut counters.account,
        Entity::Transaction => &mut counters.transaction,
        Entity::Attachment => &mut counters.attachment,
        Entity::PaymentOrder => &mut counters.payment_order,
        Entity::BankConnection => &mut counters.bank_connection,
        Entity::Category => &mut counters.category,
        Entity::CategoryRule => &mut counters.rule,
        Entity::Budget => &mut counters.budget,
        Entity::OtherAccount => &mut counters.other_account,
        Entity::Security => &mut counters.security,
        Entity::SecurityEntry => &mut counters.security_entry,
        Entity::Contact => &mut counters.contact,
        Entity::ImportBatch => &mut counters.import_batch,
        Entity::ImportProfile => &mut counters.import_profile,
    }
}

fn counter(mut counters: IdCounters, entity: Entity) -> u64 {
    *counter_mut(&mut counters, entity)
}

/// Whether `counter` would not hand out an id above `max_in_use`.
fn is_behind(counter: u64, max_in_use: Option<u64>) -> bool {
    max_in_use.is_some_and(|max| counter <= max)
}

impl Database {
    /// The ids of `entity` in use.
    fn ids_of(&self, entity: Entity) -> Box<dyn Iterator<Item = u64> + '_> {
        match entity {
            Entity::Group => Box::new(self.account_groups.iter().map(|group| group.id)),
            Entity::Account => Box::new(self.accounts().map(|account| account.id)),
            Entity::Transaction => Box::new(self.transactions.iter().map(|tx| tx.id)),
            Entity::Attachment => Box::new(self.attachments.iter().map(|attachment| attachment.id)),
            Entity::PaymentOrder => Box::new(self.payment_orders.iter().map(|order| order.id())),
            Entity::BankConnection => Box::new(self.bank_connections.iter().map(|connection| connection.id)),
            Entity::Category => Box::new(self.categories.iter().map(|category| category.id)),
            Entity::CategoryRule => Box::new(self.category_rules.iter().map(|rule| rule.id)),
            Entity::Budget => Box::new(self.budgets.iter().map(|budget| budget.id)),
            Entity::OtherAccount => Box::new(self.report_settings.other_accounts.iter().map(|other| other.id)),
            Entity::Security => Box::new(self.securities.iter().map(|security| security.id)),
            Entity::SecurityEntry => Box::new(self.security_entries.iter().map(|entry| entry.id)),
            Entity::Contact => Box::new(self.contacts.iter().map(|contact| contact.id)),
            Entity::ImportBatch => Box::new(self.import_batches.iter().map(|batch| batch.id)),
            Entity::ImportProfile => Box::new(self.import_profiles.iter().map(|saved| saved.id)),
        }
    }

    /// The ids of `entity` that something still names after the entity
    /// itself is gone, by design: a pruned import record's transactions, a
    /// deleted import profile's records. They count as handed out, so the
    /// counter never hands one out again.
    pub(crate) fn ids_still_named(&self, entity: Entity) -> Box<dyn Iterator<Item = u64> + '_> {
        match entity {
            // Also the later imports transactions would be handed over to.
            Entity::ImportBatch => {
                Box::new(self.transactions.iter().filter_map(|tx| tx.provenance.import_batch.as_ref()).flat_map(
                    |imported| std::iter::once(imported.batch).chain(imported.also_in.iter().map(|later| later.get())),
                ))
            }
            Entity::ImportProfile => Box::new(self.import_batches.iter().filter_map(|batch| match batch.profile {
                Some(ProfileUsed::Saved(id)) => Some(id),
                Some(ProfileUsed::BuiltIn { .. }) | None => None,
            })),
            _ => Box::new(std::iter::empty()),
        }
    }

    /// The highest id of `entity` that counts as handed out: in use or
    /// still named ([`Self::ids_still_named`]).
    pub(crate) fn highest_id_taken(&self, entity: Entity) -> Option<u64> {
        self.ids_of(entity).chain(self.ids_still_named(entity)).max()
    }

    /// Moves every counter that is behind the ids in use
    /// ([`Inconsistency::CounterBehind`]) past them; returns how many it
    /// moved. The app's own code never lets a counter fall behind, but a
    /// file made by hand or by another program may: then the id of a
    /// deleted newest entity would be handed out again, and what is still
    /// recorded under it (e.g. a payment order's tracked outcome) would
    /// apply to the new one.
    pub(crate) fn raise_counters_behind(&mut self) -> usize {
        let mut raised = 0;
        for entity in Entity::ALL {
            let Some(max) = self.highest_id_taken(entity) else { continue };
            let counter = counter_mut(&mut self.next_ids, entity);
            // At `u64::MAX` it stays behind: `allocate_id` copes with that.
            if is_behind(*counter, Some(max)) && max < u64::MAX {
                *counter = max + 1;
                raised += 1;
            }
        }
        raised
    }

    /// Checks that the database holds together (see the module
    /// documentation). One pass over each collection; for a long history
    /// some milliseconds.
    pub fn consistency_report(&self) -> ConsistencyReport {
        let mut report = ConsistencyReport::default();
        let ids: BTreeMap<Entity, Ids> =
            Entity::ALL.into_iter().map(|entity| (entity, Ids::of(self.ids_of(entity)))).collect();
        for (&entity, ids) in &ids {
            report.add(Inconsistency::DuplicateId(entity), ids.duplicates);
            let behind = is_behind(counter(self.next_ids, entity), self.highest_id_taken(entity));
            report.add(Inconsistency::CounterBehind(entity), usize::from(behind));
        }
        let [accounts, transactions, categories, connections, securities] =
            [Entity::Account, Entity::Transaction, Entity::Category, Entity::BankConnection, Entity::Security]
                .map(|entity| &ids[&entity]);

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
        let same_as = accounts.missing(self.accounts().filter_map(|account| account.same_as_id()));
        dangling(Reference::AccountSameAs, same_as);
        report.add(Inconsistency::SameAsChain, self.invalid_same_as().len().saturating_sub(same_as));
        let mut dangling = |reference, count| report.add(Inconsistency::Dangling(reference), count);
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
            // An order given to a login may be for no account.
            accounts.missing(
                self.payment_orders.iter().filter(|order| !order.is_without_account()).map(|order| order.account_id()),
            ),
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
        dangling(
            Reference::ImportBatchAccount,
            accounts.missing(self.import_batches.iter().flat_map(|batch| batch.accounts.iter().copied())),
        );
        dangling(
            Reference::ImportProfileAccount,
            accounts.missing(self.import_profiles.iter().filter_map(|saved| saved.last_account)),
        );
        dangling(Reference::HeldOrdersAccount, accounts.missing(self.held_orders.iter().map(HeldOrders::account_id)));
        dangling(
            Reference::HeldOrdersConnection,
            connections.missing(self.held_orders.iter().map(HeldOrders::connection_id)),
        );
        dangling(
            Reference::OrderConnection,
            connections.missing(self.payment_orders.iter().filter_map(PaymentOrder::login_connection)),
        );
        dangling(
            Reference::CollectiveMatch,
            transactions.missing(self.payment_orders.iter().flat_map(PaymentOrder::collective_matches)),
        );
        dangling(
            Reference::ReturnedDebit,
            transactions.missing(self.payment_orders.iter().filter_map(PaymentOrder::returned_transaction)),
        );
        dangling(
            Reference::RejectedContinuation,
            transactions.missing(self.report_settings.rejected_continuations.iter().map(|one| one.transaction)),
        );
        let mut lists = HashSet::new();
        let duplicates = self.held_orders.iter().filter(|held| !lists.insert((held.account_id(), held.kind()))).count();
        report.add(Inconsistency::DuplicateHeldOrders, duplicates);
        let card_payments =
            || self.accounts().filter_map(|account| Some((account.account_type, account.card_payment?)));
        report.add(
            Inconsistency::CardPaymentOnOtherType,
            card_payments().filter(|(account_type, _)| *account_type != AccountType::CreditCard).count(),
        );
        report.add(Inconsistency::CardPaymentDay, card_payments().filter(|(_, card)| card.has_invalid_day()).count());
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
    /// fixture file, so only here; opening a file raises it): every other
    /// part holds together.
    fn sample() -> Database {
        let mut database = sample_database();
        assert_eq!(database.consistency_report(), only(Inconsistency::CounterBehind(Entity::PaymentOrder), 1));
        assert_eq!(database.raise_counters_behind(), 1);
        assert_eq!(database.next_ids.payment_order, database.payment_orders.iter().map(|o| o.id() + 1).max().unwrap());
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

    /// Every counter behind is moved just past the ids in use, and only
    /// those: afterwards the report finds none.
    #[test]
    fn counters_behind_are_raised_past_the_ids_in_use() {
        let mut database = sample();
        let before = database.next_ids;
        assert_eq!(database.raise_counters_behind(), 0, "none behind");
        assert_eq!(database.next_ids, before);

        database.next_ids = IdCounters::default();
        let behind = Entity::ALL.into_iter().filter(|&entity| database.ids_of(entity).next().is_some()).count();
        assert_eq!(database.consistency_report().count(Inconsistency::CounterBehind(Entity::Contact)), 1);

        assert_eq!(database.raise_counters_behind(), behind);
        assert!(database.consistency_report().is_clean(), "{}", database.consistency_report());
        for entity in Entity::ALL {
            let next = database.ids_of(entity).max().map_or(0, |max| max + 1);
            assert_eq!(counter(database.next_ids, entity), next, "{entity:?}");
        }
        assert_eq!(behind, Entity::ALL.len(), "the sample has every kind");
    }

    /// A counter that can't be moved past `u64::MAX` is left (and still
    /// reported): `allocate_id` reuses the last id there.
    #[test]
    fn a_counter_behind_the_largest_id_stays() {
        let mut database = sample();
        database.contacts[0].id = u64::MAX;
        assert_eq!(database.raise_counters_behind(), 0);
        assert_eq!(database.consistency_report(), only(Inconsistency::CounterBehind(Entity::Contact), 1));
    }

    /// One case per reference: the change that makes it dangle.
    #[test]
    fn every_dangling_reference_is_reported_as_what_it_is() {
        type Change = fn(&mut Database);
        let cases: [(Reference, Change); 34] = [
            (Reference::TransactionAccount, |db| db.transactions.make_mut(0).account_id = NOWHERE),
            (Reference::TransactionCategory, |db| db.transactions.make_mut(0).category_id = Some(NOWHERE)),
            (Reference::TransactionOrigin, |db| {
                db.transactions.make_mut(0).provenance.origin_account_id = Some(NOWHERE)
            }),
            (Reference::AccountReference, |db| {
                let account = db.account_groups[0].accounts.first_mut().unwrap();
                account.reference = crate::model::ReferenceChoice::Account(NOWHERE);
            }),
            (Reference::AccountSameAs, |db| {
                let copy = db.account_groups[0].accounts.iter_mut().find(|a| a.same_as.is_some()).unwrap();
                copy.same_as = Some(NOWHERE);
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
            (Reference::ImportBatchAccount, |db| db.import_batches[0].accounts.push(NOWHERE)),
            (Reference::ImportProfileAccount, |db| db.import_profiles[0].last_account = Some(NOWHERE)),
            (Reference::HeldOrdersAccount, |db| db.held_orders.last_mut().unwrap().set_account_for_tests(NOWHERE)),
            (Reference::HeldOrdersConnection, |db| db.held_orders[0].set_connection_for_tests(NOWHERE)),
            (Reference::OrderConnection, |db| {
                let other = db.payment_orders.iter_mut().find(|order| order.login_connection().is_some());
                other.unwrap().set_connection_for_tests(NOWHERE);
            }),
            (Reference::CollectiveMatch, |db| {
                let order = db.payment_orders.iter_mut().find(|order| order.collective_matches().next().is_some());
                order.unwrap().set_collective_match_for_tests(NOWHERE);
            }),
            (Reference::ReturnedDebit, |db| {
                let debit = db.payment_orders.iter().find_map(PaymentOrder::returned_transaction).unwrap();
                db.rename_returned_debit(debit, NOWHERE);
            }),
            (Reference::RejectedContinuation, |db| {
                db.report_settings.rejected_continuations[0].transaction = NOWHERE;
            }),
        ];
        for (reference, change) in cases {
            assert_eq!(reported(change), only(Inconsistency::Dangling(reference), 1), "{reference:?}");
        }
    }

    /// The deletions keep up every reference the report checks: each one
    /// applied to the sample (which refers to everything) leaves it clean.
    /// A copy of a copy, of itself, or a cycle: each account with such a
    /// link counts once.
    #[test]
    fn copies_that_chain_are_reported() {
        let copy = |db: &mut Database, id: u64, of: u64| db.account_mut(id).unwrap().same_as = Some(of);
        assert_eq!(reported(|db| copy(db, 3, 3)), only(Inconsistency::SameAsChain, 1));
        // The sample's account 2 is a copy of account 1.
        assert_eq!(reported(|db| copy(db, 3, 2)), only(Inconsistency::SameAsChain, 1));
        assert_eq!(reported(|db| copy(db, 1, 2)), only(Inconsistency::SameAsChain, 2));
        // Making the original a copy breaks its copy's link too.
        assert_eq!(reported(|db| copy(db, 1, 3)), only(Inconsistency::SameAsChain, 1));
    }

    #[test]
    fn settings_of_a_card_that_cant_be_are_reported() {
        let of_card = |db: &mut Database, statement_day, debit_day| {
            let card = db.account_mut(3).unwrap();
            let payment = card.card_payment.as_mut().unwrap();
            (payment.statement_day, payment.debit_day) = (statement_day, debit_day);
        };
        for (statement_day, debit_day) in [(0, None), (32, Some(1)), (1, Some(0)), (1, Some(32)), (0, Some(99))] {
            let report = reported(|db| of_card(db, statement_day, debit_day));
            assert_eq!(report, only(Inconsistency::CardPaymentDay, 1), "{statement_day} {debit_day:?}");
        }
        assert!(reported(|db| of_card(db, 31, Some(31))).is_clean());

        // Set past `Account::set_type`, which clears them.
        let report = reported(|db| db.account_mut(3).unwrap().account_type = AccountType::Savings);
        assert_eq!(report, only(Inconsistency::CardPaymentOnOtherType, 1));
    }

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
        let also = |db: &Database| {
            let orders = db.payment_orders.iter();
            let named = orders.flat_map(|order| order.collective_matches().chain(order.returned_transaction()));
            named.chain(db.report_settings.rejected_continuations.iter().map(|one| one.transaction)).collect()
        };
        let mut named: HashSet<u64> = also(&database);
        assert!(!named.is_empty());
        named.extend(referenced(&database));
        for id in named {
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
