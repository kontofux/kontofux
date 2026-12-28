/* returnable_debits_view.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Returnable Direct Debits" of an account: the direct debits the bank
// lists as ones the user can return, fetched on request and not kept, and
// the return of one — the reason chosen, then prepared, reviewed and sent
// like a transfer (`crate::held_orders`). Opened for a transaction, the list
// is fetched at once and its debit looked for: the form opens only if
// exactly one is this transaction. Offered only where the bank says that it
// takes returns for the account (`Database::offers_debit_returns`). What it
// says about the debits: `kontofux_app::debit_returns`.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{Request, Response};
use kontofux_core::{PaymentOrder, ReturnReason, ReturnableDebit, Timestamp};

use crate::application::KontofuxApplication;
use crate::bank_setup::plain_row;
use crate::held_orders::{self, HeldOrdersView, NotFetched, ViewTexts};
use crate::plain_text;
use crate::widgets::alert;
use crate::KontofuxWindow;
use kontofux_app::bank_service::BankFailure;
use kontofux_app::dates::format_date;
use kontofux_app::debit_returns::{creditor, debit_of_transaction, debit_rows, reason_note, reason_text, DebitStatus};
use kontofux_app::held_orders::ListState;
use kontofux_app::payment_dialog::PaymentFeature;
use kontofux_app::payment_form::format_amount;

/// Opens the returnable direct debits of `account_id`.
pub(crate) fn present(window: &KontofuxWindow, account_id: u64) {
    open(window, account_id);
}

/// Opens them for the return of the transaction `transaction_id`: fetches
/// the list and, if exactly one debit in it is the transaction, asks for the
/// reason.
pub(crate) fn present_for_transaction(window: &KontofuxWindow, transaction_id: u64) {
    let Some(app) = window.application().and_downcast::<KontofuxApplication>() else { return };
    let account_id = app.with_database(|db| Some(db.transaction(transaction_id)?.account_id)).flatten();
    let Some(view) = account_id.and_then(|account_id| open(window, account_id)) else { return };
    glib::spawn_future_local(async move { view.return_transaction(transaction_id).await });
}

fn open(window: &KontofuxWindow, account_id: u64) -> Option<Rc<View>> {
    let app = window.application().and_downcast::<KontofuxApplication>()?;
    let not_offered = gettext("Your bank doesn't offer to return direct debits of this account.");
    // Unlike the other lists, never fetched to see whether the bank has it.
    if !app.with_database(|db| db.offers_debit_returns(account_id))? {
        alert(window, &gettext("Not Offered"), &not_offered);
        return None;
    }
    let offered = |services: &kontofux_core::AccountServices| services.offers_debit_returns();
    let opened = held_orders::open(window, account_id, PaymentFeature::DebitReturns, offered, &not_offered, texts())?;
    let base = HeldOrdersView::new(window, opened, account_id);
    let view = Rc::new(View { base: Rc::clone(&base), debits: RefCell::default() });
    let weak = Rc::downgrade(&view);
    let fetch = move || {
        if let Some(view) = weak.upgrade() {
            glib::spawn_future_local(async move {
                view.fetch().await;
            });
        }
    };
    let weak = Rc::downgrade(&view);
    let on_sent = move || {
        if let Some(view) = weak.upgrade() {
            view.debits.borrow_mut().order_sent();
            view.refresh();
        }
    };
    base.present(window, None, fetch, on_sent, Rc::clone(&view) as Rc<dyn std::any::Any>);
    view.refresh();
    Some(view)
}

fn texts() -> ViewTexts {
    ViewTexts {
        // Translators: dialog title, e.g. "Returnable Direct Debits – Girokonto".
        title: gettext("Returnable Direct Debits – {account}"),
        intro: gettext(
            "Your bank lists the direct debits of this account that you can still return. Fetching them may ask for your PIN and a TAN.",
        ),
        fetch: gettext("_Fetch Direct Debits"),
        empty_title: gettext("No Direct Debits"),
        empty: gettext("Your bank lists no direct debits that you can return."),
        maybe_empty_title: gettext("No Direct Debits Shown"),
        maybe_empty: gettext("The list has no direct debits, but there may be some that you can return."),
        not_listed: gettext("Your bank doesn't list the direct debits of this account that you can return."),
        fetch_failed: gettext("Could Not Fetch the Direct Debits"),
    }
}

struct View {
    base: Rc<HeldOrdersView>,
    debits: RefCell<ListState<ReturnableDebit>>,
}

impl View {
    /// Fetches the list and shows it; whether that worked.
    async fn fetch(self: &Rc<Self>) -> bool {
        let request = Request::ListReturnableDebits {
            connection: self.base.target.connection.clone(),
            account: self.base.target.account.clone(),
        };
        match self.base.fetch(request, None).await {
            Ok(Response::ReturnableDebits(listing)) => {
                if let Some(app) = self.base.app.upgrade() {
                    app.core().note_listed_debits(self.base.account_id, &listing.orders);
                }
                self.debits.replace(ListState::fetched(listing, Timestamp::now()));
                self.refresh();
                return true;
            }
            Ok(_) => self.base.show_fetch_failure(&BankFailure::Interrupted("unexpected response".into())),
            Err(NotFetched::NotListed) => {
                let mut none = ListState::default();
                none.not_offered();
                self.debits.replace(none);
                self.refresh();
            }
            Err(NotFetched::Failed) => {}
        }
        false
    }

    async fn return_transaction(self: &Rc<Self>, transaction_id: u64) {
        if !self.fetch().await {
            return;
        }
        let Some(app) = self.base.app.upgrade() else { return };
        let found = app.with_database(|db| {
            debit_of_transaction(db, self.base.account_id, transaction_id, self.debits.borrow().orders())
        });
        match found {
            Some(Ok(debit)) => self.open_form(debit, Some(transaction_id)),
            Some(Err(why)) => alert(&self.base.dialog, &gettext("Direct Debit Not Returned"), &why),
            None => {}
        }
    }

    fn refresh(self: &Rc<Self>) {
        let Some(app) = self.base.app.upgrade() else { return };
        self.base.show(&self.debits.borrow(), |debit| self.row(&app, debit));
    }

    fn row(self: &Rc<Self>, app: &KontofuxApplication, debit: &ReturnableDebit) -> adw::ActionRow {
        let account_id = self.base.account_id;
        let status = app.with_database(|db| DebitStatus::of(db, account_id, debit, self.debits.borrow().orders()));
        let amount = format_amount(app.settings(), debit.payment.amount);
        let what = format!("{amount} · {}", format_date(debit.details.booked_on));
        let why = status.and_then(DebitStatus::text);
        let subtitle = [Some(what), Some(debit.payment.purpose.clone()).filter(|text| !text.is_empty()), why]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n");
        let name = creditor(debit);
        let row = plain_text::action_row(&name, &subtitle);
        if status == Some(DebitStatus::Returnable) {
            let button = gtk::Button::with_label(&gettext("Return…"));
            button.set_valign(gtk::Align::Center);
            // Translators: {creditor} is who collected the direct debit.
            let label = gettext("Return the Direct Debit of {creditor}…").replace("{creditor}", &name);
            button.update_property(&[gtk::accessible::Property::Label(&label)]);
            let (weak, debit) = (Rc::downgrade(self), debit.clone());
            button.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.open_form(debit.clone(), None);
                }
            });
            row.add_suffix(&button);
        }
        row
    }

    /// The form asking why `debit` is returned; `transaction` is its
    /// booking, if the user came from it.
    fn open_form(self: &Rc<Self>, debit: ReturnableDebit, transaction: Option<u64>) {
        let Some(app) = self.base.app.upgrade() else { return };
        let details = adw::PreferencesGroup::new();
        for (title, value) in debit_rows(app.settings(), &debit.payment, &debit.details) {
            let row = plain_row(&title, Some(&value));
            row.add_css_class("property");
            details.add(&row);
        }
        let why = plain_text::preferences_group(
            &gettext("Why Do You Return It?"),
            &gettext(
                "The money comes back to your account. If you owe it, you still owe it: a return doesn't end a contract.",
            ),
        );
        let mut reasons: Vec<(gtk::CheckButton, ReturnReason)> = Vec::new();
        for reason in ReturnReason::ALL {
            let row = plain_text::action_row(&reason_text(reason), &reason_note(reason));
            let check = gtk::CheckButton::builder().valign(gtk::Align::Center).active(reasons.is_empty()).build();
            check.set_group(reasons.first().map(|(first, _)| first));
            row.add_prefix(&check);
            row.set_activatable_widget(Some(&check));
            why.add(&row);
            reasons.push((check, reason));
        }
        let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
        content.append(&why);
        content.append(&details);
        let weak = Rc::downgrade(self);
        self.base.push_form(&gettext("Return Direct Debit"), &content, move || {
            let chosen = reasons.iter().find(|(check, _)| check.is_active()).map(|(_, reason)| *reason);
            let (view, debit) = (weak.upgrade(), debit.clone());
            async move {
                if let (Some(view), Some(reason)) = (view, chosen) {
                    view.review(&debit, reason, transaction).await;
                }
            }
        });
    }

    async fn review(&self, debit: &ReturnableDebit, reason: ReturnReason, transaction: Option<u64>) {
        let Some(app) = self.base.app.upgrade() else { return };
        let account_id = self.base.account_id;
        let booking = transaction.or_else(|| app.with_database(|db| db.booking_of_debit(account_id, debit)).flatten());
        let heading = gettext("Direct Debit Not Returned");
        match PaymentOrder::for_returned_debit(account_id, debit, reason, booking, Timestamp::now()) {
            Ok(order) => self.base.review(order, &heading).await,
            // Its row offered no return then.
            Err(problem) => log::error!("A return could not be made: {problem:?}"),
        }
    }
}
