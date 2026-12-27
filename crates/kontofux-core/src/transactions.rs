/* transactions.rs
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

// The transaction history of a `Database`, shared between copies.
//
// The app keeps the database in an `Arc` and changes it copy-on-write: a
// change copies the database while an undo point, a running save or a
// report analysis still holds the previous version. The history is by far
// the largest part (est. 0.5-1 KB and a dozen heap strings per booking, so
// 100 MB and more for 150,000 of them), so each transaction sits behind its
// own `Arc`: copying the database copies one pointer per transaction, and
// changing a transaction copies only that one (`Arc::make_mut`). Nothing
// else in the database comes close in size: its other collections are
// bounded and small, or hold few heap values per entry.
//
// Deliberately no `iter_mut`: it would copy every shared transaction. Edits
// name what they change ([`Transactions::make_mut`], [`Transactions::by_id_mut`],
// [`Transactions::filter_mut`]), so only those are copied.
//
// The stored format is exactly that of a `Vec<Transaction>`: the sharing
// is invisible in the file (see the tests).

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Transaction;

/// The transactions of a [`crate::Database`], in stored order; cheap to
/// clone (see the module documentation). Reads like a slice: it derefs to
/// `[Arc<Transaction>]`, and [`Self::iter`] yields `&Transaction`.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct Transactions(Vec<Arc<Transaction>>);

/// The iterator of [`Transactions::iter`].
pub type Iter<'a> = std::iter::Map<std::slice::Iter<'a, Arc<Transaction>>, fn(&Arc<Transaction>) -> &Transaction>;

impl Transactions {
    pub fn new() -> Self {
        Transactions(Vec::new())
    }

    /// The transactions in stored order.
    pub fn iter(&self) -> Iter<'_> {
        self.0.iter().map(Arc::as_ref as fn(&Arc<Transaction>) -> &Transaction)
    }

    /// The transactions in stored order, as the shared values: for keeping
    /// some of them elsewhere without copying them.
    pub fn iter_shared(&self) -> std::slice::Iter<'_, Arc<Transaction>> {
        self.0.iter()
    }

    pub fn push(&mut self, transaction: Transaction) {
        self.0.push(Arc::new(transaction));
    }

    /// Keeps only the transactions `keep` accepts, in their order.
    pub fn retain(&mut self, mut keep: impl FnMut(&Transaction) -> bool) {
        self.0.retain(|transaction| keep(transaction));
    }

    /// Removes and returns the transaction at `index`.
    ///
    /// # Panics
    /// If `index` is out of bounds, like [`Vec::remove`].
    pub fn remove(&mut self, index: usize) -> Arc<Transaction> {
        self.0.remove(index)
    }

    /// Replaces the transaction at `index`.
    ///
    /// # Panics
    /// If `index` is out of bounds, like indexing.
    pub fn replace(&mut self, index: usize, transaction: Transaction) {
        self.0[index] = Arc::new(transaction);
    }

    /// The transaction at `index` for changing it; copies it first if
    /// another version of the database shares it.
    ///
    /// # Panics
    /// If `index` is out of bounds, like indexing.
    pub fn make_mut(&mut self, index: usize) -> &mut Transaction {
        Arc::make_mut(&mut self.0[index])
    }

    /// The transaction with `id` for changing it (see [`Self::make_mut`]).
    pub fn by_id_mut(&mut self, id: u64) -> Option<&mut Transaction> {
        self.0.iter_mut().find(|transaction| transaction.id == id).map(Arc::make_mut)
    }

    /// The transactions `select` accepts, for changing them: only those are
    /// copied (see [`Self::make_mut`]), so `select` should accept only
    /// transactions the change really alters.
    pub fn filter_mut<'a>(
        &'a mut self,
        mut select: impl FnMut(&Transaction) -> bool + 'a,
    ) -> impl Iterator<Item = &'a mut Transaction> + 'a {
        self.0.iter_mut().filter(move |transaction| select(transaction)).map(Arc::make_mut)
    }

    /// Moves the transactions `select` accepts out, in their order, and
    /// keeps the rest.
    pub fn extract(&mut self, mut select: impl FnMut(&Transaction) -> bool) -> Vec<Arc<Transaction>> {
        let (extracted, kept) = std::mem::take(&mut self.0).into_iter().partition(|transaction| select(transaction));
        self.0 = kept;
        extracted
    }
}

impl Deref for Transactions {
    type Target = [Arc<Transaction>];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl fmt::Debug for Transactions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl From<Vec<Transaction>> for Transactions {
    fn from(transactions: Vec<Transaction>) -> Self {
        transactions.into_iter().collect()
    }
}

impl FromIterator<Transaction> for Transactions {
    fn from_iter<I: IntoIterator<Item = Transaction>>(iter: I) -> Self {
        Transactions(iter.into_iter().map(Arc::new).collect())
    }
}

impl FromIterator<Arc<Transaction>> for Transactions {
    fn from_iter<I: IntoIterator<Item = Arc<Transaction>>>(iter: I) -> Self {
        Transactions(iter.into_iter().collect())
    }
}

impl Extend<Transaction> for Transactions {
    fn extend<I: IntoIterator<Item = Transaction>>(&mut self, iter: I) {
        self.0.extend(iter.into_iter().map(Arc::new));
    }
}

impl<'a> IntoIterator for &'a Transactions {
    type Item = &'a Transaction;
    type IntoIter = Iter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl IntoIterator for Transactions {
    type Item = Arc<Transaction>;
    type IntoIter = std::vec::IntoIter<Arc<Transaction>>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

/// As a sequence of transactions, exactly like `Vec<Transaction>`.
impl Serialize for Transactions {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

/// From a sequence of transactions, exactly like `Vec<Transaction>`, each
/// put into its `Arc` as it is read (no second copy).
impl<'de> Deserialize<'de> for Transactions {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(TransactionsVisitor)
    }
}

struct TransactionsVisitor;

/// The most elements a claimed sequence length preallocates, like serde's
/// own `Vec` (1 MiB): a length prefix is untrusted input, so it must not
/// reserve much memory before the elements are actually there.
const MAX_PREALLOCATED: usize = (1 << 20) / std::mem::size_of::<Arc<Transaction>>();

impl<'de> Visitor<'de> for TransactionsVisitor {
    type Value = Transactions;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a sequence of transactions")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut transactions = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(MAX_PREALLOCATED));
        while let Some(transaction) = seq.next_element::<Transaction>()? {
            transactions.push(Arc::new(transaction));
        }
        Ok(Transactions(transactions))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::test_support::{big_database, BIG, HUGE};
    use crate::{BankExtras, Currency, Database, Decimal, Money, Quantity, SecurityPrice};

    fn transaction(id: u64) -> Transaction {
        Transaction { id, counterparty: format!("Payee {id}"), ..Transaction::default() }
    }

    fn ids(transactions: &Transactions) -> Vec<u64> {
        transactions.iter().map(|tx| tx.id).collect()
    }

    /// How many transactions of `a` and `b` (same length) are one shared
    /// value.
    fn shared(a: &Transactions, b: &Transactions) -> usize {
        a.0.iter().zip(&b.0).filter(|(a, b)| Arc::ptr_eq(a, b)).count()
    }

    #[test]
    fn encodes_exactly_like_a_vec_of_transactions() {
        let plain: Vec<Transaction> = (1..=3).map(transaction).collect();
        let shared = Transactions::from(plain.clone());

        let encoded = postcard::to_stdvec(&shared).unwrap();

        assert_eq!(encoded, postcard::to_stdvec(&plain).unwrap());
        assert_eq!(postcard::from_bytes::<Transactions>(&encoded).unwrap(), shared);
        assert_eq!(
            postcard::to_stdvec(&Transactions::new()).unwrap(),
            postcard::to_stdvec(&Vec::<Transaction>::new()).unwrap()
        );
    }

    #[test]
    fn a_claimed_length_beyond_the_input_fails_without_preallocating_it() {
        // Length prefix u32::MAX (varint), then nothing.
        let claimed = [0xff, 0xff, 0xff, 0xff, 0x0f];

        assert!(postcard::from_bytes::<Transactions>(&claimed).is_err());
    }

    #[test]
    fn a_copy_shares_every_transaction_until_one_is_changed() {
        let original: Transactions = (1..=4).map(transaction).collect();
        let mut copy = original.clone();
        assert_eq!(shared(&original, &copy), 4);

        copy.by_id_mut(3).unwrap().comment = Some("changed".to_string());

        assert_eq!(original.iter().find(|tx| tx.id == 3).unwrap().comment, None, "the original is unchanged");
        assert_eq!(copy.iter().find(|tx| tx.id == 3).unwrap().comment.as_deref(), Some("changed"));
        assert_eq!(shared(&original, &copy), 3, "only the changed one was copied");
        assert!(copy.by_id_mut(99).is_none());
    }

    #[test]
    fn filter_mut_copies_only_the_selected_transactions() {
        let original: Transactions = (1..=6).map(transaction).collect();
        let mut copy = original.clone();
        let selected: HashSet<u64> = [2, 5].into();

        for tx in copy.filter_mut(|tx| selected.contains(&tx.id)) {
            tx.checkmark = true;
        }

        assert_eq!(shared(&original, &copy), 4);
        let reviewed: Vec<u64> = copy.iter().filter(|tx| tx.checkmark).map(|tx| tx.id).collect();
        assert_eq!(reviewed, [2, 5]);
        assert!(original.iter().all(|tx| !tx.checkmark));
    }

    #[test]
    fn editing_by_position_replacing_removing_and_extracting_keep_the_order() {
        let mut transactions: Transactions = (1..=6).map(transaction).collect();

        transactions.make_mut(0).comment = Some("first".to_string());
        transactions.replace(1, transaction(20));
        let removed = transactions.remove(2);
        let extracted = transactions.extract(|tx| tx.id % 2 == 0);
        transactions.retain(|tx| tx.id != 5);
        transactions.push(transaction(7));

        assert_eq!(transactions[0].comment.as_deref(), Some("first"));
        assert_eq!(removed.id, 3);
        assert_eq!(extracted.iter().map(|tx| tx.id).collect::<Vec<_>>(), [20, 4, 6]);
        assert_eq!(ids(&transactions), [1, 7]);
    }

    /// A copy of a big database costs one pointer per transaction, not a
    /// copy of each: changing one transaction afterwards leaves every
    /// other one shared.
    #[test]
    fn copying_a_big_database_and_changing_one_transaction_shares_the_rest() {
        let original = big_database(BIG);
        let id = original.transactions[BIG.transactions() / 2].id;

        let mut copy = original.clone();
        copy.transaction_mut(id).unwrap().comment = Some("changed".to_string());

        assert_eq!(original.transactions.len(), BIG.transactions());
        assert_eq!(shared(&original.transactions, &copy.transactions), BIG.transactions() - 1);
        assert_eq!(original.transaction(id).unwrap().comment, None);
        assert_eq!(copy.transaction(id).unwrap().comment.as_deref(), Some("changed"));
    }

    /// Undoing restores the version from before a change, which the app
    /// keeps as a second reference to the database it then changes: no
    /// change through the copy may reach the shared transactions. Compared
    /// by encoding, since a comparison of shared values couldn't tell.
    #[test]
    fn changes_to_a_copy_leave_the_version_kept_for_undoing_exactly_as_it_was() {
        let before = std::sync::Arc::new(Database::seeded(crate::test_util::DEMO_DAY));
        let encoded = crate::schema::encode(&before).unwrap();
        let ids: Vec<u64> = before.transactions.iter().map(|tx| tx.id).collect();
        let some: HashSet<u64> = ids.iter().copied().step_by(3).collect();
        let category = before.categories()[0].id;

        let mut session = std::sync::Arc::clone(&before);
        let db = std::sync::Arc::make_mut(&mut session);
        assert!(db.set_transactions_reviewed(&some, true) > 0);
        db.set_transactions_category(&some, Some(category)).unwrap();
        db.set_transfer_marks(&some, Some(crate::reports::TransferMark::NotTransfer));
        db.transaction_mut(ids[1]).unwrap().comment = Some("edited".to_string());
        let moved = Transaction::clone(db.transaction(ids[2]).unwrap());
        db.update_transaction(ids[2], moved.account_id, Transaction { purpose: "new".to_string(), ..moved }).unwrap();
        db.remove_transaction(ids[4]).unwrap();
        db.remove_transactions(&[ids[5], ids[7]].into()).unwrap();

        assert_eq!(*crate::schema::encode(&before).unwrap(), *encoded);
        assert_ne!(*crate::schema::encode(&session).unwrap(), *encoded);
    }

    /// The structural test above is the real guard; this one shows a return
    /// to deep copies in figures (est. 15 ms for 30,000 transactions in a
    /// release build, several times that unoptimised). Not in the default
    /// suite: a busy machine may take longer than a few milliseconds for
    /// anything.
    #[test]
    #[ignore]
    fn copying_a_big_database_is_quick() {
        let database = big_database(BIG);

        let (copy, cloned) = timed(|| database.clone());
        let ((), dropped) = timed(|| drop(copy));

        let limit = Duration::from_millis(if cfg!(debug_assertions) { 50 } else { 10 });
        assert!(cloned < limit && dropped < limit, "copied in {cloned:?}, dropped in {dropped:?}");
    }

    /// The size the app aims at (150,000 transactions): copying the
    /// database and changing one transaction, as an undoable change does
    /// on the UI thread, then dropping the copy. Run with
    /// `cargo test --release -p kontofux-core huge_database -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn copying_a_huge_database_and_changing_one_transaction_takes_a_few_milliseconds() {
        let database: Database = big_database(HUGE);
        let id = database.transactions[0].id;

        let (copy, changed) = timed(|| {
            let mut copy = database.clone();
            copy.transaction_mut(id).unwrap().checkmark ^= true;
            copy
        });
        let ((), dropped) = timed(|| drop(copy));
        eprintln!("{} transactions: copied and changed in {changed:?}, dropped in {dropped:?}", HUGE.transactions());

        let limit = Duration::from_millis(if cfg!(debug_assertions) { 100 } else { 20 });
        assert!(changed < limit && dropped < limit, "changed in {changed:?}, dropped in {dropped:?}");
    }

    /// What a history of the size the app aims at costs: its size in the
    /// file and in memory, and the time to copy, save and load it (without
    /// the encryption, which takes the same per byte). Run with
    /// `cargo test --release -p kontofux-core cost_of_a_huge -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn the_cost_of_a_huge_history() {
        let mut database = big_database(HUGE);
        report_cost("no bank extras", &database);
        for transaction in database.transactions.filter_mut(|_| true) {
            transaction.extras = iso_code();
        }
        report_cost("an ISO code each", &database);
    }

    /// The same for years of a big depot's statements: as many snapshots as
    /// are kept of ten years of daily syncs, each of 50 positions, without
    /// and with what a bank usually says about each.
    #[test]
    #[ignore]
    fn the_cost_of_years_of_holdings() {
        let mut database = depot_history(300, 50);
        report_cost("300 statements, no bank extras", &database);
        for position in database.depot_snapshots.iter_mut().flat_map(|snapshot| &mut snapshot.positions) {
            position.extras = usually_said(position.security_id);
        }
        report_cost("300 statements with bank extras", &database);

        let (copy, cloned) = timed(|| database.clone());
        let ((), dropped) = timed(|| drop(copy));
        let limit = Duration::from_millis(if cfg!(debug_assertions) { 50 } else { 10 });
        assert!(cloned < limit && dropped < limit, "copied in {cloned:?}, dropped in {dropped:?}");
    }

    fn depot_history(snapshots: i64, positions: u64) -> Database {
        use crate::depot::{DepotSnapshot, SnapshotPosition, SnapshotSource};
        let mut database = Database::empty();
        let depot = database.add_account("Bank", "Depot".into(), crate::AccountType::Depot, Money::zero(Currency::EUR));
        let quantity = Quantity { kind: crate::QuantityKind::Units, value: Decimal::new(123_456, 3).unwrap() };
        let value = Decimal::new(119_501, 3).unwrap();
        let price = SecurityPrice { value, unit: crate::PriceUnit::PerUnit(Currency::EUR) };
        let position = |security_id| SnapshotPosition {
            security_id,
            quantity,
            price: Some(price),
            price_date: None,
            value: Some(Money::from_minor(1_475_311, Currency::EUR)),
            bank_cost_price: Some(price),
            bank_purchase_date: None,
            extras: BankExtras::default(),
        };
        database.depot_snapshots = (0..snapshots)
            .map(|day| DepotSnapshot {
                account_id: depot,
                as_of: crate::test_util::DEMO_DAY.add_days(day),
                as_of_minutes: Some(1_050),
                source: SnapshotSource::Bank,
                total: Some(Money::from_minor(73_765_550, Currency::EUR)),
                incomplete: false,
                positions: (1..=positions).map(position).collect(),
                extras: BankExtras::default(),
            })
            .collect();
        database
    }

    /// Where the price is from and how the units are kept; of every fifth
    /// position, a bond, the accrued interest too.
    fn usually_said(security: u64) -> BankExtras {
        use crate::extras::{keys, ExactAmount, Moment, Record, TimeOfDay};
        let quoted = Moment { date: crate::test_util::DEMO_DAY, time: TimeOfDay::new(63_000, None).ok() };
        let mut part = Record::builder();
        part.put(keys::SUB_BALANCE_KIND, 13)
            .mark(keys::AVAILABLE, true)
            .put(keys::UNITS, Decimal::new(123_456, 3).ok())
            .text(keys::COUNTRY, "DE")
            .put(keys::CUSTODY, 1)
            .text(keys::LOCATION, "Clearstream Frankfurt");
        let mut interest = Record::builder();
        interest.put(keys::AMOUNT, ExactAmount::of(Money::from_minor(6_812, Currency::EUR)));
        let mut extras = BankExtras::builder();
        extras
            .put(keys::PRICE_SOURCE, 1)
            .text(keys::PRICE_MARKET, "XETR")
            .put(keys::PRICE_QUOTED_AT, quoted)
            .records(keys::SUB_BALANCES, part.build().into_iter().collect());
        if security.is_multiple_of(5) {
            extras.put(keys::ACCRUED_DAYS, 117).records(keys::ACCRUED_INTEREST, interest.build().into_iter().collect());
        }
        extras.build()
    }

    /// What nearly every booking of a camt statement has, and no more.
    fn iso_code() -> BankExtras {
        let mut extras = BankExtras::builder();
        extras.text(kontofux_model::extras::keys::ISO_CODE, "PMNT/RCDT/ESCT");
        extras.build()
    }

    /// Transactions make up nearly all of a database: what each costs is
    /// paid 150,000 times. (Schema 5's `import_batch` added 32 bytes, its
    /// list of later holders an empty boxed slice: no allocation.)
    #[test]
    fn bank_extras_cost_a_transaction_without_any_one_byte_and_one_fat_pointer() {
        assert!(std::mem::size_of::<Transaction>() <= 640, "{}", std::mem::size_of::<Transaction>());
        let encoded = |transaction: &Transaction| postcard::to_stdvec(transaction).unwrap();
        let without = encoded(&transaction(1));
        let with = encoded(&Transaction { extras: iso_code(), ..transaction(1) });
        // The number of values, then key, tags, length and text.
        assert_eq!(with.len() - without.len(), 4 + "PMNT/RCDT/ESCT".len());
        let empty = postcard::to_stdvec(&BankExtras::default()).unwrap();
        assert_eq!(empty, [0]);
    }

    fn report_cost(name: &str, database: &Database) {
        use kontofux_fuzz::TrackingAllocator;

        let best = |f: &dyn Fn() -> Duration| (0..5).map(|_| f()).min().unwrap();
        let encoded = crate::schema::encode(database).unwrap();
        TrackingAllocator::reset_held_peak();
        let decoded = crate::schema::decode(crate::schema::CURRENT_VERSION, &encoded).unwrap();
        let held = TrackingAllocator::held_peak();
        assert!(decoded == *database);
        drop(decoded);
        let saved = best(&|| timed(|| crate::schema::encode(database).unwrap()).1);
        let loaded = best(&|| timed(|| crate::schema::decode(crate::schema::CURRENT_VERSION, &encoded).unwrap()).1);
        let copied = best(&|| timed(|| database.clone()).1);
        eprintln!(
            "{name}: {} transactions, {} bytes each in place, {} bytes encoded, {held} bytes in memory, \
             copied in {copied:?}, encoded in {saved:?}, decoded in {loaded:?}",
            database.transactions.len(),
            std::mem::size_of::<Transaction>(),
            encoded.len(),
        );
    }

    fn timed<T>(f: impl FnOnce() -> T) -> (T, Duration) {
        let started = Instant::now();
        let value = f();
        (value, started.elapsed())
    }
}
