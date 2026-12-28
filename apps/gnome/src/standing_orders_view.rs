/* standing_orders_view.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Standing Orders" of an account: the ones the bank holds, as last read or
// fetched on request, and new ones, changes, suspensions and deletions — each
// prepared, reviewed and sent like a transfer (`crate::held_orders`).
// Offered only where the bank offers standing orders for the account;
// changes only where it lets them change, and only the parts it lets
// change (the bank's change rules are applied again before the review).
// An order of a list read earlier is looked for in a new one first
// (`View::act`). Where the bank allows it, a change or deletion may apply from a later
// execution instead of the next one (the bank checks its lead days).

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{Request, Response};
use kontofux_core::{
    AccountServices, HeldKind, HeldStandingOrder, ListedStandingOrder, PaymentOrder, PaymentOrderKind, PaymentRules,
    StandingOrderSuspension, Timestamp, MAX_SUSPENDED_EXECUTIONS,
};

use crate::date_row::DateRow;
use crate::held_orders::{self, row_button, HeldOrdersView, NotFetched, ViewTexts};
use crate::payment_dialog::confirm_no_double_payment;
use crate::payment_form::{
    problems_label, read_dates, show_form_problems, show_problems, with_free_reference, PayeeFields, PayeeValues,
    ScheduleFields,
};
use crate::plain_text;
use crate::widgets::alert;
use crate::KontofuxWindow;
use kontofux_app::date_row::DateRules;
use kontofux_app::held_orders::{kept_standing_orders, ListState};
use kontofux_app::payment_dialog::PaymentFeature;
use kontofux_app::payment_form::{format_amount, validate_input};
use kontofux_app::payment_form::{problem_text, schedule_text};

/// Opens the standing orders of `account_id`.
pub(crate) fn present(window: &KontofuxWindow, account_id: u64) {
    let opened = held_orders::open(
        window,
        account_id,
        PaymentFeature::StandingOrders,
        |services| services.standing_orders.is_usable(),
        &gettext("Your bank doesn't offer standing orders for this account."),
        texts(),
    );
    let Some(opened) = opened else { return };
    let base = HeldOrdersView::new(window, opened, account_id);
    let kept = base.app.upgrade().and_then(|app| app.with_database(|db| kept_standing_orders(db, account_id)));
    let view = Rc::new(View { base: Rc::clone(&base), orders: RefCell::new(kept.unwrap_or_default()) });
    let new = view.may_change().then(|| {
        row_button("list-add-symbolic", &gettext("New Standing Order"), Rc::downgrade(&view), (), |view, ()| {
            view.change(None)
        })
    });
    let weak = Rc::downgrade(&view);
    let fetch = move || {
        if let Some(view) = weak.upgrade() {
            glib::spawn_future_local(async move { view.fetch().await });
        }
    };
    let weak = Rc::downgrade(&view);
    let on_sent = move || {
        if let Some(view) = weak.upgrade() {
            view.orders.borrow_mut().order_sent();
            view.refresh();
        }
    };
    base.present(window, new, fetch, on_sent, Rc::clone(&view) as Rc<dyn std::any::Any>);
    view.refresh();
}

fn texts() -> ViewTexts {
    ViewTexts {
        // Translators: dialog title, e.g. "Standing Orders – Girokonto".
        title: gettext("Standing Orders – {account}"),
        intro: gettext(
            "Kontofux shows the standing orders your bank has for this account. Fetching them may ask for your PIN and a TAN.",
        ),
        fetch: gettext("_Fetch Standing Orders"),
        empty_title: gettext("No Standing Orders"),
        empty: gettext("Your bank has no standing orders for this account."),
        maybe_empty_title: gettext("No Orders Shown"),
        maybe_empty: gettext("The last list Kontofux read has no standing orders, but your bank may have some."),
        not_listed: gettext("Your bank doesn't list standing orders for this account."),
        fetch_failed: gettext("Could Not Fetch Standing Orders"),
    }
}

/// The optional date a change or deletion applies from, for a form.
fn effective_date_group(
    title: &str,
    description: &str,
    row_title: &str,
    name: &str,
    empty: &str,
) -> (adw::PreferencesGroup, Rc<DateRow>) {
    let group = plain_text::preferences_group(title, description);
    let row = DateRow::new(row_title, DateRules::new(name), empty);
    row.add_to(&group);
    (group, row)
}

struct View {
    base: Rc<HeldOrdersView>,
    orders: RefCell<ListState<ListedStandingOrder>>,
}

impl View {
    /// Whether the bank lets standing orders be set up and changed. The backend
    /// has its say when it comes to one ([`Self::change`]).
    fn may_change(&self) -> bool {
        self.services().is_none_or(|services| services.standing_order_changes.is_usable())
    }

    /// The bank's services for the account, where it reported them.
    fn services(&self) -> Option<&AccountServices> {
        self.base.services.as_ref()
    }

    /// Fetches the list, shows and keeps it; whether that worked.
    async fn fetch(self: &Rc<Self>) -> bool {
        let request = Request::ListStandingOrders {
            connection: self.base.target.connection.clone(),
            account: self.base.target.account.clone(),
        };
        match self.base.fetch(request, Some(HeldKind::StandingOrders)).await {
            Ok(Response::StandingOrders(listing)) => {
                self.orders.replace(self.base.keep(listing));
                self.refresh();
                return true;
            }
            Ok(_) => self.base.show_fetch_failure(&kontofux_app::bank_service::BankFailure::Interrupted(
                "unexpected response".into(),
            )),
            Err(NotFetched::NotListed) => {
                self.orders.borrow_mut().not_offered();
                self.refresh();
            }
            Err(NotFetched::Failed) => {}
        }
        false
    }

    /// Runs `action` on `order`, a row's, if the bank `allows` it. Unless its
    /// list was just fetched, the list is fetched again first and the order
    /// looked for in it.
    fn act(
        self: &Rc<Self>,
        order: ListedStandingOrder,
        allows: fn(&ListedStandingOrder) -> bool,
        action: fn(&Rc<Self>, ListedStandingOrder),
    ) {
        if self.orders.borrow().is_current() {
            action(self, order);
            return;
        }
        let view = Rc::clone(self);
        glib::spawn_future_local(async move {
            if !view.fetch().await {
                return;
            }
            let found = view.orders.borrow().find(&order, |now| now.held().is_some() && allows(now));
            match found {
                Ok(order) => action(&view, order),
                Err(why) => alert(&view.base.dialog, &gettext("Choose the Order Again"), &why),
            }
        });
    }

    fn refresh(self: &Rc<Self>) {
        let Some(app) = self.base.app.upgrade() else { return };
        self.base.show(&self.orders.borrow(), |order| self.row(&app, order));
    }

    fn row(
        self: &Rc<Self>,
        app: &crate::application::KontofuxApplication,
        order: &ListedStandingOrder,
    ) -> adw::ActionRow {
        let mut subtitle =
            format!("{} · {}", format_amount(app.settings(), order.payment.amount), schedule_text(&order.schedule));
        if order.suspension.is_some() {
            subtitle = format!("{subtitle} · {}", gettext("Suspended"));
        }
        let row = plain_text::action_row(&order.payment.payee_name, &subtitle);
        row.set_subtitle_lines(2);
        // An order of a list read earlier has no name for the bank until the
        // list is fetched again.
        if self.orders.borrow().is_current() && order.held().is_none() {
            return row;
        }
        let weak = Rc::downgrade(self);
        if self.may_change() && order.change.is_usable() {
            row.add_suffix(&row_button(
                "document-edit-symbolic",
                &gettext("Change"),
                weak.clone(),
                order.clone(),
                |view, order| view.act(order, |now| now.change.is_usable(), |view, now| view.change(Some(now))),
            ));
        }
        if order.suspend.is_usable() {
            row.add_suffix(&row_button(
                "media-playback-pause-symbolic",
                &gettext("Suspend"),
                weak.clone(),
                order.clone(),
                |view, order| view.act(order, |now| now.suspend.is_usable(), View::open_suspension),
            ));
        }
        if order.delete.is_usable() {
            row.add_suffix(&row_button(
                "user-trash-symbolic",
                &gettext("Delete"),
                weak,
                order.clone(),
                |view, order| view.act(order, |now| now.delete.is_usable(), View::delete),
            ));
        }
        row
    }

    // -- Create and change ----------------------------------------------------

    /// Opens the form to change the order `existing` or to set up a new one, if
    /// the backend offers it.
    fn change(self: &Rc<Self>, existing: Option<ListedStandingOrder>) {
        let view = Rc::clone(self);
        glib::spawn_future_local(async move {
            let Some(busy) = view.base.begin_busy() else { return };
            let available = view.base.is_available(PaymentFeature::StandingOrderChanges).await;
            drop(busy);
            if available {
                view.open_form(existing);
            }
        });
    }

    fn open_form(self: &Rc<Self>, existing: Option<ListedStandingOrder>) {
        let Some(app) = self.base.app.upgrade() else { return };
        let values = existing
            .as_ref()
            .map(|order| PayeeValues {
                name: order.payment.payee_name.clone(),
                iban: order.payment.payee_iban.clone(),
                bic: order.payment.payee_bic.clone(),
                amount: Some(order.payment.amount),
                purpose: order.payment.purpose.clone(),
                reference: order.payment.end_to_end_reference.clone(),
            })
            .unwrap_or_default();
        let fields = PayeeFields::new(&app, values, Some(self.base.account_id));
        let schedule = ScheduleFields::new(existing.as_ref().map(|order| &order.schedule));
        if existing.is_some() {
            if let Some(rules) = self.base.services.as_ref().and_then(|services| services.standing_order_change_rules) {
                fields.restrict(&rules);
                schedule.restrict(&rules);
            }
        }
        let problems = problems_label();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
        content.append(&problems);
        for group in fields.groups() {
            content.append(&group);
        }
        content.append(&schedule.group());
        let held = existing.and_then(|order| order.held());
        let dated =
            held.is_some() && self.services().is_some_and(|services| services.standing_order_dated_changes.is_some());
        let from = dated.then(|| {
            let (group, row) = effective_date_group(
                &gettext("Applies From"),
                &gettext("Your bank can apply the change from a later execution. Leave the date empty to change the standing order from its next execution."),
                &gettext("From Execution On"),
                &gettext("From execution on"),
                &gettext("Next Execution"),
            );
            content.append(&group);
            row
        });
        let title = if held.is_some() { gettext("Change Standing Order") } else { gettext("New Standing Order") };
        let weak = Rc::downgrade(self);
        self.base.push_form(&title, &content, move || {
            let (weak, fields, schedule, problems, held) =
                (weak.clone(), Rc::clone(&fields), Rc::clone(&schedule), problems.clone(), held.clone());
            let from = from.clone();
            async move {
                let effective = match &from {
                    Some(row) => match read_dates([row], &problems) {
                        Some([date]) => date,
                        None => return,
                    },
                    None => None,
                };
                if let Some(view) = weak.upgrade() {
                    view.review_form(&fields, &schedule, &problems, held, effective).await;
                }
            }
        });
    }

    async fn review_form(
        self: &Rc<Self>,
        fields: &PayeeFields,
        schedule: &ScheduleFields,
        problems: &gtk::Label,
        held: Option<HeldStandingOrder>,
        effective: Option<kontofux_core::Date>,
    ) {
        let Some(app) = self.base.app.upgrade() else { return };
        if !schedule.dates_are_readable(problems) {
            return;
        }
        let schedule_value = schedule.schedule();
        let (kind, heading) = match held {
            Some(held) => (
                PaymentOrderKind::StandingOrderChange { held, schedule: schedule_value, effective },
                gettext("Standing Order Not Changed"),
            ),
            None => (PaymentOrderKind::StandingOrder(schedule_value), gettext("Standing Order Not Possible")),
        };
        let rules =
            PaymentRules { today: kontofux_app::dates::today(), instant_transfers: false, dated_transfers: false };
        let validated = validate_input(
            fields.input(),
            kind,
            self.base.account_id,
            None,
            rules,
            fields.number_format(),
            Timestamp::now(),
        );
        let order = match with_free_reference(&app, validated) {
            Ok(order) => order,
            Err(found) => {
                show_form_problems(problems, fields, Some(schedule), &found);
                return;
            }
        };
        show_problems(problems, &[]);
        if !confirm_no_double_payment(&app, &self.base.dialog, &order).await {
            return;
        }
        self.base.review(order, &heading).await;
    }

    // -- Suspend and delete -----------------------------------------------------

    fn open_suspension(self: &Rc<Self>, order: ListedStandingOrder) {
        let Some(held) = order.held() else { return };
        let how = plain_text::combo_row(&gettext("Skip"));
        how.set_model(Some(&gtk::StringList::new(&[&gettext("Next Executions"), &gettext("Until a Date")])));
        let count = plain_text::spin_row(&gettext("Executions"), 1.0, f64::from(MAX_SUSPENDED_EXECUTIONS), 1.0);
        count.set_value(1.0);
        let until =
            DateRow::new(&gettext("Last Skipped Execution"), DateRules::new(&gettext("Last skipped execution")), "");
        until.row.set_visible(false);
        let (count_row, until_row) = (count.downgrade(), until.row.downgrade());
        how.connect_selected_notify(move |how| {
            let by_date = how.selected() == 1;
            if let (Some(count), Some(until)) = (count_row.upgrade(), until_row.upgrade()) {
                count.set_visible(!by_date);
                until.set_visible(by_date);
            }
        });
        let group = plain_text::preferences_group(
            &gettext("Suspension"),
            &gettext("Your bank skips these executions of the standing order and executes it again afterwards."),
        );
        group.add(&how);
        group.add(&count);
        until.add_to(&group);
        let problems = problems_label();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
        content.append(&problems);
        content.append(&group);
        let weak = Rc::downgrade(self);
        self.base.push_form(&gettext("Suspend Standing Order"), &content, move || {
            let (weak, held, how, count, until, problems) =
                (weak.clone(), held.clone(), how.clone(), count.clone(), Rc::clone(&until), problems.clone());
            async move {
                let Some(view) = weak.upgrade() else { return };
                let suspension = if how.selected() == 1 {
                    match read_dates([&until], &problems) {
                        Some([Some(date)]) => StandingOrderSuspension::Until(date),
                        // Said already.
                        None => return,
                        Some([None]) => {
                            show_problems(&problems, &[gettext("Choose the last execution to skip.")]);
                            return;
                        }
                    }
                } else {
                    StandingOrderSuspension::Executions(count.value().round().clamp(1.0, 99.0) as u8)
                };
                let kind = PaymentOrderKind::StandingOrderSuspension { held, suspension };
                view.review_held(kind, &gettext("Standing Order Not Suspended"), Some(&problems)).await;
            }
        });
    }

    fn delete(self: &Rc<Self>, order: ListedStandingOrder) {
        let Some(held) = order.held() else { return };
        if self.services().is_none_or(|services| services.standing_order_dated_deletions.is_none()) {
            let view = Rc::clone(self);
            glib::spawn_future_local(async move { view.review_deletion(held, None, None).await });
            return;
        }
        let (group, from) = effective_date_group(
            &gettext("Deletion"),
            &gettext("Your bank can delete the standing order from a later execution on: it is executed for the last time before that date. Leave the date empty to delete it at once."),
            &gettext("No Executions From"),
            &gettext("No executions from"),
            &gettext("At Once"),
        );
        let problems = problems_label();
        let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
        content.append(&problems);
        content.append(&group);
        let weak = Rc::downgrade(self);
        self.base.push_form(&gettext("Delete Standing Order"), &content, move || {
            let (weak, held, from, problems) = (weak.clone(), held.clone(), Rc::clone(&from), problems.clone());
            async move {
                let Some([effective]) = read_dates([&from], &problems) else { return };
                if let Some(view) = weak.upgrade() {
                    view.review_deletion(held, effective, Some(&problems)).await;
                }
            }
        });
    }

    async fn review_deletion(
        self: &Rc<Self>,
        held: HeldStandingOrder,
        effective: Option<kontofux_core::Date>,
        problems: Option<&gtk::Label>,
    ) {
        let kind = PaymentOrderKind::StandingOrderDeletion { held, effective };
        self.review_held(kind, &gettext("Standing Order Not Deleted"), problems).await;
    }

    /// Reviews the suspension or deletion `kind`; what is wrong with it is
    /// shown in `problems`, the label of its form. `heading` is for a
    /// failure later on.
    async fn review_held(self: &Rc<Self>, kind: PaymentOrderKind, heading: &str, problems: Option<&gtk::Label>) {
        match PaymentOrder::for_held_order(self.base.account_id, kind, kontofux_app::dates::today(), Timestamp::now()) {
            Ok(order) => {
                if let Some(problems) = problems {
                    show_problems(problems, &[]);
                }
                self.base.review(order, heading).await;
            }
            Err(problem) => match problems {
                Some(problems) => show_problems(problems, &[problem_text(problem)]),
                None => log::error!("The order could not be made: {problem:?}"),
            },
        }
    }
}
