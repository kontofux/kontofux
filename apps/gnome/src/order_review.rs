/* order_review.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Preparing and reviewing an order, whatever it is: a transfer, a
// standing order, or a change, suspension or deletion of an order the bank
// holds (docs/architecture.md, "Payments").
//
// `prepare` reserves the order's id, lets the backend check the order
// against the bank's rules and write it as it would be sent (offline), and
// holds what came back to the order. `review_page` then shows every detail
// as it will be sent — every text sent other than written included — with
// an explicit button that says what it does; nothing on the page is a
// default widget, so Enter never sends. What is sent is the prepared order
// the user reviewed (`crate::payment_dialog::send_order`).

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{BankErrorKind, OrderField, PreparedOrder, Response};
use kontofux_banking_app::payments;
use kontofux_core::{PaymentOrder, PaymentOrderKind};

use crate::application::KontofuxApplication;
use crate::bank_service;
use crate::bank_setup::{page, plain_row};
use crate::payment_dialog::scrolled;
use crate::plain_text;
use crate::widgets::alert;
use crate::KontofuxWindow;
use kontofux_app::bank_prompts::suspension_text;
use kontofux_app::bank_service::BankFailure;
use kontofux_app::change::Change;
use kontofux_app::dates::format_date;
use kontofux_app::payment_form::format_amount;
use kontofux_app::payment_form::schedule_text;

/// Lets the backend prepare `order` for review (reserving its id first)
/// and checks that the prepared order is `order`'s. On failure tells the
/// user why, headed `heading`, and returns `None`.
pub(crate) async fn prepare(
    app: &KontofuxApplication,
    window: &glib::WeakRef<KontofuxWindow>,
    parent: &adw::Dialog,
    order: &mut PaymentOrder,
    heading: &str,
) -> Option<PreparedOrder> {
    let request = app.try_mutate(Change::Hidden, |db| payments::prepare_request(db, order));
    let Some(Ok(request)) = request else {
        alert(parent, heading, &gettext("This account is no longer linked to a bank connection."));
        return None;
    };
    let failure = match bank_service::run(app, request).await {
        Ok(Response::Prepared(prepared)) => {
            let checked =
                app.session().as_ref().map(|session| payments::check_prepared(&session.database, order, &prepared));
            match checked {
                Some(Ok(())) => return Some(prepared),
                other => {
                    log::error!("The bank helper prepared another order than the one entered: {other:?}");
                    BankFailure::Interrupted("the prepared order doesn't match".into())
                }
            }
        }
        Ok(_) => BankFailure::Interrupted("unexpected response to preparing an order".into()),
        Err(failure) => failure,
    };
    show_prepare_failure(window, parent, heading, &failure);
    None
}

/// Tells why the order couldn't be prepared: what to change, or that the
/// bank doesn't offer it, or that orders in doubt must be checked first.
fn show_prepare_failure(
    window: &glib::WeakRef<KontofuxWindow>,
    parent: &adw::Dialog,
    heading: &str,
    failure: &BankFailure,
) {
    let Some(window) = window.upgrade() else { return };
    match failure {
        BankFailure::Bank(error) if error.kind == BankErrorKind::Unsupported => {
            alert(parent, heading, &gettext("Your bank doesn't offer this for this account."));
        }
        BankFailure::Bank(error) if error.kind == BankErrorKind::InvalidRequest => {
            let text = match error.problem {
                Some(problem) => kontofux_app::bank_service::request_problem_text(problem),
                None => gettext(
                    "Your bank's rules for this account don't allow this order, for example because the names contain characters it doesn't accept or the purpose is too long.",
                ),
            };
            alert(parent, heading, &text);
        }
        BankFailure::Bank(error) if error.kind == BankErrorKind::OrdersUnsettled => {
            crate::payment_orders_view::present_unsettled(&window, parent);
        }
        failure => crate::bank_setup::show_failure(&window, heading, failure),
    }
}

/// A read-only detail row whose value is selectable.
fn detail(title: &str, value: &str) -> adw::ActionRow {
    let row = plain_row(title, Some(value));
    row.add_css_class("property");
    row
}

/// Where a text of the order is sent other than written, as the review
/// page says it: what, as written, as sent.
pub(crate) fn conversion_rows(prepared: &PreparedOrder) -> Vec<(String, String, String)> {
    prepared
        .conversions
        .iter()
        .map(|conversion| {
            let field = match conversion.field {
                OrderField::OrderingName => gettext("Account Holder"),
                OrderField::PayeeName => gettext("Recipient"),
                OrderField::Purpose => gettext("Purpose"),
            };
            (field, conversion.original.clone(), conversion.sent.clone())
        })
        .collect()
}

/// What the review page of an order of `kind` warns of, and what its
/// button says; whether the button destroys something.
pub(crate) fn review_texts(kind: &PaymentOrderKind) -> (String, String, bool) {
    match kind {
        PaymentOrderKind::Transfer | PaymentOrderKind::InstantTransfer => (
            gettext("Please check every detail. Once your bank has executed the transfer, it can't be undone."),
            gettext("_Send Transfer"),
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
    }
}

/// The review page: every detail of `order` as it will be sent
/// (`prepared`, the backend's prepared order, with every text sent other
/// than written), what it does and an explicit button. `on_send` gets the
/// order and the prepared order.
pub(crate) fn review_page(
    app: &KontofuxApplication,
    order: &PaymentOrder,
    account: &str,
    prepared: PreparedOrder,
    on_send: impl Fn(PaymentOrder, PreparedOrder) + 'static,
) -> adw::NavigationPage {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    let what = gtk::Label::new(Some(&kontofux_app::payment_orders_view::kind_label(order.kind())));
    what.add_css_class("dim-label");
    let amount = gtk::Label::new(Some(&format_amount(app.settings(), order.amount())));
    amount.add_css_class("title-1");
    amount.set_selectable(true);
    let to = gtk::Label::new(Some(order.payee_name()));
    to.set_use_markup(false);
    to.set_wrap(true);
    to.add_css_class("title-4");
    content.append(&what);
    content.append(&amount);
    content.append(&to);
    content.append(&details(app, order, account, &prepared));
    if let Some(rows) = Some(conversion_rows(&prepared)).filter(|rows| !rows.is_empty()) {
        let sent = plain_text::preferences_group(
            &gettext("Sent Differently"),
            &gettext("Not every bank can show these characters, so they are sent spelled out or replaced."),
        );
        for (field, original, converted) in rows {
            // Translators: {original} is the text as entered, {sent} as it
            // is sent to the bank.
            let text = gettext("“{original}” is sent as “{sent}”")
                .replace("{original}", &original)
                .replace("{sent}", &converted);
            sent.add(&detail(&field, &text));
        }
        content.append(&sent);
    }

    let (warning_text, button_text, destructive) = review_texts(order.kind());
    let warning = gtk::Label::new(Some(&warning_text));
    warning.set_wrap(true);
    warning.set_xalign(0.0);
    warning.add_css_class("warning");
    content.append(&warning);

    let send = gtk::Button::with_mnemonic(&button_text);
    send.add_css_class("pill");
    send.add_css_class(if destructive { "destructive-action" } else { "suggested-action" });
    send.set_halign(gtk::Align::Center);
    let order = order.clone();
    send.connect_clicked(move |button| {
        // One click sends once.
        button.set_sensitive(false);
        on_send(order.clone(), prepared.clone());
    });
    content.append(&send);
    page(&gettext("Review"), &scrolled(&content), None)
}

/// The details of `order` as it will be sent.
fn details(
    app: &KontofuxApplication,
    order: &PaymentOrder,
    account: &str,
    prepared: &PreparedOrder,
) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    group.add(&detail(&gettext("From Account"), account));
    if !prepared.summary.ordering_name.is_empty() {
        group.add(&detail(&gettext("Account Holder"), &prepared.summary.ordering_name));
    }
    group.add(&detail(&gettext("Recipient"), order.payee_name()));
    group.add(&detail(&gettext("IBAN"), &kontofux_core::sepa::normalize_iban(order.payee_iban())));
    // The BIC and the end-to-end reference as the prepared order sends
    // them (the backend checked they are the order's).
    if let Some(bic) = &prepared.summary.payee_bic {
        group.add(&detail(&gettext("BIC"), bic));
    }
    group.add(&detail(&gettext("Amount"), &format_amount(app.settings(), order.amount())));
    group.add(&detail(&gettext("Purpose"), order.purpose()));
    if let Some(reference) = &prepared.summary.end_to_end_reference {
        group.add(&detail(&gettext("End-to-End Reference"), reference));
    }
    match (order.kind(), order.schedule()) {
        (_, Some(schedule)) => {
            group.add(&detail(&gettext("Schedule"), &schedule_text(schedule)));
            if let Some(first) = schedule.first_execution {
                group.add(&detail(&gettext("First Execution"), &format_date(first)));
            }
            let last = schedule.last_execution.map(format_date).unwrap_or_else(|| gettext("Until Cancelled"));
            group.add(&detail(&gettext("Last Execution"), &last));
            match order.kind() {
                PaymentOrderKind::StandingOrderSuspension { suspension, .. } => {
                    group.add(&detail(&gettext("Skipped"), &suspension_text(*suspension)));
                }
                PaymentOrderKind::StandingOrderChange { effective, .. } => {
                    let from = effective.map(format_date).unwrap_or_else(|| gettext("Next Execution"));
                    group.add(&detail(&gettext("Changed From"), &from));
                }
                PaymentOrderKind::StandingOrderDeletion { effective, .. } => {
                    let from = effective.map(format_date).unwrap_or_else(|| gettext("At Once"));
                    group.add(&detail(&gettext("Deleted From"), &from));
                }
                _ => {}
            }
        }
        (PaymentOrderKind::InstantTransfer, None) => {
            group.add(&detail(&gettext("Execution"), &gettext("Instant transfer")));
        }
        _ => {
            let when =
                order.requested_execution_date().map(format_date).unwrap_or_else(|| gettext("As soon as possible"));
            group.add(&detail(&gettext("Execution"), &when));
        }
    }
    group
}

#[cfg(test)]
mod tests {
    use kontofux_banking::{FieldConversion, OrderKind, OrderSummary, PaymentKind};
    use kontofux_core::{
        Currency, Date, HeldPayment, HeldStandingOrder, HeldTransfer, Money, StandingOrderPeriod,
        StandingOrderSchedule, StandingOrderSuspension,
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
            PaymentOrderKind::StandingOrder(schedule.clone()),
            PaymentOrderKind::StandingOrderChange { held: standing.clone(), schedule, effective: None },
            PaymentOrderKind::StandingOrderSuspension {
                held: standing.clone(),
                suspension: StandingOrderSuspension::Executions(2),
            },
            PaymentOrderKind::StandingOrderDeletion { held: standing, effective: Date::new(2027, 1, 1) },
            PaymentOrderKind::ScheduledTransferChange { held: transfer.clone() },
            PaymentOrderKind::ScheduledTransferDeletion { held: transfer },
        ];
        let texts: Vec<(String, String, bool)> = kinds.iter().map(review_texts).collect();
        let mut buttons: Vec<&String> = texts.iter().map(|(_, button, _)| button).collect();
        buttons.sort();
        buttons.dedup();
        assert_eq!(buttons.len(), kinds.len(), "each button says what it does");
        let destroying: Vec<bool> = texts.iter().map(|(_, _, destructive)| *destructive).collect();
        assert_eq!(destroying, [false, false, false, false, true, false, true]);
        assert!(texts[3].0.contains("the next 2 executions"), "{}", texts[3].0);
    }
}
