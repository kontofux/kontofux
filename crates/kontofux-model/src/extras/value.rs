/* extras/value.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The values of a [`BankExtras`](super::BankExtras), by shape.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{Record, Shape};
use crate::{Currency, Date, Decimal, Money};

/// A plain value. Part of the on-disk format: a new variant, or a change of
/// one, needs a new schema version (see the module documentation).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scalar {
    Flag,
    Number(i64),
    Text(Box<str>),
    Date(Date),
    Moment(Moment),
    Decimal(Decimal),
    Currency(Currency),
    Amount(ExactAmount),
}

impl Scalar {
    pub(super) fn shape(&self) -> Shape {
        match self {
            Scalar::Flag => Shape::Flag,
            Scalar::Number(_) => Shape::Number,
            Scalar::Text(_) => Shape::Text,
            Scalar::Date(_) => Shape::Date,
            Scalar::Moment(_) => Shape::Moment,
            Scalar::Decimal(_) => Shape::Decimal,
            Scalar::Currency(_) => Shape::Currency,
            Scalar::Amount(_) => Shape::Amount,
        }
    }
}

/// The value of a key: plain, or a list of records of plain values (which
/// is why this is a type of its own: a record can't hold another list).
/// Part of the on-disk format like [`Scalar`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Value {
    Plain(Scalar),
    Records(Box<[Record]>),
}

impl Value {
    pub(super) fn shape(&self) -> Shape {
        match self {
            Value::Plain(scalar) => scalar.shape(),
            Value::Records(_) => Shape::Records,
        }
    }
}

/// An exact amount in a currency as the bank wrote it, also one that
/// [`Money`] can't hold (a tenth of a cent). Equality is numeric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ExactAmount {
    pub value: Decimal,
    pub currency: Currency,
}

impl ExactAmount {
    /// `amount` exactly; `None` for the one amount a [`Decimal`] can't hold
    /// (`i64::MIN` minor units).
    pub fn of(amount: Money) -> Option<ExactAmount> {
        let currency = amount.currency();
        let scale = u8::try_from(currency.exponent()).ok()?;
        Some(ExactAmount { value: Decimal::new(amount.minor(), scale).ok()?, currency })
    }

    /// The same amount in the minor unit of its currency, if it is a whole
    /// number of them that fits.
    pub fn to_money(self) -> Option<Money> {
        let value = self.value.normalized();
        let places = self.currency.exponent().checked_sub(u32::from(value.scale()))?;
        let minor = value.mantissa().checked_mul(10i64.checked_pow(places)?)?;
        Some(Money::from_minor(minor, self.currency))
    }

    /// The same amount without its sign.
    pub fn abs(self) -> ExactAmount {
        ExactAmount { value: if self.value.is_negative() { -self.value } else { self.value }, ..self }
    }
}

/// A time of day, with its offset from UTC where the bank gives one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "TimeParts", into = "TimeParts")]
pub struct TimeOfDay {
    seconds: u32,
    offset_minutes: Option<i16>,
}

/// [`TimeOfDay`] as stored, before its invariants are checked.
#[derive(Serialize, Deserialize)]
#[serde(rename = "TimeOfDay")]
struct TimeParts {
    seconds: u32,
    offset_minutes: Option<i16>,
}

/// A time of day that doesn't exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidMoment;

impl fmt::Display for InvalidMoment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a time of day")
    }
}

impl std::error::Error for InvalidMoment {}

impl TimeOfDay {
    /// The largest offset from UTC, in minutes (as in XML schema dates).
    const MAX_OFFSET: i16 = 14 * 60;

    /// `seconds` after midnight, `offset_minutes` east of UTC.
    pub const fn new(seconds: u32, offset_minutes: Option<i16>) -> Result<TimeOfDay, InvalidMoment> {
        let offset_ok = match offset_minutes {
            Some(offset) => offset >= -Self::MAX_OFFSET && offset <= Self::MAX_OFFSET,
            None => true,
        };
        if seconds < 24 * 60 * 60 && offset_ok {
            Ok(TimeOfDay { seconds, offset_minutes })
        } else {
            Err(InvalidMoment)
        }
    }

    /// Seconds after midnight.
    pub const fn seconds(self) -> u32 {
        self.seconds
    }

    /// Minutes east of UTC; `None` if the bank didn't say (its local time).
    pub const fn offset_minutes(self) -> Option<i16> {
        self.offset_minutes
    }
}

impl From<TimeOfDay> for TimeParts {
    fn from(time: TimeOfDay) -> Self {
        TimeParts { seconds: time.seconds, offset_minutes: time.offset_minutes }
    }
}

impl TryFrom<TimeParts> for TimeOfDay {
    type Error = InvalidMoment;

    fn try_from(parts: TimeParts) -> Result<Self, Self::Error> {
        TimeOfDay::new(parts.seconds, parts.offset_minutes)
    }
}

/// A day, and the time on it where the bank said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Moment {
    pub date: Date,
    pub time: Option<TimeOfDay>,
}
