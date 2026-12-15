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
//     linked to a bank connection; instant and dated transfers only where
//     the bank offers them for the account.
//   - Before the review page, the user is reminded of any similar order
//     (same account, IBAN and amount) whose outcome is open or that was
//     accepted in the last 24 hours (`Database::similar_orders`). "Review
//     Anyway" goes on; it is never the default.
//   - The backend prepares the transfer (offline): the review page shows
//     exactly what will be sent, every text sent other than written
//     included ("ü" as "ue"), and has an explicit "Send Transfer" button;
//     nothing is a default widget there, so Enter never sends. What is
//     sent is the prepared order the user reviewed.
//   - Before sending, the order is stored as `Sending` and the database is
//     saved — and the transfer is only sent once that save succeeded.
//   - An outcome that isn't certain is shown as "unknown" — never as
//     failed or done — with the advice to check with the bank; nothing is
//     ever retried. While the bank's record holds orders nobody checked,
//     no new order is sent (`present_unsettled`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{BankErrorKind, Capabilities, InstantStatus, PaymentOutcome, PreparedOrder, Response};
use kontofux_banking_app::payments::{self, BeginError, Delivery};
use kontofux_core::recipients::{self, RecipientChoice, RecipientSource};
use kontofux_core::{
    Availability, PayeeVerification, PaymentOrder, PaymentOrderKind, PaymentOrderState, PaymentRules, Timestamp,
};

use crate::address_book::{self, ContactDraft};
use crate::application::KontofuxApplication;
use crate::bank_service;
use crate::bank_setup::{action_button, page};
use crate::iban_text;
use crate::order_review::{self, review_page};
use crate::payment_form::{
    business_day_hint, format_amount, problems_label, show_form_problems, show_problems, validate_input, DateRow,
    PayeeFields, PayeeValues,
};
use crate::payment_orders_view::{not_sent_text, state_label};
use crate::plain_text;
use crate::widgets::alert;
use crate::KontofuxWindow;
use kontofux_app::bank_service::BankFailure;
use kontofux_app::change::Change;
use kontofux_app::dates::format_timestamp;
use kontofux_app::iban_text::{IbanText, Piece};

// ---------------------------------------------------------------------------
// Availability
// ---------------------------------------------------------------------------

/// What the user wants to do, for the availability check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaymentFeature {
    Transfers,
    StandingOrders,
    /// Listing, changing and deleting transfers on a later date.
    ScheduledTransfers,
}

/// Why payments aren't offered, if they aren't.
pub(crate) fn unavailable_reason(capabilities: &Capabilities, feature: PaymentFeature) -> Option<String> {
    let offered = match feature {
        PaymentFeature::Transfers => capabilities.operations.transfers,
        PaymentFeature::StandingOrders => capabilities.operations.standing_orders,
        PaymentFeature::ScheduledTransfers => capabilities.operations.dated_transfers,
    };
    if offered {
        return None;
    }
    Some(if !capabilities.verification_of_payee {
        // Translators: {backend} is the name of the banking backend.
        gettext(
            "Sending money requires Verification of Payee, which checks the recipient's name with the bank. The banking backend of this installation ({backend}) doesn't support it, so Kontofux can only fetch balances, transactions and statements here.",
        )
        .replace("{backend}", &capabilities.backend_name)
    } else {
        gettext("The banking backend of this installation doesn't offer this yet.")
    })
}

/// A payment dialog's frame: the dialog and its navigation, empty until
/// [`PaymentDialog::show`] adds its first page.
pub(crate) struct PaymentDialog {
    pub(crate) dialog: adw::Dialog,
    pub(crate) navigation: adw::NavigationView,
}

impl PaymentDialog {
    fn new(title: &str, width: i32, height: i32) -> Self {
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
    let known = bank_service::known_capabilities(app);
    let presented = known.is_none();
    let capabilities = match known {
        Some(capabilities) => Ok(capabilities),
        None => {
            let closed = Rc::new(Cell::new(false));
            let flag = Rc::clone(&closed);
            let handler = frame.dialog.connect_closed(move |_| flag.set(true));
            frame.navigation.add(&checking_page(title));
            frame.dialog.present(Some(window));
            let capabilities = bank_service::capabilities(app).await;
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
        Ok(failure) => crate::bank_setup::show_failure(window, &gettext("Payments Not Available"), &failure),
        Err(reason) => alert(window, &gettext("Payments Not Available"), &reason),
    }
    None
}

/// The accounts payments can leave from: linked to a bank connection, in
/// euro. (id, name, IBAN)
pub(crate) fn payment_accounts(app: &KontofuxApplication) -> Vec<(u64, String, Option<String>)> {
    app.with_database(|db| {
        db.account_groups
            .iter()
            .flat_map(|group| &group.accounts)
            .filter(|account| account.currency() == kontofux_core::Currency::EUR)
            .filter_map(|account| {
                db.account_link(account.id).map(|link| (account.id, account.name.clone(), link.iban.clone()))
            })
            .collect()
    })
    .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// New Transfer
// ---------------------------------------------------------------------------

/// Opens "New Transfer", from `account_id` if given, to `recipient` (one
/// the form offers, filled in as if chosen with "Choose…") if given and
/// still offered.
pub(crate) fn present_transfer(window: &KontofuxWindow, account_id: Option<u64>, recipient: Option<RecipientSource>) {
    let Some(app) = window.application().and_downcast::<KontofuxApplication>() else {
        return;
    };
    if app.session().is_none() {
        return;
    }
    // Told without asking the backend (no helper started for it).
    let accounts = payment_accounts(&app);
    if accounts.is_empty() {
        let dialog = adw::AlertDialog::new(
            Some(&gettext("No Account for Transfers")),
            Some(&gettext(
                "Transfers are sent from accounts linked to a bank connection. Add a bank connection and link your account first.",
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

struct TransferDialog {
    app: glib::WeakRef<KontofuxApplication>,
    window: glib::WeakRef<KontofuxWindow>,
    dialog: adw::Dialog,
    navigation: adw::NavigationView,
    capabilities: Capabilities,
    accounts: Vec<(u64, String, Option<String>)>,
    account: adw::ComboRow,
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
        let account = plain_text::combo_row(&gettext("From Account"));
        let labels: Vec<IbanText> = accounts
            .iter()
            .map(|(_, name, iban)| {
                let iban = iban.iter().map(|iban| Piece::Iban(iban.clone()));
                IbanText::join(std::iter::once(Piece::Text(name.clone())).chain(iban), " · ")
            })
            .collect();
        iban_text::fill_combo(&account, labels);
        let index = account_id.and_then(|id| accounts.iter().position(|(a, _, _)| *a == id)).unwrap_or(0);
        account.set_selected(index as u32);

        let instant = plain_text::switch_row(&gettext("Instant Transfer"));
        instant.set_subtitle(&gettext("Arrives within seconds; your bank may charge a fee"));
        let execute_on = DateRow::new(&gettext("Execute On (Optional)"), None, &gettext("As Soon as Possible"), true);
        let execute_row = execute_on.row.downgrade();
        execute_on.connect_changed(move |date| {
            if let Some(row) = execute_row.upgrade() {
                row.set_subtitle(&business_day_hint(date).unwrap_or_default());
            }
        });

        let this = Rc::new(Self {
            app: app.downgrade(),
            window: window.downgrade(),
            dialog: frame.dialog.clone(),
            navigation: frame.navigation.clone(),
            capabilities,
            account,
            instant,
            execute_on,
            fields: PayeeFields::new(app, PayeeValues::default(), accounts.get(index).map(|(id, _, _)| *id)),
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
        this.instant.connect_active_notify(move |_| {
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

    /// Offers instant and dated transfers where backend and bank offer
    /// them for the selected account (an instant transfer has no date).
    fn update_services(&self) {
        let (instant, scheduled) = match (self.app.upgrade(), self.selected_account()) {
            (Some(app), Some(account_id)) => transfer_services(&app, account_id),
            _ => (false, false),
        };
        let instant = instant && self.capabilities.operations.instant_transfers;
        let scheduled = scheduled && self.capabilities.operations.dated_transfers;
        self.instant.set_visible(instant);
        if !instant {
            self.instant.set_active(false);
        }
        let dated = scheduled && !self.instant.is_active();
        self.execute_on.row.set_visible(dated);
        if !dated {
            self.execute_on.set_date(None);
        }
    }

    fn form_page(self: &Rc<Self>) -> adw::NavigationPage {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
        content.append(&self.problems);
        let from = adw::PreferencesGroup::new();
        from.add(&self.account);
        from.add(&self.instant);
        from.add(&self.execute_on.row);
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
        page(&gettext("New Transfer"), &scrolled(&content), Some(&self.continue_button))
    }

    fn selected_account(&self) -> Option<u64> {
        self.accounts.get(self.account.selected() as usize).map(|(id, _, _)| *id)
    }

    /// Checks the form, then lets the backend prepare the transfer as it
    /// would be sent; on success shows the review page.
    async fn prepare(self: Rc<Self>) {
        if self.busy.get() {
            return;
        }
        let (Some(app), Some(account_id)) = (self.app.upgrade(), self.selected_account()) else {
            return;
        };
        let kind =
            if self.instant.is_active() { PaymentOrderKind::InstantTransfer } else { PaymentOrderKind::Transfer };
        let rules = PaymentRules {
            today: kontofux_app::dates::today(),
            instant_transfers: self.instant.is_visible(),
            dated_transfers: self.execute_on.row.is_visible(),
        };
        let validated = validate_input(
            self.fields.input(),
            kind,
            account_id,
            self.execute_on.date(),
            rules,
            self.fields.number_format(),
            Timestamp::now(),
        );
        let mut order = match validated {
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
        let Some(prepared) = prepared else { return };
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
        let summary = OrderSummary::of(&app, &order);
        let payee = ContactDraft::payee(order.payee_name(), order.payee_iban(), order.payee_bic());
        // No way back to the form while (and after) the order is sent.
        if let Some(review) = self.navigation.visible_page() {
            review.set_can_pop(false);
        }
        let outcome = send_order(&app, &self.dialog, order, prepared).await;
        let save = offers_save(&outcome, is_new_payee(&app, &payee.iban)).then_some(payee);
        let result = result_page(&summary, &outcome, &self.dialog, self.window.clone(), save);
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

/// One similar order, for the reminder, e.g. "12,34 € to Erika on
/// 16.11.2026, 14:05: Outcome unknown".
pub(crate) fn similar_order_line(amount: &str, order: &PaymentOrder) -> String {
    // Translators: {amount} e.g. "12,34 €", {payee} a name, {date} when it
    // was created, {state} e.g. "Outcome unknown".
    gettext("{amount} to {payee} on {date}: {state}")
        .replace("{amount}", amount)
        .replace("{payee}", order.payee_name())
        .replace("{date}", &format_timestamp(order.created_at()))
        .replace("{state}", &state_label(order.state()))
}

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
            .map(|similar| similar_order_line(&format_amount(app, similar.amount()), similar))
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

/// How sending ended, for the result page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SendResult {
    /// The order's recorded outcome, with what the backend reported.
    Recorded {
        state: PaymentOrderState,
        outcome: Option<PaymentOutcome>,
        payee_verification: Option<PayeeVerification>,
        payee_warning_accepted: bool,
        /// Where an accepted instant transfer stood.
        instant_status: Option<InstantStatus>,
    },
    /// Not sent: the order couldn't be stored or saved first.
    NotStored(String),
}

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
    // Its outcome is recorded before the database may lock.
    let _unlocked = app.hold_unlocked();
    // From the moment it is stored as being sent, the end of the session
    // would leave it with an unknown outcome, also while it waits for a TAN
    // or an approval: the bank has it by then. Answering or cancelling there
    // gives it a known one.
    let session = app.hold_session_for_order();
    let begun = app.try_mutate(Change::Hidden, |db| payments::begin_sending(db, order, prepared, now));
    let (id, request) = match begun {
        Some(Ok(begun)) => begun,
        Some(Err(BeginError::NotReviewed(what))) => {
            log::error!("A payment order was not sent: it doesn't match what was reviewed ({what})");
            return SendResult::NotStored(gettext("The order doesn't match what you reviewed, so it was not sent."));
        }
        Some(Err(e)) => {
            log::error!("A payment order could not be stored: {e:?}");
            return SendResult::NotStored(gettext("The order could not be stored, so it was not sent."));
        }
        None => return SendResult::NotStored(gettext("Unlock your database first.")),
    };
    dialog.set_can_close(false);
    if !app.saver().flush(app).await {
        log::error!("The database could not be saved before sending a payment; not sending it");
        app.mutate(Change::Hidden, |db| payments::finish_sending(db, id, Delivery::NotStarted, Timestamp::now()));
        dialog.set_can_close(true);
        return SendResult::NotStored(gettext("Your database could not be saved, so nothing was sent to the bank."));
    }
    // The outcome is recorded with the backend's state and report in one
    // change of the database (one save), when the helper answers.
    let recorder = OrderRecorder { order_id: id, recorded: RefCell::default() };
    let result = bank_service::run_recording(app, request, &recorder, &session).await;
    let reported = match &result {
        Ok(Response::Order(answer)) => Some(answer.outcome.clone()),
        _ => None,
    };
    let recorded = match recorder.recorded.take() {
        Some(recorded) => Some(recorded),
        // No answer at all: nothing was sent, or the outcome is unknown.
        None => {
            let (delivery, _) = delivery_of(result);
            app.mutate(Change::Hidden, |db| payments::finish_sending(db, id, delivery, Timestamp::now()))
        }
    };
    dialog.set_can_close(true);
    match recorded {
        Some(Ok(outcome)) => SendResult::Recorded {
            instant_status: outcome.instant_status.filter(|_| outcome.state == PaymentOrderState::Accepted),
            state: outcome.state,
            outcome: reported,
            payee_verification: outcome.payee_verification,
            payee_warning_accepted: outcome.payee_warning_accepted,
        },
        other => {
            if let Some(Err(e)) = other {
                log::error!("The outcome of a payment order could not be recorded: {e}");
            }
            SendResult::Recorded {
                state: PaymentOrderState::Unknown,
                outcome: None,
                payee_verification: None,
                payee_warning_accepted: false,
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

impl bank_service::OutcomeRecorder for OrderRecorder {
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

/// A request that never reached a helper sent nothing (the failure says
/// why); any other failure leaves the outcome open.
pub(crate) fn delivery_of(result: Result<Response, BankFailure>) -> (Delivery, Option<BankFailure>) {
    match result {
        Ok(response) => (Delivery::Answered(response), None),
        Err(failure) if failure.sent_nothing() => (Delivery::NotStarted, Some(failure)),
        // A send is never stopped for taking long (only quick local queries
        // are); should it be, its outcome is just as unknown.
        Err(_) => (Delivery::Failed, None),
    }
}

// ---------------------------------------------------------------------------
// Result
// ---------------------------------------------------------------------------

/// What was sent, for the result page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OrderSummary {
    pub(crate) amount: String,
    pub(crate) payee: String,
    pub(crate) subject: PaymentSubject,
}

impl OrderSummary {
    pub(crate) fn of(app: &KontofuxApplication, order: &PaymentOrder) -> Self {
        Self {
            amount: format_amount(app, order.amount()),
            payee: order.payee_name().to_owned(),
            subject: PaymentSubject::of(order.kind()),
        }
    }
}

/// What a result is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaymentSubject {
    Transfer,
    StandingOrder,
    StandingOrderChange,
    StandingOrderSuspension,
    StandingOrderDeletion,
    ScheduledTransferChange,
    ScheduledTransferDeletion,
}

impl PaymentSubject {
    pub(crate) fn of(kind: &PaymentOrderKind) -> Self {
        match kind {
            PaymentOrderKind::Transfer | PaymentOrderKind::InstantTransfer => Self::Transfer,
            PaymentOrderKind::StandingOrder(_) => Self::StandingOrder,
            PaymentOrderKind::StandingOrderChange { .. } => Self::StandingOrderChange,
            PaymentOrderKind::StandingOrderSuspension { .. } => Self::StandingOrderSuspension,
            PaymentOrderKind::StandingOrderDeletion { .. } => Self::StandingOrderDeletion,
            PaymentOrderKind::ScheduledTransferChange { .. } => Self::ScheduledTransferChange,
            PaymentOrderKind::ScheduledTransferDeletion { .. } => Self::ScheduledTransferDeletion,
        }
    }
}

/// What a result page says about an order of one subject.
struct SubjectTexts {
    /// The bank accepted it: title, and text with {amount} and {payee}.
    accepted_title: String,
    accepted: String,
    not_sent_title: String,
    refused_title: String,
    /// That nothing happened at the bank.
    nothing: String,
    /// The outcome is unknown: what to do.
    unknown: String,
}

// Translators (all below): {amount} e.g. "12,50 €", {payee} a name.
fn subject_texts(subject: PaymentSubject) -> SubjectTexts {
    let unchanged = || gettext("Nothing was changed at your bank.");
    let texts =
        |accepted_title: String, accepted: String, not_sent_title: String, refused_title: String, unknown: String| {
            SubjectTexts { accepted_title, accepted, not_sent_title, refused_title, nothing: unchanged(), unknown }
        };
    match subject {
        PaymentSubject::Transfer => SubjectTexts {
            accepted_title: gettext("Transfer Sent"),
            accepted: gettext("Your bank accepted the transfer of {amount} to {payee}. It can't be undone."),
            not_sent_title: gettext("Transfer Not Sent"),
            refused_title: gettext("Transfer Not Executed"),
            nothing: gettext("No money was sent."),
            unknown: gettext(
                "Kontofux can't tell whether your bank executed the transfer. Don't send it again: check with your bank first, in its online banking or on your statement. Kontofux recognizes the transfer when its booking arrives; record what you found in Payment Orders.",
            ),
        },
        PaymentSubject::StandingOrder => texts(
            gettext("Standing Order Sent"),
            gettext("Your bank accepted the standing order of {amount} to {payee}."),
            gettext("Standing Order Not Sent"),
            gettext("Standing Order Not Set Up"),
            gettext(
                "Kontofux can't tell whether your bank received the standing order. Check with your bank, or fetch the standing orders again, before you send it again.",
            ),
        ),
        PaymentSubject::StandingOrderChange => texts(
            gettext("Standing Order Changed"),
            gettext("Your bank accepted the change of the standing order to {payee} ({amount})."),
            gettext("Change Not Sent"),
            gettext("Standing Order Not Changed"),
            gettext(
                "Kontofux can't tell whether your bank changed the standing order. Fetch the standing orders again to check before you change it again.",
            ),
        ),
        PaymentSubject::StandingOrderSuspension => texts(
            gettext("Standing Order Suspended"),
            gettext("Your bank accepted the suspension of the standing order to {payee} ({amount})."),
            gettext("Suspension Not Sent"),
            gettext("Standing Order Not Suspended"),
            gettext(
                "Kontofux can't tell whether your bank suspended the standing order. Fetch the standing orders again to check before you suspend it again.",
            ),
        ),
        PaymentSubject::StandingOrderDeletion => texts(
            gettext("Standing Order Deleted"),
            gettext("Your bank accepted the deletion of the standing order to {payee} ({amount})."),
            gettext("Deletion Not Sent"),
            gettext("Standing Order Not Deleted"),
            gettext(
                "Kontofux can't tell whether your bank deleted the standing order. Fetch the standing orders again to check.",
            ),
        ),
        PaymentSubject::ScheduledTransferChange => texts(
            gettext("Transfer Changed"),
            gettext("Your bank accepted the change of the scheduled transfer to {payee} ({amount})."),
            gettext("Change Not Sent"),
            gettext("Transfer Not Changed"),
            gettext(
                "Kontofux can't tell whether your bank changed the scheduled transfer. Fetch the scheduled transfers again to check before you change it again.",
            ),
        ),
        PaymentSubject::ScheduledTransferDeletion => texts(
            gettext("Transfer Deleted"),
            gettext("Your bank accepted the deletion of the scheduled transfer to {payee} ({amount}). It won't be executed."),
            gettext("Deletion Not Sent"),
            gettext("Transfer Not Deleted"),
            gettext(
                "Kontofux can't tell whether your bank deleted the scheduled transfer. Fetch the scheduled transfers again to check.",
            ),
        ),
    }
}

/// Whether `result` failed because the bank's record holds orders nobody
/// checked yet: the user goes to Payment Orders.
fn blocked_by_unsettled_orders(result: &SendResult) -> bool {
    matches!(
        result,
        SendResult::Recorded { outcome: Some(PaymentOutcome::NotSent(error)), .. }
            if error.kind == BankErrorKind::OrdersUnsettled
    )
}

/// The result page's icon, title and text.
pub(crate) fn result_texts(summary: &OrderSummary, result: &SendResult) -> (&'static str, String, String) {
    let texts = subject_texts(summary.subject);
    let nothing = &texts.nothing;
    match result {
        SendResult::NotStored(reason) => ("dialog-error-symbolic", texts.not_sent_title, format!("{reason} {nothing}")),
        SendResult::Recorded { state, outcome, instant_status, .. } => match state {
            PaymentOrderState::Accepted if *instant_status == Some(InstantStatus::Failed) => (
                "dialog-warning-symbolic",
                gettext("Instant Transfer Failed"),
                // Translators: {amount} e.g. "12,50 €", {payee} a name.
                gettext(
                    "Your bank accepted the instant transfer of {amount} to {payee}, but reports that it failed afterwards: the money should come back to your account. Check your account before you send it again.",
                )
                .replace("{amount}", &summary.amount)
                .replace("{payee}", &summary.payee),
            ),
            PaymentOrderState::Accepted => {
                let accepted =
                    texts.accepted.replace("{amount}", &summary.amount).replace("{payee}", &summary.payee);
                let arrived = match instant_status {
                    Some(InstantStatus::Executed) => Some(gettext("The money is on the payee's account.")),
                    Some(InstantStatus::InProcess) => {
                        Some(gettext("Your bank was still processing the instant transfer when Kontofux last asked."))
                    }
                    Some(InstantStatus::Failed) | None => None,
                };
                (
                    "object-select-symbolic",
                    texts.accepted_title,
                    match arrived {
                        Some(arrived) => format!("{accepted} {arrived}"),
                        None => accepted,
                    },
                )
            }
            PaymentOrderState::Cancelled => (
                "process-stop-symbolic",
                gettext("Cancelled"),
                format!("{} {nothing}", gettext("It was cancelled before it was authorized.")),
            ),
            PaymentOrderState::Rejected { reason } => (
                "dialog-error-symbolic",
                texts.refused_title,
                with_bank_message(format!("{} {nothing}", gettext("Your bank refused it.")), reason.as_deref()),
            ),
            PaymentOrderState::NotSent { reason, bank_message } => {
                // The backend's error says more (e.g. what to change) than
                // the reason recorded with the order.
                let why = match outcome {
                    Some(PaymentOutcome::NotSent(error)) => BankFailure::Bank(error.clone()).user_message(),
                    _ => not_sent_text(*reason),
                };
                (
                    "dialog-error-symbolic",
                    texts.not_sent_title,
                    with_bank_message(format!("{why} {nothing}"), bank_message.as_deref()),
                )
            }
            // `Unknown`, and anything unexpected: never "failed", never
            // "done".
            _ => ("dialog-warning-symbolic", gettext("Outcome Unknown"), texts.unknown),
        },
    }
}

/// `text`, followed by what the bank said, if anything.
fn with_bank_message(text: String, bank_message: Option<&str>) -> String {
    match bank_message {
        Some(message) => format!("{text}\n\n{}\n{message}", gettext("Message from the bank:")),
        None => text,
    }
}

/// What the payee check found, for the result page.
pub(crate) fn payee_result_text(verification: Option<&PayeeVerification>, warning_accepted: bool) -> Option<String> {
    let text = match verification {
        Some(PayeeVerification::Match) => gettext("The payee name matched the account."),
        Some(PayeeVerification::CloseMatch { suggested_name: Some(name) }) => {
            gettext("The payee name almost matched; the account holder is “{name}”.").replace("{name}", name)
        }
        Some(PayeeVerification::CloseMatch { suggested_name: None }) => gettext("The payee name almost matched."),
        Some(PayeeVerification::NoMatch) => gettext("The payee name did not match the account."),
        Some(PayeeVerification::NotPossible) => gettext("The payee name could not be checked."),
        Some(PayeeVerification::NoDeviationReported) => {
            gettext("Your bank reported no deviation of the payee name, but did not confirm it.")
        }
        None if warning_accepted => String::new(),
        None => return None,
    };
    let sent_anyway = warning_accepted.then(|| gettext("You chose to send it anyway."));
    Some([Some(text), sent_anyway].into_iter().flatten().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" "))
}

/// Whether the result page offers to save the payee to the address book:
/// after the bank accepted the transfer, for a payee that is neither one
/// of the user's accounts nor in the address book already
/// (`is_new_payee`).
pub(crate) fn offers_save(result: &SendResult, is_new_payee: bool) -> bool {
    is_new_payee && matches!(result, SendResult::Recorded { state: PaymentOrderState::Accepted, .. })
}

/// The page shown after sending. With `save`, it offers to save the payee
/// to the address book (see [`offers_save`]).
pub(crate) fn result_page(
    summary: &OrderSummary,
    result: &SendResult,
    dialog: &adw::Dialog,
    window: glib::WeakRef<KontofuxWindow>,
    save: Option<ContactDraft>,
) -> adw::NavigationPage {
    let (icon, title, text) = result_texts(summary, result);
    let status = adw::StatusPage::builder().icon_name(icon).title(&title).build();
    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let description = gtk::Label::new(Some(&text));
    description.set_use_markup(false);
    description.set_wrap(true);
    description.set_selectable(true);
    description.set_justify(gtk::Justification::Center);
    body.append(&description);
    if let SendResult::Recorded { payee_verification, payee_warning_accepted, state, .. } = result {
        if let Some(text) = payee_result_text(payee_verification.as_ref(), *payee_warning_accepted) {
            let label = gtk::Label::new(Some(&text));
            label.set_use_markup(false);
            label.set_wrap(true);
            label.set_justify(gtk::Justification::Center);
            label.add_css_class(if *payee_warning_accepted { "warning" } else { "dim-label" });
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
                window.app().forget_undo(token);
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
    use kontofux_banking::{BankError, ComponentVersion, SupportedOperations, SupportedTanKinds};
    use kontofux_core::{BackendId, NotSentReason};

    use super::*;

    fn capabilities(vop: bool, operations: SupportedOperations) -> Capabilities {
        Capabilities {
            backend: BackendId::new("example").unwrap(),
            backend_name: "Example Banking".into(),
            components: vec![ComponentVersion { name: "example".into(), version: "1.0".into() }],
            protocols: vec![],
            verification_of_payee: vop,
            operations,
            tan_kinds: SupportedTanKinds::default(),
        }
    }

    #[test]
    fn without_payee_verification_the_reason_names_the_backend() {
        let reading = SupportedOperations { standing_orders: true, ..SupportedOperations::default() };
        let reason = unavailable_reason(&capabilities(false, reading), PaymentFeature::Transfers).unwrap();
        assert!(reason.contains("Example Banking") && reason.contains("Verification of Payee"), "{reason}");
        assert_eq!(unavailable_reason(&capabilities(false, reading), PaymentFeature::StandingOrders), None);
        let paying = SupportedOperations { transfers: true, ..reading };
        assert_eq!(unavailable_reason(&capabilities(true, paying), PaymentFeature::Transfers), None);
    }

    #[test]
    fn only_requests_that_never_started_count_as_not_sent() {
        for failure in [
            BankFailure::Busy,
            BankFailure::Locked,
            BankFailure::Unavailable("no helper".into()),
            BankFailure::DemoBankOnly,
            BankFailure::DemoOnly,
            BankFailure::NoSandbox,
            // Regression: these exits before the request was sent recorded
            // the order as unknown.
            BankFailure::CancelledBeforeStart,
            BankFailure::OtherBackend,
            BankFailure::StateMismatch("state of another login".into()),
        ] {
            // The reason it didn't start is kept for the message.
            assert_eq!(delivery_of(Err(failure.clone())), (Delivery::NotStarted, Some(failure)));
        }
        assert_eq!(delivery_of(Err(BankFailure::Interrupted("lost".into()))), (Delivery::Failed, None));
        assert_eq!(delivery_of(Err(BankFailure::NotResponding)), (Delivery::Failed, None), "the outcome stays unknown");
        // A cancelled operation may have reached the bank.
        assert_eq!(delivery_of(Err(BankFailure::Bank(BankError::cancelled()))), (Delivery::Failed, None));
        let response = Response::StandingOrders(vec![]);
        assert_eq!(delivery_of(Ok(response.clone())), (Delivery::Answered(response), None));
    }

    fn summary() -> OrderSummary {
        summary_of(PaymentSubject::Transfer)
    }

    fn summary_of(subject: PaymentSubject) -> OrderSummary {
        OrderSummary { amount: "12,34 €".into(), payee: "Erika".into(), subject }
    }

    fn recorded(state: PaymentOrderState, outcome: Option<PaymentOutcome>) -> SendResult {
        SendResult::Recorded {
            state,
            outcome,
            payee_verification: None,
            payee_warning_accepted: false,
            instant_status: None,
        }
    }

    fn instant(status: InstantStatus) -> SendResult {
        SendResult::Recorded {
            state: PaymentOrderState::Accepted,
            outcome: Some(PaymentOutcome::Accepted),
            payee_verification: None,
            payee_warning_accepted: false,
            instant_status: Some(status),
        }
    }

    #[test]
    fn only_an_accepted_transfer_to_a_new_payee_offers_saving_it() {
        let accepted = recorded(PaymentOrderState::Accepted, Some(PaymentOutcome::Accepted));
        let unknown = recorded(PaymentOrderState::Unknown, Some(PaymentOutcome::Unknown));
        let rejected = recorded(PaymentOrderState::Rejected { reason: None }, None);
        let not_sent = recorded(not_sent(NotSentReason::Network, None), None);
        for (result, is_new_payee, expected) in [
            (&accepted, true, true),
            (&instant(InstantStatus::Executed), true, true),
            (&accepted, false, false),
            (&unknown, true, false),
            (&rejected, true, false),
            (&not_sent, true, false),
            (&SendResult::NotStored("disk full".into()), true, false),
        ] {
            assert_eq!(offers_save(result, is_new_payee), expected, "{result:?} {is_new_payee}");
        }
    }

    #[test]
    fn an_outcome_in_doubt_is_never_shown_as_failed_or_done() {
        let (icon, title, text) =
            result_texts(&summary(), &recorded(PaymentOrderState::Unknown, Some(PaymentOutcome::Unknown)));
        assert_eq!((icon, title.as_str()), ("dialog-warning-symbolic", "Outcome Unknown"));
        assert!(text.contains("check with your bank") && text.contains("Don't send it again"), "{text}");
        for word in ["sent", "accepted", "failed", "refused", "No money"] {
            assert!(!text.contains(word), "{word}: {text}");
        }
    }

    #[test]
    fn an_instant_transfer_says_where_it_stands() {
        let (_, title, text) = result_texts(&summary(), &instant(InstantStatus::Executed));
        assert_eq!(title, "Transfer Sent");
        assert!(text.contains("on the payee's account"), "{text}");
        let (_, _, text) = result_texts(&summary(), &instant(InstantStatus::InProcess));
        assert!(text.contains("still processing"), "{text}");
        let (icon, title, text) = result_texts(&summary(), &instant(InstantStatus::Failed));
        assert_eq!((icon, title.as_str()), ("dialog-warning-symbolic", "Instant Transfer Failed"));
        assert!(text.contains("come back"), "{text}");
    }

    #[test]
    fn too_many_unsettled_orders_lead_to_payment_orders() {
        let error = BankError::new(BankErrorKind::OrdersUnsettled, "record full");
        let state = PaymentOrderState::NotSent { reason: NotSentReason::OrdersUnsettled, bank_message: None };
        let result = recorded(state, Some(PaymentOutcome::NotSent(error)));
        assert!(blocked_by_unsettled_orders(&result));
        let (_, title, text) = result_texts(&summary(), &result);
        assert_eq!(title, "Transfer Not Sent");
        assert!(text.contains("Payment Orders") && text.contains("No money was sent"), "{text}");
        assert!(!blocked_by_unsettled_orders(&recorded(PaymentOrderState::Unknown, None)));
    }

    #[test]
    fn every_kind_of_order_has_its_own_result_and_says_nothing_changed_when_nothing_did() {
        let subjects = [
            PaymentSubject::Transfer,
            PaymentSubject::StandingOrder,
            PaymentSubject::StandingOrderChange,
            PaymentSubject::StandingOrderSuspension,
            PaymentSubject::StandingOrderDeletion,
            PaymentSubject::ScheduledTransferChange,
            PaymentSubject::ScheduledTransferDeletion,
        ];
        let accepted = recorded(PaymentOrderState::Accepted, Some(PaymentOutcome::Accepted));
        let unknown = recorded(PaymentOrderState::Unknown, None);
        let mut titles = Vec::new();
        for subject in subjects {
            let (_, title, text) = result_texts(&summary_of(subject), &accepted);
            assert!(text.contains("12,34 €") && text.contains("Erika"), "{subject:?}: {text}");
            titles.push(title);
            let (_, title, text) = result_texts(&summary_of(subject), &unknown);
            assert_eq!(title, "Outcome Unknown");
            assert!(text.contains("can't tell"), "{subject:?}: {text}");
            let (_, _, text) = result_texts(&summary_of(subject), &recorded(PaymentOrderState::Cancelled, None));
            assert!(text.contains("No money was sent") || text.contains("Nothing was changed"), "{text}");
        }
        let mut distinct = titles.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), titles.len(), "{titles:?}");
    }

    #[test]
    fn every_outcome_has_its_own_result() {
        let results = [
            recorded(PaymentOrderState::Accepted, Some(PaymentOutcome::Accepted)),
            recorded(PaymentOrderState::Cancelled, Some(PaymentOutcome::Cancelled)),
            recorded(PaymentOrderState::Rejected { reason: Some("9010 abgelehnt".into()) }, None),
            recorded(PaymentOrderState::Unknown, None),
            SendResult::NotStored("Not stored.".into()),
            recorded(not_sent(NotSentReason::Network, None), None),
        ];
        // Not stored and not sent are both "not sent"; their texts differ.
        let titles: Vec<(String, String)> = results
            .iter()
            .map(|r| {
                let (_, title, text) = result_texts(&summary(), r);
                (title, text)
            })
            .collect();
        for (index, title) in titles.iter().enumerate() {
            assert!(!titles[..index].contains(title), "{title:?}");
        }
        let (_, _, accepted) = result_texts(&summary(), &results[0]);
        assert!(accepted.contains("12,34 €") && accepted.contains("Erika") && accepted.contains("can't be undone"));
        let (_, _, rejected) = result_texts(&summary(), &results[2]);
        assert!(rejected.contains("9010 abgelehnt") && rejected.contains("No money was sent"));
        let (_, _, unknown) = result_texts(&summary(), &results[3]);
        assert!(unknown.contains("Don't send it again"));
    }

    fn not_sent(reason: NotSentReason, bank_message: Option<&str>) -> PaymentOrderState {
        PaymentOrderState::NotSent { reason, bank_message: bank_message.map(Into::into) }
    }

    #[test]
    fn a_failure_before_sending_says_why_and_that_nothing_was_sent() {
        let error = BankError::new(BankErrorKind::BadCredentials, "9942");
        let state = not_sent(NotSentReason::BadCredentials, Some("9942 PIN falsch"));
        let result = recorded(state.clone(), Some(PaymentOutcome::NotSent(error)));
        let (_, title, text) = result_texts(&summary(), &result);
        assert_eq!(title, "Transfer Not Sent");
        assert!(text.contains("PIN") && text.contains("No money was sent"), "{text}");
        assert!(text.contains("9942 PIN falsch"), "{text}");
        // Without the backend's error, the recorded reason speaks.
        let (_, _, text) = result_texts(&summary_of(PaymentSubject::StandingOrder), &recorded(state, None));
        assert!(text.contains("did not accept the PIN") && text.contains("Nothing was changed"), "{text}");
    }

    #[test]
    fn similar_orders_are_listed_with_their_state() {
        let draft = kontofux_core::PaymentDraft {
            account_id: 1,
            kind: PaymentOrderKind::Transfer,
            payee_name: "Erika Mustermann".into(),
            payee_iban: "DE02120300000000202051".into(),
            payee_bic: None,
            amount: kontofux_core::Money::from_minor(1_234, kontofux_core::Currency::EUR),
            purpose: "Rent".into(),
            end_to_end_reference: None,
            requested_execution_date: None,
        };
        let rules = PaymentRules {
            today: kontofux_core::Date::new(2026, 11, 16).unwrap(),
            instant_transfers: false,
            dated_transfers: false,
        };
        let order = PaymentOrder::validate_draft(&draft, rules, || "KFX1".into(), Timestamp(1_794_830_400)).unwrap();
        let line = similar_order_line("12,34 €", &order);
        assert!(line.starts_with("12,34 € to Erika Mustermann on ") && line.ends_with(": Checked"), "{line}");
    }

    #[test]
    fn the_payee_check_is_reported_and_sending_anyway_stands_out() {
        assert_eq!(payee_result_text(None, false), None);
        let close = PayeeVerification::CloseMatch { suggested_name: Some("Erika Musterfrau".into()) };
        let text = payee_result_text(Some(&close), true).unwrap();
        assert!(text.contains("Erika Musterfrau") && text.contains("anyway"), "{text}");
        assert_eq!(payee_result_text(None, true).unwrap(), "You chose to send it anyway.");
    }
}
