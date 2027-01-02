/* held_orders.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the views of the orders a bank holds for an account share
// ("Standing Orders", "Scheduled Transfers"): opening them where the bank
// offers them with the list kept of the last time (what they show of it:
// `kontofux_app::held_orders`), at once and without the bank helper, which is
// asked what it offers only when the user wants something of the bank; the
// list fetched from the bank on request
// (it may ask for PIN and TAN) and kept, and every order on what it holds —
// a new standing order, a change, a suspension, a deletion — through the
// same steps as a transfer: prepare, review, send, result (`order_review`,
// `payment_dialog::send_order`), recorded as payment orders. After an
// order the list is marked as possibly outdated. Where the list is kept, the
// view says whether a synchronization fetches it, and "Automatic Fetching…"
// changes that (`held_fetching_dialog`). "Returnable Direct Debits" uses the
// same frame for a list that isn't kept, and "Trusted Recipients" and
// "Exemption Orders" for one that belongs to a login, not to an account.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{BankErrorKind, HeldListing, PreparedOrder, Request, Response};
use kontofux_banking_app::payments::{self, PaymentTarget};
use kontofux_core::{AccountServices, HeldKind, PaymentOrder, Timestamp};

use crate::application::KontofuxApplication;
use crate::order_review::{self, review_page};
use crate::payment_dialog::{is_available, result_page, scrolled, send_order, PaymentDialog};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::widgets::{self, alert};
use crate::KontofuxWindow;
use kontofux_app::bank_progress::StepNames;
use kontofux_app::bank_service::BankFailure;
use kontofux_app::dates::today;
use kontofux_app::held_fetching;
use kontofux_app::held_orders::{HeldOrder, ListPage, ListState, ListedItem};
use kontofux_app::payment_dialog::{OrderSummary, PaymentFeature};

/// The texts that tell one kind of view from the other.
pub(crate) struct ViewTexts {
    /// The dialog's title; {account} is the account's name, or the
    /// connection's for a list of the login.
    pub(crate) title: String,
    pub(crate) intro: String,
    pub(crate) fetch: String,
    pub(crate) empty_title: String,
    pub(crate) empty: String,
    pub(crate) maybe_empty_title: String,
    pub(crate) maybe_empty: String,
    pub(crate) not_listed: String,
    pub(crate) fetch_failed: String,
}

/// What a view needs to open: its dialog's frame, the account, where its
/// orders go, and what the bank offers.
pub(crate) struct Opened {
    pub(crate) app: KontofuxApplication,
    frame: PaymentDialog,
    texts: ViewTexts,
    feature: PaymentFeature,
    pub(crate) account_name: String,
    pub(crate) target: PaymentTarget,
    /// What the bank offers the account, if it said yet.
    pub(crate) services: Option<AccountServices>,
}

/// Checks that the bank offers `feature` for `account_id` (`offered` of the
/// account's services, if known); explains why not otherwise. Whether the
/// backend does is asked before anything goes to the bank
/// ([`HeldOrdersView::fetch`]). The view's dialog is titled by `texts`.
pub(crate) fn open(
    window: &KontofuxWindow,
    account_id: u64,
    feature: PaymentFeature,
    offered: fn(&AccountServices) -> bool,
    not_offered: &str,
    texts: ViewTexts,
) -> Option<Opened> {
    let app = window.application().and_downcast::<KontofuxApplication>()?;
    // What the database tells is checked first: no helper needed for it.
    let found = {
        let session = app.session();
        let session = session.as_ref()?;
        let account_name = session.database.account(account_id)?.name.clone();
        let services = session.database.account_link(account_id).and_then(|link| link.services);
        (account_name, payments::target(&session.database, account_id).ok(), services)
    };
    let (account_name, target, services) = found;
    let Some(target) = target else {
        alert(
            window,
            &gettext("No Bank Connection"),
            &gettext("Link this account to a bank connection to see the orders your bank holds for it."),
        );
        return None;
    };
    if services.as_ref().is_some_and(|services| !offered(services)) {
        alert(window, &gettext("Not Offered"), not_offered);
        return None;
    }
    Some(opened(app, feature, texts, account_name, target, services))
}

/// The account of a view whose list belongs to a login: none has this id.
pub(crate) const OF_LOGIN: u64 = 0;

/// As [`open`], for the login of `connection_id`; the caller checked that the
/// bank offers it. `None` if there is no such connection any more.
pub(crate) fn open_for_login(
    window: &KontofuxWindow,
    connection_id: u64,
    feature: PaymentFeature,
    texts: ViewTexts,
) -> Option<Opened> {
    let app = window.application().and_downcast::<KontofuxApplication>()?;
    let (name, target) = app.with_database(|database| {
        let name = database.bank_connection(connection_id)?.name.clone();
        Some((name, payments::login_target(database, connection_id).ok()?))
    })??;
    Some(opened(app, feature, texts, name, target, None))
}

fn opened(
    app: KontofuxApplication,
    feature: PaymentFeature,
    texts: ViewTexts,
    account_name: String,
    target: PaymentTarget,
    services: Option<AccountServices>,
) -> Opened {
    let title = texts.title.replace("{account}", &account_name);
    let frame = PaymentDialog::new(&title, 580, 680);
    Opened { app, frame, texts, feature, account_name, target, services }
}

/// A view of the orders a bank holds: its dialog, list and navigation.
pub(crate) struct HeldOrdersView {
    pub(crate) app: glib::WeakRef<KontofuxApplication>,
    pub(crate) window: glib::WeakRef<KontofuxWindow>,
    /// What the backend has to offer for the list.
    feature: PaymentFeature,
    /// The account, or [`OF_LOGIN`].
    pub(crate) account_id: u64,
    /// The account's name, or the connection's.
    pub(crate) account_name: String,
    pub(crate) target: PaymentTarget,
    pub(crate) services: Option<AccountServices>,
    /// Which kept list it shows, if the list is one.
    kind: Option<HeldKind>,
    pub(crate) dialog: adw::Dialog,
    pub(crate) navigation: adw::NavigationView,
    texts: ViewTexts,
    toasts: adw::ToastOverlay,
    /// Why the list shown may not be what the bank holds now: the first
    /// reason, as a banner takes three lines at most.
    banner: adw::Banner,
    /// The other reasons.
    more_doubts: gtk::Label,
    /// When the list shown was read.
    as_of: gtk::Label,
    /// Whether a synchronization fetches the list, with the button to choose
    /// that; hidden where there is nothing to choose.
    automatic: gtk::Box,
    automatic_text: gtk::Label,
    /// The page shown before any list was fetched.
    intro: adw::StatusPage,
    stack: gtk::Stack,
    list: gtk::ListBox,
    fetch_button: gtk::Button,
    busy: Cell<bool>,
    /// Told that an order was sent, which may change the list.
    on_sent: RefCell<Option<Box<dyn Fn()>>>,
}

impl HeldOrdersView {
    /// The view of `account_id`'s list, which is kept as the one of `kind`, or
    /// isn't kept.
    pub(crate) fn new(window: &KontofuxWindow, opened: Opened, account_id: u64, kind: Option<HeldKind>) -> Rc<Self> {
        let list = widgets::boxed_list();
        let fetch_button = gtk::Button::from_icon_name("view-refresh-symbolic");
        fetch_button.set_tooltip_text(Some(&gettext("Fetch from Bank")));
        fetch_button.update_property(&[gtk::accessible::Property::Label(&gettext("Fetch from Bank"))]);
        let as_of = gtk::Label::new(None);
        as_of.add_css_class("caption");
        as_of.add_css_class("dim-label");
        as_of.set_margin_top(6);
        as_of.set_visible(false);
        let more_doubts = gtk::Label::new(None);
        more_doubts.add_css_class("caption");
        more_doubts.set_wrap(true);
        more_doubts.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        more_doubts.set_justify(gtk::Justification::Center);
        for set_margin in [gtk::Label::set_margin_start, gtk::Label::set_margin_end] {
            set_margin(&more_doubts, 12);
        }
        more_doubts.set_margin_top(6);
        more_doubts.set_visible(false);
        let automatic_text = gtk::Label::new(None);
        automatic_text.add_css_class("caption");
        automatic_text.add_css_class("dim-label");
        automatic_text.set_wrap(true);
        automatic_text.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        automatic_text.set_justify(gtk::Justification::Center);
        let automatic = gtk::Box::new(gtk::Orientation::Vertical, 0);
        for set_margin in [gtk::Box::set_margin_start, gtk::Box::set_margin_end, gtk::Box::set_margin_top] {
            set_margin(&automatic, 6);
        }
        automatic.append(&automatic_text);
        automatic.set_visible(false);
        Rc::new(Self {
            app: opened.app.downgrade(),
            window: window.downgrade(),
            feature: opened.feature,
            account_id,
            account_name: opened.account_name,
            target: opened.target,
            services: opened.services,
            kind,
            dialog: opened.frame.dialog,
            navigation: opened.frame.navigation,
            texts: opened.texts,
            toasts: adw::ToastOverlay::new(),
            banner: plain_text::banner(""),
            more_doubts,
            as_of,
            automatic,
            automatic_text,
            intro: adw::StatusPage::new(),
            stack: gtk::Stack::new(),
            list,
            fetch_button,
            busy: Cell::new(false),
            on_sent: RefCell::default(),
        })
    }

    /// Shows the dialog with its list page; `new` (if any) goes into the
    /// header bar, `fetch` runs when the user asks for the list, `on_sent`
    /// once an order was sent. `keep` is kept alive until the dialog closes.
    pub(crate) fn present(
        self: &Rc<Self>,
        window: &KontofuxWindow,
        new: Option<gtk::Button>,
        fetch: impl Fn() + 'static,
        on_sent: impl Fn() + 'static,
        keep: Rc<dyn std::any::Any>,
    ) {
        self.on_sent.replace(Some(Box::new(on_sent)));
        crate::widgets::keep_until_closed(&self.dialog, keep);
        let frame = PaymentDialog { dialog: self.dialog.clone(), navigation: self.navigation.clone() };
        frame.show(window, &self.list_page(new, fetch));
    }

    fn list_page(self: &Rc<Self>, new: Option<gtk::Button>, fetch: impl Fn() + 'static) -> adw::NavigationPage {
        let texts = &self.texts;
        let fetch_pill = gtk::Button::with_mnemonic(&texts.fetch);
        fetch_pill.add_css_class("pill");
        fetch_pill.add_css_class("suggested-action");
        fetch_pill.set_halign(gtk::Align::Center);
        self.intro.set_icon_name(Some("view-refresh-symbolic"));
        self.intro.set_title(&self.dialog.title());
        self.intro.set_child(Some(&fetch_pill));
        self.intro.set_vexpand(true);
        let without_orders = |title: &str, text: &str| {
            let page =
                adw::StatusPage::builder().icon_name("x-office-calendar-symbolic").title(title).vexpand(true).build();
            page.set_plain_description(text);
            page
        };
        let pages = [
            (ListPage::NeverFetched, self.intro.clone()),
            (ListPage::NotOffered, without_orders(&gettext("Not Offered"), &texts.not_listed)),
            (ListPage::Empty, without_orders(&texts.empty_title, &texts.empty)),
            (ListPage::MaybeEmpty, without_orders(&texts.maybe_empty_title, &texts.maybe_empty)),
        ];
        for (page, widget) in &pages {
            self.stack.add_named(widget, Some(page_name(*page)));
        }
        self.stack.add_named(&scrolled(&self.list), Some(page_name(ListPage::Orders)));
        self.banner.set_button_label(Some(&gettext("_Fetch")));
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&self.banner);
        content.append(&self.as_of);
        content.append(&self.more_doubts);
        let automatic_button = gtk::Button::with_mnemonic(&gettext("_Automatic Fetching…"));
        automatic_button.add_css_class("flat");
        automatic_button.set_halign(gtk::Align::Center);
        widgets::set_button_wraps(&automatic_button, true);
        let weak = Rc::downgrade(self);
        automatic_button.connect_clicked(move |_| {
            let Some(view) = weak.upgrade() else { return };
            let Some(app) = view.app.upgrade() else { return };
            let chosen = Rc::downgrade(&view);
            crate::held_fetching_dialog::present(&view.dialog, app.core(), view.account_id, move || {
                if let Some(view) = chosen.upgrade() {
                    view.show_automatic();
                }
            });
        });
        self.automatic.append(&automatic_button);
        content.append(&self.automatic);
        content.append(&self.stack);
        self.toasts.set_child(Some(&content));

        let header = adw::HeaderBar::new();
        header.pack_start(&self.fetch_button);
        if let Some(new) = new {
            header.pack_end(&new);
        }
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&self.toasts));

        let fetch = Rc::new(fetch);
        for button in [&fetch_pill, &self.fetch_button] {
            let fetch = Rc::clone(&fetch);
            button.connect_clicked(move |_| fetch());
        }
        self.banner.connect_button_clicked(move |_| fetch());
        adw::NavigationPage::new(&toolbar, &self.dialog.title())
    }

    /// Marks the view busy with a bank operation until the guard is
    /// dropped: the list and its fetch buttons don't react meanwhile.
    /// `None` if an operation of this view already runs.
    pub(crate) fn begin_busy(self: &Rc<Self>) -> Option<BusyGuard> {
        if self.busy.replace(true) {
            return None;
        }
        self.set_controls_sensitive(false);
        Some(BusyGuard(Rc::downgrade(self)))
    }

    fn set_controls_sensitive(&self, sensitive: bool) {
        self.fetch_button.set_sensitive(sensitive);
        self.stack.set_sensitive(sensitive);
        self.banner.set_sensitive(sensitive);
    }

    /// Whether the backend offers `feature`; if not, the user was told why.
    pub(crate) async fn is_available(&self, feature: PaymentFeature) -> bool {
        let (Some(app), Some(window)) = (self.app.upgrade(), self.window.upgrade()) else { return false };
        is_available(&window, &app, &self.dialog, feature).await
    }

    /// Runs the listing `request`, if the backend offers it: the bank's answer.
    /// If it fails, the user was told why, and a bank that doesn't list these
    /// orders is remembered with the list kept of them, if one is.
    pub(crate) async fn fetch(self: &Rc<Self>, request: Request) -> Result<Response, NotFetched> {
        let app = self.app.upgrade().ok_or(NotFetched::Failed)?;
        let busy = self.begin_busy().ok_or(NotFetched::Failed)?;
        if !self.is_available(self.feature).await {
            return Err(NotFetched::Failed);
        }
        let fetched = app.bank_service().fetch(request, &StepNames::default(), None).await;
        drop(busy);
        let failure = match fetched.response {
            Ok(response) => return Ok(response),
            Err(failure) => failure,
        };
        self.show_fetch_failure(&failure);
        if !not_listed(&failure) {
            return Err(NotFetched::Failed);
        }
        if let Some(kind) = self.kind {
            app.core().held_orders_not_offered(self.account_id, self.target.connection_id, kind);
        }
        Err(NotFetched::NotListed)
    }

    /// Keeps the list `listing`, just fetched. Returns what the view shows.
    pub(crate) fn keep<T: HeldOrder>(&self, listing: HeldListing<T>) -> ListState<T> {
        match self.app.upgrade() {
            Some(app) => app.core().keep_held_orders(self.account_id, self.target.connection_id, listing),
            None => ListState::fetched(listing, Timestamp::now()),
        }
    }

    /// Tells that the list couldn't be fetched, and why.
    pub(crate) fn show_fetch_failure(&self, failure: &BankFailure) {
        let Some(window) = self.window.upgrade() else { return };
        if not_listed(failure) {
            alert(&self.dialog, &self.texts.fetch_failed, &self.texts.not_listed);
        } else {
            crate::bank_setup::show_failure(&window, &self.texts.fetch_failed, failure);
        }
    }

    /// Shows what `state` knows of the bank's orders, with a row for each.
    pub(crate) fn show<T: ListedItem>(&self, state: &ListState<T>, row: impl Fn(&T) -> adw::ActionRow) {
        self.show_with(state, Vec::new(), row);
    }

    /// As [`Self::show`], with `known` against the list before what `state`
    /// says itself.
    pub(crate) fn show_with<T: ListedItem>(
        &self,
        state: &ListState<T>,
        known: Vec<String>,
        row: impl Fn(&T) -> adw::ActionRow,
    ) {
        self.list.remove_all();
        for order in state.orders() {
            self.list.append(&row(order));
        }
        let (page, doubts) = (state.page(), [known, state.doubts()].concat());
        self.stack.set_visible_child_name(page_name(page));
        // The page with the button to fetch the list says it itself.
        let never_fetched = page == ListPage::NeverFetched;
        let (first, others) = match doubts.split_first() {
            Some((first, others)) if !never_fetched => (Some(first), others),
            _ => (None, &[][..]),
        };
        self.banner.set_revealed(first.is_some());
        if let Some(first) = first {
            self.banner.set_title(first);
        }
        self.more_doubts.set_visible(!others.is_empty());
        self.more_doubts.set_label(&others.join(" "));
        if never_fetched {
            let intro = [vec![self.texts.intro.clone()], doubts].concat();
            self.intro.set_plain_description(&intro.join("\n\n"));
        }
        let as_of = state.as_of();
        self.as_of.set_visible(as_of.is_some());
        self.as_of.set_label(&as_of.unwrap_or_default());
        self.show_automatic();
    }

    /// Says whether a synchronization fetches the list, if the list is kept.
    fn show_automatic(&self) {
        let summary = self.app.upgrade().zip(self.kind).and_then(|(app, kind)| {
            app.with_database(|db| held_fetching::summary(db, self.account_id, kind, today())).flatten()
        });
        self.automatic.set_visible(summary.is_some());
        self.automatic_text.set_label(&summary.unwrap_or_default());
    }

    /// Pushes a form page titled `title` with `content` and a "Continue"
    /// button that runs `on_continue` (one check at a time).
    pub(crate) fn push_form<F>(&self, title: &str, content: &gtk::Box, on_continue: impl Fn() -> F + 'static)
    where
        F: std::future::Future<Output = ()> + 'static,
    {
        let continue_button = crate::bank_setup::action_button(&gettext("_Continue"));
        let on_continue = Rc::new(on_continue);
        continue_button.connect_clicked(move |button| {
            let (button, on_continue) = (button.clone(), Rc::clone(&on_continue));
            glib::spawn_future_local(async move {
                button.set_sensitive(false);
                on_continue().await;
                button.set_sensitive(true);
            });
        });
        self.navigation.push(&crate::bank_setup::page(title, &scrolled(content), Some(&continue_button)));
    }

    /// Lets the backend prepare `order` and shows the review page, from
    /// which it is sent; failures are told under `heading`.
    pub(crate) async fn review(self: &Rc<Self>, mut order: PaymentOrder, heading: &str) {
        let Some(app) = self.app.upgrade() else { return };
        let Some(busy) = self.begin_busy() else {
            alert(&self.dialog, heading, &BankFailure::Busy.user_message());
            return;
        };
        let prepared = order_review::prepare(&app, &self.window, &self.dialog, &mut order, heading).await;
        drop(busy);
        let Some(prepared) = prepared else { return };
        let weak = Rc::downgrade(self);
        let page = review_page(&app, &order, &self.account_name, prepared, move |order, prepared| {
            if let Some(view) = weak.upgrade() {
                glib::spawn_future_local(async move { view.send(order, prepared).await });
            }
        });
        self.navigation.push(&page);
    }

    async fn send(self: Rc<Self>, order: PaymentOrder, prepared: PreparedOrder) {
        let Some(app) = self.app.upgrade() else { return };
        let Some(_busy) = self.begin_busy() else {
            // Another operation of this view is still running; nothing
            // was sent.
            alert(&self.dialog, &gettext("Not Sent"), &BankFailure::Busy.user_message());
            return;
        };
        let summary = OrderSummary::of(app.settings(), &order);
        // No way back to the form while (and after) the order is sent.
        if let Some(review) = self.navigation.visible_page() {
            review.set_can_pop(false);
        }
        let result = send_order(&app, &self.dialog, order, prepared).await;
        if let Some(on_sent) = &*self.on_sent.borrow() {
            on_sent();
        }
        self.navigation.push(&result_page(&summary, &result, &self.dialog, self.window.clone(), None, None));
    }
}

/// Why a list wasn't fetched; see [`HeldOrdersView::fetch`].
pub(crate) enum NotFetched {
    /// The bank doesn't list these orders for the account.
    NotListed,
    Failed,
}

/// Whether the bank doesn't list the orders asked for.
fn not_listed(failure: &BankFailure) -> bool {
    matches!(failure, BankFailure::Bank(error) if error.kind == BankErrorKind::Unsupported)
}

/// What the stack calls `page`.
fn page_name(page: ListPage) -> &'static str {
    match page {
        ListPage::NeverFetched => "never-fetched",
        ListPage::NotOffered => "not-offered",
        ListPage::Empty => "empty",
        ListPage::MaybeEmpty => "maybe-empty",
        ListPage::Orders => "orders",
    }
}

/// A flat icon button for a list row, labelled for assistive technology,
/// that calls `on_click` with `target` while `view` lives.
pub(crate) fn row_button<V: 'static, T: Clone + 'static>(
    icon: &str,
    label: &str,
    view: Weak<V>,
    target: T,
    on_click: fn(&Rc<V>, T),
) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(label));
    button.update_property(&[gtk::accessible::Property::Label(label)]);
    button.set_valign(gtk::Align::Center);
    button.add_css_class("flat");
    button.connect_clicked(move |_| {
        if let Some(view) = view.upgrade() {
            on_click(&view, target.clone());
        }
    });
    button
}

/// Ends a [`HeldOrdersView`]'s busy state when dropped; see
/// [`HeldOrdersView::begin_busy`].
pub(crate) struct BusyGuard(Weak<HeldOrdersView>);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        if let Some(view) = self.0.upgrade() {
            view.busy.set(false);
            view.set_controls_sensitive(true);
        }
    }
}
