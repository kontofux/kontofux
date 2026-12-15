/* extras/check.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What may cross from the bank helper to the app in a [`BankExtras`]:
//! known keys where they belong, within limits. Not part of the on-disk
//! format; a set read from the database is never checked this way.

use super::value::{Scalar, Value};
use super::{keys, BankExtras, Item, Record, Shape};

/// Longest text of most keys, in bytes.
pub const MAX_TEXT: usize = 1024;
/// Longest text of a free-form note of the bank, in bytes.
pub const MAX_NOTE: usize = 16 << 10;
/// Longest text the bank has to give with an account statement, in bytes:
/// FinTS allows 65,536 characters, each up to two bytes long here.
pub const MAX_STATUTORY_TEXT: usize = 128 << 10;
/// Most keys of one set, and of one record.
pub const MAX_ITEMS: usize = 256;
/// Most records of one key.
pub const MAX_RECORDS: usize = 1_000;
/// Largest set, in bytes ([`BankExtras::size`]).
pub const MAX_SIZE: usize = 512 << 10;

/// What a set of extras, or a record in one, is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Transaction,
    /// What the bank says about an account with its balance.
    Account,
    /// One statement (or report) of an account.
    Statement,
    Security,
    /// A securities account's holdings on one day.
    Holdings,
    /// One position of [`Scope::Holdings`].
    Position,
    /// A movement of a security.
    Movement,
    /// An electronic statement document.
    Document,
    /// A payment order.
    Order,
    /// Record: one payment of a batch that is booked as one transaction.
    BatchPart,
    /// Record: a booking (or one payment of it) that is no transaction.
    Entry,
    /// Record: a balance of a statement.
    Balance,
    /// Record: an amount, one per currency.
    AmountInCurrency,
    /// Record: a part of a position.
    SubBalance,
    /// Record: a position the holdings don't count.
    UncountedPosition,
    /// Record: how much of a security a statement starts or ends with.
    SecurityBalance,
    /// Record: a movement that is no entry of the depot.
    UncountedMovement,
    /// Record: the rate of a currency conversion.
    ExchangeRate,
    /// Record: an amount under a name of the bank's.
    NamedAmount,
    /// Record: a fee.
    Charge,
    /// Record: an interest.
    Interest,
    /// Record: a rate of an interest.
    InterestRate,
    /// Record: a reference under a name of the bank's.
    OtherReference,
    /// Record: a block of structured remittance information.
    Remittance,
    /// Record: a document (an invoice) a payment is for.
    ReferredDocument,
    /// Record: an amount of such documents.
    ReferredAmount,
    /// Record: a field of a booking's text that has no other place.
    OtherField,
    /// Record: an entry of a statement that couldn't be read.
    UnreadableEntry,
    /// Record: a credit line named with a balance.
    CreditLine,
    /// Record: how many entries of a statement there are, and their sum.
    EntryTotals,
    /// Record: a limit for what leaves an account.
    AccountLimit,
    /// Record: one of a list that belongs to a record
    /// ([`keys::NESTED`]); has what the records of that list have.
    Nested,
}

impl Scope {
    pub(super) const fn bit(self) -> u64 {
        1 << self as u32
    }
}

/// A key as [`keys::ALL`] lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeySpec {
    pub name: &'static str,
    pub number: u16,
    pub shape: Shape,
    /// The longest value of a text.
    pub max_text: usize,
    /// What the records of a list are.
    pub records: Option<Scope>,
    /// Where the helper may send it; nowhere for what only the app adds.
    pub(super) scopes: u64,
}

impl KeySpec {
    /// Whether the helper may send it as a part of a `scope`.
    pub fn belongs_to(&self, scope: Scope) -> bool {
        self.scopes & scope.bit() != 0
    }

    /// Whether the helper may send it at all.
    pub fn comes_from_the_helper(&self) -> bool {
        self.scopes != 0
    }
}

/// The longest text of `key`.
pub(super) fn max_text(key: u16) -> usize {
    keys::spec(key).map_or(MAX_TEXT, |spec| spec.max_text)
}

impl BankExtras {
    /// Checks that this set may come from the helper as the extras of a
    /// `scope`; what is wrong with it otherwise.
    pub fn check(&self, scope: Scope) -> Result<(), &'static str> {
        if self.items().len() > MAX_ITEMS {
            return Err("too many values");
        }
        for Item { key, value } in self.items() {
            let spec = admitted(*key, value.shape(), scope)?;
            match value {
                Value::Plain(scalar) => check_scalar(spec, scalar)?,
                Value::Records(records) => {
                    if records.is_empty() || records.len() > MAX_RECORDS {
                        return Err("an empty list, or too many records");
                    }
                    let scope = spec.records.ok_or("records of no kind")?;
                    records.iter().try_for_each(|record| check_record(record, scope))?;
                }
            }
        }
        if self.size() > MAX_SIZE {
            return Err("too large");
        }
        Ok(())
    }

    /// How many bytes this set takes encoded, at most; close to it for
    /// texts, which are what can be large. Nothing for an empty set.
    pub fn size(&self) -> usize {
        self.items()
            .iter()
            .map(|item| match &item.value {
                Value::Plain(scalar) => scalar_size(scalar),
                Value::Records(records) => 4 + records.iter().map(Record::size).sum::<usize>(),
            })
            .map(|value| KEY_SIZE + 1 + value)
            .sum()
    }
}

impl Record {
    /// Like [`BankExtras::size`], of one record of a list.
    pub fn size(&self) -> usize {
        1 + self.0.iter().map(|item| KEY_SIZE + scalar_size(&item.value)).sum::<usize>()
    }
}

/// The longest encoding of a key's number.
const KEY_SIZE: usize = 3;

/// The longest encoding of a value of this shape, with its tag.
fn scalar_size(scalar: &Scalar) -> usize {
    1 + match scalar {
        Scalar::Flag => 0,
        Scalar::Number(_) => 10,
        Scalar::Text(text) => 5 + text.len(),
        Scalar::Date(_) => 5,
        Scalar::Moment(_) => 5 + 1 + 3 + 1 + 3,
        Scalar::Decimal(_) => 11,
        Scalar::Currency(_) => 4,
        Scalar::Amount(_) => 15,
    }
}

fn check_record(record: &Record, scope: Scope) -> Result<(), &'static str> {
    if record.0.is_empty() || record.0.len() > MAX_ITEMS {
        return Err("an empty record, or too many values in one");
    }
    let listed = match scope {
        Scope::Nested => Some(nested_scope(record).ok_or("a nested record of no list")?),
        _ => None,
    };
    record.0.iter().try_for_each(|item| {
        let admitted = |scope| admitted(item.key, item.value.shape(), scope);
        let spec = match listed {
            Some(listed) => admitted(Scope::Nested).or_else(|_| admitted(listed))?,
            None => admitted(scope)?,
        };
        check_scalar(spec, &item.value)
    })
}

/// What a record of [`keys::NESTED`] is, by the list it names.
fn nested_scope(record: &Record) -> Option<Scope> {
    record.get(keys::OWNER_NUMBER).filter(|owner| *owner > 0)?;
    let list = u16::try_from(record.get(keys::LIST)?).ok()?;
    keys::spec(list)?.records.filter(|scope| *scope != Scope::Nested)
}

/// The key `number`, if it exists with `shape` and may be in a `scope`.
fn admitted(number: u16, shape: Shape, scope: Scope) -> Result<&'static KeySpec, &'static str> {
    let spec = keys::spec(number).ok_or("unknown key")?;
    if spec.shape != shape {
        return Err("a value of another shape");
    }
    if spec.scopes & scope.bit() == 0 {
        return Err("a key that doesn't belong here");
    }
    Ok(spec)
}

fn check_scalar(spec: &KeySpec, scalar: &Scalar) -> Result<(), &'static str> {
    let Scalar::Text(text) = scalar else { return Ok(()) };
    if text.trim().is_empty() {
        return Err("a blank text");
    }
    if text.len() > spec.max_text {
        return Err("a text that is too long");
    }
    if text.contains('\0') {
        return Err("a NUL character");
    }
    Ok(())
}
