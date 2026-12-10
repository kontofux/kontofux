/* held_orders.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the views of the orders a bank holds for an account share
// ("Standing Orders", "Scheduled Transfers"): opening them where the bank
// offers them, the list fetched from the bank on request (it may ask for
// PIN and TAN) and not stored, and every order on what it holds — a new
// standing order, a change, a suspension, a deletion — through the same
// steps as a transfer: prepare, review, send, result (`order_review`,
// `payment_dialog::send_order`), recorded as payment orders. After an
// order the list is marked as possibly outdated.

use std::cell::Cell;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use kontofux_banking::{BankErrorKind, Capabilities, PreparedOrder, Request, Response};
use kontofux_banking_app::payments::{self, PaymentTarget};
use kontofux_core::{AccountServices, PaymentOrder};

use crate::application::KontofuxApplication;
use crate::bank_service::{self, BankFailure};
use crate::order_review::{self, review_page};
use crate::payment_dialog::{
    open_payment_dialog, result_page, scrolled, send_order, OrderSummary, PaymentDialog, PaymentFeature,
};
use crate::plain_text::{self, PlainDescriptionExt};
use crate::widgets::alert;
use crate::KontofuxWindow;

/// The texts that tell one kind of view from the other.
pub(crate) struct ViewTexts {
    /// The dialog's title; {account} is the account's name.
    pub(crate) title: String,
    pub(crate) intro: String,
    pub(crate) fetch: String,
    pub(crate) empty_title: String,
    pub(crate) empty: String,
    pub(crate) not_listed: String,
    pub(crate) fetch_failed: String,
}

/// What a view needs to open: its dialog's frame, the account, where its
/// orders go, and what backend and bank offer.
pub(crate) struct Opened {
    pub(crate) app: KontofuxApplication,
    frame: PaymentDialog,
    texts: ViewTexts,
    pub(crate) capabilities: Capabilities,
    pub(crate) account_name: String,
    pub(crate) target: PaymentTarget,
    /// What the bank offers the account, if it said yet.
    pub(crate) services: Option<AccountServices>,
}

/// Checks that `feature` is offered for `account_id` (for a linked
/// account, by the bank: `offered` of the account's services, if known;
/// by the backend); explains why not otherwise. The view's dialog, titled
/// by `texts`, may open meanwhile (see `open_payment_dialog`).
pub(crate) async fn open(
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
    let title = texts.title.replace("{account}", &account_name);
    let (frame, capabilities) = open_payment_dialog(window, &app, feature, &title, (580, 680)).await?;
    Some(Opened { app, frame, texts, capabilities, account_name, target, services })
}

/// A view of the orders a bank holds: its dialog, list and navigation.
pub(crate) struct HeldOrdersView {
    pub(crate) app: glib::WeakRef<KontofuxApplication>,
    pub(crate) window: glib::WeakRef<KontofuxWindow>,
    pub(crate) capabilities: Capabilities,
    pub(crate) account_id: u64,
    pub(crate) account_name: String,
    pub(crate) target: PaymentTarget,
    pub(crate) services: Option<AccountServices>,
    pub(crate) dialog: adw::Dialog,
    pub(crate) navigation: adw::NavigationView,
    texts: ViewTexts,
    toasts: adw::ToastOverlay,
    banner: adw::Banner,
    stack: gtk::Stack,
    list: gtk::ListBox,
    fetch_button: gtk::Button,
    busy: Cell<bool>,
}

impl HeldOrdersView {
    pub(crate) fn new(window: &KontofuxWindow, opened: Opened, account_id: u64) -> Rc<Self> {
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        let fetch_button = gtk::Button::from_icon_name("view-refresh-symbolic");
        fetch_button.set_tooltip_text(Some(&gettext("Fetch from Bank")));
        fetch_button.update_property(&[gtk::accessible::Property::Label(&gettext("Fetch from Bank"))]);
        Rc::new(Self {
            app: opened.app.downgrade(),
            window: window.downgrade(),
            capabilities: opened.capabilities,
            account_id,
            account_name: opened.account_name,
            target: opened.target,
            services: opened.services,
            dialog: opened.frame.dialog,
            navigation: opened.frame.navigation,
            texts: opened.texts,
            toasts: adw::ToastOverlay::new(),
            banner: plain_text::banner(&gettext("Your bank's list may have changed. Fetch it again to see it.")),
            stack: gtk::Stack::new(),
            list,
            fetch_button,
            busy: Cell::new(false),
        })
    }

    /// Shows the dialog with its list page; `new` (if any) goes into the
    /// header bar, `fetch` runs when the user asks for the list. `keep` is
    /// kept alive until the dialog closes.
    pub(crate) fn present(
        self: &Rc<Self>,
        window: &KontofuxWindow,
        new: Option<gtk::Button>,
        fetch: impl Fn() + 'static,
        keep: Rc<dyn std::any::Any>,
    ) {
        let keep = std::cell::RefCell::new(Some(keep));
        self.dialog.connect_closed(move |_| {
            keep.take();
        });
        let frame = PaymentDialog { dialog: self.dialog.clone(), navigation: self.navigation.clone() };
        frame.show(window, &self.list_page(new, fetch));
    }

    fn list_page(&self, new: Option<gtk::Button>, fetch: impl Fn() + 'static) -> adw::NavigationPage {
        let texts = &self.texts;
        let fetch_pill = gtk::Button::with_mnemonic(&texts.fetch);
        fetch_pill.add_css_class("pill");
        fetch_pill.add_css_class("suggested-action");
        fetch_pill.set_halign(gtk::Align::Center);
        let intro = adw::StatusPage::builder()
            .icon_name("view-refresh-symbolic")
            .title(self.dialog.title())
            .child(&fetch_pill)
            .vexpand(true)
            .build();
        intro.set_plain_description(&texts.intro);
        let empty = adw::StatusPage::builder()
            .icon_name("x-office-calendar-symbolic")
            .title(&texts.empty_title)
            .vexpand(true)
            .build();
        empty.set_plain_description(&texts.empty);
        self.stack.add_named(&intro, Some("intro"));
        self.stack.add_named(&empty, Some("empty"));
        self.stack.add_named(&scrolled(&self.list), Some("list"));
        self.banner.set_button_label(Some(&gettext("_Fetch")));
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&self.banner);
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

    /// Runs the listing `request`: the bank's answer, or `None` after the
    /// user was told why it failed.
    pub(crate) async fn fetch(self: &Rc<Self>, request: Request) -> Option<Response> {
        let app = self.app.upgrade()?;
        let busy = self.begin_busy()?;
        let result = bank_service::run(&app, request).await;
        drop(busy);
        match result {
            Ok(response) => {
                self.banner.set_revealed(false);
                Some(response)
            }
            Err(failure) => {
                self.show_fetch_failure(&failure);
                None
            }
        }
    }

    /// Tells that the list couldn't be fetched, and why.
    pub(crate) fn show_fetch_failure(&self, failure: &BankFailure) {
        let Some(window) = self.window.upgrade() else { return };
        match failure {
            BankFailure::Bank(error) if error.kind == BankErrorKind::Unsupported => {
                alert(&self.dialog, &self.texts.fetch_failed, &self.texts.not_listed);
            }
            failure => crate::bank_setup::show_failure(&window, &self.texts.fetch_failed, failure),
        }
    }

    /// Shows `rows` as the list (or that there is nothing).
    pub(crate) fn show_rows(&self, rows: Vec<adw::ActionRow>) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        self.stack.set_visible_child_name(if rows.is_empty() { "empty" } else { "list" });
        for row in rows {
            self.list.append(&row);
        }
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
        let summary = OrderSummary::of(&app, &order);
        // No way back to the form while (and after) the order is sent.
        if let Some(review) = self.navigation.visible_page() {
            review.set_can_pop(false);
        }
        let result = send_order(&app, &self.dialog, order, prepared).await;
        self.banner.set_revealed(true);
        self.navigation.push(&result_page(&summary, &result, &self.dialog, self.window.clone(), None));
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
