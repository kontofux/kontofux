/* extras/builder.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Making a [`BankExtras`] or [`Record`].

use super::value::{Scalar, Value};
use super::{check, BankExtras, Flag, Item, Key, Plain, Record};

/// Sets `key` to `value` in `items`, which stay sorted.
fn put<V>(items: &mut Vec<Item<V>>, key: u16, value: V) {
    match items.binary_search_by_key(&key, |item| item.key) {
        Ok(index) => items[index].value = value,
        Err(index) => items.insert(index, Item { key, value }),
    }
}

/// Collects the values of a [`BankExtras`]. A value that says nothing
/// (`None`, a blank text, an empty list) isn't added; a key set again gets
/// the new value.
#[derive(Default, Clone)]
pub struct ExtrasBuilder {
    items: Vec<Item<Value>>,
}

/// Collects the values of a [`Record`], like [`ExtrasBuilder`].
#[derive(Default, Clone)]
pub struct RecordBuilder {
    items: Vec<Item<Scalar>>,
}

macro_rules! write_values {
    ($wrap:expr) => {
        pub fn put<T: Plain>(&mut self, key: Key<T>, value: impl Into<Option<T>>) -> &mut Self {
            if let Some(value) = value.into() {
                put(&mut self.items, key.number, $wrap(value.scalar()));
            }
            self
        }

        /// Sets `key` to `text` as its limit allows: without NUL characters
        /// and cut to the key's longest text ([`bounded`]).
        pub fn text<'a>(&mut self, key: Key<str>, text: impl Into<Option<&'a str>>) -> &mut Self {
            let text = text.into().map(|text| bounded(text, check::max_text(key.number)));
            if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
                put(&mut self.items, key.number, $wrap(Scalar::Text(text.into())));
            }
            self
        }

        /// Sets `key` if `condition` holds.
        pub fn mark(&mut self, key: Key<Flag>, condition: bool) -> &mut Self {
            if condition {
                put(&mut self.items, key.number, $wrap(Scalar::Flag));
            }
            self
        }
    };
}

impl ExtrasBuilder {
    write_values!(Value::Plain);

    pub(super) fn from_items(items: Vec<Item<Value>>) -> Self {
        ExtrasBuilder { items }
    }

    /// Sets every value of `values`, e.g. those a transaction shares with a
    /// record of a payment.
    pub fn values(&mut self, values: RecordBuilder) -> &mut Self {
        for Item { key, value } in values.items {
            put(&mut self.items, key, Value::Plain(value));
        }
        self
    }

    pub fn records(&mut self, key: Key<[Record]>, records: Vec<Record>) -> &mut Self {
        if !records.is_empty() {
            put(&mut self.items, key.number, Value::Records(records.into()));
        }
        self
    }

    /// Removes the value of the key `number`, if there is one.
    pub fn remove(&mut self, number: u16) {
        self.items.retain(|item| item.key != number);
    }

    pub fn build(self) -> BankExtras {
        BankExtras((!self.items.is_empty()).then(|| self.items.into()))
    }
}

impl RecordBuilder {
    write_values!(|scalar| scalar);

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The record; `None` if it holds nothing.
    pub fn build(self) -> Option<Record> {
        (!self.items.is_empty()).then(|| Record(self.items.into()))
    }
}

/// `text` without NUL characters, cut to at most `max` bytes at a
/// character boundary.
pub fn bounded(text: &str, max: usize) -> String {
    let mut bounded = String::with_capacity(text.len().min(max));
    for character in text.chars().filter(|character| *character != '\0') {
        if bounded.len() + character.len_utf8() > max {
            break;
        }
        bounded.push(character);
    }
    bounded
}
