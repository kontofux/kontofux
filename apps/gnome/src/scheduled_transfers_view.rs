/* scheduled_transfers_view.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Scheduled Transfers" of an account: the transfers on a later date the
// bank holds and hasn't executed yet, as last read or fetched on request,
// and changes and deletions of them — each prepared, reviewed and sent like
// a transfer (`crate::held_orders`). A transfer of a list read earlier is
// looked for in a new one first (`View::act`). New ones are made in "New
// Transfer" with an execution date. Offered only where the bank offers
// transfers on a later date for the account.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{Request, Response};
use kontofux_core::{HeldKind, ListedTransfer, PaymentOrder, PaymentOrderKind, PaymentRules, Timestamp};

use crate::application::KontofuxApplication;
use crate::held_orders::{self, row_button, HeldOrdersView, NotFetched, ViewTexts};
use crate::payment_dialog::confirm_no_double_payment;
use crate::payment_form::{
    execution_date_row, problems_label, read_dates, show_form_problems, show_problems, with_free_reference,
    PayeeFields, PayeeValues,
};
use crate::plain_text;
use crate::widgets::alert;
use crate::KontofuxWindow;
use kontofux_app::held_orders::{execution_text, kept_scheduled_transfers, ListState};
use kontofux_app::payment_dialog::PaymentFeature;
use kontofux_app::payment_form::{format_amount, validate_input};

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
        let kept = base.app.upgrade().and_then(|app| app.with_database(|db| kept_scheduled_transfers(db, account_id)));
        let view = Rc::new(View { base: Rc::clone(&base), transfers: RefCell::new(kept.unwrap_or_default()) });
        let weak = Rc::downgrade(&view);
        let fetch = move || {
            if let Some(view) = weak.upgrade() {
                glib::spawn_future_local(async move { view.fetch().await });
            }
        };
        let weak = Rc::downgrade(&view);
        let on_sent = move || {
            if let Some(view) = weak.upgrade() {
                view.transfers.borrow_mut().order_sent();
                view.refresh();
            }
        };
        base.present(&window, None, fetch, on_sent, Rc::clone(&view) as Rc<dyn std::any::Any>);
        view.refresh();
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
        maybe_empty: gettext("The last list Kontofux read has no scheduled transfers, but your bank may hold some."),
        not_listed: gettext("Your bank doesn't list scheduled transfers for this account."),
        fetch_failed: gettext("Could Not Fetch Scheduled Transfers"),
    }
}

struct View {
    base: Rc<HeldOrdersView>,
    transfers: RefCell<ListState<ListedTransfer>>,
}

impl View {
    /// Fetches the list, shows and keeps it; whether that worked.
    async fn fetch(self: &Rc<Self>) -> bool {
        let request = Request::ListScheduledTransfers {
            connection: self.base.target.connection.clone(),
            account: self.base.target.account.clone(),
        };
        match self.base.fetch(request, HeldKind::ScheduledTransfers).await {
            Ok((Response::ScheduledTransfers(listing), needed_tan)) => {
                self.transfers.replace(self.base.keep(listing, needed_tan));
                self.refresh();
                return true;
            }
            Ok(_) => self.base.show_fetch_failure(&kontofux_app::bank_service::BankFailure::Interrupted(
                "unexpected response".into(),
            )),
            Err(NotFetched::NotListed) => {
                self.transfers.borrow_mut().not_offered();
                self.refresh();
            }
            Err(NotFetched::Failed) => {}
        }
        false
    }

    /// Runs `action` on `transfer`, a row's, if the bank `allows` it. Unless
    /// its list was just fetched, the list is fetched again first and the
    /// transfer looked for in it.
    fn act(
        self: &Rc<Self>,
        transfer: ListedTransfer,
        allows: fn(&ListedTransfer) -> bool,
        action: fn(&Rc<Self>, ListedTransfer),
    ) {
        if self.transfers.borrow().is_current() {
            action(self, transfer);
            return;
        }
        let view = Rc::clone(self);
        glib::spawn_future_local(async move {
            if !view.fetch().await {
                return;
            }
            let found = view.transfers.borrow().find(&transfer, |now| now.held().is_some() && allows(now));
            match found {
                Ok(transfer) => action(&view, transfer),
                Err(why) => alert(&view.base.dialog, &gettext("Choose the Order Again"), &why),
            }
        });
    }

    fn refresh(self: &Rc<Self>) {
        let Some(app) = self.base.app.upgrade() else { return };
        self.base.show(&self.transfers.borrow(), |transfer| self.row(&app, transfer));
    }

    fn row(self: &Rc<Self>, app: &KontofuxApplication, transfer: &ListedTransfer) -> adw::ActionRow {
        let subtitle = format!(
            "{} · {}",
            format_amount(app.settings(), transfer.payment.amount),
            execution_text(transfer.execution_date, kontofux_app::dates::today())
        );
        let row = plain_text::action_row(&transfer.payment.payee_name, &subtitle);
        // A transfer of a list read earlier has no name for the bank until
        // the list is fetched again.
        if self.transfers.borrow().is_current() && transfer.held().is_none() {
            return row;
        }
        let weak = Rc::downgrade(self);
        if transfer.change.is_usable() {
            row.add_suffix(&row_button(
                "document-edit-symbolic",
                &gettext("Change"),
                weak.clone(),
                transfer.clone(),
                |view, transfer| view.act(transfer, |now| now.change.is_usable(), View::open_form),
            ));
        }
        if transfer.delete.is_usable() {
            row.add_suffix(&row_button(
                "user-trash-symbolic",
                &gettext("Delete"),
                weak,
                transfer.clone(),
                |view, transfer| view.act(transfer, |now| now.delete.is_usable(), View::delete),
            ));
        }
        row
    }

    fn open_form(self: &Rc<Self>, transfer: ListedTransfer) {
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
        let date = execution_date_row(&gettext("Execute On"), &gettext("Execution date"), "");
        date.set_date(Some(transfer.execution_date));
        let when = adw::PreferencesGroup::new();
        date.add_to(&when);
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
                let Some([date]) = read_dates([&date], &problems) else { return };
                if let Some(view) = weak.upgrade() {
                    view.review_change(&fields, date, &problems, held).await;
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

    fn delete(self: &Rc<Self>, transfer: ListedTransfer) {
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
