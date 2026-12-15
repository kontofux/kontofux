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
// user here to check it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::glib;
use kontofux_banking_app::orders::{self, UnrecognisedOrder};
use kontofux_core::extras::keys;
use kontofux_core::{
    BankExtras, InstantStatus, NotSentReason, PaymentOrder, PaymentOrderKind, PaymentOrderState, Timestamp,
    TrackedStatus,
};

use crate::application::KontofuxApplication;
use crate::bank_details::plain_row as plain_row_of;
use crate::bank_setup::plain_row;
use crate::detail_row::{detail_row, DetailTexts};
use crate::payment_dialog::payee_result_text;
use crate::payment_form::{format_amount, schedule_text};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::widgets;
use crate::KontofuxWindow;
use kontofux_app::change::Change;
use kontofux_app::dates::{format_date, format_timestamp};

/// A state's label.
pub(crate) fn state_label(state: &PaymentOrderState) -> String {
    match state {
        PaymentOrderState::Draft => gettext("Draft"),
        PaymentOrderState::Validated => gettext("Checked"),
        PaymentOrderState::Sending => gettext("Sending"),
        PaymentOrderState::Accepted => gettext("Accepted by the bank"),
        PaymentOrderState::Rejected { .. } => gettext("Refused by the bank"),
        PaymentOrderState::NotSent { .. } => gettext("Not sent"),
        PaymentOrderState::Unknown => gettext("Outcome unknown"),
        PaymentOrderState::Cancelled => gettext("Cancelled"),
    }
}

/// Why an order never reached the bank, as a sentence.
pub(crate) fn not_sent_text(reason: NotSentReason) -> String {
    match reason {
        NotSentReason::NotStarted => gettext("Kontofux could not hand it to the bank."),
        NotSentReason::Network => gettext("Your bank could not be reached."),
        NotSentReason::Security => gettext("The connection to your bank was not secure."),
        NotSentReason::BadCredentials => gettext("Your bank did not accept the PIN or login name."),
        NotSentReason::AccessBlocked => gettext("Your bank has blocked the online banking access."),
        NotSentReason::Refused => gettext("Your bank's rules for this account did not allow it."),
        NotSentReason::Cancelled => gettext("It was cancelled before it was sent."),
        NotSentReason::Stale => gettext("Your bank's parameters changed after you reviewed it."),
        NotSentReason::OrdersUnsettled => gettext("Orders whose outcome is unknown had to be checked first."),
        NotSentReason::Other => gettext("An error occurred before it was sent."),
    }
}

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

/// Where an accepted instant transfer stood, as a sentence: a failed one
/// moved no money, although the bank accepted it.
pub(crate) fn instant_status_text(status: InstantStatus) -> String {
    match status {
        InstantStatus::Executed => gettext("The money arrived on the payee's account."),
        InstantStatus::InProcess => {
            gettext("Your bank was still processing it when Kontofux last asked: check your account.")
        }
        InstantStatus::Failed => {
            gettext("It failed after your bank had accepted it: the money should come back to your account.")
        }
    }
}

/// The warning for an order recorded as not executed whose booking showed
/// it was executed after all.
pub(crate) fn executed_despite_text(previous: &PaymentOrderState) -> String {
    // Translators: {state} is how the order was recorded, e.g. "Not sent".
    gettext(
        "Kontofux had recorded this order as “{state}”, but its booking arrived: your bank executed it. If you sent it again, check your account for a double payment.",
    )
    .replace("{state}", &state_label(previous))
}

pub(crate) fn kind_label(kind: &PaymentOrderKind) -> String {
    match kind {
        PaymentOrderKind::Transfer => gettext("Transfer"),
        PaymentOrderKind::InstantTransfer => gettext("Instant transfer"),
        PaymentOrderKind::StandingOrder(_) => gettext("New standing order"),
        PaymentOrderKind::StandingOrderChange { .. } => gettext("Standing order change"),
        PaymentOrderKind::StandingOrderSuspension { .. } => gettext("Standing order suspension"),
        PaymentOrderKind::StandingOrderDeletion { .. } => gettext("Standing order deletion"),
        PaymentOrderKind::ScheduledTransferChange { .. } => gettext("Scheduled transfer change"),
        PaymentOrderKind::ScheduledTransferDeletion { .. } => gettext("Scheduled transfer deletion"),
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
        let unknown = database
            .payment_orders()
            .filter(|order| *order.state() == PaymentOrderState::Unknown)
            .map(|order| crate::payment_dialog::similar_order_line(&format_amount(app, order.amount()), order));
        let unrecognised = orders::unrecognised(database)
            .into_iter()
            .filter(|found| !found.dismissed)
            .map(|found| unrecognised_title(&found));
        unknown.chain(unrecognised).collect()
    })
    .unwrap_or_default()
}

/// "Bank order of (date): outcome unknown", for an order the bank keeps
/// that Kontofux doesn't know.
fn unrecognised_title(found: &UnrecognisedOrder) -> String {
    let status = match found.order.status {
        TrackedStatus::Accepted => gettext("accepted by the bank"),
        TrackedStatus::InDoubt(_) => gettext("outcome unknown"),
    };
    // Translators: {date} when the order was sent, {status} e.g. "outcome
    // unknown".
    gettext("Bank order of {date}: {status}")
        .replace("{date}", &format_timestamp(found.order.recorded_at))
        .replace("{status}", &status)
}

fn count_u32(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// How many orders the history shows at first (besides those that need
/// attention), and how many more each "Show Older Orders" adds.
const PAGE_SIZE: usize = 50;

/// The orders of the history that are listed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Listed {
    /// Their ids, newest first.
    ids: Vec<u64>,
    /// Older ones are left for "Show Older Orders".
    has_older: bool,
}

impl Listed {
    /// Of `history` (newest first: each order's id and whether it needs
    /// the user's attention), every order that needs attention and the
    /// `limit` newest others.
    fn of(history: impl IntoIterator<Item = (u64, bool)>, limit: usize) -> Self {
        let mut listed = Listed::default();
        let mut others = 0;
        for (id, needs_attention) in history {
            if !needs_attention {
                if others == limit {
                    listed.has_older = true;
                    continue;
                }
                others += 1;
            }
            listed.ids.push(id);
        }
        listed
    }

    /// Where the orders are that this list has and `shown` doesn't, as
    /// (position, id) in this list, so that inserting them in this order
    /// turns `shown` into it; `None` if that isn't possible (an order
    /// shown is gone from the list).
    fn added_to(&self, shown: &[u64]) -> Option<Vec<(usize, u64)>> {
        let mut shown = shown.iter().peekable();
        let added = self.ids.iter().copied().enumerate().filter(|(_, id)| shown.next_if_eq(&id).is_none()).collect();
        shown.next().is_none().then_some(added)
    }
}

/// Whether an order needs the user's attention: it is always listed, and
/// its row opens expanded.
fn needs_attention(order: &PaymentOrder) -> bool {
    *order.state() == PaymentOrderState::Unknown
        || order.executed_despite().is_some()
        || order.instant_status() == Some(InstantStatus::Failed)
}

/// The history's orders to list, with `limit` that need no attention.
fn listed_orders(app: &KontofuxApplication, limit: usize) -> Listed {
    app.with_database(|database| {
        Listed::of(database.payment_orders().map(|order| (order.id(), needs_attention(order))), limit)
    })
    .unwrap_or_default()
}

/// The orders `ids` with the names of their accounts, by id.
fn orders_of(app: &KontofuxApplication, ids: impl Iterator<Item = u64>) -> HashMap<u64, (PaymentOrder, String)> {
    let ids: HashSet<u64> = ids.collect();
    app.with_database(|database| {
        let wanted = database.payment_orders().filter(|order| ids.contains(&order.id()));
        wanted
            .map(|order| {
                let account = database.account(order.account_id()).map(|a| a.name.clone()).unwrap_or_default();
                (order.id(), (order.clone(), account))
            })
            .collect()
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
            if let Some((order, account)) = orders.remove(&id) {
                self.list.insert(&self.row(app, order, account), self.row_index(position));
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
        app.mutate(Change::Hidden, |db| orders::dismiss(db, connection, entry));
        self.refresh();
    }

    /// The row of `order`, sent from `account`. Its details are built when
    /// it is first expanded (at once if it opens expanded).
    fn row(self: &Rc<Self>, app: &KontofuxApplication, order: PaymentOrder, account: String) -> adw::ExpanderRow {
        let row = plain_text::expander_row(order.payee_name(), "");
        // Translators: "<amount> · <state> · <date>" of a payment order.
        row.set_subtitle(
            &gettext("{amount} · {state} · {date}")
                .replace("{amount}", &format_amount(app, order.amount()))
                .replace("{state}", &state_label(order.state()))
                .replace("{date}", &format_timestamp(order.created_at())),
        );
        let icon = gtk::Image::from_icon_name(state_icon(&order));
        icon.update_property(&[gtk::accessible::Property::Label(&state_label(order.state()))]);
        if *order.state() == PaymentOrderState::Unknown || order.executed_despite().is_some() {
            icon.add_css_class("warning");
        }
        row.add_prefix(&icon);
        if needs_attention(&order) {
            self.add_details(&row, &order, &account);
            row.set_expanded(true);
        } else {
            let pending = RefCell::new(Some((order, account)));
            let weak = Rc::downgrade(self);
            row.connect_expanded_notify(move |row| {
                if !row.is_expanded() {
                    return;
                }
                if let (Some(view), Some((order, account))) = (weak.upgrade(), pending.take()) {
                    view.add_details(row, &order, &account);
                }
            });
        }
        row
    }

    /// Adds the detail rows of `order`, sent from `account`, to its `row`.
    fn add_details(self: &Rc<Self>, row: &adw::ExpanderRow, order: &PaymentOrder, account: &str) {
        if let Some(previous) = order.executed_despite() {
            let warning = plain_row(&gettext("Executed After All"), Some(&executed_despite_text(previous)));
            warning.add_css_class("warning");
            row.add_row(&warning);
        }

        let details = [
            (gettext("Kind"), kind_label(order.kind())),
            (gettext("From Account"), account.to_owned()),
            (gettext("IBAN"), kontofux_core::sepa::normalize_iban(order.payee_iban())),
            (gettext("Purpose"), order.purpose().to_owned()),
            (gettext("End-to-End Reference"), order.end_to_end_reference().to_owned()),
        ];
        for (title, value) in details {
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
        if let Some(status) = order.instant_status() {
            let detail = plain_row(&gettext("Instant Transfer"), Some(&instant_status_text(status)));
            detail.add_css_class("property");
            if status == InstantStatus::Failed {
                detail.add_css_class("error");
            }
            row.add_row(&detail);
        }
        if let Some(text) = payee_result_text(order.payee_verification(), order.payee_warning_accepted()) {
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
        let resolved = app.try_mutate(Change::Hidden, |db| {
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
        let dialog = adw::AlertDialog::new(
            Some(&gettext("Remove Order from History?")),
            Some(&gettext("This only removes Kontofux's record; it changes nothing at your bank.")),
        );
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
            if response == "remove" && matches!(app.try_mutate(change, |db| db.remove_payment_order(id)), Some(Ok(_))) {
                view.refresh();
            }
        });
        dialog.present(Some(&self.dialog));
    }
}

/// What the bank asks for in a question about the order.
fn reference_rows(extras: &BankExtras) -> Vec<DetailTexts> {
    [
        // Translators: the bank's number of a transfer or a standing order
        // ("Auftragsidentifikation").
        plain_row_of(gettext("Bank’s Order ID"), extras.text(keys::ORDER_ID)),
        // Translators: the bank's reference of a transfer it took on
        // ("Verarbeitungsreferenz").
        plain_row_of(gettext("Processing Reference"), extras.text(keys::PROCESSING_REFERENCE)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_instant_status_is_told_apart() {
        let texts: Vec<String> =
            [InstantStatus::Executed, InstantStatus::InProcess, InstantStatus::Failed].map(instant_status_text).into();
        for (index, text) in texts.iter().enumerate() {
            assert!(!text.is_empty() && !texts[..index].contains(text), "{text}");
        }
        assert!(texts[2].contains("come back"));
    }

    #[test]
    fn every_state_has_a_label() {
        let states = [
            PaymentOrderState::Draft,
            PaymentOrderState::Validated,
            PaymentOrderState::Sending,
            PaymentOrderState::Accepted,
            PaymentOrderState::Rejected { reason: None },
            PaymentOrderState::NotSent { reason: NotSentReason::Network, bank_message: None },
            PaymentOrderState::Unknown,
            PaymentOrderState::Cancelled,
        ];
        let labels: Vec<String> = states.iter().map(state_label).collect();
        for (index, label) in labels.iter().enumerate() {
            assert!(!labels[..index].contains(label), "{label}");
        }
    }

    #[test]
    fn every_reason_for_not_sending_has_its_own_text() {
        let reasons = [
            NotSentReason::NotStarted,
            NotSentReason::Network,
            NotSentReason::Security,
            NotSentReason::BadCredentials,
            NotSentReason::AccessBlocked,
            NotSentReason::Refused,
            NotSentReason::Cancelled,
            NotSentReason::Stale,
            NotSentReason::OrdersUnsettled,
            NotSentReason::Other,
        ];
        let texts: Vec<String> = reasons.into_iter().map(not_sent_text).collect();
        for (index, text) in texts.iter().enumerate() {
            assert!(!texts[..index].contains(text), "{text}");
        }
    }

    /// A history of the orders `newest` down to 1; those of `attention`
    /// need it.
    fn history(newest: u64, attention: &'static [u64]) -> impl Iterator<Item = (u64, bool)> {
        (1..=newest).rev().map(move |id| (id, attention.contains(&id)))
    }

    #[test]
    fn the_history_is_listed_up_to_the_limit() {
        assert_eq!(Listed::of(history(0, &[]), 3), Listed { ids: vec![], has_older: false });
        assert_eq!(Listed::of(history(2, &[]), 3), Listed { ids: vec![2, 1], has_older: false });
        assert_eq!(Listed::of(history(3, &[]), 3), Listed { ids: vec![3, 2, 1], has_older: false });
        assert_eq!(Listed::of(history(5, &[]), 3), Listed { ids: vec![5, 4, 3], has_older: true });
    }

    #[test]
    fn orders_needing_attention_are_always_listed() {
        // (orders, those needing attention, limit) -> listed, more left
        type Case = (u64, &'static [u64], usize, &'static [u64], bool);
        let cases: [Case; 5] = [
            (9, &[2], 3, &[9, 8, 7, 2], true),
            (9, &[1, 4, 8], 3, &[9, 8, 7, 6, 4, 1], true),
            // They don't count towards the page.
            (5, &[5, 4], 3, &[5, 4, 3, 2, 1], false),
            (4, &[1], 3, &[4, 3, 2, 1], false),
            (3, &[1, 2, 3], 0, &[3, 2, 1], false),
        ];
        for (newest, attention, limit, ids, has_older) in cases {
            let listed = Listed::of(history(newest, attention), limit);
            assert_eq!(listed, Listed { ids: ids.to_vec(), has_older }, "{newest} {attention:?} {limit}");
        }
    }

    #[test]
    fn an_older_page_goes_between_the_orders_shown() {
        let shown = Listed::of(history(9, &[2, 5]), 2);
        assert_eq!(shown.ids, [9, 8, 5, 2]);
        let next = Listed::of(history(9, &[2, 5]), 4);
        let added = next.added_to(&shown.ids).unwrap();
        assert_eq!(added, [(2, 7), (3, 6)]);

        let mut list = shown.ids;
        for (position, id) in added {
            list.insert(position, id);
        }

        assert_eq!(list, next.ids);
        assert_eq!(next.added_to(&list), Some(vec![]));
    }

    #[test]
    fn a_shown_order_that_is_gone_needs_a_new_list() {
        let next = Listed::of(history(9, &[]), 4);
        assert_eq!(next.added_to(&[9, 8, 2]), None, "no longer needs attention");
        assert_eq!(next.added_to(&[10, 9]), None, "removed");
        assert_eq!(next.added_to(&[8, 7]), Some(vec![(0, 9), (3, 6)]), "a new order");
    }

    #[test]
    fn only_orders_needing_attention_open_expanded() {
        use kontofux_core::{AccountType, Currency, Database, Date, Money, PaymentDraft, PaymentRules};

        let now = Timestamp(1_794_830_400);
        let mut database = Database::empty();
        let account_id =
            database.add_account("Bank", "Checking".into(), AccountType::Checking, Money::zero(Currency::EUR));
        let draft = PaymentDraft {
            account_id,
            kind: PaymentOrderKind::Transfer,
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: Money::from_minor(12_345, Currency::EUR),
            purpose: "Rechnung 4711".into(),
            end_to_end_reference: None,
            requested_execution_date: None,
        };
        let rules =
            PaymentRules { today: Date::new(2026, 11, 16).unwrap(), instant_transfers: false, dated_transfers: false };
        let order = PaymentOrder::validate_draft(&draft, rules, || "REF1".into(), now).unwrap();
        assert!(!needs_attention(&order), "{:?}", order.state());
        let id = database.add_payment_order(order, now).unwrap();
        assert!(!needs_attention(database.payment_order(id).unwrap()), "being sent");

        database.record_payment_in_doubt(id, now).unwrap();

        assert!(needs_attention(database.payment_order(id).unwrap()), "outcome unknown");
    }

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

    #[test]
    fn an_order_executed_after_all_names_how_it_was_recorded() {
        let text = executed_despite_text(&PaymentOrderState::Cancelled);
        assert!(text.contains("“Cancelled”") && text.contains("double payment"), "{text}");
    }
}
