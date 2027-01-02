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
// The review page's texts are `kontofux_app::order_review`.

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{BankErrorKind, PreparedOrder, Response};
use kontofux_banking_app::payments;
use kontofux_core::{PaymentOrder, PaymentOrderKind};

use crate::application::KontofuxApplication;
use crate::bank_setup::{page, plain_row};
use crate::payment_dialog::scrolled;
use crate::plain_text;
use crate::widgets::alert;
use crate::KontofuxWindow;
use kontofux_app::bank_prompts::suspension_text;
use kontofux_app::bank_service::BankFailure;
use kontofux_app::change::Change;
use kontofux_app::dates::format_date;
use kontofux_app::debit_returns::review_rows;
use kontofux_app::exemption_orders;
use kontofux_app::order_review::{begin_error_text, conversion_rows, not_offered_text, refused_text, review_texts};
use kontofux_app::payment_form::format_amount;
use kontofux_app::payment_form::schedule_text;
use kontofux_app::trusted_payees;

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
    let request = app.core().try_mutate(Change::Hidden, |db| payments::prepare_request(db, order));
    let request = match request {
        Some(Ok(request)) => request,
        refused => {
            let why = refused.and_then(Result::err).as_ref().and_then(begin_error_text);
            let no_link = || gettext("This account is no longer linked to a bank connection.");
            alert(parent, heading, &why.unwrap_or_else(no_link));
            return None;
        }
    };
    let failure = match app.bank_service().run(request).await {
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
    show_prepare_failure(window, parent, heading, order.kind(), &failure);
    None
}

/// Tells why the order of `kind` couldn't be prepared: what to change, or that the
/// bank doesn't offer it, or that orders in doubt must be checked first.
fn show_prepare_failure(
    window: &glib::WeakRef<KontofuxWindow>,
    parent: &adw::Dialog,
    heading: &str,
    kind: &PaymentOrderKind,
    failure: &BankFailure,
) {
    let Some(window) = window.upgrade() else { return };
    match failure {
        BankFailure::Bank(error) if error.kind == BankErrorKind::Unsupported => {
            alert(parent, heading, &not_offered_text(kind));
        }
        BankFailure::Bank(error) if error.kind == BankErrorKind::InvalidRequest => {
            alert(parent, heading, &refused_text(kind, error.problem));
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

/// The review page: every detail of `order` as it will be sent
/// (`prepared`, the backend's prepared order, with every text sent other
/// than written), what it does and an explicit button. `account` is the
/// account's name, or the connection's for an order of the login. `on_send` gets the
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
    to.set_visible(!order.payee_name().is_empty());
    to.set_use_markup(false);
    to.set_wrap(true);
    to.add_css_class("title-4");
    content.append(&what);
    if !order.is_for_login() {
        content.append(&amount);
    }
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
    if let Some(rows) = review_rows(app.settings(), &prepared.summary) {
        group.add(&detail(&gettext("Account"), account));
        rows.iter().for_each(|(title, value)| group.add(&detail(title, value)));
        return group;
    }
    let for_login = trusted_payees::review_rows(app.settings(), &prepared.summary)
        .or_else(|| exemption_orders::review_rows(app.settings(), order, &prepared.summary));
    if let Some(rows) = for_login {
        group.add(&detail(&gettext("Bank"), account));
        rows.iter().for_each(|(title, value)| group.add(&detail(title, value)));
        return group;
    }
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
