/* payment_dialog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// "New Transfer": form → prepare → review → send → result, and the sending
// step and result page shared with every other order (`send_order`,
// `result_page`; preparing and reviewing: `crate::order_review`).
//
// Money leaves the account here, so the flow follows the rules of
// `kontofux_banking_app::payments`:
//
//   - Only offered when the banking backend can verify payees (otherwise
//     `open_payment_dialog` explains why not) — and only for accounts
//     that send transfers (`sender_accounts`); instant and dated transfers only where
//     the bank offers them for the account, internal ones also only to
//     another of the user's accounts with the same login (`InternalOffer`).
//   - Before the review page, the user is reminded of any similar order
//     (same account, IBAN and amount) whose outcome is open or that was
//     accepted in the last 24 hours (`Database::similar_orders`). "Review
//     Anyway" goes on; it is never the default.
//   - The backend prepares the transfer (offline): the review page shows
//     exactly what will be sent, every text sent other than written
//     included ("ü" as "ue"), and has an explicit "Send Transfer" button;
//     nothing is a default widget there, so Enter never sends. What is
//     sent is the prepared order the user reviewed.
//   - The way back from the result is "Correct and Try Again", only where
//     nothing was sent for certain (`offers_correction`): to the form, never
//     to the review, so every attempt is a new order with a review, payee
//     check and TAN of its own; the earlier one stays in Payment Orders.
//   - Before sending, the order is stored as `Sending` and the database is
//     saved — and the transfer is only sent once that save succeeded.
//   - An outcome that isn't certain is shown as "unknown" — never as
//     failed or done — with the advice to check with the bank; nothing is
//     ever retried. While the bank's record holds orders nobody checked,
//     no new order is sent (`present_unsettled`).
//
// What the dialog decides and says without widgets (availability, how
// sending ended, the result's texts) is `kontofux_app::payment_dialog`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{Capabilities, PreparedOrder, Response};
use kontofux_banking_app::payments::{self, BeginError, Delivery};
use kontofux_core::recipients::{self, RecipientChoice, RecipientSource};
use kontofux_core::{
    Availability, PaymentOrder, PaymentOrderError, PaymentOrderKind, PaymentOrderState, PaymentRules, Timestamp,
};

use crate::address_book;
use crate::application::KontofuxApplication;
use crate::bank_setup::{action_button, page};
use crate::date_row::DateRow;
use crate::detail_row::detail_row;
use crate::iban_text;
use crate::order_review::{self, review_page};
use crate::payment_form::{
    execution_date_row, problems_label, read_dates, show_form_problems, show_problems, with_free_reference,
    PayeeFields, PayeeValues,
};
use crate::plain_text;
use crate::widgets::alert;
use crate::KontofuxWindow;
use kontofux_app::address_book::ContactDraft;
use kontofux_app::bank_service::{BankFailure, OutcomeRecorder};
use kontofux_app::change::Change;
use kontofux_app::date_row::Entered;
use kontofux_app::iban_text::{IbanText, Piece};
use kontofux_app::instant_status::InstantTransferStatus;
use kontofux_app::order_review::begin_error_text;
use kontofux_app::payment_dialog::{
    blocked_by_unsettled_orders, cannot_send_text, delivery_of, no_sender_text, offers_correction, offers_save,
    proposes_normal_transfer, result_status, result_texts, sender_accounts, similar_order_line, unavailable_reason,
    ExecutionChoices, InternalOffer, InternalSwitch, OrderSummary, PayeeResult, PaymentFeature, SendResult,
};
use kontofux_app::payment_form::{format_amount, validate_input};

// ---------------------------------------------------------------------------
// Availability
// ---------------------------------------------------------------------------

/// A payment dialog's frame: the dialog and its navigation, empty until
/// [`PaymentDialog::show`] adds its first page.
pub(crate) struct PaymentDialog {
    pub(crate) dialog: adw::Dialog,
    pub(crate) navigation: adw::NavigationView,
}

impl PaymentDialog {
    pub(crate) fn new(title: &str, width: i32, height: i32) -> Self {
        let navigation = adw::NavigationView::new();
        let dialog =
            adw::Dialog::builder().title(title).content_width(width).content_height(height).child(&navigation).build();
        PaymentDialog { dialog, navigation }
    }

    /// Shows `page` as the first page: in place of the "checking" page if
    /// the dialog is open already (see [`open_payment_dialog`]), else by
    /// presenting the dialog on `window`.
    pub(crate) fn show(&self, window: &KontofuxWindow, page: &adw::NavigationPage) {
        if self.navigation.visible_page().is_some() {
            self.navigation.replace(std::slice::from_ref(page));
        } else {
            self.navigation.add(page);
            self.dialog.present(Some(window));
        }
    }
}

/// The page a payment dialog shows while the backend is asked what it
/// offers (the bank helper starts for that once per run).
fn checking_page(title: &str) -> adw::NavigationPage {
    let status = adw::StatusPage::builder().title(gettext("Checking Online Banking…")).vexpand(true).build();
    status.set_paintable(Some(&adw::SpinnerPaintable::new(Some(&status))));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&status));
    adw::NavigationPage::new(&toolbar, title)
}

/// Opens a payment dialog for `feature` (titled `title`, `width` ×
/// `height`) if the backend offers it; otherwise explains why not (or that
/// the helper failed) and returns `None`. The dialog's frame comes with the
/// backend's capabilities; the caller adds its first page with
/// [`PaymentDialog::show`].
///
/// The first time in a run the capabilities are asked from the bank
/// helper: the dialog opens at once with a "checking" page meanwhile, so
/// the click is answered. `None` too if the user closed it meanwhile.
pub(crate) async fn open_payment_dialog(
    window: &KontofuxWindow,
    app: &KontofuxApplication,
    feature: PaymentFeature,
    title: &str,
    (width, height): (i32, i32),
) -> Option<(PaymentDialog, Capabilities)> {
    let frame = PaymentDialog::new(title, width, height);
    let known = app.bank_service().known_capabilities();
    let presented = known.is_none();
    let capabilities = match known {
        Some(capabilities) => Ok(capabilities),
        None => {
            let closed = Rc::new(Cell::new(false));
            let flag = Rc::clone(&closed);
            let handler = frame.dialog.connect_closed(move |_| flag.set(true));
            frame.navigation.add(&checking_page(title));
            frame.dialog.present(Some(window));
            let capabilities = app.bank_service().capabilities().await;
            frame.dialog.disconnect(handler);
            if closed.get() {
                return None;
            }
            capabilities
        }
    };
    let unavailable = match capabilities {
        Ok(capabilities) => match unavailable_reason(&capabilities, feature) {
            None => return Some((frame, capabilities)),
            Some(reason) => Err(reason),
        },
        Err(failure) => Ok(failure),
    };
    // The explanation replaces the dialog.
    if presented {
        frame.dialog.close();
    }
    match unavailable {
        Ok(failure) => show_unavailable(window, &failure),
        Err(reason) => alert(window, &gettext("Payments Not Available"), &reason),
    }
    None
}

/// Tells that the bank helper couldn't say what it offers.
fn show_unavailable(window: &KontofuxWindow, failure: &BankFailure) {
    crate::bank_setup::show_failure(window, &gettext("Payments Not Available"), failure);
}

/// Asks the backend, the first time in a run, whether it offers `feature`, for
/// a dialog that is open already. Tells on `dialog` why not, or that the helper
/// failed. Also `false` if the user closed the dialog meanwhile.
pub(crate) async fn is_available(
    window: &KontofuxWindow,
    app: &KontofuxApplication,
    dialog: &adw::Dialog,
    feature: PaymentFeature,
) -> bool {
    let capabilities = app.bank_service().capabilities().await;
    if dialog.root().is_none() {
        return false;
    }
    match capabilities {
        Ok(capabilities) => match unavailable_reason(&capabilities, feature) {
            None => return true,
            Some(reason) => alert(dialog, &gettext("Payments Not Available"), &reason),
        },
        Err(failure) => show_unavailable(window, &failure),
    }
    false
}

// ---------------------------------------------------------------------------
// New Transfer
// ---------------------------------------------------------------------------

/// Opens "New Transfer", from `account_id` if payments can leave from it;
/// else the form says so and the user chooses the account, none is taken in
/// its place. To
/// `recipient` (one the form offers, filled in as if chosen with "Choose…")
/// if given and still offered.
pub(crate) fn present_transfer(window: &KontofuxWindow, account_id: Option<u64>, recipient: Option<RecipientSource>) {
    let Some(app) = window.application().and_downcast::<KontofuxApplication>() else {
        return;
    };
    if app.session().is_none() {
        return;
    }
    // Told without asking the backend (no helper started for it).
    let accounts = app.with_database(sender_accounts).unwrap_or_default();
    if accounts.is_empty() {
        let dialog = adw::AlertDialog::new(
            Some(&gettext("No Account for Transfers")),
            Some(&gettext(
                "Transfers are sent from accounts in euro that are linked to a bank connection, if the bank offers transfers for them. You have no such account yet.",
            )),
        );
        dialog.add_response("close", &gettext("_Close"));
        dialog.set_close_response("close");
        dialog.present(Some(window));
        return;
    }
    let window = window.clone();
    glib::spawn_future_local(async move {
        let title = gettext("New Transfer");
        let opened = open_payment_dialog(&window, &app, PaymentFeature::Transfers, &title, (560, 720)).await;
        let Some((frame, capabilities)) = opened else {
            return;
        };
        TransferDialog::present(&window, &app, frame, capabilities, accounts, account_id, recipient);
    });
}

/// "From Account", offering `accounts` with the one `requested` selected, and
/// the account behind each of its items. If that one isn't offered, or none
/// was requested, a first item without an account asks to choose one: a combo
/// row always has an item selected. `cannot_send`, why the one requested isn't
/// offered, stands below it until an account is chosen.
fn sender_row(
    accounts: &[(u64, String, Option<String>)],
    requested: Option<u64>,
    cannot_send: Option<&str>,
) -> (adw::ComboRow, Vec<Option<u64>>) {
    let mut senders: Vec<Option<u64>> = accounts.iter().map(|(id, _, _)| Some(*id)).collect();
    let mut labels: Vec<IbanText> = accounts
        .iter()
        .map(|(_, name, iban)| {
            let iban = iban.iter().map(|iban| Piece::Iban(iban.clone()));
            IbanText::join(std::iter::once(Piece::Text(name.clone())).chain(iban), " · ")
        })
        .collect();
    let requested = requested.and_then(|id| senders.iter().position(|sender| *sender == Some(id)));
    if requested.is_none() {
        senders.insert(0, None);
        // Translators: in place of the account a transfer is sent from.
        labels.insert(0, IbanText::plain(gettext("Choose an Account")));
    }
    let row = plain_text::combo_row(&gettext("From Account"));
    iban_text::fill_combo(&row, labels);
    row.set_selected(requested.unwrap_or(0) as u32);
    if let Some(reason) = cannot_send.filter(|_| requested.is_none()) {
        row.set_subtitle(reason);
        row.connect_selected_notify(|row| row.set_subtitle(""));
    }
    (row, senders)
}

/// The page of New Transfer's form, to go back to.
const FORM_TAG: &str = "transfer-form";

struct TransferDialog {
    app: glib::WeakRef<KontofuxApplication>,
    window: glib::WeakRef<KontofuxWindow>,
    dialog: adw::Dialog,
    navigation: adw::NavigationView,
    capabilities: Capabilities,
    accounts: Vec<(u64, String, Option<String>)>,
    account: adw::ComboRow,
    /// The account of each item of `account` (see [`sender_row`]).
    senders: Vec<Option<u64>>,
    /// An internal transfer: shown where one is possible.
    internal: adw::SwitchRow,
    internal_offer: RefCell<InternalOffer>,
    instant: adw::SwitchRow,
    /// A later execution date, where the bank offers one.
    execute_on: Rc<DateRow>,
    fields: Rc<PayeeFields>,
    problems: gtk::Label,
    continue_button: gtk::Button,
    busy: Cell<bool>,
}

/// What the bank offers an account for transfers: instant, and on a later
/// date. Not reported yet (`None`) or left to the bank counts as offered.
fn transfer_services(app: &KontofuxApplication, account_id: u64) -> (bool, bool) {
    let session = app.session();
    let services = session.as_ref().and_then(|session| session.database.account_link(account_id)?.services);
    let offered = |availability: Availability| availability != Availability::NotOffered;
    services
        .map_or((true, true), |services| (offered(services.instant_transfers), offered(services.scheduled_transfers)))
}

impl TransferDialog {
    fn present(
        window: &KontofuxWindow,
        app: &KontofuxApplication,
        frame: PaymentDialog,
        capabilities: Capabilities,
        accounts: Vec<(u64, String, Option<String>)>,
        account_id: Option<u64>,
        recipient: Option<RecipientSource>,
    ) {
        let cannot_send = app.with_database(|database| cannot_send_text(database, account_id)).flatten();
        let (account, senders) = sender_row(&accounts, account_id, cannot_send.as_deref());
        let sender = senders.get(account.selected() as usize).copied().flatten();
        let internal = plain_text::switch_row(&gettext("Internal Transfer"));
        internal.set_subtitle(&gettext(
            "To your own account at the same bank: without a date, and usually without a check of the recipient's name",
        ));
        internal.set_visible(false);
        let instant = plain_text::switch_row(&gettext("Instant Transfer"));
        instant.set_subtitle(&gettext("Arrives within seconds; your bank may charge a fee"));
        let execute_on = execution_date_row(
            &gettext("Execute On (Optional)"),
            &gettext("Execution date"),
            &gettext("As Soon as Possible"),
        );

        let this = Rc::new(Self {
            app: app.downgrade(),
            window: window.downgrade(),
            dialog: frame.dialog.clone(),
            navigation: frame.navigation.clone(),
            capabilities,
            account,
            senders,
            internal,
            internal_offer: RefCell::default(),
            instant,
            execute_on,
            fields: PayeeFields::new(app, PayeeValues::default(), sender),
            problems: problems_label(),
            continue_button: action_button(&gettext("_Continue")),
            busy: Cell::new(false),
            accounts,
        });
        this.update_services();
        let weak = Rc::downgrade(&this);
        this.account.connect_selected_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.update_services();
                this.fields.set_sender(this.selected_account());
            }
        });
        let weak = Rc::downgrade(&this);
        this.internal.connect_active_notify(move |switch| {
            if let Some(this) = weak.upgrade() {
                this.internal_offer.borrow_mut().switched(switch.is_active());
                this.update_services();
            }
        });
        let weak = Rc::downgrade(&this);
        this.instant.connect_active_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.update_services();
            }
        });
        let weak = Rc::downgrade(&this);
        this.fields.connect_iban_changed(move || {
            if let Some(this) = weak.upgrade() {
                this.update_services();
            }
        });
        crate::widgets::keep_until_closed(&this.dialog, Rc::clone(&this));
        frame.show(window, &this.form_page());
        if let Some(choice) = recipient.and_then(|source| this.offered_recipient(app, source)) {
            this.fields.choose(&choice);
        }
    }

    /// The recipient `source` as the form offers it when sending from the
    /// selected account, if it does.
    fn offered_recipient(&self, app: &KontofuxApplication, source: RecipientSource) -> Option<RecipientChoice> {
        let session = app.session();
        let database = &session.as_ref()?.database;
        recipients::recipient_choices(database, self.selected_account()).into_iter().find(|c| c.source == source)
    }

    /// The sender and the payee's IBAN, if an internal transfer can go there.
    fn internal_payee(&self) -> Option<(u64, String)> {
        let (app, account_id) = (self.app.upgrade()?, self.selected_account()?);
        let iban = kontofux_core::sepa::normalize_iban(&self.fields.iban());
        let session = app.session();
        recipients::offers_internal_transfer(&session.as_ref()?.database, account_id, &iban)
            .then_some((account_id, iban))
    }

    /// Offers internal, instant and dated transfers where backend and bank
    /// offer them for the selected account and payee (an internal transfer is
    /// neither, an instant one has no date).
    fn update_services(&self) {
        let chose_execution = self.instant.is_active() || self.execute_on.entered() != Entered::Nothing;
        let internal = self.internal_offer.borrow_mut().update(self.internal_payee(), chose_execution);
        if let Some(switch) = internal {
            self.internal.set_visible(switch != InternalSwitch::Hidden);
            self.internal.set_active(switch == InternalSwitch::Shown { on: true });
        }
        let (instant, date) = match (self.app.upgrade(), self.selected_account()) {
            (Some(app), Some(account_id)) => transfer_services(&app, account_id),
            _ => (false, false),
        };
        let operations = self.capabilities.operations;
        let offered = ExecutionChoices {
            instant: instant && operations.instant_transfers,
            date: date && operations.dated_transfers,
        };
        let shown = offered.shown(self.internal.is_active(), self.instant.is_active());
        self.instant.set_visible(shown.instant);
        if !shown.instant {
            self.instant.set_active(false);
        }
        self.execute_on.row.set_visible(shown.date);
        if !shown.date {
            self.execute_on.set_date(None);
        }
    }

    fn form_page(self: &Rc<Self>) -> adw::NavigationPage {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
        content.append(&self.problems);
        let from = adw::PreferencesGroup::new();
        from.add(&self.account);
        from.add(&self.internal);
        from.add(&self.instant);
        self.execute_on.add_to(&from);
        content.append(&from);
        for group in self.fields.groups() {
            content.append(&group);
        }
        let weak = Rc::downgrade(self);
        self.continue_button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                glib::spawn_future_local(async move { this.prepare().await });
            }
        });
        let form = page(&gettext("New Transfer"), &scrolled(&content), Some(&self.continue_button));
        form.set_tag(Some(FORM_TAG));
        form
    }

    fn selected_account(&self) -> Option<u64> {
        self.senders.get(self.account.selected() as usize).copied().flatten()
    }

    /// Checks the form, then lets the backend prepare the transfer as it
    /// would be sent; on success shows the review page.
    async fn prepare(self: Rc<Self>) {
        if self.busy.get() {
            return;
        }
        let Some(app) = self.app.upgrade() else { return };
        let Some(account_id) = self.selected_account() else {
            show_problems(&self.problems, &[no_sender_text()]);
            self.account.grab_focus();
            return;
        };
        let Some([execute_on]) = read_dates([&self.execute_on], &self.problems) else { return };
        let kind = if self.internal.is_active() {
            PaymentOrderKind::InternalTransfer
        } else if self.instant.is_active() {
            PaymentOrderKind::InstantTransfer
        } else {
            PaymentOrderKind::Transfer
        };
        let rules = PaymentRules {
            today: kontofux_app::dates::today(),
            instant_transfers: self.instant.is_visible(),
            dated_transfers: self.execute_on.row.is_visible(),
        };
        let validated = validate_input(
            self.fields.input(),
            kind,
            account_id,
            execute_on,
            rules,
            self.fields.number_format(),
            Timestamp::now(),
        );
        let mut order = match with_free_reference(&app, validated) {
            Ok(order) => order,
            Err(found) => {
                show_form_problems(&self.problems, &self.fields, None, &found);
                return;
            }
        };
        show_problems(&self.problems, &[]);
        self.set_busy(true);
        let go_on = confirm_no_double_payment(&app, &self.dialog, &order).await;
        self.set_busy(false);
        if !go_on {
            return;
        }

        self.set_busy(true);
        let prepared =
            order_review::prepare(&app, &self.window, &self.dialog, &mut order, &gettext("Transfer Not Possible"))
                .await;
        self.set_busy(false);
        let Some(prepared) = prepared else {
            // The bank may offer less than before.
            self.update_services();
            return;
        };
        let account_label = self.account_label(account_id);
        let weak = Rc::downgrade(&self);
        let review = review_page(&app, &order, &account_label, prepared, move |order, prepared| {
            if let Some(this) = weak.upgrade() {
                glib::spawn_future_local(async move { this.send(order, prepared).await });
            }
        });
        self.navigation.push(&review);
    }

    fn account_label(&self, account_id: u64) -> String {
        self.accounts.iter().find(|(id, _, _)| *id == account_id).map(|(_, name, _)| name.clone()).unwrap_or_default()
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.continue_button.set_sensitive(!busy);
    }

    async fn send(self: Rc<Self>, order: PaymentOrder, prepared: PreparedOrder) {
        let Some(app) = self.app.upgrade() else { return };
        let summary = OrderSummary::of(app.settings(), &order);
        let kind = order.kind().clone();
        let payee = ContactDraft::payee(order.payee_name(), order.payee_iban(), order.payee_bic());
        // No way back to the form while (and after) the order is sent.
        if let Some(review) = self.navigation.visible_page() {
            review.set_can_pop(false);
        }
        let outcome = send_order(&app, &self.dialog, order, prepared).await;
        if proposes_normal_transfer(&kind, &outcome) {
            // Back in the form, "Continue" is about a normal transfer.
            self.internal.set_active(false);
        }
        let save = offers_save(&outcome, is_new_payee(&app, &payee.iban)).then_some(payee);
        let correct = offers_correction(&kind, &outcome).then(|| correct_button(&self.navigation));
        let result = result_page(&summary, &outcome, &self.dialog, self.window.clone(), save, correct);
        self.navigation.push(&result);
    }
}

/// A scrolled, clamped page body.
pub(crate) fn scrolled(content: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let clamp =
        adw::Clamp::builder().child(content).margin_top(12).margin_bottom(24).margin_start(12).margin_end(12).build();
    gtk::ScrolledWindow::builder().child(&clamp).vexpand(true).hscrollbar_policy(gtk::PolicyType::Never).build()
}

// ---------------------------------------------------------------------------
// Similar orders
// ---------------------------------------------------------------------------

/// Whether to go on with `order` although similar orders exist (see the
/// module documentation): asks only if there are any. No default answer.
pub(crate) async fn confirm_no_double_payment(
    app: &KontofuxApplication,
    parent: &impl IsA<gtk::Widget>,
    order: &PaymentOrder,
) -> bool {
    let lines = app.with_database(|database| {
        database
            .similar_orders(order, Timestamp::now())
            .into_iter()
            .map(|similar| similar_order_line(&format_amount(app.settings(), similar.amount()), similar))
            .collect::<Vec<String>>()
    });
    let Some(lines) = lines else { return false };
    if lines.is_empty() {
        return true;
    }
    let dialog = adw::AlertDialog::new(
        Some(&gettext("Send a Similar Payment Again?")),
        Some(&gettext(
            "You already sent a payment of the same amount to this IBAN from this account. If its outcome is unknown, check your account first: sending it again may pay twice.",
        )),
    );
    dialog.set_body_use_markup(false);
    let list = gtk::Label::new(Some(&lines.join("\n")));
    list.set_use_markup(false);
    list.set_wrap(true);
    list.set_xalign(0.0);
    list.set_selectable(true);
    dialog.set_extra_child(Some(&list));
    dialog.add_response("cancel", &gettext("_Cancel"));
    dialog.add_response("review", &gettext("_Review Anyway"));
    dialog.set_response_appearance("review", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(None);
    dialog.set_close_response("cancel");
    dialog.choose_future(parent).await == "review"
}

// ---------------------------------------------------------------------------
// Sending
// ---------------------------------------------------------------------------

/// Stores `order` as `Sending`, saves, sends it as `prepared`, the prepared
/// order the user reviewed, and records the outcome. The dialog can't be
/// closed meanwhile.
pub(crate) async fn send_order(
    app: &KontofuxApplication,
    dialog: &adw::Dialog,
    order: PaymentOrder,
    prepared: PreparedOrder,
) -> SendResult {
    let now = Timestamp::now();
    let kind = order.kind().clone();
    // Its outcome is recorded before the database may lock.
    let _unlocked = app.core().hold_unlocked();
    // From the moment it is stored as being sent, the end of the session
    // would leave it with an unknown outcome, also while it waits for a TAN
    // or an approval: the bank has it by then. Answering or cancelling there
    // gives it a known one.
    let session = app.core().hold_session_for_order();
    let begun = app.core().try_mutate(Change::Hidden, |db| payments::begin_sending(db, order, prepared, now));
    let (id, request) = match begun {
        Some(Ok(begun)) => begun,
        Some(Err(BeginError::NotReviewed(what))) => {
            log::error!("A payment order was not sent: it doesn't match what was reviewed ({what})");
            return SendResult::NotStored(gettext("The order doesn't match what you reviewed, so it was not sent."));
        }
        Some(Err(BeginError::NotInternal)) => {
            return SendResult::NotInternal;
        }
        Some(Err(BeginError::Order(PaymentOrderError::AlreadyReturned))) => return SendResult::AlreadyReturned,
        Some(Err(BeginError::Order(PaymentOrderError::SameOrderOpen))) => return SendResult::SameOrderOpen,
        Some(Err(e)) => {
            let why = begin_error_text(&e).unwrap_or_else(|| {
                log::error!("A payment order could not be stored: {e:?}");
                gettext("The order could not be stored, so it was not sent.")
            });
            return SendResult::NotStored(why);
        }
        None => return SendResult::NotStored(gettext("Unlock your database first.")),
    };
    dialog.set_can_close(false);
    if !app.core().flush().await {
        log::error!("The database could not be saved before sending a payment; not sending it");
        app.core()
            .mutate(Change::Hidden, |db| payments::finish_sending(db, id, Delivery::NotStarted, Timestamp::now()));
        dialog.set_can_close(true);
        return SendResult::NotStored(gettext("Your database could not be saved, so nothing was sent to the bank."));
    }
    // The outcome is recorded with the backend's state and report in one
    // change of the database (one save), when the helper answers.
    let recorder = OrderRecorder { order_id: id, recorded: RefCell::default() };
    let result = app.bank_service().run_recording(request, &recorder, &session).await;
    let reported = match &result {
        Ok(Response::Order(answer)) => Some(answer.outcome.clone()),
        _ => None,
    };
    let recorded = match recorder.recorded.take() {
        Some(recorded) => Some(recorded),
        // No answer at all: nothing was sent, or the outcome is unknown.
        None => {
            let (delivery, _) = delivery_of(result);
            app.core().mutate(Change::Hidden, |db| payments::finish_sending(db, id, delivery, Timestamp::now()))
        }
    };
    dialog.set_can_close(true);
    match recorded {
        Some(Ok(outcome)) => SendResult::Recorded {
            instant_status: InstantTransferStatus::of(&kind, &outcome.state, outcome.instant_status),
            payee: PayeeResult::of_outcome(&outcome),
            state: outcome.state,
            outcome: reported,
        },
        other => {
            if let Some(Err(e)) = other {
                log::error!("The outcome of a payment order could not be recorded: {e}");
            }
            SendResult::Recorded {
                state: PaymentOrderState::Unknown,
                outcome: None,
                payee: PayeeResult::default(),
                instant_status: None,
            }
        }
    }
}

/// Records the outcome of the order being sent ([`payments::finish_sending`])
/// in the change that stores the backend's answer.
struct OrderRecorder {
    order_id: u64,
    recorded: RefCell<Option<Result<kontofux_core::PaymentOutcome, kontofux_core::PaymentOrderError>>>,
}

impl OutcomeRecorder for OrderRecorder {
    fn record(&self, database: &mut kontofux_core::Database, outcome: &Result<Response, kontofux_banking::BankError>) {
        let delivery = match outcome {
            Ok(response) => Delivery::Answered(response.clone()),
            // An error response may come after the order left.
            Err(_) => Delivery::Failed,
        };
        let recorded = payments::finish_sending(database, self.order_id, delivery, Timestamp::now());
        self.recorded.replace(Some(recorded));
    }
}

// ---------------------------------------------------------------------------
// Result
// ---------------------------------------------------------------------------

/// The page shown after sending. With `save`, it offers to save the payee
/// to the address book (see [`offers_save`]); `correct` is the button back to
/// the form, where that is offered (see [`offers_correction`]).
pub(crate) fn result_page(
    summary: &OrderSummary,
    result: &SendResult,
    dialog: &adw::Dialog,
    window: glib::WeakRef<KontofuxWindow>,
    save: Option<ContactDraft>,
    correct: Option<gtk::Button>,
) -> adw::NavigationPage {
    let (icon, title, text) = result_texts(summary, result);
    let status = adw::StatusPage::builder().icon_name(icon).title(&title).build();
    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    if let Some(texts) = result_status(result) {
        let list = crate::widgets::boxed_list();
        let row = detail_row(&texts, &[]);
        row.add_css_class("property");
        list.append(&row);
        body.append(&list);
    }
    let description = gtk::Label::new(Some(&text));
    description.set_use_markup(false);
    description.set_wrap(true);
    description.set_selectable(true);
    description.set_justify(gtk::Justification::Center);
    body.append(&description);
    if let SendResult::Recorded { payee, state, .. } = result {
        if let Some(text) = payee.text() {
            let label = gtk::Label::new(Some(&text));
            label.set_use_markup(false);
            label.set_wrap(true);
            label.set_justify(gtk::Justification::Center);
            label.add_css_class(if payee.stands_out() { "warning" } else { "dim-label" });
            body.append(&label);
        }
        if *state == PaymentOrderState::Unknown || blocked_by_unsettled_orders(result) {
            let orders = gtk::Button::with_mnemonic(&gettext("_Payment Orders"));
            orders.add_css_class("pill");
            orders.set_halign(gtk::Align::Center);
            // Weak: the dialog contains the button.
            let dialog = dialog.downgrade();
            let window = window.clone();
            orders.connect_clicked(move |_| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
                if let Some(window) = window.upgrade() {
                    crate::payment_orders_view::present(&window);
                }
            });
            body.append(&orders);
        }
    }
    let toasts = adw::ToastOverlay::new();
    if let Some(draft) = save {
        body.append(&save_payee_button(draft, window, &toasts));
    }
    if let Some(correct) = correct {
        body.append(&correct);
    }
    let done = gtk::Button::with_mnemonic(&gettext("_Done"));
    done.add_css_class("pill");
    done.add_css_class("suggested-action");
    done.set_halign(gtk::Align::Center);
    let close = dialog.downgrade();
    done.connect_clicked(move |_| {
        if let Some(dialog) = close.upgrade() {
            dialog.close();
        }
    });
    body.append(&done);
    status.set_child(Some(&body));
    toasts.set_child(Some(&status));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&toasts));
    let page = adw::NavigationPage::new(&toolbar, &title);
    // Going back would offer sending again.
    page.set_can_pop(false);
    page
}

/// "Correct and Try Again": back to the form as the user left it. The pages
/// after it go with their prepared order: going on from the form checks and
/// prepares a new one, which is reviewed, checked by the bank and authorised
/// like any other.
fn correct_button(navigation: &adw::NavigationView) -> gtk::Button {
    let button = gtk::Button::with_mnemonic(&gettext("Correct and _Try Again"));
    button.add_css_class("pill");
    button.set_halign(gtk::Align::Center);
    // Weak: the navigation contains the button.
    let navigation = navigation.downgrade();
    button.connect_clicked(move |_| {
        if let Some(navigation) = navigation.upgrade() {
            navigation.pop_to_tag(FORM_TAG);
        }
    });
    button
}

/// "Save to Address Book…": opens the contact editor filled in with the
/// payee; once saved, the button goes and `toasts` offers to undo it. An
/// undo brings the button back if the payee is new again.
fn save_payee_button(
    draft: ContactDraft,
    window: glib::WeakRef<KontofuxWindow>,
    toasts: &adw::ToastOverlay,
) -> gtk::Button {
    let button = gtk::Button::with_mnemonic(&gettext("Save to _Address Book…"));
    button.add_css_class("pill");
    button.set_halign(gtk::Align::Center);
    let toasts = toasts.downgrade();
    button.connect_clicked(move |button| {
        let Some(window) = window.upgrade() else { return };
        let (shown, toasts, toast_window) = (button.downgrade(), toasts.clone(), window.downgrade());
        let iban = draft.iban.clone();
        let editing = address_book::Editing::New(draft.clone());
        address_book::present_editor(&window, button, editing, move |message, token| {
            if let Some(button) = shown.upgrade() {
                button.set_visible(false);
            }
            let Some(window) = toast_window.upgrade() else { return };
            let Some(toasts) = toasts.upgrade() else {
                // The payment dialog closed meanwhile: no toast to undo with.
                window.app().core().forget_undo(token);
                return;
            };
            let toast = window.undo_toast(&message, token);
            // After the toast's own handler, which undoes the change.
            let (shown, undo_window, iban) = (shown.clone(), window.downgrade(), iban.clone());
            toast.connect_button_clicked(move |_| {
                if let (Some(button), Some(window)) = (shown.upgrade(), undo_window.upgrade()) {
                    button.set_visible(is_new_payee(&window.app(), &iban));
                }
            });
            toasts.add_toast(toast);
        });
    });
    button
}

/// Whether the payee with `iban` could be added to the address book now
/// (see [`recipients::is_new_payee`]).
fn is_new_payee(app: &KontofuxApplication, iban: &str) -> bool {
    let session = app.session();
    session.as_ref().is_some_and(|session| recipients::is_new_payee(&session.database, iban))
}

#[cfg(test)]
mod tests {
    use kontofux_app::payment_dialog::PaymentSubject;
    use kontofux_core::PayeeVerification;

    use super::*;

    /// Regression: an account the form doesn't offer was silently replaced by
    /// the first one, and the transfer would have left from that.
    #[test]
    fn a_transfer_never_starts_from_another_account_than_requested() {
        crate::display_test::with_gtk(|| {
            let accounts = [(3, "Giro".to_owned(), None), (5, "Savings".to_owned(), None)];
            for (requested, selected) in [(Some(3), Some(3)), (Some(5), Some(5)), (Some(9), None), (None, None)] {
                let (row, senders) = sender_row(&accounts, requested, None);
                assert_eq!(senders[row.selected() as usize], selected, "{requested:?}");
                assert_eq!(row.model().map(|items| items.n_items() as usize), Some(senders.len()));
                // The user can choose every account, in the same order.
                let offered: Vec<u64> = senders.into_iter().flatten().collect();
                assert_eq!(offered, [3, 5], "{requested:?}");
            }
        });
    }

    #[test]
    fn the_form_says_why_the_requested_account_is_not_selected() {
        crate::display_test::with_gtk(|| {
            let accounts = [(3, "Giro".to_owned(), None)];
            let reason = "Transfers can't be sent from “Cash & Coins”.";
            let (row, _) = sender_row(&accounts, Some(9), Some(reason));
            assert_eq!(row.subtitle().as_deref(), Some(reason));
            assert!(!row.uses_markup(), "a name is no markup");
            row.set_selected(1);
            assert_eq!(row.subtitle().as_deref(), Some(""), "answered");
            let (row, _) = sender_row(&accounts, Some(3), None);
            assert!(row.subtitle().is_none_or(|subtitle| subtitle.is_empty()));
        });
    }

    /// The status of an instant transfer is the first thing below the title,
    /// where it can't be missed.
    #[test]
    fn the_result_page_starts_with_an_instant_transfers_status() {
        crate::display_test::with_gtk(|| {
            for (status, title, value) in [
                (Some(InstantTransferStatus::Received), "Transfer Sent", Some("Received by Payee")),
                (Some(InstantTransferStatus::Failed), "Instant Transfer Failed", Some("Failed")),
                (None, "Transfer Sent", None),
            ] {
                let summary =
                    OrderSummary {
                        amount: "12,34 €".into(), payee: "Erika".into(), subject: PaymentSubject::Transfer
                    };
                let result = SendResult::Recorded {
                    state: PaymentOrderState::Accepted,
                    outcome: None,
                    payee: PayeeResult::default(),
                    instant_status: status,
                };
                let page = result_page(&summary, &result, &adw::Dialog::new(), glib::WeakRef::new(), None, None);
                let texts: Vec<String> =
                    crate::display_test::labels(page.upcast_ref()).iter().map(|label| label.text().into()).collect();
                let below = texts.iter().rposition(|text| text == title).expect("the title is shown") + 1;
                match value {
                    Some(value) => assert_eq!(texts[below..][..2], ["Instant Transfer Status", value], "{texts:?}"),
                    None => assert!(texts[below].starts_with("Your bank accepted"), "{texts:?}"),
                }
            }
        });
    }

    /// The form comes back with what was typed; the review with the order
    /// that was sent is gone.
    #[test]
    fn correcting_goes_back_to_the_form_as_it_was_left() {
        crate::display_test::with_gtk(|| {
            let navigation = adw::NavigationView::new();
            let entry = gtk::Entry::new();
            let form = page("New Transfer", &entry, None);
            form.set_tag(Some(FORM_TAG));
            navigation.add(&form);
            entry.set_text("Erika Musterman");
            for title in ["Review", "Cancelled"] {
                let page = page(title, &gtk::Box::new(gtk::Orientation::Vertical, 0), None);
                page.set_can_pop(false);
                navigation.push(&page);
            }

            correct_button(&navigation).emit_clicked();

            assert_eq!(navigation.visible_page(), Some(form));
            assert_eq!(navigation.navigation_stack().n_items(), 1, "nothing else is left to go back to");
            assert_eq!(entry.text(), "Erika Musterman");
        });
    }

    /// What the bank's payee check found, or that it couldn't be read, is on
    /// the result page.
    #[test]
    fn the_result_page_says_what_came_of_the_payee_check() {
        crate::display_test::with_gtk(|| {
            for (verification, unreadable, expected, class) in [
                (Some(PayeeVerification::Match), false, "The payee name matched the account.", "dim-label"),
                (None, true, "Your bank checked the payee name, but Kontofux couldn't read the result.", "warning"),
            ] {
                let summary =
                    OrderSummary {
                        amount: "12,34 €".into(), payee: "Erika".into(), subject: PaymentSubject::Transfer
                    };
                let result = SendResult::Recorded {
                    state: PaymentOrderState::Accepted,
                    outcome: None,
                    payee: PayeeResult { verification, confirmed: false, unreadable },
                    instant_status: None,
                };
                let page = result_page(&summary, &result, &adw::Dialog::new(), glib::WeakRef::new(), None, None);
                let labels = crate::display_test::labels(page.upcast_ref());
                let label = labels.iter().find(|label| label.text() == expected).expect("the check is shown");
                assert!(label.has_css_class(class), "{expected}");
            }
        });
    }
}
