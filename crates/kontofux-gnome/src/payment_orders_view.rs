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
// don't delay the dialog or keep thousands of rows alive.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::glib;
use kontofux_banking_app::orders::{self, UnrecognisedOrder};
use kontofux_core::{
    InstantStatus, NotSentReason, PaymentOrder, PaymentOrderKind, PaymentOrderState, Timestamp, TrackedStatus,
};

use crate::application::KontofuxApplication;
use crate::bank_setup::plain_row;
use crate::change::Change;
use crate::dates::{format_date, format_timestamp};
use crate::payment_dialog::payee_result_text;
use crate::payment_form::{format_amount, schedule_text};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::KontofuxWindow;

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
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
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
        page: Cell::new(Page::default()),
        older: RefCell::new(None),
    });
    view.refresh();
    let keep = RefCell::new(Some(view));
    dialog.connect_closed(move |_| {
        keep.take();
    });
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
    let session = app.session();
    let Some(session) = session.as_ref() else { return Vec::new() };
    let database = &session.database;
    let unknown = database
        .payment_orders()
        .filter(|order| *order.state() == PaymentOrderState::Unknown)
        .map(|order| crate::payment_dialog::similar_order_line(&format_amount(app, order.amount()), order));
    let unrecognised = orders::unrecognised(database)
        .into_iter()
        .filter(|found| !found.dismissed)
        .map(|found| unrecognised_title(&found));
    unknown.chain(unrecognised).collect()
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

/// How many orders the history shows at first, and how many more each
/// "Show Older Orders" adds.
const PAGE_SIZE: usize = 50;

/// Which of the history's orders (newest first) are shown: the first
/// `shown` of `total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Page {
    shown: usize,
    total: usize,
}

impl Default for Page {
    /// Nothing listed yet; the first page is wanted.
    fn default() -> Self {
        Page { shown: PAGE_SIZE, total: 0 }
    }
}

impl Page {
    /// The page of a history of `total` orders that shows what this one
    /// showed (at least the first page; fewer if fewer are left).
    fn of(self, total: usize) -> Page {
        Page { shown: self.shown.max(PAGE_SIZE).min(total), total }
    }

    /// The page after "Show Older Orders".
    fn older(self) -> Page {
        Page { shown: self.shown.saturating_add(PAGE_SIZE).min(self.total), total: self.total }
    }

    /// Orders not shown yet.
    fn has_older(self) -> bool {
        self.shown < self.total
    }
}

/// Whether an order's row opens expanded: it needs the user's attention.
fn opens_expanded(order: &PaymentOrder) -> bool {
    *order.state() == PaymentOrderState::Unknown
        || order.executed_despite().is_some()
        || order.instant_status() == Some(InstantStatus::Failed)
}

/// The orders `range` of the history (newest first) with the names of
/// their accounts.
fn orders_in(app: &KontofuxApplication, range: std::ops::Range<usize>) -> Vec<(PaymentOrder, String)> {
    let session = app.session();
    let Some(database) = session.as_ref().map(|session| &session.database) else { return Vec::new() };
    database
        .payment_orders()
        .skip(range.start)
        .take(range.len())
        .map(|order| {
            let account = database.account(order.account_id()).map(|a| a.name.clone()).unwrap_or_default();
            (order.clone(), account)
        })
        .collect()
}

fn order_count(app: &KontofuxApplication) -> usize {
    app.session().as_ref().map_or(0, |session| session.database.payment_orders().count())
}

struct View {
    app: glib::WeakRef<KontofuxApplication>,
    dialog: adw::Dialog,
    list: gtk::ListBox,
    stack: gtk::Stack,
    /// The orders listed.
    page: Cell<Page>,
    /// "Show Older Orders", while there are older ones.
    older: RefCell<Option<adw::ButtonRow>>,
}

impl View {
    /// Lists the history anew, as many orders as before.
    fn refresh(self: &Rc<Self>) {
        self.list.remove_all();
        self.older.take();
        let Some(app) = self.app.upgrade() else { return };
        let page = self.page.get().of(order_count(&app));
        self.page.set(page);
        let unrecognised: Vec<UnrecognisedOrder> =
            app.session().as_ref().map(|session| orders::unrecognised(&session.database)).unwrap_or_default();
        let empty = page.total == 0 && unrecognised.is_empty();
        self.stack.set_visible_child_name(if empty { "empty" } else { "list" });
        for found in unrecognised {
            self.list.append(&self.unrecognised_row(&found));
        }
        self.append_orders(&app, 0..page.shown);
    }

    /// Appends the rows of the orders `range` and, if older ones are left,
    /// "Show Older Orders".
    fn append_orders(self: &Rc<Self>, app: &KontofuxApplication, range: std::ops::Range<usize>) {
        if let Some(older) = self.older.take() {
            self.list.remove(&older);
        }
        for (order, account) in orders_in(app, range) {
            self.list.append(&self.row(app, order, account));
        }
        if self.page.get().has_older() {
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
    }

    /// Adds the next page of older orders below the ones shown.
    fn show_older(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else { return };
        let page = self.page.get();
        if order_count(&app) != page.total {
            // The history changed meanwhile: the shown rows may be stale.
            self.page.set(page.older());
            self.refresh();
            return;
        }
        let older = page.older();
        self.page.set(older);
        // The focus was on the button, which goes: the first older order
        // takes its place and the focus.
        let first_new = self.older.borrow().as_ref().map(|button| button.index());
        self.append_orders(&app, page.shown..older.shown);
        if let Some(row) = first_new.and_then(|index| self.list.row_at_index(index)) {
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
        let explanation = plain_row(&gettext("Check Your Account"), Some(&text));
        if !found.dismissed {
            let dismiss = gtk::Button::with_mnemonic(&gettext("_Dismiss"));
            dismiss.set_valign(gtk::Align::Center);
            let (connection, entry) = (found.connection_id, found.order.entry.clone());
            let weak = Rc::downgrade(self);
            dismiss.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.dismiss(connection, &entry);
                }
            });
            explanation.add_suffix(&dismiss);
            row.set_expanded(true);
        }
        row.add_row(&explanation);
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
        if opens_expanded(&order) {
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
            let detail = plain_row(&gettext("Payee Check"), Some(&text));
            detail.add_css_class("property");
            row.add_row(&detail);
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
            let explanation = plain_row(
                &gettext("Check Your Account"),
                Some(&gettext(
                    "Kontofux couldn't tell whether the bank executed this order. Check your account, then record what you found. Don't send the order again before.",
                )),
            );
            let executed = gtk::Button::with_mnemonic(&gettext("_Executed"));
            let not_executed = gtk::Button::with_mnemonic(&gettext("_Not Executed"));
            for (button, was_executed) in [(&executed, true), (&not_executed, false)] {
                button.set_valign(gtk::Align::Center);
                let weak = Rc::downgrade(self);
                button.connect_clicked(move |_| {
                    if let Some(view) = weak.upgrade() {
                        view.resolve(id, was_executed);
                    }
                });
                explanation.add_suffix(button);
            }
            row.add_row(&explanation);
        } else if order.state().is_final() {
            let remove = gtk::Button::with_mnemonic(&gettext("_Remove from History"));
            remove.set_valign(gtk::Align::Center);
            remove.add_css_class("flat");
            let action = plain_row("", None);
            action.add_suffix(&remove);
            let weak = Rc::downgrade(self);
            remove.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.remove(id);
                }
            });
            row.add_row(&action);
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
            if response == "remove"
                && matches!(app.try_mutate(Change::Hidden, |db| db.remove_payment_order(id)), Some(Ok(_)))
            {
                view.refresh();
            }
        });
        dialog.present(Some(&self.dialog));
    }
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

    #[test]
    fn the_history_is_shown_a_page_at_a_time() {
        let first = Page::default().of(120);
        assert_eq!(first, Page { shown: PAGE_SIZE, total: 120 });
        assert!(first.has_older());
        let second = first.older();
        assert_eq!(second.shown, 2 * PAGE_SIZE);
        let last = second.older();
        assert_eq!(last.shown, 120, "no more than there are");
        assert!(!last.has_older());
        assert_eq!(last.older(), last);
    }

    #[test]
    fn listing_the_history_again_keeps_the_pages_shown() {
        let shown = Page::default().of(120).older();
        assert_eq!(shown.of(121).shown, 2 * PAGE_SIZE, "a new order: as many as before");
        assert_eq!(shown.of(30), Page { shown: 30, total: 30 }, "removed ones: all left");
        assert_eq!(Page::default().of(0), Page { shown: 0, total: 0 });
        assert_eq!(Page { shown: 0, total: 0 }.of(80).shown, PAGE_SIZE, "at least the first page");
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
        assert!(!opens_expanded(&order), "{:?}", order.state());
        let id = database.add_payment_order(order, now).unwrap();
        assert!(!opens_expanded(database.payment_order(id).unwrap()), "being sent");

        database.record_payment_in_doubt(id, now).unwrap();

        assert!(opens_expanded(database.payment_order(id).unwrap()), "outcome unknown");
    }

    #[test]
    fn an_order_executed_after_all_names_how_it_was_recorded() {
        let text = executed_despite_text(&PaymentOrderState::Cancelled);
        assert!(text.contains("“Cancelled”") && text.contains("double payment"), "{text}");
    }
}
