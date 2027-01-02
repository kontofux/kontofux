/* orders/tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use kontofux_model::{
    Currency, DebitDetails, ExemptionDetails, HeldExemptionOrder, HeldPayment, HeldStandingOrder, HeldTransfer,
    MaritalStatus, ReturnReason, StandingOrderPeriod, StandingOrderSchedule, TrustedPayee, TrustedPayeeDetails,
};

use super::*;
use crate::validate::{Validate, MAX_HELD_REF_LEN};

fn payment(minor: i64) -> PaymentRequest {
    PaymentRequest {
        order_ref: 1,
        account: AccountRef { iban: Some("DE89370400440532013000".into()), ..AccountRef::default() },
        kind: PaymentKind::Standard,
        payee_name: "Jürgen Müller".into(),
        payee_iban: "DE02120300000000202051".into(),
        payee_bic: None,
        amount: Money::from_minor(minor, Currency::EUR),
        purpose: "Miete März".into(),
        end_to_end_reference: "E2E".into(),
    }
}

fn prepared(payment: &PaymentRequest) -> PreparedOrder {
    PreparedOrder {
        summary: OrderSummary {
            kind: OrderKind::Transfer(payment.kind),
            account_iban: payment.account.iban.clone(),
            ordering_name: "Erika Mustermann".into(),
            payee_name: payment.payee_name.clone(),
            payee_iban: payment.payee_iban.clone(),
            payee_bic: payment.payee_bic.clone(),
            amount: payment.amount,
            purpose: "Miete Maerz".into(),
            end_to_end_reference: Some(payment.end_to_end_reference.clone()),
            price: None,
        },
        conversions: vec![FieldConversion {
            field: OrderField::Purpose,
            original: payment.purpose.clone(),
            sent: "Miete Maerz".into(),
        }],
        recipe: vec![1, 2, 3],
    }
}

fn schedule(day: u8) -> StandingOrderSchedule {
    StandingOrderSchedule {
        period: StandingOrderPeriod::Monthly,
        cycle: 1,
        execution_day: day,
        first_execution: Date::new(2026, 12, u32::from(day)),
        last_execution: None,
    }
}

fn standing_order() -> StandingOrderRequest {
    let payment = payment(75_000);
    StandingOrderRequest {
        order_ref: 2,
        account: payment.account,
        payee_name: "Hausverwaltung".into(),
        payee_iban: payment.payee_iban,
        payee_bic: None,
        amount: payment.amount,
        purpose: "Miete".into(),
        end_to_end_reference: "KFX-STO".into(),
        schedule: schedule(1),
    }
}

fn held_payment() -> HeldPayment {
    HeldPayment {
        payee_name: "Hausverwaltung".into(),
        payee_iban: "DE02120300000000202051".into(),
        payee_bic: None,
        amount: Money::from_minor(75_000, Currency::EUR),
        purpose: "Miete".into(),
        end_to_end_reference: Some("KFX-STO".into()),
    }
}

fn held_standing_order() -> HeldStandingOrder {
    HeldStandingOrder { backend_ref: "STO-1".into(), payment: held_payment(), schedule: schedule(1) }
}

fn held_transfer() -> HeldTransfer {
    HeldTransfer {
        backend_ref: "CSE-1".into(),
        payment: held_payment(),
        execution_date: Date::new(2026, 12, 10).unwrap(),
    }
}

/// The prepared order of `order` as a backend writes it, converting
/// nothing.
fn prepared_as_written(order: &OrderRequest) -> PreparedOrder {
    let held = |p: &HeldPayment| {
        (
            p.payee_name.clone(),
            p.payee_iban.clone(),
            p.payee_bic.clone(),
            p.amount,
            p.purpose.clone(),
            p.end_to_end_reference.clone(),
        )
    };
    let (payee_name, payee_iban, payee_bic, amount, purpose, end_to_end_reference) = match order {
        OrderRequest::Transfer(p) | OrderRequest::ChangeScheduled { order: p, .. } => (
            p.payee_name.clone(),
            p.payee_iban.clone(),
            p.payee_bic.clone(),
            p.amount,
            p.purpose.clone(),
            Some(p.end_to_end_reference.clone()),
        ),
        OrderRequest::StandingOrder(o) | OrderRequest::ChangeStandingOrder { order: o, .. } => (
            o.payee_name.clone(),
            o.payee_iban.clone(),
            o.payee_bic.clone(),
            o.amount,
            o.purpose.clone(),
            Some(o.end_to_end_reference.clone()),
        ),
        OrderRequest::SuspendStandingOrder { held: h, .. } | OrderRequest::DeleteStandingOrder { held: h, .. } => {
            held(&h.payment)
        }
        OrderRequest::DeleteScheduled { held: h, .. } => held(&h.payment),
        OrderRequest::ReturnDebit { payment, .. } => held(payment),
        OrderRequest::TrustedPayee { order, .. } => {
            let zero = Money::zero(Currency::EUR);
            match (order.details().cloned(), order.entry().cloned()) {
                (Some(to), _) => (to.name, to.iban, to.bic, zero, String::new(), None),
                (None, Some(entry)) => {
                    let (name, iban) = (entry.name.unwrap_or_default(), entry.iban.unwrap_or_default());
                    (name, iban, entry.bic, zero, String::new(), None)
                }
                (None, None) => unreachable!(),
            }
        }
        OrderRequest::Exemption { order, .. } => {
            (String::new(), String::new(), None, order.amount(), String::new(), None)
        }
    };
    let account = order.account();
    PreparedOrder {
        summary: OrderSummary {
            kind: order.kind(),
            account_iban: account.and_then(|account| account.iban.clone()),
            ordering_name: if account.is_some() { "Erika Mustermann".into() } else { String::new() },
            payee_name,
            payee_iban,
            payee_bic,
            amount,
            purpose,
            end_to_end_reference,
            price: None,
        },
        conversions: vec![],
        recipe: vec![1],
    }
}

fn debit_return() -> OrderRequest {
    OrderRequest::ReturnDebit {
        order_ref: 6,
        account: payment(1).account,
        payment: held_payment(),
        details: DebitDetails {
            booked_on: Date::new(2026, 12, 1).unwrap(),
            booked_time: None,
            bank_id: Some("D-1".into()),
            transaction_code: Some("NDDT+105".into()),
            mandate_reference: Some("MANDAT-7".into()),
            creditor_id: Some("DE98ZZZ09999999999".into()),
            value_date: Date::new(2026, 12, 2),
        },
        reason: ReturnReason::Disputed,
    }
}

fn trusted_entry() -> TrustedPayee {
    TrustedPayee {
        id: "1".into(),
        entry_name: Some("Miete".into()),
        name: Some("Hausverwaltung".into()),
        iban: Some("DE02120300000000202051".into()),
        bic: None,
    }
}

fn trusted_details() -> TrustedPayeeDetails {
    TrustedPayeeDetails {
        entry_name: "Wohnung".into(),
        name: "Hausverwaltung Nord".into(),
        iban: "DE89370400440532013000".into(),
        bic: Some("COBADEFFXXX".into()),
    }
}

fn trusting(order: TrustedPayeeOrder) -> OrderRequest {
    OrderRequest::TrustedPayee { order_ref: 7, order }
}

fn trusted_orders() -> [OrderRequest; 3] {
    [
        trusting(TrustedPayeeOrder::Add(trusted_details())),
        trusting(TrustedPayeeOrder::Change { entry: trusted_entry(), details: trusted_details() }),
        trusting(TrustedPayeeOrder::Remove(trusted_entry())),
    ]
}

/// Every field of the entry and of what it is to say: what the user saw is
/// what goes.
#[test]
fn a_prepared_order_on_a_trusted_payee_keeps_every_field() {
    fn entry_of(summary: &mut OrderSummary) -> &mut TrustedPayee {
        let OrderKind::TrustedPayee(order) = &mut summary.kind else { unreachable!() };
        let (TrustedPayeeOrder::Change { entry, .. } | TrustedPayeeOrder::Remove(entry)) = &mut **order else {
            unreachable!()
        };
        entry
    }
    fn details_of(summary: &mut OrderSummary) -> &mut TrustedPayeeDetails {
        let OrderKind::TrustedPayee(order) = &mut summary.kind else { unreachable!() };
        let (TrustedPayeeOrder::Change { details, .. } | TrustedPayeeOrder::Add(details)) = &mut **order else {
            unreachable!()
        };
        details
    }
    let of_entry: [fn(&mut OrderSummary); 5] = [
        |summary| entry_of(summary).id = "2".into(),
        |summary| entry_of(summary).entry_name = None,
        |summary| entry_of(summary).name = Some("Other".into()),
        |summary| entry_of(summary).iban = None,
        |summary| entry_of(summary).bic = Some("COBADEFFXXX".into()),
    ];
    let of_details: [fn(&mut OrderSummary); 4] = [
        |summary| details_of(summary).entry_name.push('x'),
        |summary| details_of(summary).name.push('x'),
        |summary| details_of(summary).iban = "DE02120300000000202051".into(),
        |summary| details_of(summary).bic = None,
    ];
    let shown: [fn(&mut OrderSummary); 7] = [
        |summary| summary.payee_name.push('x'),
        |summary| summary.payee_iban.push('x'),
        |summary| summary.payee_bic = Some("DEUTDEFFXXX".into()),
        |summary| summary.amount = Money::from_minor(1, Currency::EUR),
        |summary| summary.purpose.push('x'),
        |summary| summary.account_iban = Some("DE02120300000000202051".into()),
        |summary| summary.ordering_name.push('x'),
    ];
    for order in trusted_orders() {
        let prepared = prepared_as_written(&order);
        assert_eq!(prepared.check_describes(&order), Ok(()));
        assert!(prepared.validate().is_ok() && order.validate().is_ok());
        let OrderRequest::TrustedPayee { order: what, .. } = &order else { unreachable!() };
        let changes = [
            shown.as_slice(),
            if what.entry().is_some() { &of_entry } else { &[] },
            if what.details().is_some() { &of_details } else { &[] },
        ];
        for change in changes.into_iter().flatten() {
            let mut other = prepared.clone();
            change(&mut other.summary);
            assert!(other.check_describes(&order).is_err(), "{other:?}");
        }
        for other in trusted_orders().iter().filter(|other| **other != order) {
            assert!(prepared.check_describes(other).is_err());
        }
        let mut converted = prepared.clone();
        converted.conversions.push(FieldConversion {
            field: OrderField::EntryName,
            original: "Miete".into(),
            sent: "Miet".into(),
        });
        assert!(converted.check_describes(&order).is_err());
    }
}

#[test]
fn an_order_on_a_trusted_payee_is_valid_and_pays_nothing() {
    let invalid = [
        TrustedPayeeOrder::Add(TrustedPayeeDetails { iban: "DE03120300000000202051".into(), ..trusted_details() }),
        TrustedPayeeOrder::Remove(TrustedPayee { id: String::new(), ..trusted_entry() }),
    ];
    for order in invalid {
        let order = trusting(order);
        assert!(order.validate().is_err());
        assert!(prepared_as_written(&order).validate().is_err());
    }
    let mut paying = prepared_as_written(&trusted_orders()[0]);
    paying.summary.amount = Money::from_minor(1, Currency::EUR);
    assert!(paying.validate().is_err());
    let mut transfer = prepared(&payment(1));
    transfer.summary.amount = Money::zero(Currency::EUR);
    assert!(transfer.validate().is_err(), "only such an order pays nothing");
}

#[test]
fn only_an_order_on_a_listed_entry_is_compared_before_it_is_sent() {
    for (orders, list) in [(trusted_orders(), Progress::TrustedPayees), (exemptions(), Progress::ExemptionOrders)] {
        let compared: Vec<Option<Progress>> = orders.iter().map(OrderRequest::compared_list).collect();
        assert_eq!(compared, [None, Some(list), Some(list)]);
    }
    assert_eq!(OrderRequest::Transfer(payment(1)).compared_list(), None);
}

fn held_exemption() -> HeldExemptionOrder {
    HeldExemptionOrder {
        id: "1".into(),
        bank_code: Some("70022200".into()),
        valid_from: Date::new(2026, 1, 1).unwrap(),
        valid_to: None,
        amount: Money::from_minor(30_000, Currency::EUR),
        marital_status: Some(MaritalStatus::MarriedJointly),
        submitted: Date::new(2025, 12, 3),
    }
}

fn declared() -> ExemptionDetails {
    ExemptionDetails {
        amount: Money::from_minor(20_000, Currency::EUR),
        valid_from: Date::new(2026, 1, 1).unwrap(),
        valid_to: Date::new(2026, 12, 31),
        marital_status: MaritalStatus::MarriedJointly,
        partner_consent: true,
    }
}

fn exempting(order: ExemptionChange) -> OrderRequest {
    let listed_times = if order.held().is_some() { 2 } else { 0 };
    OrderRequest::Exemption { order_ref: 8, order, listed_times }
}

fn exemptions() -> [OrderRequest; 3] {
    [
        exempting(ExemptionChange::Create(declared())),
        exempting(ExemptionChange::Change { held: held_exemption(), details: declared() }),
        exempting(ExemptionChange::Delete { held: held_exemption(), partner_consent: true }),
    ]
}

/// What the user declared and every word about the order at the bank is what
/// goes, the partner's agreement above all.
#[test]
fn a_prepared_exemption_order_keeps_every_field() {
    fn order_of(summary: &mut OrderSummary) -> &mut ExemptionChange {
        let OrderKind::Exemption(order) = &mut summary.kind else { unreachable!() };
        order
    }
    fn held_of(summary: &mut OrderSummary) -> &mut HeldExemptionOrder {
        let (ExemptionChange::Change { held, .. } | ExemptionChange::Delete { held, .. }) = order_of(summary) else {
            unreachable!()
        };
        held
    }
    fn details_of(summary: &mut OrderSummary) -> &mut ExemptionDetails {
        let (ExemptionChange::Change { details, .. } | ExemptionChange::Create(details)) = order_of(summary) else {
            unreachable!()
        };
        details
    }
    let of_held: [fn(&mut OrderSummary); 7] = [
        |summary| held_of(summary).id = "2".into(),
        |summary| held_of(summary).bank_code = None,
        |summary| held_of(summary).valid_from = Date::new(2026, 1, 2).unwrap(),
        |summary| held_of(summary).valid_to = Date::new(2026, 12, 31),
        |summary| held_of(summary).amount = Money::from_minor(1, Currency::EUR),
        |summary| held_of(summary).marital_status = None,
        |summary| held_of(summary).submitted = None,
    ];
    let of_details: [fn(&mut OrderSummary); 5] = [
        |summary| details_of(summary).amount = Money::from_minor(1, Currency::EUR),
        |summary| details_of(summary).valid_from = Date::new(2026, 1, 2).unwrap(),
        |summary| details_of(summary).valid_to = None,
        |summary| details_of(summary).marital_status = MaritalStatus::Widowed,
        |summary| details_of(summary).partner_consent = false,
    ];
    let consent: [fn(&mut OrderSummary); 1] = [|summary| {
        let ExemptionChange::Delete { partner_consent, .. } = order_of(summary) else { unreachable!() };
        *partner_consent = false;
    }];
    let shown: [fn(&mut OrderSummary); 7] = [
        |summary| summary.amount = Money::from_minor(1, Currency::EUR),
        |summary| summary.payee_name.push('x'),
        |summary| summary.payee_iban.push('x'),
        |summary| summary.payee_bic = Some("DEUTDEFFXXX".into()),
        |summary| summary.purpose.push('x'),
        |summary| summary.account_iban = Some("DE02120300000000202051".into()),
        |summary| summary.end_to_end_reference = Some("E2E".into()),
    ];
    for order in exemptions() {
        let prepared = prepared_as_written(&order);
        assert_eq!(prepared.check_describes(&order), Ok(()));
        let OrderRequest::Exemption { order: what, .. } = &order else { unreachable!() };
        let changes = [
            shown.as_slice(),
            if what.held().is_some() { &of_held } else { &[] },
            if what.details().is_some() { &of_details } else { &consent },
        ];
        for change in changes.into_iter().flatten() {
            let mut other = prepared.clone();
            change(&mut other.summary);
            assert!(other.check_describes(&order).is_err(), "{other:?}");
        }
        for other in exemptions().iter().filter(|other| **other != order) {
            assert!(prepared.check_describes(other).is_err());
        }
        for shown in [format!("{order:?}"), format!("{prepared:?}")] {
            assert!(!shown.contains("200") && !shown.contains("300") && !shown.contains("Married"), "{shown}");
        }
    }
}

/// Exempting nothing is an order, too; a negative amount, a missing agreement
/// or an order the bank didn't list isn't.
#[test]
fn an_exemption_order_is_checked_by_the_service_too() {
    let nothing = ExemptionDetails { amount: Money::zero(Currency::EUR), ..declared() };
    let nothing = exempting(ExemptionChange::Create(nothing));
    assert!(nothing.validate().is_ok() && prepared_as_written(&nothing).validate().is_ok());
    for invalid in [
        ExemptionChange::Create(ExemptionDetails { amount: Money::from_minor(-1, Currency::EUR), ..declared() }),
        ExemptionChange::Create(ExemptionDetails { partner_consent: false, ..declared() }),
        ExemptionChange::Delete { held: held_exemption(), partner_consent: false },
        ExemptionChange::Delete {
            held: HeldExemptionOrder { marital_status: None, ..held_exemption() },
            partner_consent: false,
        },
    ] {
        let order = exempting(invalid);
        assert!(order.validate().is_err());
        assert!(prepared_as_written(&order).validate().is_err());
    }
    let delete = ExemptionChange::Delete { held: held_exemption(), partner_consent: true };
    for (order, listed_times) in [(ExemptionChange::Create(declared()), 1), (delete, 0)] {
        assert!(OrderRequest::Exemption { order_ref: 8, order, listed_times }.validate().is_err());
    }
    let mut other_amount = prepared_as_written(&exemptions()[0]);
    other_amount.summary.amount = Money::from_minor(1, Currency::EUR);
    assert!(other_amount.validate().is_err());
}

fn every_kind() -> Vec<OrderRequest> {
    let account = payment(1).account;
    vec![
        OrderRequest::Transfer(payment(1_250)),
        OrderRequest::StandingOrder(standing_order()),
        OrderRequest::ChangeStandingOrder { held: held_standing_order(), order: standing_order(), effective: None },
        OrderRequest::ChangeStandingOrder {
            held: held_standing_order(),
            order: standing_order(),
            effective: Date::new(2026, 12, 15),
        },
        OrderRequest::SuspendStandingOrder {
            order_ref: 3,
            account: account.clone(),
            held: held_standing_order(),
            suspension: StandingOrderSuspension::Executions(2),
        },
        OrderRequest::DeleteStandingOrder {
            order_ref: 4,
            account: account.clone(),
            held: held_standing_order(),
            effective: None,
        },
        OrderRequest::DeleteStandingOrder {
            order_ref: 4,
            account: account.clone(),
            held: held_standing_order(),
            effective: Date::new(2026, 12, 15),
        },
        OrderRequest::ChangeScheduled {
            held: held_transfer(),
            order: PaymentRequest { kind: PaymentKind::Scheduled(Date::new(2026, 12, 12).unwrap()), ..payment(1_250) },
        },
        OrderRequest::DeleteScheduled { order_ref: 5, account, held: held_transfer() },
        debit_return(),
    ]
    .into_iter()
    .chain(trusted_orders())
    .chain(exemptions())
    .collect()
}

#[test]
fn payments_need_a_positive_euro_amount() {
    assert!(payment(100).validate().is_ok());
    assert!(payment(0).validate().is_err());
    assert!(payment(-100).validate().is_err());
    let usd = PaymentRequest { amount: Money::from_minor(100, Currency::new("USD").unwrap()), ..payment(1) };
    assert!(usd.validate().is_err());
}

#[test]
fn payments_are_held_to_the_sepa_rules_in_the_service_too() {
    let bad = [
        PaymentRequest { payee_iban: "DE02120300000000202052".into(), ..payment(1) },
        PaymentRequest { payee_iban: "DE02 1203 0000 0000 2020 51".into(), ..payment(1) },
        PaymentRequest { payee_name: "".into(), ..payment(1) },
        PaymentRequest { payee_name: " Erika".into(), ..payment(1) },
        PaymentRequest { payee_name: "Café".into(), ..payment(1) },
        PaymentRequest { payee_bic: Some("XYZ".into()), ..payment(1) },
        PaymentRequest { purpose: "x".repeat(141), ..payment(1) },
        PaymentRequest { end_to_end_reference: "".into(), ..payment(1) },
        PaymentRequest { end_to_end_reference: "A B".into(), ..payment(1) },
    ];
    for request in bad {
        assert!(request.validate().is_err(), "{request:?}");
    }
    assert!(PaymentRequest { payee_bic: Some("BYLADEM1001".into()), ..payment(1) }.validate().is_ok());
}

#[test]
fn every_kind_of_order_is_valid_and_described_by_its_prepared_order() {
    for order in every_kind() {
        assert_eq!(order.validate(), Ok(()), "{order:?}");
        let prepared = prepared_as_written(&order);
        assert_eq!(prepared.validate(), Ok(()), "{prepared:?}");
        assert_eq!(prepared.check_describes(&order), Ok(()), "{order:?}");
    }
}

#[test]
fn a_prepared_order_of_one_kind_never_describes_another() {
    let orders = every_kind();
    for (index, order) in orders.iter().enumerate() {
        for (other_index, other) in orders.iter().enumerate().filter(|(i, _)| *i != index) {
            assert_eq!(
                prepared_as_written(other).check_describes(order),
                Err("the kind of order, its date or schedule"),
                "{other_index} describes {index}"
            );
        }
    }
}

#[test]
fn new_and_changed_standing_orders_follow_the_sepa_rules_but_listed_ones_need_not() {
    let no_start = StandingOrderRequest {
        schedule: StandingOrderSchedule { first_execution: None, ..schedule(1) },
        ..standing_order()
    };
    assert!(OrderRequest::StandingOrder(no_start.clone()).validate().is_err(), "a new order needs its start");
    let change = OrderRequest::ChangeStandingOrder { held: held_standing_order(), order: no_start, effective: None };
    assert!(change.validate().is_ok(), "a change keeps what the bank has");
    let odd_name = StandingOrderRequest { payee_name: "Café".into(), ..standing_order() };
    assert!(OrderRequest::StandingOrder(odd_name).validate().is_err());

    // What the bank lists may break the rules for new orders; deleting it
    // must still be possible.
    let mut odd = held_standing_order();
    odd.payment.payee_name = "Café".into();
    let account = payment(1).account;
    let delete =
        |held| OrderRequest::DeleteStandingOrder { order_ref: 1, account: account.clone(), held, effective: None };
    assert!(delete(odd.clone()).validate().is_ok());
    let unnamed = HeldStandingOrder { backend_ref: String::new(), ..odd.clone() };
    assert!(delete(unnamed).validate().is_err());
    let listed_whole = HeldStandingOrder { backend_ref: "r".repeat(MAX_HELD_REF_LEN), ..odd.clone() };
    assert!(delete(listed_whole).validate().is_ok(), "a reference may carry the order as listed");
    let too_long = HeldStandingOrder { backend_ref: "r".repeat(MAX_HELD_REF_LEN + 1), ..odd };
    assert!(delete(too_long).validate().is_err());
}

#[test]
fn suspensions_skip_a_bounded_number_of_executions_and_scheduled_changes_keep_a_date() {
    let account = payment(1).account;
    let suspend = |suspension| OrderRequest::SuspendStandingOrder {
        order_ref: 1,
        account: account.clone(),
        held: held_standing_order(),
        suspension,
    };
    assert!(suspend(StandingOrderSuspension::Executions(0)).validate().is_err());
    assert!(suspend(StandingOrderSuspension::Executions(100)).validate().is_err());
    assert!(suspend(StandingOrderSuspension::Until(Date::new(2027, 3, 1).unwrap())).validate().is_ok());

    let undated = OrderRequest::ChangeScheduled { held: held_transfer(), order: payment(1) };
    assert!(undated.validate().is_err(), "a scheduled transfer keeps a date");
}

#[test]
fn a_prepared_order_describes_the_order_with_its_conversions() {
    let order = OrderRequest::Transfer(payment(1_250));
    assert_eq!(prepared(&payment(1_250)).check_describes(&order), Ok(()));
    // Without a conversion, the purpose is sent as written.
    let mut as_written = prepared(&payment(1_250));
    as_written.conversions.clear();
    as_written.summary.purpose = "Miete März".into();
    assert_eq!(as_written.check_describes(&order), Ok(()));
}

#[test]
fn a_prepared_order_that_sends_anything_else_is_refused() {
    let order = OrderRequest::Transfer(payment(1_250));
    let base = || prepared(&payment(1_250));
    let mut cases: Vec<(PreparedOrder, &str)> = Vec::new();
    let mut other = base();
    other.summary.amount = Money::from_minor(1_251, Currency::EUR);
    cases.push((other, "the amount"));
    let mut other = base();
    other.summary.payee_iban = "DE89370400440532013000".into();
    cases.push((other, "the payee's IBAN"));
    let mut other = base();
    other.summary.payee_bic = Some("BYLADEM1001".into());
    cases.push((other, "the payee's BIC"));
    let mut other = base();
    other.summary.end_to_end_reference = Some("OTHER".into());
    cases.push((other, "the end-to-end reference"));
    let mut other = base();
    other.summary.end_to_end_reference = None;
    cases.push((other, "the end-to-end reference"));
    let mut other = base();
    other.summary.kind = OrderKind::Transfer(PaymentKind::Instant);
    cases.push((other, "the kind of order, its date or schedule"));
    let mut other = base();
    other.summary.account_iban = Some("DE02120300000000202051".into());
    cases.push((other, "the account the order is for"));
    let mut other = base();
    other.summary.payee_name = "Mallory".into();
    cases.push((other, "the payee's name"));
    let mut other = base();
    other.summary.purpose = "Something else".into();
    cases.push((other, "the purpose"));
    let mut other = base();
    other.conversions[0].original = "Miete Mai".into();
    cases.push((other, "the purpose"));
    let mut other = base();
    other.conversions.clear();
    cases.push((other, "the purpose"));
    let mut other = base();
    other.conversions.push(other.conversions[0].clone());
    cases.push((other, "a text converted twice"));
    let mut other = base();
    other.conversions.push(FieldConversion {
        field: OrderField::OrderingName,
        original: "Erika".into(),
        sent: "Erika".into(),
    });
    cases.push((other, "a conversion that changes nothing"));
    let mut other = base();
    other.conversions.push(FieldConversion {
        field: OrderField::OrderingName,
        original: "Ärika".into(),
        sent: "Aerika".into(),
    });
    cases.push((other, "the account holder's name"));
    for (prepared, what) in cases {
        assert_eq!(prepared.check_describes(&order), Err(what), "{prepared:?}");
    }
}

#[test]
fn a_prepared_standing_order_keeps_its_schedule_and_a_deletion_its_order() {
    let order = OrderRequest::StandingOrder(standing_order());
    let mut other_day = prepared_as_written(&order);
    other_day.summary.kind = OrderKind::StandingOrder(schedule(15));
    assert_eq!(other_day.check_describes(&order), Err("the kind of order, its date or schedule"));

    let account = payment(1).account;
    let deletion =
        OrderRequest::DeleteStandingOrder { order_ref: 4, account, held: held_standing_order(), effective: None };
    let mut other_date = prepared_as_written(&deletion);
    other_date.summary.kind = OrderKind::DeleteStandingOrder { effective: Date::new(2026, 12, 15) };
    assert_eq!(other_date.check_describes(&deletion), Err("the kind of order, its date or schedule"));
    let mut other_amount = prepared_as_written(&deletion);
    other_amount.summary.amount = Money::from_minor(1, Currency::EUR);
    assert_eq!(other_amount.check_describes(&deletion), Err("the amount"));
    let mut converted = prepared_as_written(&deletion);
    converted.conversions.push(FieldConversion {
        field: OrderField::Purpose,
        original: "Miete".into(),
        sent: "Miet".into(),
    });
    converted.summary.purpose = "Miet".into();
    assert_eq!(converted.check_describes(&deletion), Err("a conversion of an order that sends no payment"));
}

/// Every field of the debit and the reason: what the user saw is what goes.
#[test]
fn a_prepared_return_names_exactly_the_debit_reviewed() {
    let order = debit_return();
    let prepared = prepared_as_written(&order);
    assert_eq!(prepared.check_describes(&order), Ok(()));
    let details: [fn(&mut DebitDetails); 7] = [
        |details| details.booked_on = details.booked_on.add_days(1),
        |details| details.booked_time = kontofux_model::extras::TimeOfDay::new(1, None).ok(),
        |details| details.bank_id = Some("D-2".into()),
        |details| details.transaction_code = None,
        |details| details.mandate_reference = Some("MANDAT-8".into()),
        |details| details.creditor_id = None,
        |details| details.value_date = None,
    ];
    for change in details {
        let mut other = prepared.clone();
        let OrderKind::ReturnDebit { details, .. } = &mut other.summary.kind else { unreachable!() };
        change(details);
        assert!(other.check_describes(&order).is_err(), "{other:?}");
    }
    let mut other_reason = prepared.clone();
    let OrderKind::ReturnDebit { reason, .. } = &mut other_reason.summary.kind else { unreachable!() };
    *reason = ReturnReason::NoMandate;
    assert!(other_reason.check_describes(&order).is_err());
    let payment: [fn(&mut OrderSummary); 6] = [
        |summary| summary.payee_name.push('x'),
        |summary| summary.payee_iban.push('x'),
        |summary| summary.payee_bic = Some("BYLADEM1001".into()),
        |summary| summary.amount = Money::from_minor(1, Currency::EUR),
        |summary| summary.purpose.push('x'),
        |summary| summary.end_to_end_reference = Some("OTHER".into()),
    ];
    for change in payment {
        let mut other = prepared.clone();
        change(&mut other.summary);
        assert!(other.check_describes(&order).is_err(), "{other:?}");
    }
}

#[test]
fn a_return_is_bounded_and_never_of_a_company_debit() {
    let changed = |change: fn(&mut HeldPayment, &mut DebitDetails)| {
        let mut order = debit_return();
        let OrderRequest::ReturnDebit { payment, details, .. } = &mut order else { unreachable!() };
        change(payment, details);
        order.validate()
    };
    assert!(changed(|payment, _| payment.payee_iban.clear()).is_ok(), "the bank may give no IBAN");
    assert!(changed(|_, details| details.transaction_code = Some("NDDT+104".into())).is_err());
    assert!(changed(|_, details| details.bank_id = Some("x".repeat(257))).is_err());
    assert!(changed(|_, details| details.mandate_reference = Some(String::new())).is_err());
    assert!(changed(|payment, _| payment.purpose = "x".repeat(257)).is_err());
    assert!(changed(|payment, _| payment.amount = Money::from_minor(0, Currency::EUR)).is_err());
    let mut priced = prepared_as_written(&debit_return());
    priced.summary.price = Some(Money::from_minor(-1, Currency::EUR));
    assert!(priced.validate().is_err());
}

#[test]
fn a_scheduled_transfer_must_keep_its_date() {
    let dated = |day| PaymentRequest { kind: PaymentKind::Scheduled(Date::new(2026, 12, day).unwrap()), ..payment(1) };
    let order = OrderRequest::Transfer(dated(10));
    assert_eq!(prepared(&dated(10)).check_describes(&order), Ok(()));
    assert!(prepared(&dated(11)).check_describes(&order).is_err());
}

#[test]
fn prepared_orders_are_bounded_and_debug_hides_the_recipe() {
    let mut order = prepared(&payment(1));
    assert!(order.validate().is_ok());
    order.recipe = vec![0xAB; 4];
    assert!(!format!("{order:?}").contains("171"), "the recipe's bytes are not printed");
    order.recipe = vec![0; MAX_RECIPE_LEN + 1];
    assert!(order.validate().is_err());
    order.recipe = Vec::new();
    assert!(order.validate().is_err(), "a payment comes with the backend's prepared order");

    let deletion =
        OrderRequest::DeleteScheduled { order_ref: 1, account: AccountRef::default(), held: held_transfer() };
    let mut prepared = prepared_as_written(&deletion);
    assert!(prepared.validate().is_ok());
    prepared.recipe = Vec::new();
    assert!(prepared.validate().is_err(), "a deletion comes with the backend's prepared order too");
}

#[test]
fn only_an_accepted_order_has_an_instant_status() {
    let result = |outcome| OrderResult {
        order_ref: 1,
        outcome,
        payee_verification: None,
        payee_warning_accepted: false,
        instant_status: Some(InstantStatus::InProcess),
        extras: kontofux_model::BankExtras::default(),
    };
    assert!(result(PaymentOutcome::Accepted).validate().is_ok());
    assert!(result(PaymentOutcome::Unknown).validate().is_err());
}
