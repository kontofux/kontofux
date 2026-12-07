/* held_ref.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The backend's reference to an order the bank holds
//! (`HeldStandingOrder::backend_ref`, `HeldTransfer::backend_ref`): the
//! order as the bank listed it, with its id, the schedule and execution
//! time of a standing order and the document it was listed with.
//!
//! A change, suspension or deletion is prepared offline, in another helper
//! run than the listing; the library needs the listed order for that (a
//! suspension always, a deletion where the bank asks for the order's data,
//! and every order on a standing order names its schedule exactly as
//! listed). So the listing hands the whole order to the app inside the
//! reference, and the app carries it back unchanged.
//!
//! References are versioned ([`HELD_REF_PREFIX`]), base64url-encoded
//! postcard, at most [`MAX_HELD_REF_LEN`] bytes: an order whose reference
//! would be longer is not offered for any action. They come back from the
//! app's database, so they are read strictly (fail closed): anything this
//! backend didn't write is refused before anything is prepared.

use base64ct::{Base64UrlUnpadded, Encoding};
use kontofux_banking::validate::MAX_HELD_REF_LEN;
use kontofux_banking::BankError;
use kontofux_fints_banking::ops::{
    Payload, PayloadFormat, PendingTransfer, ScheduleUnit, StandingOrder, StandingOrderSchedule,
};
use kontofux_fints_banking::{AccountRef, OrderId, SepaDescriptor, Time, VirtualDate};
use serde::{Deserialize, Serialize};

use crate::orders::invalid;

/// The version prefix of every held-order reference this backend hands out.
pub const HELD_REF_PREFIX: &str = "h1.";

/// What a reference holds.
#[derive(Serialize, Deserialize)]
enum Held {
    Standing { order_id: String, schedule: Schedule, time: Option<(u8, u8, u8)>, document: Document },
    Transfer { order_id: String, document: Document },
}

/// A standing order's schedule as the bank listed it (virtual dates
/// included, so that 31 April stays 31 April).
#[derive(Serialize, Deserialize)]
struct Schedule {
    weekly: bool,
    every: u8,
    day: u8,
    first: (u16, u8, u8),
    last: Option<(u16, u8, u8)>,
}

/// The pain.001 document the order was listed with.
#[derive(Serialize, Deserialize)]
struct Document {
    schema: String,
    bytes: Vec<u8>,
}

/// The reference to the listed standing order `order`; `None` if it can't
/// be named: no id, no SEPA document, or a reference beyond the bound.
pub fn of_standing_order(order: &StandingOrder) -> Option<String> {
    let schedule = order.schedule();
    let unit = match schedule.unit() {
        ScheduleUnit::Monthly => false,
        ScheduleUnit::Weekly => true,
        #[allow(unreachable_patterns)]
        _ => return None,
    };
    encode(&Held::Standing {
        order_id: order.order_id()?.as_str().to_owned(),
        schedule: Schedule {
            weekly: unit,
            every: schedule.every(),
            day: schedule.day(),
            first: parts(schedule.first()),
            last: schedule.last().map(parts),
        },
        time: order.execution_time().map(|time| (time.hour(), time.minute(), time.second())),
        document: document(order.document()?)?,
    })
}

/// The reference to the listed transfer on a later date `order`; `None` as
/// for [`of_standing_order`].
pub fn of_scheduled_transfer(order: &PendingTransfer) -> Option<String> {
    encode(&Held::Transfer { order_id: order.order_id()?.as_str().to_owned(), document: document(order.document()?)? })
}

/// The standing order of `account` that `reference` names, as the bank
/// listed it.
///
/// # Errors
///
/// [`kontofux_banking::BankErrorKind::InvalidRequest`] for a reference
/// this backend didn't write, or one to a transfer.
pub fn standing_order(account: AccountRef, reference: &str) -> Result<StandingOrder, BankError> {
    let refused = || invalid("the standing order's reference");
    let Some(Held::Standing { order_id, schedule, time, document }) = decode(reference) else {
        return Err(refused());
    };
    let order_id = OrderId::new(&order_id).map_err(|_| refused())?;
    let mut order =
        StandingOrder::from_order_id(account, order_id, bank_schedule(&schedule)?).with_document(payload(document)?);
    if let Some((hour, minute, second)) = time {
        order = order.with_execution_time(Time::new(hour, minute, second).map_err(|_| refused())?);
    }
    Ok(order)
}

/// The transfer on a later date of `account` that `reference` names, as
/// the bank listed it.
///
/// # Errors
///
/// As [`standing_order`].
pub fn scheduled_transfer(account: AccountRef, reference: &str) -> Result<PendingTransfer, BankError> {
    let Some(Held::Transfer { order_id, document }) = decode(reference) else {
        return Err(invalid("the transfer's reference"));
    };
    let order_id = OrderId::new(&order_id).map_err(|_| invalid("the transfer's reference"))?;
    Ok(PendingTransfer::from_order_id(account, order_id).with_document(payload(document)?))
}

/// The bank's id of the held order `reference` names; `None` for a
/// reference this backend didn't write.
pub fn order_id(reference: &str) -> Option<String> {
    match decode(reference)? {
        Held::Standing { order_id, .. } | Held::Transfer { order_id, .. } => Some(order_id),
    }
}

fn document(payload: &Payload) -> Option<Document> {
    match payload.format() {
        PayloadFormat::Sepa(schema) => {
            Some(Document { schema: schema.as_str().to_owned(), bytes: payload.bytes().to_vec() })
        }
        _ => None,
    }
}

fn payload(document: Document) -> Result<Payload, BankError> {
    let schema = SepaDescriptor::new(&document.schema).map_err(|_| invalid("the listed order's schema"))?;
    Ok(Payload::new(PayloadFormat::Sepa(schema), document.bytes))
}

fn parts(date: VirtualDate) -> (u16, u8, u8) {
    (date.year(), date.month(), date.day())
}

fn virtual_date((year, month, day): (u16, u8, u8)) -> Result<VirtualDate, BankError> {
    VirtualDate::new(year, month, day).map_err(|_| invalid("the listed schedule"))
}

fn bank_schedule(schedule: &Schedule) -> Result<StandingOrderSchedule, BankError> {
    let first = virtual_date(schedule.first)?;
    let listed = if schedule.weekly {
        StandingOrderSchedule::weekly(first, schedule.every, schedule.day)
    } else {
        StandingOrderSchedule::monthly(first, schedule.every, schedule.day)
    }
    .map_err(|_| invalid("the listed schedule"))?;
    match schedule.last {
        Some(last) => Ok(listed.until(virtual_date(last)?)),
        None => Ok(listed),
    }
}

fn encode(held: &Held) -> Option<String> {
    let bytes = postcard::to_allocvec(held).ok()?;
    let reference = format!("{HELD_REF_PREFIX}{}", Base64UrlUnpadded::encode_string(&bytes));
    (reference.len() <= MAX_HELD_REF_LEN).then_some(reference)
}

/// What `reference` holds; `None` for anything this backend didn't write.
fn decode(reference: &str) -> Option<Held> {
    if reference.len() > MAX_HELD_REF_LEN {
        return None;
    }
    let bytes = Base64UrlUnpadded::decode_vec(reference.strip_prefix(HELD_REF_PREFIX)?).ok()?;
    match postcard::take_from_bytes(&bytes) {
        Ok((held, [])) => Some(held),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use kontofux_fints_banking::{Date, Iban};

    use super::*;

    const SCHEMA: &str = "urn:iso:std:iso:20022:tech:xsd:pain.001.001.09";

    fn account() -> AccountRef {
        AccountRef::sepa(Iban::parse("DE89370400440532013000").unwrap(), None)
    }

    fn listed_document() -> Payload {
        Payload::new(PayloadFormat::Sepa(SepaDescriptor::new(SCHEMA).unwrap()), b"<Document/>".to_vec())
    }

    fn standing(id: &str) -> StandingOrder {
        let april = StandingOrderSchedule::monthly(VirtualDate::new(2027, 4, 31).unwrap(), 1, 99)
            .unwrap()
            .until(Date::new(2028, 3, 31).unwrap());
        StandingOrder::from_order_id(account(), OrderId::new(id).unwrap(), april)
            .with_document(listed_document())
            .with_execution_time(Time::new(7, 30, 0).unwrap())
    }

    #[test]
    fn a_listed_standing_order_comes_back_exactly_as_listed() {
        let listed = standing("STO-1");
        let reference = of_standing_order(&listed).unwrap();
        assert!(reference.starts_with(HELD_REF_PREFIX));
        assert_eq!(standing_order(account(), &reference).unwrap(), listed, "31 April stays 31 April");
    }

    #[test]
    fn a_listed_transfer_comes_back_exactly_as_listed() {
        let listed =
            PendingTransfer::from_order_id(account(), OrderId::new("CSE-1").unwrap()).with_document(listed_document());
        let reference = of_scheduled_transfer(&listed).unwrap();
        assert_eq!(scheduled_transfer(account(), &reference).unwrap(), listed);
    }

    #[test]
    fn an_order_without_its_document_or_beyond_the_bound_gets_no_reference() {
        let bare = StandingOrder::from_order_id(
            account(),
            OrderId::new("STO-1").unwrap(),
            standing("STO-1").schedule().clone(),
        );
        assert_eq!(of_standing_order(&bare), None);
        let huge =
            Payload::new(PayloadFormat::Sepa(SepaDescriptor::new(SCHEMA).unwrap()), vec![b'x'; MAX_HELD_REF_LEN]);
        assert_eq!(of_standing_order(&standing("STO-1").with_document(huge)), None);
    }

    #[test]
    fn references_this_backend_didnt_write_are_refused() {
        let reference = of_standing_order(&standing("STO-1")).unwrap();
        let body = reference.strip_prefix(HELD_REF_PREFIX).unwrap();
        let mut truncated = reference.clone();
        truncated.truncate(reference.len() - 4);
        for foreign in [
            "STO-1".to_owned(),
            body.to_owned(),
            format!("h2.{body}"),
            format!("{HELD_REF_PREFIX}!!"),
            truncated,
            format!("{reference}AAAA"),
            "h".repeat(MAX_HELD_REF_LEN + 1),
        ] {
            assert!(standing_order(account(), &foreign).is_err(), "{foreign:.40}");
        }
        assert!(scheduled_transfer(account(), &reference).is_err(), "a standing order is no transfer");
    }
}
