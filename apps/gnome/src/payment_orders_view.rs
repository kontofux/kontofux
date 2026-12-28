/* payment_orders_view.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "Payment Orders": every transfer and standing order sent from Kontofux,
// newest first, with its details, the payee check and its history. Orders
// whose outcome is unknown stand out; the user resolves them after
// checking the account (a synced or imported booking resolves them
// automatically, and so does the bank's record once it knows). An order
// recorded as not executed whose booking arrived later stands out too: the
// user may have paid twice. Orders the banking backend keeps track of that
// Kontofux has no order for ("bank orders Kontofux doesn't know") are
// listed first, until the user dismisses them. Nothing here sends anything.
//
// The history has no limit, so the dialog shows the newest orders first
// and older ones a page at a time ("Show Older Orders"), and an order's
// detail rows are built when it is first expanded: years of transfers
// don't delay the dialog or keep thousands of rows alive. An order that
// needs the user's attention is listed however old it is: alerts send the
// user here to check it. Which orders are listed, and the orders' texts,
// are `kontofux_app::payment_orders_view`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::glib;
use kontofux_banking_app::orders::{self, UnrecognisedOrder};
use kontofux_core::extras::keys;
use kontofux_core::{InstantStatus, PaymentOrder, PaymentOrderState, Timestamp};

use crate::application::KontofuxApplication;
use crate::bank_setup::plain_row;
use crate::detail_row::detail_row;
use crate::plain_text::{self, PlainDescriptionExt};
use crate::widgets;
use crate::KontofuxWindow;
use kontofux_app::change::Change;
use kontofux_app::dates::{format_date, format_timestamp};
use kontofux_app::debit_returns;
use kontofux_app::detail_row::DetailTexts;
use kontofux_app::instant_status;
use kontofux_app::payment_dialog::PayeeResult;
use kontofux_app::payment_form::format_amount;
use kontofux_app::payment_form::schedule_text;
use kontofux_app::payment_orders_view::{
    count_u32, executed_despite_text, kind_label, needs_attention, not_sent_text, order_state_label, order_title,
    reference_rows, sent_from, state_label, unrecognised_title, Listed, PAGE_SIZE,
};

fn state_icon(order: &PaymentOrder) -> &'static str {
    match order.state() {
        _ if order.executed_despite().is_some() => "dialog-warning-symbolic",
        PaymentOrderState::Accepted if order.instant_status() == Some(InstantStatus::Failed) => "dialog-error-symbolic",
        PaymentOrderState::Accepted => "object-select-symbolic",
        PaymentOrderState::Rejected { .. } | PaymentOrderState::NotSent { .. } => "dialog-error-symbolic",
        PaymentOrderState::Unknown | PaymentOrderState::Sending => "dialog-warning-symbolic",
        _ => "process-stop-symbolic",
    }
}

/// Opens the payment order history.
pub(crate) fn present(window: &KontofuxWindow) {
    let Some(app) = window.application().and_downcast::<KontofuxApplication>() else {
        return;
    };
    if app.session().is_none() {
        return;
    }
    let list = widgets::boxed_list();
    let empty = adw::StatusPage::builder()
        .icon_name("mail-send-symbolic")
        .title(gettext("No Payment Orders"))
        .vexpand(true)
        .build();
    empty.set_plain_description(&gettext("Transfers and standing orders you send from Kontofux are listed here."));
    let stack = gtk::Stack::new();
    stack.add_named(&empty, Some("empty"));
    stack.add_named(&crate::payment_dialog::scrolled(&list), Some("list"));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&stack));
    let dialog = adw::Dialog::builder()
        .title(gettext("Payment Orders"))
        .content_width(600)
        .content_height(640)
        .child(&toolbar)
        .build();
    let view = Rc::new(View {
        app: app.downgrade(),
        dialog: dialog.clone(),
        list,
        stack,
        limit: Cell::new(PAGE_SIZE),
        unrecognised: Cell::new(0),
        listed: RefCell::default(),
        older: RefCell::new(None),
    });
    view.refresh();
    crate::widgets::keep_until_closed(&dialog, view);
    dialog.present(Some(window));
}

/// Warns that `count` orders recorded as not executed turned out to be
/// executed (their booking arrived), and offers to show them.
pub(crate) fn warn_executed_despite(window: &KontofuxWindow, count: usize) {
    if count == 0 {
        return;
    }
    let dialog = adw::AlertDialog::new(
        Some(&ngettext("Payment Executed After All", "Payments Executed After All", count_u32(count))),
        Some(
            &ngettext(
                "A payment order Kontofux had recorded as not executed was booked on your account. If you sent it again, check for a double payment.",
                "{n} payment orders Kontofux had recorded as not executed were booked on your account. If you sent them again, check for double payments.",
                count_u32(count),
            )
            .replace("{n}", &count.to_string()),
        ),
    );
    dialog.set_body_use_markup(false);
    dialog.add_response("close", &gettext("_Close"));
    dialog.add_response("orders", &gettext("_Payment Orders"));
    dialog.set_default_response(Some("orders"));
    dialog.set_close_response("close");
    let weak = window.downgrade();
    dialog.connect_response(Some("orders"), move |_, _| {
        if let Some(window) = weak.upgrade() {
            present(&window);
        }
    });
    dialog.present(Some(window));
}

/// Explains that no order is sent while the bank's record holds orders
/// nobody checked, lists those orders and offers to open Payment Orders.
pub(crate) fn present_unsettled(window: &KontofuxWindow, parent: &impl IsA<gtk::Widget>) {
    let Some(app) = window.application().and_downcast::<KontofuxApplication>() else { return };
    let lines = unsettled_lines(&app);
    let dialog = adw::AlertDialog::new(
        Some(&gettext("Check Your Payment Orders First")),
        Some(&gettext(
            "Your bank's records for Kontofux hold as many orders as they can whose outcome nobody has checked yet. Check your account, record in Payment Orders what you found, then send this order again.",
        )),
    );
    dialog.set_body_use_markup(false);
    if !lines.is_empty() {
        let list = gtk::Label::new(Some(&lines.join("\n")));
        list.set_use_markup(false);
        list.set_wrap(true);
        list.set_xalign(0.0);
        list.set_selectable(true);
        dialog.set_extra_child(Some(&list));
    }
    dialog.add_response("close", &gettext("_Close"));
    dialog.add_response("orders", &gettext("_Payment Orders"));
    dialog.set_default_response(Some("orders"));
    dialog.set_close_response("close");
    let weak = window.downgrade();
    dialog.connect_response(Some("orders"), move |_, _| {
        if let Some(window) = weak.upgrade() {
            present(&window);
        }
    });
    dialog.present(Some(parent));
}

/// The orders the user has to check, one line each.
fn unsettled_lines(app: &KontofuxApplication) -> Vec<String> {
    app.with_database(|database| {
        let unknown =
            database.payment_orders().filter(|order| *order.state() == PaymentOrderState::Unknown).map(|order| {
                kontofux_app::payment_dialog::similar_order_line(&format_amount(app.settings(), order.amount()), order)
            });
        let unrecognised = orders::unrecognised(database)
            .into_iter()
            .filter(|found| !found.dismissed)
            .map(|found| unrecognised_title(&found));
        unknown.chain(unrecognised).collect()
    })
    .unwrap_or_default()
}

/// The history's orders to list, with `limit` that need no attention.
fn listed_orders(app: &KontofuxApplication, limit: usize) -> Listed {
    app.with_database(|database| {
        Listed::of(database.payment_orders().map(|order| (order.id(), needs_attention(order))), limit)
    })
    .unwrap_or_default()
}

/// The orders `ids` with where they were sent from (see [`sent_from`]), by
/// id.
fn orders_of(
    app: &KontofuxApplication,
    ids: impl Iterator<Item = u64>,
) -> HashMap<u64, (PaymentOrder, (String, String))> {
    let ids: HashSet<u64> = ids.collect();
    app.with_database(|database| {
        let wanted = database.payment_orders().filter(|order| ids.contains(&order.id()));
        wanted.map(|order| (order.id(), (order.clone(), sent_from(database, order)))).collect()
    })
    .unwrap_or_default()
}

struct View {
    app: glib::WeakRef<KontofuxApplication>,
    dialog: adw::Dialog,
    list: gtk::ListBox,
    stack: gtk::Stack,
    /// How many orders that need no attention are listed at most.
    limit: Cell<usize>,
    /// The rows above the orders: bank orders Kontofux doesn't know.
    unrecognised: Cell<usize>,
    /// The orders listed, below those.
    listed: RefCell<Vec<u64>>,
    /// "Show Older Orders", while there are older ones.
    older: RefCell<Option<adw::ButtonRow>>,
}

impl View {
    /// Lists the history anew, as many pages as before.
    fn refresh(self: &Rc<Self>) {
        self.list.remove_all();
        self.older.take();
        self.listed.take();
        let Some(app) = self.app.upgrade() else { return };
        let unrecognised = app.with_database(orders::unrecognised).unwrap_or_default();
        self.unrecognised.set(unrecognised.len());
        for found in unrecognised {
            self.list.append(&self.unrecognised_row(&found));
        }
        let listed = listed_orders(&app, self.limit.get());
        let added = listed.ids.iter().copied().enumerate().collect();
        self.insert_orders(&app, listed, added);
        let empty = self.list.first_child().is_none();
        self.stack.set_visible_child_name(if empty { "empty" } else { "list" });
    }

    /// Inserts the rows of the orders `added` (position and id in
    /// `listed`, see [`Listed::added_to`]), which makes the list show
    /// `listed`, and offers "Show Older Orders" if older ones are left.
    fn insert_orders(self: &Rc<Self>, app: &KontofuxApplication, listed: Listed, added: Vec<(usize, u64)>) {
        if let Some(older) = self.older.take() {
            self.list.remove(&older);
        }
        let mut orders = orders_of(app, added.iter().map(|(_, id)| *id));
        for (position, id) in added {
            if let Some((order, from)) = orders.remove(&id) {
                self.list.insert(&self.row(app, order, from), self.row_index(position));
            }
        }
        if listed.has_older {
            let older = plain_text::button_row(&gettext("Show _Older Orders"));
            older.set_use_underline(true);
            let weak = Rc::downgrade(self);
            older.connect_activated(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.show_older();
                }
            });
            self.list.append(&older);
            self.older.replace(Some(older));
        }
        self.listed.replace(listed.ids);
    }

    /// The list row of the order at `position` of the listed ones.
    fn row_index(&self, position: usize) -> i32 {
        i32::try_from(self.unrecognised.get() + position).unwrap_or(i32::MAX)
    }

    /// Adds the next page of older orders to the ones shown.
    fn show_older(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        self.limit.set(self.limit.get().saturating_add(PAGE_SIZE));
        let listed = listed_orders(&app, self.limit.get());
        let added = listed.added_to(&self.listed.borrow());
        let Some(added) = added else {
            // The history changed meanwhile: the shown rows may be stale.
            self.refresh();
            return;
        };
        // The focus was on the button, which goes: the first order added
        // gets it.
        let first = added.first().map(|(position, _)| self.row_index(*position));
        self.insert_orders(&app, listed, added);
        if let Some(row) = first.and_then(|index| self.list.row_at_index(index)) {
            row.grab_focus();
        }
    }

    /// A bank order Kontofux has no order for: the user checks the account
    /// and dismisses it.
    fn unrecognised_row(self: &Rc<Self>, found: &UnrecognisedOrder) -> adw::ExpanderRow {
        let row = plain_text::expander_row(&gettext("Bank Order Kontofux Doesn't Know"), &unrecognised_title(found));
        let icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
        icon.add_css_class("warning");
        icon.update_property(&[gtk::accessible::Property::Label(&gettext("Bank order"))]);
        row.add_prefix(&icon);
        let text = if found.dismissed {
            gettext("Dismissed; Kontofux tells your bank's records with the next bank operation.")
        } else {
            gettext(
                "Kontofux's banking records hold this order, but Kontofux has no payment order for it (it may have been removed from the history). Check your account for it, then dismiss it.",
            )
        };
        let mut buttons = Vec::new();
        if !found.dismissed {
            let dismiss = gtk::Button::with_mnemonic(&gettext("_Dismiss"));
            let (connection, entry) = (found.connection_id, found.order.entry.clone());
            let weak = Rc::downgrade(self);
            dismiss.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.dismiss(connection, &entry);
                }
            });
            buttons.push(dismiss);
            row.set_expanded(true);
        }
        let explanation = DetailTexts::new(gettext("Check Your Account"), &text);
        row.add_row(&detail_row(&explanation, &buttons.iter().collect::<Vec<_>>()));
        row
    }

    fn dismiss(self: &Rc<Self>, connection: u64, entry: &str) {
        let Some(app) = self.app.upgrade() else { return };
        app.core().mutate(Change::Hidden, |db| orders::dismiss(db, connection, entry));
        self.refresh();
    }

    /// The row of `order`, sent `from` there. Its details are built when
    /// it is first expanded (at once if it opens expanded).
    fn row(
        self: &Rc<Self>,
        app: &KontofuxApplication,
        order: PaymentOrder,
        from: (String, String),
    ) -> adw::ExpanderRow {
        let title = order_title(&order);
        let row = plain_text::expander_row(&title, "");
        // Translators: "<amount> · <state> · <date>" of a payment order.
        let subtitle = gettext("{amount} · {state} · {date}")
            .replace("{amount}", &format_amount(app.settings(), order.amount()))
            .replace("{state}", &order_state_label(&order))
            .replace("{date}", &format_timestamp(order.created_at()));
        row.set_subtitle(&subtitle);
        crate::iban_text::say_dates(&row, &title, &subtitle);
        let icon = gtk::Image::from_icon_name(state_icon(&order));
        icon.update_property(&[gtk::accessible::Property::Label(&order_state_label(&order))]);
        if *order.state() == PaymentOrderState::Unknown || order.executed_despite().is_some() {
            icon.add_css_class("warning");
        }
        row.add_prefix(&icon);
        if needs_attention(&order) {
            self.add_details(&row, &order, from);
            row.set_expanded(true);
        } else {
            let pending = RefCell::new(Some((order, from)));
            let weak = Rc::downgrade(self);
            row.connect_expanded_notify(move |row| {
                if !row.is_expanded() {
                    return;
                }
                if let (Some(view), Some((order, from))) = (weak.upgrade(), pending.take()) {
                    view.add_details(row, &order, from);
                }
            });
        }
        row
    }

    /// Adds the detail rows of `order`, sent `from` there, to its `row`.
    fn add_details(self: &Rc<Self>, row: &adw::ExpanderRow, order: &PaymentOrder, from: (String, String)) {
        if let Some(previous) = order.executed_despite() {
            let warning = plain_row(&gettext("Executed After All"), Some(&executed_despite_text(previous)));
            warning.add_css_class("warning");
            row.add_row(&warning);
        }

        let details = [
            (gettext("Kind"), kind_label(order.kind())),
            from,
            (gettext("IBAN"), kontofux_core::sepa::normalize_iban(order.payee_iban())),
            (gettext("Purpose"), order.purpose().to_owned()),
            (gettext("End-to-End Reference"), order.end_to_end_reference().to_owned()),
        ];
        // Not every kind of order has each of them.
        for (title, value) in details.into_iter().filter(|(_, value)| !value.is_empty()) {
            let detail = plain_row(&title, Some(&value));
            detail.add_css_class("property");
            row.add_row(&detail);
        }
        for (title, value) in debit_returns::order_rows(order) {
            let detail = plain_row(&title, Some(&value));
            detail.add_css_class("property");
            row.add_row(&detail);
        }
        if let Some(schedule) = order.schedule() {
            let mut text = schedule_text(schedule);
            if let Some(first) = schedule.first_execution {
                text = format!("{text} · {}", gettext("from {date}").replace("{date}", &format_date(first)));
            }
            let detail = plain_row(&gettext("Schedule"), Some(&text));
            detail.add_css_class("property");
            row.add_row(&detail);
        }
        if let Some(status) = instant_status::order_row(order) {
            let detail = detail_row(&status, &[]);
            detail.add_css_class("property");
            row.add_row(&detail);
        }
        if let Some(text) = PayeeResult::of_order(order).text() {
            let said = order.extras().text(keys::PAYEE_CHECK_TEXT).map(str::to_owned);
            row.add_row(&detail_row(&DetailTexts::new(gettext("Payee Check"), &text).with_note(said), &[]));
        }
        if let PaymentOrderState::NotSent { reason, .. } = order.state() {
            let detail = plain_row(&gettext("Not Sent"), Some(&not_sent_text(*reason)));
            detail.add_css_class("property");
            row.add_row(&detail);
        }
        if let PaymentOrderState::Rejected { reason: Some(reason) }
        | PaymentOrderState::NotSent { bank_message: Some(reason), .. } = order.state()
        {
            let detail = plain_row(&gettext("Message from the bank:"), Some(reason));
            row.add_row(&detail);
        }
        if order.matched_transaction_id().is_some() {
            row.add_row(&plain_row(&gettext("Booked on the account"), None));
        }
        for texts in reference_rows(order.extras()) {
            row.add_row(&detail_row(&texts, &[]));
        }
        let history: Vec<String> = order
            .history()
            .iter()
            .map(|event| format!("{} – {}", format_timestamp(event.at), state_label(&event.state)))
            .collect();
        let detail = plain_row(&gettext("History"), Some(&history.join("\n")));
        detail.add_css_class("property");
        row.add_row(&detail);
        self.add_actions(row, order);
    }

    fn add_actions(self: &Rc<Self>, row: &adw::ExpanderRow, order: &PaymentOrder) {
        let id = order.id();
        if *order.state() == PaymentOrderState::Unknown {
            let explanation = DetailTexts::new(
                gettext("Check Your Account"),
                &gettext(
                    "Kontofux couldn't tell whether the bank executed this order. Check your account, then record what you found. Don't send the order again before.",
                ),
            );
            let executed = gtk::Button::with_mnemonic(&gettext("_Executed"));
            let not_executed = gtk::Button::with_mnemonic(&gettext("_Not Executed"));
            for (button, was_executed) in [(&executed, true), (&not_executed, false)] {
                let weak = Rc::downgrade(self);
                button.connect_clicked(move |_| {
                    if let Some(view) = weak.upgrade() {
                        view.resolve(id, was_executed);
                    }
                });
            }
            row.add_row(&detail_row(&explanation, &[&executed, &not_executed]));
        } else if order.state().is_final() {
            let remove = gtk::Button::with_mnemonic(&gettext("_Remove from History"));
            remove.add_css_class("flat");
            let weak = Rc::downgrade(self);
            remove.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.remove(id);
                }
            });
            row.add_row(&detail_row(&DetailTexts::new("", ""), &[&remove]));
        }
    }

    fn resolve(self: &Rc<Self>, id: u64, executed: bool) {
        let Some(app) = self.app.upgrade() else { return };
        let resolved = app.core().try_mutate(Change::Hidden, |db| {
            let now = Timestamp::now();
            db.resolve_unknown_payment(id, executed, now)?;
            // The bank's record may forget it now.
            orders::reconcile_all(db, now);
            Ok::<(), kontofux_core::PaymentOrderError>(())
        });
        if let Some(Err(e)) = resolved {
            log::warn!("Could not resolve a payment order: {e}");
            return;
        }
        self.refresh();
    }

    fn remove(self: &Rc<Self>, id: u64) {
        let Some(app) = self.app.upgrade() else { return };
        let Some(text) = app.with_database(|db| debit_returns::removal_text(db.payment_order(id))) else { return };
        let dialog = adw::AlertDialog::new(Some(&gettext("Remove Order from History?")), Some(&text));
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("remove", &gettext("_Remove"));
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
        dialog.set_close_response("cancel");
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            let Some(view) = weak.upgrade() else { return };
            let Some(app) = view.app.upgrade() else { return };
            // Its transaction may take over who it went to.
            let booking = app.with_database(|db| db.payment_order(id)?.matched_transaction_id()).flatten();
            let change = booking.map_or(Change::Hidden.into(), |booking| Change::TransactionMarks.on([booking]));
            if response == "remove"
                && matches!(app.core().try_mutate(change, |db| db.remove_payment_order(id)), Some(Ok(_)))
            {
                view.refresh();
            }
        });
        dialog.present(Some(&self.dialog));
    }
}

#[cfg(test)]
mod tests {
    use kontofux_core::BankExtras;

    use super::*;

    /// The rows of an order with buttons, in English and as long as in German.
    #[test]
    fn an_orders_buttons_fit_the_least_window_and_wrap_only_where_needed() {
        crate::display_test::with_gtk(|| {
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                let explanation = "Kontofux couldn't tell whether the bank executed this order. Check your account, then record what you found. Don't send the order again before.";
                let cases: [(&str, &str, &[&str]); 3] = [
                    ("Check Your Account", explanation, &["_Executed", "_Not Executed"]),
                    ("Check Your Account", explanation, &["_Dismiss"]),
                    ("", "", &["_Remove from History"]),
                ];
                for (title, text, labels) in cases {
                    for german in [false, true] {
                        let shown = |text: &str| match crate::display_test::german(text).filter(|_| german) {
                            Some(translation) => translation.to_owned(),
                            None => text.to_owned(),
                        };
                        let buttons: Vec<_> =
                            labels.iter().map(|label| gtk::Button::with_mnemonic(&shown(label))).collect();
                        let texts = DetailTexts::new(shown(title), &shown(text));
                        let row = detail_row(&texts, &buttons.iter().collect::<Vec<_>>());
                        // The least window's, less the dialog's margins.
                        for room in [360 - 2 * 12, 560, 1200] {
                            let case = format!("{scale}, {labels:?}, German: {german}, {room}");
                            let least = row.measure(gtk::Orientation::Horizontal, -1).0;
                            assert!(least <= room, "{case}: {least}");
                            let needless = crate::display_test::needless_breaks(&row, room);
                            assert!(needless.is_empty(), "{case}: {needless:?}");
                        }
                    }
                }
            }
        });
    }

    #[test]
    fn the_banks_references_of_an_order_are_shown_and_fit() {
        let mut extras = BankExtras::builder();
        extras
            .text(keys::ORDER_ID, "DE02120300000000202051")
            .text(keys::PROCESSING_REFERENCE, "20261211-TRANSFER-0001");
        let rows = reference_rows(&extras.build());
        let shown: Vec<_> = rows.iter().map(|row| (&*row.title, &*row.value.text)).collect();
        assert_eq!(
            shown,
            [("Bank’s Order ID", "DE02120300000000202051"), ("Processing Reference", "20261211-TRANSFER-0001")]
        );
        assert!(rows[0].value == kontofux_app::iban_text::IbanText::plain("DE02120300000000202051"), "no IBAN");
        assert!(reference_rows(&BankExtras::default()).is_empty());
        crate::display_test::assert_rows_fit(rows);
    }
}
