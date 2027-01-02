/* order_review.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the review page of a payment order says (the GNOME app's
// `order_review` is the page): every text sent other than written, what
// the order does and what its button says, and whether it destroys
// something.

use kontofux_banking::{OrderField, PreparedOrder, RequestProblem};
use kontofux_banking_app::payments::BeginError;
use kontofux_core::{OtherOrderKind, PaymentOrderError, PaymentOrderKind};

use crate::bank_prompts::suspension_text;
use crate::bank_service::request_problem_text;
use crate::i18n::gettext;

/// Where a text of the order is sent other than written, as the review
/// page says it: what, as written, as sent.
pub fn conversion_rows(prepared: &PreparedOrder) -> Vec<(String, String, String)> {
    prepared
        .conversions
        .iter()
        .map(|conversion| {
            let field = match conversion.field {
                OrderField::OrderingName => gettext("Account Holder"),
                OrderField::PayeeName => gettext("Recipient"),
                OrderField::Purpose => gettext("Purpose"),
                OrderField::EntryName => gettext("Name of the Entry"),
            };
            (field, conversion.original.clone(), conversion.sent.clone())
        })
        .collect()
}

/// What the review page of an order on a list of the login says; see
/// [`review_texts`].
fn login_order_texts(kind: OtherOrderKind, elsewhere: Option<&str>) -> (String, String, bool) {
    match kind {
        OtherOrderKind::TrustedPayeeAddition => (
            gettext("Please make sure that the IBAN really is the recipient's. Your bank may no longer ask for a TAN for transfers to it."),
            gettext("_Trust Recipient"),
            false,
        ),
        OtherOrderKind::TrustedPayeeChange => (
            gettext("Please check every detail, above all the IBAN. Your bank may no longer ask for a TAN for transfers to it."),
            gettext("_Change Trusted Recipient"),
            false,
        ),
        OtherOrderKind::TrustedPayeeRemoval => (
            gettext("Your bank will ask for a TAN again for transfers to this recipient. Transfers you have already sent don't change."),
            gettext("_Remove Trusted Recipient"),
            true,
        ),
        // No amount of the law is named: it changes.
        OtherOrderKind::ExemptionOrderCreation => (
            gettext("Please check every detail. Your bank reports exemption orders to the tax authorities. Those at all banks together may not exceed the legal limit."),
            gettext("_Submit Exemption Order"),
            false,
        ),
        OtherOrderKind::ExemptionOrderChange => (
            gettext("Please check every detail. Your bank reports exemption orders to the tax authorities. Those at all banks together may not exceed the legal limit. Your bank may refuse an amount below what was used this year. If it lists the order more than once, for several years, the change is for all of them."),
            gettext("_Change Exemption Order"),
            false,
        ),
        OtherOrderKind::ExemptionOrderRemoval => (
            match elsewhere {
                None => gettext("Your bank will deduct tax from interest and other investment income again, unless another exemption order or a certificate covers it. If it lists the order more than once, for several years, all of them are deleted. This can't be undone."),
                // Translators: {bank_code} is a German bank code ("Bankleitzahl").
                Some(bank_code) => gettext("The institution with the bank code {bank_code} will deduct tax from interest and other investment income again, unless another exemption order or a certificate covers it. If your bank lists the order more than once, for several years, all of them are deleted. This can't be undone.")
                    .replace("{bank_code}", bank_code),
            },
            gettext("_Delete Exemption Order"),
            true,
        ),
    }
}

/// What the review page of an order of `kind` warns of, and what its
/// button says; whether the button destroys something.
pub fn review_texts(kind: &PaymentOrderKind) -> (String, String, bool) {
    match kind {
        PaymentOrderKind::Transfer | PaymentOrderKind::InstantTransfer => (
            gettext("Please check every detail. Once your bank has executed the transfer, it can't be undone."),
            gettext("_Send Transfer"),
            false,
        ),
        PaymentOrderKind::InternalTransfer => (
            gettext("Please check every detail. The transfer goes to your own account at the same bank, usually without a check of the recipient's name. Once your bank has executed it, it can't be undone."),
            gettext("_Send Internal Transfer"),
            false,
        ),
        PaymentOrderKind::StandingOrder(_) => (
            gettext("Please check every detail. Your bank will execute the standing order on schedule until it is changed or deleted."),
            gettext("_Send Standing Order"),
            false,
        ),
        PaymentOrderKind::StandingOrderChange { .. } => (
            gettext("Please check every detail. Your bank will execute the standing order as changed from its next execution on."),
            gettext("_Change Standing Order"),
            false,
        ),
        PaymentOrderKind::StandingOrderSuspension { suspension, .. } => (
            // Translators: {skipped} e.g. "the next 2 executions".
            gettext("Your bank will skip {skipped} of this standing order.")
                .replace("{skipped}", &suspension_text(*suspension)),
            gettext("_Suspend Standing Order"),
            false,
        ),
        PaymentOrderKind::StandingOrderDeletion { .. } => (
            gettext("Your bank will stop this standing order. This can't be undone."),
            gettext("_Delete Standing Order"),
            true,
        ),
        PaymentOrderKind::ScheduledTransferChange { .. } => (
            gettext("Please check every detail. Your bank will execute the transfer as changed on its new date."),
            gettext("_Change Transfer"),
            false,
        ),
        PaymentOrderKind::ScheduledTransferDeletion { .. } => (
            gettext("Your bank won't execute this transfer. This can't be undone."),
            gettext("_Delete Transfer"),
            true,
        ),
        PaymentOrderKind::DirectDebitReturn(_) => (
            gettext("Please check every detail. Your bank takes the money back from the creditor, who usually has to pay a fee for it and may charge you. If you owe the amount, you still owe it. A return can't be undone."),
            gettext("_Return Direct Debit"),
            true,
        ),
        PaymentOrderKind::Other(other) => {
            other.kind().map_or_else(unsent_texts, |kind| login_order_texts(kind, other.exemption_elsewhere()))
        }
        PaymentOrderKind::CollectiveTransfer { .. } => unsent_texts(),
    }
}

/// Of an order this version doesn't send.
fn unsent_texts() -> (String, String, bool) {
    (gettext("Please check every detail before you send the order."), gettext("_Send Order"), false)
}

/// That the bank doesn't take an order of `kind`.
pub fn not_offered_text(kind: &PaymentOrderKind) -> String {
    match kind {
        PaymentOrderKind::Other(_) => gettext("Your bank doesn't offer this for your login."),
        _ => gettext("Your bank doesn't offer this for this account."),
    }
}

/// Why an order can't be prepared or sent, before anything went to the bank,
/// where the user can do something about it.
pub fn begin_error_text(error: &BeginError) -> Option<String> {
    match error {
        BeginError::NotInternal => Some(request_problem_text(RequestProblem::NotAnInternalRecipient)),
        BeginError::ReturnsNotOffered => {
            Some(gettext("Your bank doesn't offer to return direct debits of this account."))
        }
        BeginError::Order(PaymentOrderError::AlreadyReturned) => Some(gettext(
            "The return of this direct debit, or of one with the same details, was accepted already, or was sent and it isn't known whether your bank has carried it out. See Payment Orders. Nothing was sent now.",
        )),
        BeginError::LoginOrderNotOffered => Some(gettext("Your bank doesn't offer this for your login.")),
        BeginError::Order(PaymentOrderError::SameOrderOpen) => Some(gettext(
            "You already sent an order that comes to the same, and it isn't known whether your bank has carried it out. See Payment Orders. Nothing was sent now.",
        )),
        _ => None,
    }
}

/// Why the backend refused to prepare an order of `kind`: what to change, if
/// it says so.
pub fn refused_text(kind: &PaymentOrderKind, problem: Option<RequestProblem>) -> String {
    match (kind, problem) {
        // Nothing the user wrote is wrong: the bank's list says too little.
        (PaymentOrderKind::DirectDebitReturn(_), _) => gettext(
            "Your bank's list doesn't say enough about this direct debit to return it with Kontofux. Return it in your bank's online banking, or ask your bank.",
        ),
        (_, Some(problem)) => request_problem_text(problem),
        (PaymentOrderKind::Other(_), None) => gettext("Your bank's rules don't allow this order."),
        (_, None) => gettext(
            "Your bank's rules for this account don't allow this order, for example because the names contain characters it doesn't accept or the purpose is too long.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use kontofux_banking::{FieldConversion, OrderKind, OrderSummary, PaymentKind};
    use kontofux_core::{
        Currency, Date, ExemptionChange, ExemptionList, HeldExemptionOrder, HeldPayment, HeldStandingOrder,
        HeldTransfer, MaritalStatus, Money, OtherOrder, PaymentOrder, ReturnedDebit, StandingOrderPeriod,
        StandingOrderSchedule, StandingOrderSuspension, Timestamp,
    };

    use super::*;

    #[test]
    fn the_review_names_every_text_sent_other_than_written() {
        let prepared = PreparedOrder {
            summary: OrderSummary {
                kind: OrderKind::Transfer(PaymentKind::Standard),
                account_iban: None,
                ordering_name: "Juergen Mueller".into(),
                payee_name: "Erika".into(),
                payee_iban: "DE02120300000000202051".into(),
                payee_bic: None,
                amount: Money::from_minor(1, Currency::EUR),
                purpose: "Miete Maerz".into(),
                end_to_end_reference: Some("KFX-1".into()),
                price: None,
            },
            conversions: vec![
                FieldConversion {
                    field: OrderField::Purpose,
                    original: "Miete März".into(),
                    sent: "Miete Maerz".into(),
                },
                FieldConversion {
                    field: OrderField::OrderingName,
                    original: "Jürgen Müller".into(),
                    sent: "Juergen Mueller".into(),
                },
            ],
            recipe: vec![1],
        };
        let rows = conversion_rows(&prepared);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], ("Purpose".into(), "Miete März".into(), "Miete Maerz".into()));
        assert_eq!(rows[1].0, "Account Holder");
    }

    #[test]
    fn every_kind_of_order_says_what_its_button_does_and_only_deletions_destroy() {
        let payment = HeldPayment {
            payee_name: "Hausverwaltung".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: Money::from_minor(75_000, Currency::EUR),
            purpose: "Miete".into(),
            end_to_end_reference: None,
        };
        let schedule = StandingOrderSchedule {
            period: StandingOrderPeriod::Monthly,
            cycle: 1,
            execution_day: 1,
            first_execution: Date::new(2027, 1, 1),
            last_execution: None,
        };
        let standing =
            HeldStandingOrder { backend_ref: "STO-1".into(), payment: payment.clone(), schedule: schedule.clone() };
        let transfer =
            HeldTransfer { backend_ref: "CSE-1".into(), payment, execution_date: Date::new(2027, 1, 1).unwrap() };
        let kinds = [
            PaymentOrderKind::Transfer,
            PaymentOrderKind::InternalTransfer,
            PaymentOrderKind::StandingOrder(schedule.clone()),
            PaymentOrderKind::StandingOrderChange { held: standing.clone(), schedule, effective: None },
            PaymentOrderKind::StandingOrderSuspension {
                held: standing.clone(),
                suspension: StandingOrderSuspension::Executions(2),
            },
            PaymentOrderKind::StandingOrderDeletion { held: standing, effective: Date::new(2027, 1, 1) },
            PaymentOrderKind::ScheduledTransferChange { held: transfer.clone() },
            PaymentOrderKind::ScheduledTransferDeletion { held: transfer },
            debit_return(),
            for_login(OtherOrderKind::TrustedPayeeAddition),
            for_login(OtherOrderKind::TrustedPayeeChange),
            for_login(OtherOrderKind::TrustedPayeeRemoval),
            for_login(OtherOrderKind::ExemptionOrderCreation),
            for_login(OtherOrderKind::ExemptionOrderChange),
            for_login(OtherOrderKind::ExemptionOrderRemoval),
        ];
        let texts: Vec<(String, String, bool)> = kinds.iter().map(review_texts).collect();
        let mut buttons: Vec<&String> = texts.iter().map(|(_, button, _)| button).collect();
        buttons.sort();
        buttons.dedup();
        assert_eq!(buttons.len(), kinds.len(), "each button says what it does");
        let destroying: Vec<bool> = texts.iter().map(|(_, _, destructive)| *destructive).collect();
        let destroys = |kind: &usize| [5, 7, 8, 11, 14].contains(kind);
        assert_eq!(destroying, (0..kinds.len()).map(|kind| destroys(&kind)).collect::<Vec<_>>());
        assert!(texts[1].0.contains("without a check of the recipient's name"), "{}", texts[1].0);
        assert!(texts[4].0.contains("the next 2 executions"), "{}", texts[4].0);
        assert!(texts[8].0.contains("If you owe the amount, you still owe it."), "{}", texts[8].0);
        for text in [&texts[9].0, &texts[10].0] {
            assert!(text.contains("IBAN") && text.contains("no longer ask for a TAN"), "{text}");
        }
        for text in [&texts[12].0, &texts[13].0] {
            assert!(text.contains("at all banks together may not exceed the legal limit"), "{text}");
        }
        assert!(texts[13].0.contains("for all of them") && texts[14].0.contains("all of them are deleted"));
        for (text, ..) in &texts[12..] {
            assert!(!text.contains(char::is_numeric), "no amount of the law: {text}");
        }
    }

    /// Who deducts the tax again: whoever holds the order.
    #[test]
    fn a_deletion_names_the_institution_that_holds_the_order() {
        let entries = kontofux_core::offline_demo::exemption_orders(Date::new(2027, 1, 2).unwrap());
        let text = |entry: usize| {
            let held = entries[entry].held().unwrap();
            let held = HeldExemptionOrder { marital_status: Some(MaritalStatus::Single), ..held };
            let list = Some(ExemptionList { entries: &entries, complete: true });
            let change = ExemptionChange::Delete { held, partner_consent: false };
            let order = PaymentOrder::for_exemption(1, &change, list, Timestamp(0)).unwrap();
            review_texts(order.kind()).0
        };
        assert!(text(0).starts_with("Your bank will deduct tax"), "{}", text(0));
        assert!(text(2).starts_with("The institution with the bank code 87654321 will deduct tax"), "{}", text(2));
        for text in [text(0), text(2)] {
            assert!(text.contains("unless another exemption order or a certificate covers it"), "{text}");
        }
    }

    fn debit_return() -> PaymentOrderKind {
        PaymentOrderKind::DirectDebitReturn(ReturnedDebit {
            transaction: None,
            booked_on: Date::new(2026, 12, 15).unwrap(),
            booked_time: None,
            bank_id: Some("1".into()),
            transaction_code: None,
            mandate_reference: None,
            creditor_id: None,
            reason: Some("MD06".into()),
            details: Default::default(),
        })
    }

    fn for_login(kind: OtherOrderKind) -> PaymentOrderKind {
        PaymentOrderKind::Other(OtherOrder {
            number: kind.number(),
            connection_id: Some(1),
            target: None,
            details: Default::default(),
        })
    }

    #[test]
    fn an_order_that_cant_begin_says_why() {
        let open = begin_error_text(&BeginError::Order(PaymentOrderError::SameOrderOpen)).unwrap();
        assert!(open.contains("it isn't known"), "{open}");
        let not_offered = not_offered_text(&for_login(OtherOrderKind::TrustedPayeeChange));
        assert_eq!(begin_error_text(&BeginError::LoginOrderNotOffered).as_ref(), Some(&not_offered));
        assert!(not_offered_text(&PaymentOrderKind::Transfer).contains("this account"));
        let again = begin_error_text(&BeginError::Order(PaymentOrderError::AlreadyReturned)).unwrap();
        assert!(again.contains("accepted already"), "{again}");
        assert!(begin_error_text(&BeginError::ReturnsNotOffered).unwrap().contains("doesn't offer"));
        assert!(begin_error_text(&BeginError::NotInternal).is_some());
        assert_eq!(begin_error_text(&BeginError::NotReviewed("x")), None);
    }

    /// A return has no name, IBAN or purpose the user could correct.
    #[test]
    fn a_refused_return_doesnt_ask_for_other_texts() {
        let problem = Some(RequestProblem::NotAccepted);
        assert!(refused_text(&debit_return(), problem).contains("bank's list doesn't say enough"));
        assert_eq!(
            refused_text(&PaymentOrderKind::Transfer, problem),
            request_problem_text(RequestProblem::NotAccepted)
        );
        assert!(refused_text(&PaymentOrderKind::Transfer, None).contains("rules for this account"));
    }
}
