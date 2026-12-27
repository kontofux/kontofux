/* scheduled_transfers_view.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Scheduled Transfers" of an account: the transfers on a later date the
// bank holds and hasn't executed yet, fetched on request, and changes and
// deletions of them — each prepared, reviewed and sent like a transfer
// (`crate::held_orders`). New ones are made in "New Transfer" with an
// execution date. Offered only where the bank offers transfers on a later
// date for the account.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{Request, Response, ScheduledTransfer};
use kontofux_core::{PaymentOrder, PaymentOrderKind, PaymentRules, Timestamp};

use crate::application::KontofuxApplication;
use crate::held_orders::{self, row_button, HeldOrdersView, ViewTexts};
use crate::payment_dialog::confirm_no_double_payment;
use crate::payment_form::{
    problems_label, show_form_problems, show_problems, with_free_reference, DateRow, PayeeFields, PayeeValues,
};
use crate::plain_text;
use crate::KontofuxWindow;
use kontofux_app::dates::format_date;
use kontofux_app::payment_dialog::PaymentFeature;
use kontofux_app::payment_form::{business_day_hint, format_amount, validate_input};

/// Opens the scheduled transfers of `account_id`.
pub(crate) fn present(window: &KontofuxWindow, account_id: u64) {
    let window = window.clone();
    glib::spawn_future_local(async move {
        let Some(opened) = held_orders::open(
            &window,
            account_id,
            PaymentFeature::ScheduledTransfers,
            |services| services.scheduled_transfers.is_usable(),
            &gettext("Your bank doesn't offer scheduled transfers for this account."),
            texts(),
        )
        .await
        else {
            return;
        };
        let base = HeldOrdersView::new(&window, opened, account_id);
        let view = Rc::new(View { base: Rc::clone(&base), transfers: RefCell::default() });
        let weak = Rc::downgrade(&view);
        let fetch = move || {
            if let Some(view) = weak.upgrade() {
                glib::spawn_future_local(async move { view.fetch().await });
            }
        };
        base.present(&window, None, fetch, view);
    });
}

fn texts() -> ViewTexts {
    ViewTexts {
        // Translators: dialog title, e.g. "Scheduled Transfers – Girokonto".
        title: gettext("Scheduled Transfers – {account}"),
        intro: gettext(
            "Kontofux shows the transfers on a later date your bank holds for this account and hasn't executed yet. Fetching them may ask for your PIN and a TAN.",
        ),
        fetch: gettext("_Fetch Scheduled Transfers"),
        empty_title: gettext("No Scheduled Transfers"),
        empty: gettext("Your bank holds no transfers on a later date for this account."),
        not_listed: gettext("Your bank doesn't list scheduled transfers for this account."),
        fetch_failed: gettext("Could Not Fetch Scheduled Transfers"),
    }
}

struct View {
    base: Rc<HeldOrdersView>,
    transfers: RefCell<Vec<ScheduledTransfer>>,
}

impl View {
    async fn fetch(self: Rc<Self>) {
        let request = Request::ListScheduledTransfers {
            connection: self.base.target.connection.clone(),
            account: self.base.target.account.clone(),
        };
        match self.base.fetch(request).await {
            Some(Response::ScheduledTransfers(transfers)) => {
                self.transfers.replace(transfers);
                self.refresh();
            }
            Some(_) => self.base.show_fetch_failure(&kontofux_app::bank_service::BankFailure::Interrupted(
                "unexpected response".into(),
            )),
            None => {}
        }
    }

    fn refresh(self: &Rc<Self>) {
        let Some(app) = self.base.app.upgrade() else { return };
        let rows = self.transfers.borrow().iter().map(|transfer| self.row(&app, transfer)).collect();
        self.base.show_rows(rows);
    }

    fn row(self: &Rc<Self>, app: &KontofuxApplication, transfer: &ScheduledTransfer) -> adw::ActionRow {
        let subtitle = format!(
            "{} · {}",
            format_amount(app.settings(), transfer.payment.amount),
            format_date(transfer.execution_date)
        );
        let row = plain_text::action_row(&transfer.payment.payee_name, &subtitle);
        if transfer.held().is_none() {
            return row;
        }
        let weak = Rc::downgrade(self);
        if transfer.change.is_usable() {
            row.add_suffix(&row_button(
                "document-edit-symbolic",
                &gettext("Change"),
                weak.clone(),
                transfer.clone(),
                |view, transfer| view.open_form(transfer),
            ));
        }
        if transfer.delete.is_usable() {
            row.add_suffix(&row_button(
                "user-trash-symbolic",
                &gettext("Delete"),
                weak,
                transfer.clone(),
                |view, transfer| view.delete(transfer),
            ));
        }
        row
    }

    fn open_form(self: &Rc<Self>, transfer: ScheduledTransfer) {
        let (Some(app), Some(held)) = (self.base.app.upgrade(), transfer.held()) else { return };
        let payment = &transfer.payment;
        let fields = PayeeFields::new(
            &app,
            PayeeValues {
                name: payment.payee_name.clone(),
                iban: payment.payee_iban.clone(),
                bic: payment.payee_bic.clone(),
                amount: Some(payment.amount),
                purpose: payment.purpose.clone(),
                reference: payment.end_to_end_reference.clone(),
            },
            Some(self.base.account_id),
        );
        let date =
            DateRow::new(&gettext("Execute On"), Some(transfer.execution_date), &gettext("Choose a Date"), false);
        let date_row = date.row.downgrade();
        date.connect_changed(move |date| {
            if let Some(row) = date_row.upgrade() {
                row.set_subtitle(&business_day_hint(date).unwrap_or_default());
            }
        });
        let when = adw::PreferencesGroup::new();
        when.add(&date.row);
        let problems = problems_label();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
        content.append(&problems);
        content.append(&when);
        for group in fields.groups() {
            content.append(&group);
        }
        let weak = Rc::downgrade(self);
        self.base.push_form(&gettext("Change Scheduled Transfer"), &content, move || {
            let (weak, fields, date, problems, held) =
                (weak.clone(), Rc::clone(&fields), Rc::clone(&date), problems.clone(), held.clone());
            async move {
                if let Some(view) = weak.upgrade() {
                    view.review_change(&fields, date.date(), &problems, held).await;
                }
            }
        });
    }

    async fn review_change(
        self: &Rc<Self>,
        fields: &PayeeFields,
        date: Option<kontofux_core::Date>,
        problems: &gtk::Label,
        held: kontofux_core::HeldTransfer,
    ) {
        let Some(app) = self.base.app.upgrade() else { return };
        let rules =
            PaymentRules { today: kontofux_app::dates::today(), instant_transfers: false, dated_transfers: true };
        let validated = validate_input(
            fields.input(),
            PaymentOrderKind::ScheduledTransferChange { held },
            self.base.account_id,
            date,
            rules,
            fields.number_format(),
            Timestamp::now(),
        );
        let order = match with_free_reference(&app, validated) {
            Ok(order) => order,
            Err(found) => {
                show_form_problems(problems, fields, None, &found);
                return;
            }
        };
        show_problems(problems, &[]);
        if !confirm_no_double_payment(&app, &self.base.dialog, &order).await {
            return;
        }
        self.base.review(order, &gettext("Transfer Not Changed")).await;
    }

    fn delete(self: &Rc<Self>, transfer: ScheduledTransfer) {
        let Some(held) = transfer.held() else { return };
        let kind = PaymentOrderKind::ScheduledTransferDeletion { held };
        match PaymentOrder::for_held_order(self.base.account_id, kind, kontofux_app::dates::today(), Timestamp::now()) {
            Ok(order) => {
                let base = Rc::clone(&self.base);
                glib::spawn_future_local(async move { base.review(order, &gettext("Transfer Not Deleted")).await });
            }
            Err(problem) => log::error!("A deletion could not be made: {problem:?}"),
        }
    }
}
