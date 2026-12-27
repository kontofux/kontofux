/* extras/mod.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a bank says beyond the fields every object has: a sparse, sorted
//! list of (key, value) pairs per transaction, account, security and so on.
//! Most objects have none or one, so absent data costs nothing but the
//! empty list.
//!
//! [`BankExtras`] is part of the database's on-disk format and of the
//! helper protocol. Its rules:
//!
//! - **Keys** ([`keys`]) have a number, a shape and a meaning. None of them
//!   ever changes, and a number is never used again. A new key needs no new
//!   schema version: a build that doesn't know it keeps it as it is.
//! - **Shapes** ([`Shape`]) are how a value is encoded. A new one, or a
//!   change of one, changes the format and needs a new schema version.
//! - A list of records has one level: a record holds plain values only, so
//!   no input makes the decoder recurse. Data with more levels are kept like
//!   tables: the inner list is a key of its own, whose records name the
//!   position of the outer record they belong to.
//! - Decoding checks the structure only (keys sorted and unique, real dates,
//!   times, currencies and decimals). What a key may hold, and how much, is
//!   checked where the data cross from the helper to the app
//!   ([`BankExtras::check`]), so those limits can change.
//!
//! The values are the bank's: untrusted text to show as plain text, and
//! personal data (`Debug` prints keys and shapes, never a value).

mod builder;
mod check;
pub mod keys;
mod value;

#[cfg(test)]
mod tests;

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use serde::de::{Error, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use builder::{bounded, ExtrasBuilder, PriceKeys, RecordBuilder};
pub use check::{
    KeySpec, Scope, MAX_ITEMS as MAX_EXTRAS_ITEMS, MAX_NOTE, MAX_RECORDS as MAX_EXTRAS_RECORDS,
    MAX_SIZE as MAX_EXTRAS_SIZE, MAX_STATUTORY_TEXT, MAX_TEXT,
};
pub use value::{ExactAmount, InvalidMoment, Moment, TimeOfDay};
use value::{Scalar, Value};

use crate::{Currency, Date, Decimal};

/// The name of a datum of a [`BankExtras`] or [`Record`] whose value is a
/// `T`: one of the constants in [`keys`].
pub struct Key<T: ?Sized> {
    number: u16,
    shape: PhantomData<fn() -> Box<T>>,
}

impl<T: ?Sized> Clone for Key<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ?Sized> Copy for Key<T> {}

impl<T: ?Sized> Key<T> {
    const fn new(number: u16) -> Self {
        Key { number, shape: PhantomData }
    }

    pub const fn number(self) -> u16 {
        self.number
    }
}

/// The value of a key that is only there or not (e.g.
/// [`keys::REVERSAL`]).
pub enum Flag {}

/// How a value is encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// Nothing but the key.
    Flag,
    /// A whole number, or a code whose meaning its key explains.
    Number,
    Text,
    Date,
    /// A day, with the time of day and its offset from UTC where known.
    Moment,
    /// An exact decimal number (a rate, a number of units).
    Decimal,
    Currency,
    /// An exact amount in a currency, also one `Money` can't hold.
    Amount,
    /// A list of [`Record`]s.
    Records,
}

/// A value that is copied out of a set.
pub trait Plain: Sized {
    #[doc(hidden)]
    fn read(value: &Scalar) -> Option<Self>;
    #[doc(hidden)]
    fn scalar(self) -> Scalar;
}

macro_rules! plain {
    ($($type:ty => $variant:ident),* $(,)?) => {
        $(impl Plain for $type {
            fn read(value: &Scalar) -> Option<Self> {
                match value {
                    Scalar::$variant(value) => Some(*value),
                    _ => None,
                }
            }

            fn scalar(self) -> Scalar {
                Scalar::$variant(self)
            }
        })*
    };
}

plain!(
    i64 => Number,
    Date => Date,
    Moment => Moment,
    Decimal => Decimal,
    Currency => Currency,
    ExactAmount => Amount,
);

/// A key's number and its value.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Item<V> {
    key: u16,
    value: V,
}

fn find<V>(items: &[Item<V>], key: u16) -> Option<&V> {
    items.binary_search_by_key(&key, |item| item.key).ok().map(|index| &items[index].value)
}

/// What a bank said about one object beyond its fields (see the module
/// documentation). Copying it copies no value.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct BankExtras(
    /// Sorted by key, each key once; `None` for none, so most objects
    /// allocate nothing.
    Option<Arc<[Item<Value>]>>,
);

/// One record of a list in [`BankExtras`]: plain values by key, sorted.
#[derive(Clone, PartialEq, Eq)]
pub struct Record(Box<[Item<Scalar>]>);

/// The plain values of a set or a record, by key.
macro_rules! read_values {
    () => {
        /// The value of `key`, if there is one.
        pub fn get<T: Plain>(&self, key: Key<T>) -> Option<T> {
            self.scalar(key.number).and_then(T::read)
        }

        /// The text of `key`, if there is one.
        pub fn text(&self, key: Key<str>) -> Option<&str> {
            match self.scalar(key.number) {
                Some(Scalar::Text(text)) => Some(text),
                _ => None,
            }
        }

        pub fn has(&self, key: Key<Flag>) -> bool {
            matches!(self.scalar(key.number), Some(Scalar::Flag))
        }
    };
}

impl BankExtras {
    read_values!();

    fn items(&self) -> &[Item<Value>] {
        self.0.as_deref().unwrap_or_default()
    }

    fn scalar(&self, key: u16) -> Option<&Scalar> {
        match find(self.items(), key) {
            Some(Value::Plain(scalar)) => Some(scalar),
            _ => None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items().is_empty()
    }

    /// The records of `key`; none if it is missing.
    pub fn records(&self, key: Key<[Record]>) -> &[Record] {
        match find(self.items(), key.number) {
            Some(Value::Records(records)) => records,
            _ => &[],
        }
    }

    /// The records of `key` that belong to the `owner`th record (from 1) of
    /// another list of this set ([`keys::NESTED`]).
    pub fn nested(&self, key: Key<[Record]>, owner: i64) -> impl Iterator<Item = &Record> {
        self.records(keys::NESTED).iter().filter(move |record| {
            record.get(keys::OWNER_NUMBER) == Some(owner) && record.get(keys::LIST) == Some(i64::from(key.number))
        })
    }

    /// The records of every list of this set as those of the `owner`th record
    /// (from 1) of another list ([`keys::NESTED`]), for a record that says
    /// what this set does.
    pub fn lists_of(&self, owner: i64) -> Vec<Record> {
        let lists = self.items().iter().filter_map(|item| match &item.value {
            Value::Records(records) if item.key != keys::NESTED.number() => Some((item.key, records)),
            _ => None,
        });
        lists.flat_map(|(list, records)| records.iter().map(move |record| record.nested_in(list, owner))).collect()
    }

    /// This set with the records of `lists` that only `other` has added
    /// after its own, with what is nested in them; `None` if that would make
    /// a set beyond the limits of `scope` ([`BankExtras::check`]). For the
    /// entries of a statement: all its [`keys::NESTED`] records are theirs,
    /// numbered on over `lists` in this order.
    pub fn with_entries_of(&self, other: &BankExtras, lists: &[Key<[Record]>], scope: Scope) -> Option<BankExtras> {
        let own = self.entries(lists);
        let more: Vec<Entry<'_>> = other.entries(lists).into_iter().filter(|entry| !own.contains(entry)).collect();
        if more.is_empty() {
            return Some(self.clone());
        }
        let mut all: Vec<Entry<'_>> = own.into_iter().chain(more).collect();
        all.sort_by_key(|entry| lists.iter().position(|list| list.number == entry.list));
        let mut joined = self.edit();
        for list in lists {
            let records = all.iter().filter(|entry| entry.list == list.number).map(|entry| entry.record.clone());
            joined.remove(list.number);
            joined.records(*list, records.collect());
        }
        let nested = (1i64..).zip(&all).flat_map(|(position, entry)| {
            entry.nested.iter().map(move |record| record.nested_in(nested_list(record), position))
        });
        joined.remove(keys::NESTED.number());
        joined.records(keys::NESTED, nested.collect());
        let joined = joined.build();
        joined.check(scope).is_ok().then_some(joined)
    }

    /// The records of `lists`, numbered on, with what is nested in each.
    fn entries(&self, lists: &[Key<[Record]>]) -> Vec<Entry<'_>> {
        let records = lists.iter().flat_map(|list| self.records(*list).iter().map(|record| (list.number, record)));
        (1i64..)
            .zip(records)
            .map(|(position, (list, record))| {
                let nested = self.records(keys::NESTED).iter();
                let of_it = nested.filter(|nested| nested.get(keys::OWNER_NUMBER) == Some(position));
                Entry { list, record, nested: of_it.map(|nested| nested.nested_in(nested_list(nested), 0)).collect() }
            })
            .collect()
    }

    pub fn builder() -> ExtrasBuilder {
        ExtrasBuilder::default()
    }

    /// A builder that starts with everything in this set, keys this build
    /// doesn't know included.
    pub fn edit(&self) -> ExtrasBuilder {
        ExtrasBuilder::from_items(self.items().to_vec())
    }

    /// Adds what `other` knows and this set doesn't; what it has stays.
    /// Returns whether anything was added. Keys that only make sense
    /// together ([`keys::TOGETHER`]) are taken together or not at all.
    pub fn fill_from(&mut self, other: &BankExtras) -> bool {
        let has = |key: u16| find(self.items(), key).is_some();
        let blocked =
            |key: u16| keys::TOGETHER.iter().any(|group| group.contains(&key) && group.iter().any(|k| has(*k)));
        let missing: Vec<&Item<Value>> =
            other.items().iter().filter(|item| !has(item.key) && !blocked(item.key)).collect();
        if missing.is_empty() {
            return false;
        }
        let mut items = self.items().to_vec();
        items.extend(missing.into_iter().cloned());
        items.sort_unstable_by_key(|item| item.key);
        self.0 = Some(items.into());
        true
    }

    /// This set with all that the bank says about a `scope` replaced by
    /// `latest`; what only the app adds, and keys this build doesn't know,
    /// stay.
    pub fn updated(&self, scope: Scope, latest: &BankExtras) -> BankExtras {
        let is_the_banks = |key: u16| keys::spec(key).is_some_and(|spec| spec.scopes & scope.bit() != 0);
        let mut items: Vec<Item<Value>> = self.items().iter().filter(|item| !is_the_banks(item.key)).cloned().collect();
        items.extend(latest.items().iter().filter(|item| is_the_banks(item.key)).cloned());
        items.sort_unstable_by_key(|item| item.key);
        BankExtras((!items.is_empty()).then(|| items.into()))
    }
}

impl Record {
    read_values!();

    fn scalar(&self, key: u16) -> Option<&Scalar> {
        find(&self.0, key)
    }

    pub fn builder() -> RecordBuilder {
        RecordBuilder::default()
    }

    /// A builder that starts with everything in this record, keys this build
    /// doesn't know included.
    pub fn edit(&self) -> RecordBuilder {
        RecordBuilder::from_items(self.0.to_vec())
    }

    /// This record of the list `list` as one that belongs to the `owner`th
    /// record (from 1) of another list ([`keys::NESTED`]).
    fn nested_in(&self, list: u16, owner: i64) -> Record {
        let mut items = self.0.to_vec();
        for (key, value) in [(keys::LIST, i64::from(list)), (keys::OWNER_NUMBER, owner)] {
            let item = Item { key: key.number(), value: Scalar::Number(value) };
            match items.binary_search_by_key(&item.key, |item| item.key) {
                Ok(index) => items[index] = item,
                Err(index) => items.insert(index, item),
            }
        }
        Record(items.into())
    }
}

/// A record of one of the lists of a statement's entries, with what is
/// nested in it (numbered 0, to compare it with another set's).
#[derive(PartialEq)]
struct Entry<'a> {
    list: u16,
    record: &'a Record,
    nested: Vec<Record>,
}

/// The list a [`keys::NESTED`] record is like.
fn nested_list(record: &Record) -> u16 {
    record.get(keys::LIST).and_then(|list| u16::try_from(list).ok()).unwrap_or_default()
}

/// The keys and shapes of `items`.
fn debug_items<V>(items: &[Item<V>], shape: fn(&V) -> String, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_map()
        .entries(items.iter().map(|item| {
            let name = keys::spec(item.key).map_or_else(|| item.key.to_string(), |spec| spec.name.to_string());
            (DebugText(name), DebugText(shape(&item.value)))
        }))
        .finish()
}

/// Text printed without quotes.
struct DebugText(String);

impl fmt::Debug for DebugText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for BankExtras {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shape = |value: &Value| match value {
            Value::Plain(scalar) => format!("{:?}", scalar.shape()),
            Value::Records(records) => format!("{:?}({})", Shape::Records, records.len()),
        };
        debug_items(self.items(), shape, f)
    }
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        debug_items(&self.0, |scalar| format!("{:?}", scalar.shape()), f)
    }
}

impl Serialize for BankExtras {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.items())
    }
}

impl<'de> Deserialize<'de> for BankExtras {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let items = deserializer.deserialize_seq(SortedItems(PhantomData))?;
        Ok(BankExtras((!items.is_empty()).then(|| items.into())))
    }
}

impl Serialize for Record {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(&self.0)
    }
}

impl<'de> Deserialize<'de> for Record {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(SortedItems(PhantomData)).map(|items| Record(items.into()))
    }
}

/// Reads items whose keys ascend.
struct SortedItems<V>(PhantomData<V>);

/// The most items a claimed length reserves memory for before they arrive:
/// it is untrusted, and real sets are small.
const MAX_PREALLOCATED: usize = 32;

impl<'de, V: Deserialize<'de>> Visitor<'de> for SortedItems<V> {
    type Value = Vec<Item<V>>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("values with ascending keys")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut items: Vec<Item<V>> = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(MAX_PREALLOCATED));
        while let Some(item) = seq.next_element::<Item<V>>()? {
            if items.last().is_some_and(|last| last.key >= item.key) {
                return Err(A::Error::custom("keys out of order"));
            }
            items.push(item);
        }
        Ok(items)
    }
}
