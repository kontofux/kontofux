/* depot/uncounted.rs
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

//! What a bank lists in a depot's statements that the depot doesn't count:
//! positions of nothing or less than nothing, movements without a quantity,
//! and whatever doesn't fit a security or the limits. They join those the
//! backend couldn't represent, in the same list and the same form.

use super::merge::{MovementDirection, MovementIndicator, SyncMovement, SyncPosition, SyncSecurity};
use crate::extras::{keys, ExactAmount, Key, Moment, Record, RecordBuilder, MAX_EXTRAS_RECORDS};
use crate::{BankExtras, Date, Money};

/// Records for one list of a statement, each with what the bank says about
/// it beyond plain values.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Uncounted {
    records: Vec<(Record, BankExtras)>,
    left_out: usize,
}

impl Uncounted {
    /// Keeps a position, as far as there is room.
    pub(super) fn position(&mut self, position: &SyncPosition) {
        self.add(|| {
            let (first, others) = match position.market_values.split_first() {
                Some((first, others)) => (Some(*first), others),
                None => (None, &[][..]),
            };
            let about = with_market_values(&position.extras, others.iter().copied());
            let mut record = Record::builder();
            identity(&mut record, &position.security);
            record
                .plain_values(&position.security.extras)
                .plain_values(&about)
                .text(keys::KIND_CODE, position.security.type_code.as_deref())
                .quantity(&position.quantity)
                .price((keys::PRICE, keys::PRICE_PERCENT), position.price)
                .price((keys::COST_PER_UNIT, keys::COST_PERCENT), position.cost_price)
                .put(keys::PURCHASED_ON, position.purchase_date)
                .put(keys::AMOUNT, first.and_then(ExactAmount::of));
            day(&mut record, &about, keys::PRICE_QUOTED_AT, position.price_date);
            (record, about)
        });
    }

    /// Keeps a movement, as far as there is room.
    pub(super) fn movement(&mut self, movement: &SyncMovement) {
        self.add(|| {
            let mut record = Record::builder();
            identity(&mut record, &movement.security);
            let direction = match movement.direction {
                MovementDirection::Receipt => 1,
                MovementDirection::Delivery => 2,
            };
            record
                .plain_values(&movement.extras)
                .quantity(&movement.quantity)
                .price((keys::PRICE, keys::PRICE_PERCENT), movement.price)
                .put(keys::DIRECTION, direction)
                .put(keys::MOVEMENT_KIND, kind_number(movement.indicator))
                .put(keys::SETTLEMENT, movement.settlement.and_then(ExactAmount::of))
                .mark(keys::REVERSAL, movement.reversal)
                .text(keys::NOTES, &*movement.narrative);
            day(&mut record, &movement.extras, keys::TRADED_AT, movement.trade_date);
            day(&mut record, &movement.extras, keys::SETTLED_AT, movement.settlement_date);
            (record, movement.extras.clone())
        });
    }

    fn add(&mut self, record: impl FnOnce() -> (RecordBuilder, BankExtras)) {
        if self.records.len() >= MAX_EXTRAS_RECORDS {
            self.left_out += 1;
            return;
        }
        let (record, about) = record();
        self.records.extend(record.build().map(|record| (record, about)));
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// `extras`, those of the statement, with these records after the ones
    /// its `list` has.
    pub(crate) fn added_to(self, extras: &BankExtras, list: Key<[Record]>) -> BankExtras {
        if self.is_empty() {
            return extras.clone();
        }
        let mut records = extras.records(list).to_vec();
        let mut nested = extras.records(keys::NESTED).to_vec();
        let mut left_out = self.left_out;
        for ((record, about), owner) in self.records.into_iter().zip(records.len() as i64 + 1..) {
            if records.len() >= MAX_EXTRAS_RECORDS {
                left_out += 1;
                continue;
            }
            records.push(record);
            nested.extend(about.lists_of(owner));
        }
        let beyond = nested.len().saturating_sub(MAX_EXTRAS_RECORDS);
        nested.truncate(MAX_EXTRAS_RECORDS);
        let left_out = extras.get(keys::RECORDS_LEFT_OUT).unwrap_or(0) + (left_out + beyond) as i64;
        let mut joined = extras.edit();
        joined
            .records(list, records)
            .records(keys::NESTED, nested)
            .put(keys::RECORDS_LEFT_OUT, Some(left_out).filter(|count| *count > 0));
        joined.build()
    }
}

/// `extras` of a position with its `values` in other currencies than the one
/// its field has.
pub(super) fn with_market_values(extras: &BankExtras, values: impl Iterator<Item = Money>) -> BankExtras {
    let mut values = values.peekable();
    if values.peek().is_none() {
        return extras.clone();
    }
    let record = |value: Money| {
        let mut record = Record::builder();
        record.put(keys::AMOUNT, ExactAmount::of(value));
        record.build()
    };
    let records = extras.records(keys::MARKET_VALUES).iter().cloned();
    let records = values.filter_map(record).chain(records).collect();
    let mut extras = extras.edit();
    extras.records(keys::MARKET_VALUES, records);
    extras.build()
}

/// The number of `indicator` in [`keys::MOVEMENT_KIND`].
pub(super) fn kind_number(indicator: MovementIndicator) -> i64 {
    match indicator {
        MovementIndicator::Settlement => 1,
        MovementIndicator::CorporateAction => 2,
        MovementIndicator::Collateral => 3,
        MovementIndicator::Lending => 4,
        MovementIndicator::Other => 5,
    }
}

fn identity(record: &mut RecordBuilder, security: &SyncSecurity) {
    record
        .text(keys::NAME, &*security.name)
        .text(keys::ISIN, security.isin.as_ref().map(|isin| isin.as_str()))
        .text(keys::WKN, security.wkn.as_ref().map(|wkn| wkn.as_str()));
}

/// Sets `key` to `date`, unless `about` says it with a time.
fn day(record: &mut RecordBuilder, about: &BankExtras, key: Key<Moment>, date: Option<Date>) {
    if about.get(key).is_none() {
        record.put(key, date.map(|date| Moment { date, time: None }));
    }
}
