/* window.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The main window: a template with the password and setup pages
// (`crate::unlock_page`), the account sidebar (`crate::accounts`), the
// Overview (`crate::overview`), the Transactions tab
// (`crate::transactions`) and the Reports tab (`crate::reports`). This file
// wires them together: actions, the dialogs that change accounts, groups
// and transactions, how a change is shown, and closing.
//
// Every change goes through `KontofuxApplication::mutate` (or its
// variants), which saves it and calls `database_changed` on every window;
// a window then refreshes only the views the change touched (see
// `kontofux_app::change`).

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_banking_app::sync::SyncScope;
use kontofux_core::{GroupNameError, MoneyError};

use crate::account_dialog::KontofuxAccountDialog;
use crate::accounts;
use crate::application::{KontofuxApplication, LockTrigger, UndoOutcome, UndoToken};
use crate::depot_overview::DepotOverview;
use crate::edit_group_dialog::KontofuxEditGroupDialog;
use crate::holdings_view::{DetailData, HoldingsView};
use crate::plain_text;
use crate::reports_view::{DrillDown, KontofuxReportsView};
use crate::saver::SaveFailure;
use crate::transaction_dialog::{AccountChoice, KontofuxTransactionDialog, TransactionDraft};
use crate::transactions::{self, BatchEdit, TransactionsCallbacks, TransactionsView};
use crate::transfer_shortcut;
use kontofux_app::account_dialog::{type_change_warning, AccountDraft, AccountFacts, ReferenceCandidate};
use kontofux_app::bank_facts::bank_facts;
use kontofux_app::change::{Change, Changed, Touched, Views};
use kontofux_app::depot_edit;
use kontofux_app::depot_rows::{self, ScopeContent};
use kontofux_app::lifecycle::{close_after_save, close_decision, CloseAction, CloseState, PendingClose};
use kontofux_app::row_list::Pending;
use kontofux_app::transaction_details::{transaction_details, DetailsContext, OtherSide, TransactionDetails};
use kontofux_app::transaction_rows::transfer_of;

/// Window actions that need the unlocked database.
const SESSION_ACTIONS: &[&str] = &[
    "import-statements",
    "bank-connections",
    "add-bank-connection",
    "synchronize",
    "statements",
    "fetch-statements",
    "new-transfer",
    "payment-orders",
    "address-book",
    "change-password",
    "lock",
    "find",
    "add-account",
    "report-period",
    "choose-salary",
    "confirm-salary",
    "categories",
];

mod imp {
    use super::*;

    #[derive(Debug, Default, gtk::CompositeTemplate)]
    #[template(resource = "/io/github/kontofux/Kontofux/window.ui")]
    pub struct KontofuxWindow {
        #[template_child]
        pub stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub save_error_banner: TemplateChild<adw::Banner>,
        #[template_child]
        pub lock_refused_banner: TemplateChild<adw::Banner>,
        #[template_child]
        pub password_entry: TemplateChild<gtk::PasswordEntry>,
        #[template_child]
        pub login_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub login_error_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub restore_backup_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub show_database_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub setup_password_entry: TemplateChild<gtk::PasswordEntry>,
        #[template_child]
        pub setup_strength_bar: TemplateChild<gtk::LevelBar>,
        #[template_child]
        pub setup_strength_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub setup_confirm_entry: TemplateChild<gtk::PasswordEntry>,
        #[template_child]
        pub setup_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub setup_error_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub view_switcher: TemplateChild<adw::ViewSwitcher>,
        #[template_child]
        pub switcher_bar: TemplateChild<adw::ViewSwitcherBar>,
        #[template_child]
        pub split_view: TemplateChild<adw::OverlaySplitView>,
        #[template_child]
        pub sidebar_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub sync_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub view_stack: TemplateChild<adw::ViewStack>,
        #[template_child]
        pub content_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub chart_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub add_account_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub account_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub overview_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub summary_cards: TemplateChild<gtk::Box>,
        #[template_child]
        pub income_card: TemplateChild<gtk::Frame>,
        #[template_child]
        pub chart_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub chart_empty_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub holdings_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub period_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub income_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub spending_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub total_balance_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub balance_chart_axis: TemplateChild<gtk::DrawingArea>,
        #[template_child]
        pub balance_chart_scrollbar: TemplateChild<gtk::Scrollbar>,
        #[template_child]
        pub balance_chart: TemplateChild<gtk::DrawingArea>,
        #[template_child]
        pub period_toggle_group: TemplateChild<adw::ToggleGroup>,
        #[template_child]
        pub transactions_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub reports_view: TemplateChild<KontofuxReportsView>,

        /// What the account sidebar is currently scoped to — drives both
        /// the Overview summary/chart and the Transactions tab.
        pub(crate) selected_filter: Cell<accounts::AccountFilter>,

        /// The account sidebar's rows, updated in place where they can be.
        pub(crate) sidebar_rows: RefCell<accounts::SidebarRows>,

        /// True while `refresh_sidebar` updates the account sidebar, so
        /// the selections that removing and restoring rows emit don't each
        /// refresh the view.
        pub(crate) rebuilding_sidebar: Cell<bool>,

        /// Which granularity the balance chart is grouped at.
        pub(crate) selected_period: Cell<kontofux_core::BalancePeriod>,

        /// The balance chart's horizontal panning.
        pub(crate) balance_chart_pan: OnceCell<crate::chart_pan::ChartPan>,

        /// The Transactions tab's content, built once.
        pub(crate) transactions_view: OnceCell<Rc<TransactionsView>>,
        /// What the Transactions tab must catch up with before it is next
        /// shown (it is updated only while visible).
        pub(crate) transactions_pending: RefCell<Pending>,
        /// Whether the Overview's figures must catch up before it is next
        /// shown.
        pub(crate) overview_dirty: Cell<bool>,
        /// Whether that update should scroll to the top (a different
        /// account selection).
        pub(crate) transactions_scroll_to_top: Cell<bool>,
        /// Whether the Reports tab must catch up before it is next shown.
        pub(crate) reports_dirty: Cell<bool>,
        /// What the selection holds: decides the pages and the Overview's
        /// cards (see `kontofux_app::depot_rows::Pages`).
        pub(crate) scope_content: Cell<ScopeContent>,
        /// The Holdings tab's content (one securities account), built once.
        pub(crate) holdings_view: OnceCell<Rc<HoldingsView>>,
        /// Whether the Holdings tab must catch up before it is next shown.
        pub(crate) holdings_dirty: Cell<bool>,
        /// The Overview's cards of one securities account, built once.
        pub(crate) depot_overview: OnceCell<DepotOverview>,
        /// The Reports figure whose transactions the Transactions tab shows
        /// alone, if any.
        pub(crate) drill_down: RefCell<Option<DrillDown>>,
        /// The open "Categorise Transactions" dialog, refreshed with each
        /// new analysis.
        pub(crate) categorise: RefCell<std::rc::Weak<crate::categorise_dialog::Categorise>>,
        /// The open "Transfers Between Your Accounts" dialog, refreshed
        /// with each new analysis.
        pub(crate) transfers: RefCell<std::rc::Weak<crate::transfers_dialog::Transfers>>,
        /// The open "Address Book" dialog, listed anew after every change
        /// to the database.
        pub(crate) address_book: RefCell<std::rc::Weak<crate::address_book::AddressBook>>,

        /// What a close request waits for (see `kontofux_app::lifecycle`).
        pub(crate) pending_close: Cell<PendingClose>,
        /// Set once the user explicitly chose to close despite changes
        /// that could not be saved.
        pub(crate) discard_unsaved: Cell<bool>,
        /// Whether the "cancel the bank operation?" question is showing.
        pub(crate) bank_close_question_open: Cell<bool>,
        /// Where the window's size is remembered (see `crate::window_state`).
        pub(crate) window_settings: OnceCell<gio::Settings>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for KontofuxWindow {
        const NAME: &'static str = "KontofuxWindow";
        type Type = super::KontofuxWindow;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            KontofuxReportsView::ensure_type();
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for KontofuxWindow {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            obj.setup_gactions();
            if let Some(settings) = crate::window_state::settings() {
                crate::window_state::restore(&settings, &*obj);
                let _ = self.window_settings.set(settings);
            }
            self.view_switcher.set_stack(Some(&*self.view_stack));
            self.split_view
                .bind_property("show-sidebar", &*self.sidebar_button, "active")
                .bidirectional()
                .sync_create()
                .build();
            let win = obj.downgrade();
            self.split_view.connect_collapsed_notify(move |_| {
                if let Some(win) = win.upgrade() {
                    win.update_adaptive_chrome();
                }
            });
            self.overview_dirty.set(true);
            let view = obj.build_transactions_view();
            self.transactions_box.append(view.widget());
            let _ = self.transactions_view.set(view);
            self.holdings_dirty.set(true);
            let holdings = obj.build_holdings_view();
            self.holdings_box.append(holdings.widget());
            let _ = self.holdings_view.set(holdings);
            let depot_overview = DepotOverview::new();
            self.overview_box.insert_child_after(&depot_overview.cards, Some(&*self.summary_cards));
            self.overview_box.append(&depot_overview.distribution);
            let _ = self.depot_overview.set(depot_overview);

            // Selecting a sidebar row — "All Accounts", a group, or a
            // single account — stores the choice and re-renders the
            // overview and the transactions, not the sidebar itself.
            let win = obj.downgrade();
            accounts::connect_selection_changed(&self.account_list, move |filter| {
                let Some(win) = win.upgrade() else { return };
                if win.imp().rebuilding_sidebar.get() || win.imp().selected_filter.replace(filter) == filter {
                    return;
                }
                win.refresh_selection();
                // A narrow window shows what was chosen.
                if win.imp().split_view.is_collapsed() {
                    win.imp().split_view.set_show_sidebar(false);
                }
            });

            // A tab catches up once it is shown.
            let win = obj.downgrade();
            self.view_stack.connect_visible_child_name_notify(move |_| {
                if let Some(win) = win.upgrade() {
                    win.update_overview_if_needed();
                    win.update_transactions_if_needed();
                    win.update_holdings_if_needed();
                    win.update_reports_if_needed();
                    win.update_period_actions();
                }
            });
            self.reports_dirty.set(true);
            obj.setup_reports();

            // Dev-mode runs work against demo data in an isolated
            // `kontofux_dev` directory (see `dev_mode`/`paths`), not a
            // real user's data — the title says so.
            if kontofux_app::dev_mode::is_dev_mode() {
                let base_title = obj.title().map(|t| t.to_string()).unwrap_or_default();
                obj.set_title(Some(&format!("DEMO — {base_title}")));
            }

            obj.setup_unlock_pages();

            // The "application" property can't be read this early in
            // construction, so what needs the application waits for the
            // next main-loop iteration: user activity counts against the
            // inactivity lock, and a window created while the database is
            // unlocked (e.g. the app was activated again while a pending
            // save kept it running) shows it right away.
            let win = obj.downgrade();
            glib::idle_add_local_once(move || {
                let Some(win) = win.upgrade() else {
                    return;
                };
                let app = win.app();
                crate::auto_lock::watch_activity(&win, &app);
                if app.session().is_some() {
                    win.show_main_view();
                } else {
                    win.set_session_actions_enabled(false);
                }
                win.set_save_failure(app.saver().failure());
            });

            self.lock_refused_banner.connect_button_clicked(|banner| banner.set_revealed(false));
            let win = obj.downgrade();
            self.save_error_banner.connect_button_clicked(move |_| {
                if let Some(win) = win.upgrade() {
                    let app = win.app();
                    app.saver().retry(&app);
                }
            });

            let win = obj.downgrade();
            self.add_account_button.connect_clicked(move |_| {
                if let Some(w) = win.upgrade() {
                    w.open_add_account_dialog();
                }
            });

            let win = obj.downgrade();
            self.period_toggle_group.connect_active_name_notify(move |group| {
                if let Some(w) = win.upgrade() {
                    if let Some(period) = crate::overview::period_from_toggle_name(group.active_name().as_deref()) {
                        w.imp().selected_period.set(period);
                        w.refresh_chart();
                    }
                }
            });
            obj.setup_chart_scrolling();
        }
    }

    impl WidgetImpl for KontofuxWindow {}

    impl WindowImpl for KontofuxWindow {
        fn close_request(&self) -> glib::Propagation {
            if self.obj().handle_close_request() {
                if let Some(settings) = self.window_settings.get() {
                    crate::window_state::store(settings, &*self.obj());
                }
                self.parent_close_request()
            } else {
                glib::Propagation::Stop
            }
        }
    }
    impl ApplicationWindowImpl for KontofuxWindow {}
    impl AdwApplicationWindowImpl for KontofuxWindow {}
}

glib::wrapper! {
    pub struct KontofuxWindow(ObjectSubclass<imp::KontofuxWindow>)
        @extends gtk::Widget, gtk::Window, gtk::ApplicationWindow, adw::ApplicationWindow,
        @implements gio::ActionGroup, gio::ActionMap;
}

impl KontofuxWindow {
    pub fn new<P: IsA<gtk::Application>>(application: &P) -> Self {
        glib::Object::builder().property("application", application).build()
    }

    /// The `KontofuxApplication` that owns this window, which is also where
    /// the unlocked-database session lives (see `kontofux_app::session::Session`).
    pub(crate) fn app(&self) -> KontofuxApplication {
        self.application().and_downcast::<KontofuxApplication>().expect("window must belong to a KontofuxApplication")
    }

    fn setup_gactions(&self) {
        let import_action = gio::ActionEntry::builder("import-statements")
            .activate(move |win: &Self, _, _| crate::import_dialog::present(win))
            .build();
        let bank_connections_action = gio::ActionEntry::builder("bank-connections")
            .activate(move |win: &Self, _, _| crate::bank_connections::present(&win.app(), win))
            .build();
        let add_bank_connection_action = gio::ActionEntry::builder("add-bank-connection")
            .activate(move |win: &Self, _, _| {
                crate::bank_setup::present(&win.app(), win);
            })
            .build();
        let synchronize_action = gio::ActionEntry::builder("synchronize")
            .activate(move |win: &Self, _, _| win.synchronize(SyncScope::All))
            .build();
        let statements_action = gio::ActionEntry::builder("statements")
            .activate(move |win: &Self, _, _| crate::statements_view::present(win, win.imp().selected_filter.get()))
            .build();
        let fetch_statements_action = gio::ActionEntry::builder("fetch-statements")
            .activate(move |win: &Self, _, _| {
                let window = win.clone();
                glib::spawn_future_local(async move {
                    let scope = kontofux_banking_app::statements::StatementScope::All;
                    if let Some(fetched) = crate::statements_view::fetch_new_statements(&window, scope).await {
                        window.show_fetched_statements(&fetched);
                    }
                });
            })
            .build();
        let new_transfer_action = gio::ActionEntry::builder("new-transfer")
            .activate(move |win: &Self, _, _| crate::payment_dialog::present_transfer(win, None, None))
            .build();
        let new_transfer_from_action = gio::ActionEntry::builder(transfer_shortcut::NEW_TRANSFER_FROM_ACTION)
            .parameter_type(Some(&u64::static_variant_type()))
            .activate(move |win: &Self, _, target| {
                if let Some(from) = target.and_then(u64::from_variant) {
                    crate::payment_dialog::present_transfer(win, Some(from), None);
                }
            })
            .build();
        let transfer_to_action = gio::ActionEntry::builder(transfer_shortcut::TRANSFER_TO_ACTION)
            .parameter_type(Some(&transfer_shortcut::target_type()))
            .activate(move |win: &Self, _, target| {
                if let Some((from, to)) = target.and_then(transfer_shortcut::parse_target) {
                    crate::payment_dialog::present_transfer(win, Some(from), Some(to));
                }
            })
            .build();
        let payment_orders_action = gio::ActionEntry::builder("payment-orders")
            .activate(move |win: &Self, _, _| crate::payment_orders_view::present(win))
            .build();
        let address_book_action = gio::ActionEntry::builder("address-book")
            .activate(move |win: &Self, _, _| {
                crate::address_book::present(win, win);
            })
            .build();
        let change_password_action = gio::ActionEntry::builder("change-password")
            .activate(move |win: &Self, _, _| crate::password_dialog::present(win))
            .build();
        let lock_action = gio::ActionEntry::builder("lock")
            .activate(move |win: &Self, _, _| win.app().request_lock(LockTrigger::User))
            .build();
        let add_account_action = gio::ActionEntry::builder("add-account")
            .activate(move |win: &Self, _, _| win.open_add_account_dialog())
            .build();
        let find_action = gio::ActionEntry::builder("find")
            .activate(move |win: &Self, _, _| {
                // Not where there are no transactions (a securities account).
                let stack = &win.imp().view_stack;
                if stack
                    .child_by_name(depot_rows::TRANSACTIONS_PAGE)
                    .is_some_and(|child| stack.page(&child).is_visible())
                {
                    stack.set_visible_child_name(depot_rows::TRANSACTIONS_PAGE);
                    win.transactions_view().start_search();
                }
            })
            .build();
        self.add_action_entries([
            import_action,
            bank_connections_action,
            add_bank_connection_action,
            synchronize_action,
            statements_action,
            fetch_statements_action,
            new_transfer_action,
            new_transfer_from_action,
            transfer_to_action,
            payment_orders_action,
            address_book_action,
            change_password_action,
            lock_action,
            find_action,
            add_account_action,
        ]);
    }

    /// Shows the view switcher in the header (wide) or at the bottom
    /// (narrow) and the sidebar button (narrow), all only on the main view.
    pub(crate) fn update_adaptive_chrome(&self) {
        let imp = self.imp();
        let main = imp.stack.visible_child_name().as_deref() == Some("main")
            && imp.content_stack.visible_child_name().as_deref() == Some("views");
        let narrow = imp.split_view.is_collapsed();
        imp.view_switcher.set_visible(main && !narrow);
        imp.switcher_bar.set_reveal(main && narrow);
        imp.sidebar_button.set_visible(main && narrow);
    }

    /// Enables the actions that need the unlocked database, or disables
    /// them while it is locked.
    pub(crate) fn set_session_actions_enabled(&self, enabled: bool) {
        for name in SESSION_ACTIONS {
            if let Some(action) = self.lookup_action(name).and_downcast::<gio::SimpleAction>() {
                action.set_enabled(enabled);
            }
        }
    }

    /// Synchronizes the accounts in `scope` with their banks; see
    /// `crate::bank_sync`.
    pub(crate) fn synchronize(&self, scope: SyncScope) {
        let window = self.clone();
        glib::spawn_future_local(async move {
            crate::bank_sync::synchronize(&window, scope, None).await;
        });
    }

    pub(crate) fn transactions_view(&self) -> &Rc<TransactionsView> {
        self.imp().transactions_view.get().expect("built in constructed")
    }

    fn build_transactions_view(&self) -> Rc<TransactionsView> {
        let weak = self.downgrade();
        let on_create_requested = Box::new(move || {
            if let Some(win) = weak.upgrade() {
                win.open_create_transaction_dialog();
            }
        });
        let weak = self.downgrade();
        let on_edit_requested = Box::new(move |id| {
            if let Some(win) = weak.upgrade() {
                win.open_edit_transaction_dialog(id);
            }
        });
        let weak = self.downgrade();
        let on_delete_requested = Box::new(move |id| {
            if let Some(win) = weak.upgrade() {
                win.delete_transaction(id);
            }
        });
        let weak = self.downgrade();
        let on_reviewed_changed = Box::new(move |id, reviewed| {
            if let Some(win) = weak.upgrade() {
                win.app().mutate(Change::TransactionMarks.on([id]), |db| {
                    if let Some(tx) = db.transaction_mut(id) {
                        tx.checkmark = reviewed;
                    }
                });
            }
        });
        let weak = self.downgrade();
        let on_batch_edit = Box::new(move |ids, edit| {
            if let Some(win) = weak.upgrade() {
                win.batch_edit_transactions(ids, edit);
            }
        });
        let weak = self.downgrade();
        let on_category_requested = Box::new(move |id| {
            if let Some(win) = weak.upgrade() {
                crate::category_picker::present(&win, id);
            }
        });
        let weak = self.downgrade();
        let on_recurring_requested = Box::new(move |id| {
            if let Some(win) = weak.upgrade() {
                crate::recurring_dialog::present(&win, &[id]);
            }
        });
        let weak = self.downgrade();
        let on_transfer_changed = Box::new(move |id, transfer: bool| {
            if let Some(win) = weak.upgrade() {
                win.set_transfer_marks(std::iter::once(id).collect(), transfer);
            }
        });
        let weak = self.downgrade();
        let on_depot_record_requested = Box::new(move |id| {
            if let Some(win) = weak.upgrade() {
                crate::depot_dialogs::record_transaction(&win, id);
            }
        });
        let weak = self.downgrade();
        let offers_payee = Box::new(move |id| weak.upgrade().is_some_and(|win| win.payee_of(id).is_some()));
        let weak = self.downgrade();
        let on_save_payee_requested = Box::new(move |id| {
            if let Some(win) = weak.upgrade() {
                win.save_payee(id);
            }
        });
        let weak = self.downgrade();
        let on_selection_cleared = Box::new(move || {
            if let Some(win) = weak.upgrade() {
                win.imp().drill_down.take();
            }
        });
        let weak = self.downgrade();
        let details =
            Box::new(move |id| weak.upgrade().and_then(|win| win.transaction_details(id)).unwrap_or_default());
        TransactionsView::new(TransactionsCallbacks {
            on_create_requested,
            transfer_targets: self.transfer_targets(),
            on_edit_requested,
            on_delete_requested,
            on_reviewed_changed,
            on_batch_edit,
            on_category_requested,
            on_recurring_requested,
            on_transfer_changed,
            on_depot_record_requested,
            offers_payee,
            on_save_payee_requested,
            on_selection_cleared,
            details,
        })
    }

    /// What the transaction `id` shows when its row is expanded.
    fn transaction_details(&self, id: u64) -> Option<TransactionDetails> {
        let app = self.app();
        let session = app.session();
        let database = &session.as_ref()?.database;
        let transaction = database.transaction(id)?;
        let context = DetailsContext {
            transfer: transfer_of(transaction, app.analysis().as_deref()),
            several_accounts: match self.selected_account_ids(database) {
                Some(ids) => ids.len() > 1,
                None => database.account_groups.iter().flat_map(|group| &group.accounts).nth(1).is_some(),
            },
            settings: app.settings(),
        };
        Some(transaction_details(database, transaction, context))
    }

    /// The payee of the transaction `id` as a new contact, if it could be
    /// added to the address book (see `recipients::is_new_payee`): as the
    /// bank names it, completed by the transfer sent with Kontofux.
    fn payee_of(&self, id: u64) -> Option<kontofux_app::address_book::ContactDraft> {
        let app = self.app();
        let session = app.session();
        let database = &session.as_ref()?.database;
        let payee = OtherSide::of(database, database.transaction(id)?, None);
        let iban = payee.iban?.text;
        kontofux_core::recipients::is_new_payee(database, &iban).then(|| {
            let name = payee.name.map(|name| name.text).unwrap_or_default();
            kontofux_app::address_book::ContactDraft::payee(
                &name,
                &iban,
                payee.bic.as_ref().map(|bic| bic.text.as_str()),
            )
        })
    }

    /// "Add Payee to Address Book…": the contact editor, filled in with the
    /// payee of the transaction `id`.
    fn save_payee(&self, id: u64) {
        let Some(draft) = self.payee_of(id) else { return };
        let weak = self.downgrade();
        let editing = crate::address_book::Editing::New(draft);
        crate::address_book::present_editor(self, self, editing, move |message, token| {
            if let Some(win) = weak.upgrade() {
                win.show_undo_toast(&message, token);
            }
        });
    }

    /// Shows what `change` touched (called by the application after every
    /// change to the database).
    pub(crate) fn database_changed(&self, change: &Changed) {
        self.refresh_changed(change.kind.views(), &change.transactions);
        if change.may_touch_contacts() {
            crate::address_book::database_changed(self);
        }
    }

    /// Re-renders everything so it picks up a just-changed setting (e.g.
    /// number formatting).
    pub(crate) fn refresh_for_settings_change(&self) {
        self.refresh(Views::ALL);
    }

    /// Refreshes `views` from the session. A no-op while locked.
    pub(crate) fn refresh(&self, views: Views) {
        self.refresh_changed(views, &Touched::Any);
    }

    /// Refreshes `views` after a change that touched `touched`.
    fn refresh_changed(&self, views: Views, touched: &Touched) {
        if self.app().session().is_none() {
            return;
        }
        let selection_changed = views.sidebar && self.refresh_sidebar();
        if selection_changed {
            self.refresh_selection();
            return;
        }
        if views.overview {
            self.refresh_overview();
        }
        if views.transactions {
            self.imp().transactions_pending.borrow_mut().changed(touched);
            self.update_transactions_if_needed();
        }
        if views.holdings {
            self.imp().holdings_dirty.set(true);
            self.update_holdings_if_needed();
        }
        if views.reports {
            self.imp().reports_dirty.set(true);
            self.update_reports_if_needed();
        }
    }

    /// The sidebar's selection changed: the overview and the transactions
    /// show the new scope, the list from its top.
    fn refresh_selection(&self) {
        let imp = self.imp();
        self.update_transfer_sender();
        self.refresh_overview();
        imp.transactions_pending.replace(Pending::reload());
        imp.transactions_scroll_to_top.set(true);
        self.apply_drill_down();
        self.update_transactions_if_needed();
        imp.holdings_dirty.set(true);
        self.update_holdings_if_needed();
        imp.reports_dirty.set(true);
        self.update_reports_if_needed();
    }

    /// Updates the account sidebar. Returns whether the selection had to
    /// change (the selected account or group is gone).
    fn refresh_sidebar(&self) -> bool {
        let imp = self.imp();
        let app = self.app();
        let session_ref = app.session();
        let Some(session) = session_ref.as_ref() else {
            return false;
        };
        let database = &session.database;

        let marks = accounts::AccountMarks {
            last_syncs: database.account_links.iter().map(|link| (link.account_id, link.last_sync)).collect(),
            statement_counts: database.statement_counts(),
            dismissed_counts: database.dismissed_booking_counts(),
            services: database
                .account_links
                .iter()
                .filter_map(|link| Some((link.account_id, link.services?)))
                .collect(),
            depot_prices: database
                .account_groups
                .iter()
                .flat_map(|group| &group.accounts)
                .filter_map(|account| Some((account.id, database.depot_valuation(account.id)?.as_of)))
                .collect(),
        };
        imp.sync_button.set_visible(!marks.last_syncs.is_empty());
        let has_accounts = database.account_groups.iter().any(|group| !group.accounts.is_empty());
        imp.content_stack.set_visible_child_name(if has_accounts { "views" } else { "no-accounts" });
        let previous = imp.selected_filter.get();
        let data = accounts::SidebarData { groups: &database.account_groups, settings: app.settings(), marks: &marks };
        // Removing and restoring rows emits `row-selected`; ignored here.
        imp.rebuilding_sidebar.set(true);
        let resolved =
            imp.sidebar_rows.borrow_mut().update(&imp.account_list, &data, previous, || self.sidebar_callbacks());
        imp.rebuilding_sidebar.set(false);
        imp.selected_filter.set(resolved);
        drop(session_ref);
        self.update_transfer_sender();
        self.update_adaptive_chrome();
        resolved != previous
    }

    fn sidebar_callbacks(&self) -> accounts::AccountsCallbacks {
        fn on<A: 'static>(win: &KontofuxWindow, f: impl Fn(&KontofuxWindow, A) + 'static) -> Box<dyn Fn(A)> {
            let weak = win.downgrade();
            Box::new(move |argument| {
                if let Some(win) = weak.upgrade() {
                    f(&win, argument);
                }
            })
        }
        let on_delete = on(self, |win, (id, name)| win.confirm_delete_account(id, name));
        let on_edit_group = on(self, |win, (id, name)| win.open_edit_group_dialog(id, name));
        let on_forget = on(self, |win, (id, name)| win.confirm_forget_dismissed(id, name));
        accounts::AccountsCallbacks {
            on_delete_requested: Box::new(move |id, name| on_delete((id, name))),
            on_edit_requested: on(self, |win, id| win.open_edit_account_dialog(id)),
            on_edit_group_requested: Box::new(move |id, name| on_edit_group((id, name))),
            on_sync_requested: on(self, |win, id| win.synchronize(SyncScope::Account(id))),
            on_statements_requested: on(self, |win, id| {
                crate::statements_view::present(win, accounts::AccountFilter::Account(id));
            }),
            on_transfer_requested: on(self, |win, id| crate::payment_dialog::present_transfer(win, Some(id), None)),
            transfer_targets: self.transfer_targets(),
            on_standing_orders_requested: on(self, crate::standing_orders_view::present),
            on_scheduled_transfers_requested: on(self, crate::scheduled_transfers_view::present),
            on_forget_dismissed_requested: Box::new(move |id, name| on_forget((id, name))),
        }
    }

    /// What "Transfer To" offers from an account, read from the session
    /// when asked (nothing while locked).
    fn transfer_targets(&self) -> transfer_shortcut::TargetsSource {
        let weak = self.downgrade();
        Rc::new(move |from| {
            let Some(win) = weak.upgrade() else { return Vec::new() };
            let app = win.app();
            let session = app.session();
            session
                .as_ref()
                .map(|session| kontofux_core::recipients::transfer_targets(&session.database, from))
                .unwrap_or_default()
        })
    }

    /// Offers transfers from the selected account on the transactions' "+"
    /// button, if it sends any (see `transfer_shortcut::sender_of`).
    fn update_transfer_sender(&self) {
        let app = self.app();
        let session = app.session();
        let sender = session.as_ref().and_then(|session| {
            transfer_shortcut::sender_of(self.imp().selected_filter.get(), |id| {
                kontofux_core::recipients::sends_transfers(&session.database, id)
            })
        });
        self.transactions_view().set_transfer_sender(sender);
    }

    /// Which account ids `imp.selected_filter`'s current scope covers, for
    /// passing to `Database`'s filtering methods: `None` for "All Accounts"
    /// (no restriction), the account itself for a single-account selection,
    /// or every account belonging to a selected group.
    pub(crate) fn selected_account_ids(&self, database: &kontofux_core::Database) -> Option<Vec<u64>> {
        match self.imp().selected_filter.get() {
            accounts::AccountFilter::All => None,
            accounts::AccountFilter::Account(id) => Some(vec![id]),
            accounts::AccountFilter::Group(id) => Some(
                database
                    .account_groups
                    .iter()
                    .find(|g| g.id == id)
                    .map(|g| g.accounts.iter().map(|a| a.id).collect())
                    .unwrap_or_default(),
            ),
        }
    }

    /// The sidebar's selection as reports see it: it decides their
    /// accounts and report cycle.
    pub(crate) fn selected_report_scope(&self) -> kontofux_core::reports::ReportScope {
        use kontofux_core::reports::ReportScope;
        match self.imp().selected_filter.get() {
            accounts::AccountFilter::All => ReportScope::All,
            accounts::AccountFilter::Account(id) => ReportScope::Account(id),
            accounts::AccountFilter::Group(id) => ReportScope::Group(id),
        }
    }

    /// Brings the Transactions tab up to date with the session, if it is
    /// stale and actually visible.
    pub(crate) fn update_transactions_if_needed(&self) {
        let imp = self.imp();
        if imp.transactions_pending.borrow().is_none()
            || imp.view_stack.visible_child_name().as_deref() != Some(depot_rows::TRANSACTIONS_PAGE)
        {
            return;
        }
        let app = self.app();
        let session_ref = app.session();
        let Some(session) = session_ref.as_ref() else {
            return;
        };
        let database = &session.database;
        let account_ids = self.selected_account_ids(database);
        let analysis = app.analysis();
        let source = transactions::Source {
            database,
            account_ids: account_ids.as_deref(),
            analysis: analysis.as_ref(),
            settings: app.settings(),
        };
        let catch_up = imp.transactions_pending.borrow_mut().take();
        self.transactions_view().catch_up(catch_up, &source, imp.transactions_scroll_to_top.replace(false));
    }

    fn holdings_view(&self) -> &Rc<HoldingsView> {
        self.imp().holdings_view.get().expect("built in constructed")
    }

    pub(crate) fn depot_overview(&self) -> &DepotOverview {
        self.imp().depot_overview.get().expect("built in constructed")
    }

    /// The Holdings tab, which looks up a position's detail when it is
    /// opened and hands what the user changes to `crate::depot_dialogs`.
    fn build_holdings_view(&self) -> Rc<HoldingsView> {
        let weak = self.downgrade();
        let detail_source = Box::new(move |account_id, security_id| {
            let win = weak.upgrade()?;
            let app = win.app();
            let session = app.session();
            let database = &session.as_ref()?.database;
            let today = kontofux_app::dates::today();
            let detail = depot_rows::position_detail(database, account_id, security_id, today.year(), app.settings())?;
            let security = database.security(security_id)?;
            let matched = database
                .depot_position(account_id, security_id)
                .and_then(Result::ok)
                .and_then(|figures| figures.quantity_match);
            let can_estimate = database.bank_average_estimate(account_id, security_id).is_some();
            Some(DetailData {
                name: security.name.clone(),
                detail,
                entries: depot_rows::movement_rows(database, account_id, Some(security_id)),
                history: database.depot_position_history(account_id, security_id, kontofux_core::BalancePeriod::Week),
                kinds: depot_edit::kind_choices(&security.name),
                kind_selected: depot_edit::kind_selection(security),
                actions: depot_edit::mismatch_actions(matched, can_estimate),
                duplicate: depot_edit::duplicate_hint(database, account_id, security_id),
            })
        });
        let weak = self.downgrade();
        let actions = Box::new(move |action| {
            if let Some(win) = weak.upgrade() {
                crate::depot_dialogs::handle(&win, action);
            }
        });
        HoldingsView::new(detail_source, actions)
    }

    /// Brings the Holdings tab up to date with the session, if it is stale
    /// and actually visible.
    pub(crate) fn update_holdings_if_needed(&self) {
        let imp = self.imp();
        if !imp.holdings_dirty.get()
            || imp.view_stack.visible_child_name().as_deref() != Some(depot_rows::HOLDINGS_PAGE)
        {
            return;
        }
        let ScopeContent::OneDepot(account_id) = imp.scope_content.get() else {
            return;
        };
        let app = self.app();
        let session_ref = app.session();
        let Some(session) = session_ref.as_ref() else {
            return;
        };
        let database = &session.database;
        let link = database.account_link(account_id);
        let services = link.and_then(|link| link.services);
        self.holdings_view().update(
            database,
            account_id,
            link.is_some(),
            services.as_ref(),
            app.settings(),
            kontofux_app::dates::today(),
        );
        imp.holdings_dirty.set(false);
    }

    /// Forgets everything the window shows of the database and shows the
    /// password page (the database is locking). Open dialogs close.
    pub(crate) fn show_locked(&self) {
        let imp = self.imp();
        // Each round closes the topmost dialog; bounded in case one
        // refuses to go.
        for _ in 0..32 {
            let Some(dialog) = self.visible_dialog() else {
                break;
            };
            dialog.force_close();
            if self.visible_dialog().as_ref() == Some(&dialog) {
                log::warn!("A dialog did not close when the database locked");
                break;
            }
        }
        imp.toast_overlay.dismiss_all();
        imp.rebuilding_sidebar.set(true);
        imp.sidebar_rows.borrow_mut().clear(&imp.account_list);
        imp.rebuilding_sidebar.set(false);
        imp.selected_filter.set(accounts::AccountFilter::All);
        self.transactions_view().clear();
        imp.transactions_pending.replace(Pending::reload());
        imp.overview_dirty.set(true);
        self.holdings_view().clear();
        imp.holdings_dirty.set(true);
        self.depot_overview().clear();
        imp.drill_down.take();
        imp.reports_view.clear();
        imp.reports_dirty.set(true);
        self.update_period_actions();
        self.clear_overview();
        self.set_save_failure(None);
        self.show_locked_page();
    }

    /// Opens the "New Account" dialog, offering the currently known group
    /// names to pick from.
    fn open_add_account_dialog(&self) {
        let app = self.app();
        let session_ref = app.session();
        let Some(session) = session_ref.as_ref() else {
            return;
        };
        let existing_groups: Vec<String> = session.database.account_groups.iter().map(|g| g.name.clone()).collect();
        let references = reference_candidates(&session.database);
        drop(session_ref);

        let dialog =
            KontofuxAccountDialog::new_for_create(&existing_groups, &references, app.settings().number_format());
        let weak_win = self.downgrade();
        dialog.connect_submit(move |draft| {
            if let Some(win) = weak_win.upgrade() {
                win.app().mutate(Change::Ledger, |db| {
                    let id = db.add_account(&draft.group, draft.name.clone(), draft.account_type, draft.balance);
                    apply_account_draft_extras(db, id, &draft, false);
                    apply_reference_account(db, id, &draft);
                });
            }
        });
        dialog.present(Some(self));
    }

    /// Opens the "Edit Account" dialog pre-filled with the account's
    /// current values. A no-op if the account or its group can no longer
    /// be found.
    fn open_edit_account_dialog(&self, id: u64) {
        let app = self.app();
        let session_ref = app.session();
        let Some(session) = session_ref.as_ref() else {
            return;
        };
        let database = &session.database;

        let Some(current_group) = database.account_groups.iter().find(|g| g.accounts.iter().any(|a| a.id == id)) else {
            return;
        };
        let Some(account) = current_group.accounts.iter().find(|a| a.id == id) else {
            return;
        };
        let existing_groups: Vec<String> = database.account_groups.iter().map(|g| g.name.clone()).collect();

        let facts = AccountFacts {
            has_transactions: database.transactions.iter().any(|tx| tx.account_id == id),
            has_depot_data: database.has_depot_data(id),
            has_entries: database.security_entries(id).next().is_some(),
            has_valuation: database.depot_valuation(id).is_some(),
            reference: database.reference_account(id).map(|reference| reference.id),
        };
        let dialog = KontofuxAccountDialog::new_for_edit(
            account,
            &current_group.name,
            &existing_groups,
            facts,
            &reference_candidates(database),
            &bank_facts(database, account, app.settings()),
            app.settings().number_format(),
        );
        drop(session_ref);

        let weak_win = self.downgrade();
        dialog.connect_submit(move |draft| {
            let Some(win) = weak_win.upgrade() else { return };
            let warning = {
                let app = win.app();
                let session = app.session();
                session.as_ref().and_then(|session| {
                    let database = &session.database;
                    let current = database.account(id)?.account_type;
                    type_change_warning(current, draft.account_type, database.depot_snapshots(id).len())
                })
            };
            match warning {
                None => win.apply_account_edit(id, &draft),
                Some(warning) => win.confirm_type_change(id, draft, &warning),
            }
        });
        dialog.present(Some(self));
    }

    /// Asks before a securities account becomes another type and loses
    /// its records of holdings and prices (`warning` names them), then
    /// applies `draft`; nothing changes if the user cancels.
    fn confirm_type_change(&self, id: u64, draft: AccountDraft, warning: &str) {
        let dialog = adw::AlertDialog::new(Some(&gettext("Change Type?")), Some(warning));
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("change", &gettext("C_hange Type"));
        dialog.set_response_appearance("change", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let weak_win = self.downgrade();
        dialog.connect_response(Some("change"), move |_, _| {
            if let Some(win) = weak_win.upgrade() {
                win.apply_account_edit(id, &draft);
            }
        });
        dialog.present(Some(self));
    }

    /// Applies the edited account `draft` to the account `id`.
    fn apply_account_edit(&self, id: u64, draft: &AccountDraft) {
        let refused = self.app().mutate(Change::Ledger, |db| {
            db.move_account_to_group(id, &draft.group);
            let refused = db.set_account_type(id, draft.account_type).err();
            // A valued securities account's balance is its holdings'
            // value; its currency is that of its entries.
            let keeps_value = db.depot_valuation(id).is_some()
                || (db.has_depot_data(id)
                    && db.account(id).is_some_and(|account| account.currency() != draft.balance.currency()));
            if let Some(account) = db.account_mut(id) {
                account.name = draft.name.clone();
                if !keeps_value {
                    account.balance = draft.balance;
                }
            }
            apply_account_draft_extras(db, id, draft, keeps_value);
            apply_reference_account(db, id, draft);
            refused
        });
        if let Some(Some(error)) = refused {
            self.show_toast(&account_type_error_text(error));
        }
    }

    /// Opens the "New Transaction" dialog, pre-selecting the account the
    /// sidebar is currently scoped to (only when it's scoped to exactly
    /// one). A no-op if no database is unlocked.
    fn open_create_transaction_dialog(&self) {
        let app = self.app();
        let session_ref = app.session();
        let Some(session) = session_ref.as_ref() else {
            return;
        };
        let database = &session.database;
        let accounts = account_options(database);

        let preselected_account_id = match self.imp().selected_filter.get() {
            accounts::AccountFilter::Account(id) => Some(id),
            _ => None,
        };
        let categories = database.categories().to_vec();
        let number_format = app.settings().number_format();
        drop(session_ref);

        let dialog =
            KontofuxTransactionDialog::new_for_create(&accounts, preselected_account_id, &categories, number_format);
        let weak_win = self.downgrade();
        dialog.connect_submit(move |draft| {
            if let Some(win) = weak_win.upgrade() {
                let result = win.app().try_mutate(Change::Ledger, |db| {
                    db.add_transaction(
                        draft.account_id,
                        apply_transaction_draft(kontofux_core::Transaction::default(), &draft),
                    )
                });
                win.report_refusal(result);
            }
        });
        dialog.present(Some(self));
    }

    /// Opens the "Edit Transaction" dialog pre-filled with the
    /// transaction's current values. A no-op if it can no longer be found.
    fn open_edit_transaction_dialog(&self, id: u64) {
        let app = self.app();
        let session_ref = app.session();
        let Some(session) = session_ref.as_ref() else {
            return;
        };
        let database = &session.database;
        let Some(transaction) = database.transaction(id) else {
            return;
        };
        let accounts = account_options(database);
        let automatic = crate::reports::automatic_category(app.analysis().as_deref(), id)
            .and_then(|category| kontofux_app::categories::full_name(database.categories(), category));

        let dialog = KontofuxTransactionDialog::new_for_edit(
            transaction,
            &accounts,
            database.categories(),
            automatic.as_deref(),
            app.settings().number_format(),
        );
        drop(session_ref);

        let weak_win = self.downgrade();
        dialog.connect_submit(move |draft| {
            if let Some(win) = weak_win.upgrade() {
                // Applied on top of the stored transaction, so everything
                // the dialog doesn't show (bank/SEPA references, provenance
                // used for duplicate detection) is kept.
                let result = win.app().try_mutate(Change::Ledger.on([id]), |db| {
                    let Some(existing) = db.transaction(id).cloned() else {
                        return Ok(false);
                    };
                    db.update_transaction(id, draft.account_id, apply_transaction_draft(existing, &draft))
                });
                win.report_refusal(result);
            }
        });
        dialog.present(Some(self));
    }

    /// Deletes a transaction right away; a toast offers to undo it.
    fn delete_transaction(&self, id: u64) {
        let app = self.app();
        let label = {
            let session = app.session();
            let Some(transaction) = session.as_ref().and_then(|session| session.database.transaction(id)) else {
                return;
            };
            transaction.counterparty.clone()
        };
        let result = app.mutate_with_undo(Change::Ledger.on([id]), |db| db.remove_transaction(id));
        match result {
            Some(Ok((_, token))) => {
                let message = if label.is_empty() {
                    gettext("Transaction deleted")
                } else {
                    gettext("“{name}” deleted").replace("{name}", &label)
                };
                self.show_undo_toast(&message, token);
            }
            Some(Err(error)) => self.show_toast(&money_error_message(error)),
            None => {}
        }
    }

    /// Performs `edit` on the transactions `ids` selected on the
    /// Transactions tab, as one change the user can undo.
    fn batch_edit_transactions(&self, ids: HashSet<u64>, edit: BatchEdit) {
        match edit {
            BatchEdit::Reviewed(reviewed) => {
                // Nothing to change: no copy of the database, no undo
                // point replacing the previous one, no "0 marked" toast.
                let would_change =
                    self.app().session().as_ref().map(|session| session.database.would_change_reviewed(&ids, reviewed));
                if would_change == Some(false) {
                    self.show_toast(&if reviewed {
                        gettext("The selected transactions are already marked as reviewed")
                    } else {
                        gettext("The selected transactions are already marked as unreviewed")
                    });
                    return;
                }
                let result = self.app().mutate_with_undo(Change::TransactionMarks.on(ids.iter().copied()), |db| {
                    Ok::<_, std::convert::Infallible>(db.set_transactions_reviewed(&ids, reviewed))
                });
                if let Some(Ok((changed, token))) = result {
                    let n = u32::try_from(changed).unwrap_or(u32::MAX);
                    let message = if reviewed {
                        ngettext("{n} transaction marked as reviewed", "{n} transactions marked as reviewed", n)
                    } else {
                        ngettext("{n} transaction marked as unreviewed", "{n} transactions marked as unreviewed", n)
                    };
                    self.show_undo_toast(&message.replace("{n}", &changed.to_string()), token);
                }
            }
            BatchEdit::Category => crate::category_picker::present_batch(self, ids),
            BatchEdit::Recurring => {
                let ids: Vec<u64> = ids.into_iter().collect();
                crate::recurring_dialog::present(self, &ids);
            }
            BatchEdit::Transfer(transfer) => self.set_transfer_marks(ids, transfer),
            BatchEdit::Delete => self.confirm_delete_transactions(ids),
        }
    }

    /// Asks before deleting the transactions `ids`; a toast offers to undo
    /// it.
    fn confirm_delete_transactions(&self, ids: HashSet<u64>) {
        let n = u32::try_from(ids.len()).unwrap_or(u32::MAX);
        let heading =
            ngettext("Delete {n} Transaction?", "Delete {n} Transactions?", n).replace("{n}", &ids.len().to_string());
        let dialog = adw::AlertDialog::new(
            Some(&heading),
            Some(&gettext(
                "Bookings from your bank don’t come back with the next synchronization. You can undo this right afterwards.",
            )),
        );
        dialog.set_heading_use_markup(false);
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("delete", &gettext("_Delete"));
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let weak = self.downgrade();
        dialog.connect_response(Some("delete"), move |_, _| {
            let Some(win) = weak.upgrade() else { return };
            let change = Change::Ledger.on(ids.iter().copied());
            match win.app().mutate_with_undo(change, |db| db.remove_transactions(&ids)) {
                Some(Ok((removed, token))) => {
                    let n = u32::try_from(removed).unwrap_or(u32::MAX);
                    let message = ngettext("{n} transaction deleted", "{n} transactions deleted", n)
                        .replace("{n}", &removed.to_string());
                    win.show_undo_toast(&message, token);
                }
                Some(Err(error)) => win.show_toast(&money_error_message(error)),
                None => {}
            }
        });
        dialog.present(Some(self));
    }

    /// Explains why a change was refused (the database is then unchanged).
    fn report_refusal<T>(&self, result: Option<Result<T, MoneyError>>) {
        if let Some(Err(error)) = result {
            self.show_toast(&money_error_message(error));
        }
    }

    /// Tells what fetching statements of all accounts brought, with a
    /// button to show them if there are new ones.
    fn show_fetched_statements(&self, fetched: &crate::statements_view::Fetched) {
        if fetched.stored == 0 {
            self.show_toast(&fetched.message);
            return;
        }
        let toast = plain_text::toast_builder().title(fetched.message.as_str()).button_label(gettext("_Show")).build();
        let weak = self.downgrade();
        toast.connect_button_clicked(move |_| {
            if let Some(win) = weak.upgrade() {
                crate::statements_view::present(&win, accounts::AccountFilter::All);
            }
        });
        self.add_toast(toast);
    }

    pub(crate) fn show_toast(&self, message: &str) {
        let toast = plain_text::toast(message);
        self.add_toast(toast);
    }

    pub(crate) fn add_toast(&self, toast: adw::Toast) {
        self.imp().toast_overlay.add_toast(toast);
    }

    /// Says until dismissed that an automatic lock was refused (the user
    /// may have been away); see `KontofuxApplication::request_lock`.
    pub(crate) fn show_lock_refused(&self) {
        self.imp().lock_refused_banner.set_revealed(true);
    }

    /// Shows `message` with an "Undo" button for the change `token` names.
    pub(crate) fn show_undo_toast(&self, message: &str, token: UndoToken) {
        let toast = self.undo_toast(message, token);
        self.imp().toast_overlay.add_toast(toast);
    }

    /// A toast showing `message` with an "Undo" button for the change
    /// `token` names, for any toast overlay (e.g. a dialog's).
    pub(crate) fn undo_toast(&self, message: &str, token: UndoToken) -> adw::Toast {
        let toast = plain_text::toast_builder().title(message).button_label(gettext("_Undo")).build();
        let weak = self.downgrade();
        toast.connect_button_clicked(move |_| {
            let Some(win) = weak.upgrade() else {
                return;
            };
            match win.app().undo(token) {
                UndoOutcome::Restored | UndoOutcome::Gone => {}
                UndoOutcome::Outdated => {
                    win.show_toast(&gettext("Can't undo: other changes were made since"));
                }
            }
        });
        let weak = self.downgrade();
        toast.connect_dismissed(move |_| {
            if let Some(win) = weak.upgrade() {
                win.app().forget_undo(token);
            }
        });
        toast
    }

    /// Opens the "Edit Group" (rename) dialog pre-filled with the group's
    /// current name.
    fn open_edit_group_dialog(&self, id: u64, current_name: String) {
        let dialog = KontofuxEditGroupDialog::new(&current_name);
        let weak_win = self.downgrade();
        dialog.connect_save(move |new_name| match weak_win.upgrade() {
            Some(win) => win.rename_group(id, &new_name),
            None => Ok(()),
        });
        dialog.present(Some(self));
    }

    /// Renames the group; the error message for the dialog if the name is
    /// refused.
    fn rename_group(&self, id: u64, new_name: &str) -> Result<(), String> {
        match self.app().try_mutate(Change::Ledger, |db| db.rename_group(id, new_name)) {
            Some(Ok(())) => Ok(()),
            Some(Err(GroupNameError::Taken)) => Err(gettext("A group with this name already exists.")),
            Some(Err(GroupNameError::Empty)) => Err(gettext("Please enter a group name.")),
            // The group or the session is gone: nothing left to rename.
            Some(Err(GroupNameError::UnknownGroup)) | None => Ok(()),
        }
    }

    /// Asks before deleting an account, naming everything that goes with
    /// it; a toast then offers to undo it.
    fn confirm_delete_account(&self, id: u64, name: String) {
        let deletion = {
            let app = self.app();
            let session = app.session();
            let Some(deletion) = session.as_ref().and_then(|session| session.database.account_deletion(id)) else {
                return;
            };
            deletion
        };
        let dialog =
            adw::AlertDialog::new(Some(&gettext("Delete Account?")), Some(&account_deletion_text(&name, &deletion)));
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("delete", &gettext("_Delete"));
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");

        let weak_win = self.downgrade();
        dialog.connect_response(Some("delete"), move |_, _| {
            let Some(win) = weak_win.upgrade() else {
                return;
            };
            let deleted =
                win.app().mutate_with_undo(Change::Ledger, |db| if db.remove_account(id) { Ok(()) } else { Err(()) });
            if let Some(Ok(((), token))) = deleted {
                win.show_undo_toast(&gettext("“{name}” deleted").replace("{name}", &name), token);
            }
        });
        dialog.present(Some(self));
    }

    /// Asks before letting the deleted bank and file bookings of an
    /// account come back with the next sync or import.
    fn confirm_forget_dismissed(&self, id: u64, name: String) {
        let count = {
            let app = self.app();
            let session = app.session();
            session.as_ref().and_then(|s| s.database.dismissed_booking_counts().get(&id).copied()).unwrap_or(0)
        };
        if count == 0 {
            return;
        }
        let n = u32::try_from(count).unwrap_or(u32::MAX);
        let body = ngettext(
            "Kontofux keeps {n} transaction you deleted from “{name}” from being imported again from your bank or a statement file. If you allow it again, the next synchronization or import may bring it back.\n\nKontofux remembers up to {max} deleted transactions per account; beyond that, the oldest are forgotten.",
            "Kontofux keeps {n} transactions you deleted from “{name}” from being imported again from your bank or a statement file. If you allow them again, the next synchronization or import may bring them back.\n\nKontofux remembers up to {max} deleted transactions per account; beyond that, the oldest are forgotten.",
            n,
        )
        .replace("{n}", &count.to_string())
        .replace("{name}", &name)
        .replace("{max}", &kontofux_core::MAX_DISMISSED_PER_ACCOUNT.to_string());
        let dialog = adw::AlertDialog::new(Some(&gettext("Allow Deleted Transactions Again?")), Some(&body));
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("allow", &gettext("_Allow Again"));
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let weak_win = self.downgrade();
        dialog.connect_response(Some("allow"), move |_, _| {
            if let Some(win) = weak_win.upgrade() {
                win.app().mutate(Change::Sidebar, |db| db.forget_dismissed_bookings(id));
            }
        });
        dialog.present(Some(self));
    }

    /// Shows or hides the "changes could not be saved" banner, with the
    /// cause in its title.
    pub(crate) fn set_save_failure(&self, failure: Option<SaveFailure>) {
        let banner = &self.imp().save_error_banner;
        if let Some(failure) = failure {
            banner.set_title(&failure.message());
        } else {
            // Saved after all: nothing keeps the database from locking.
            self.imp().lock_refused_banner.set_revealed(false);
        }
        banner.set_revealed(failure.is_some());
    }

    /// Decides a close request (see `kontofux_app::lifecycle`); `true` lets the
    /// window close.
    fn handle_close_request(&self) -> bool {
        let imp = self.imp();
        let Some(app) = self.application().and_downcast::<KontofuxApplication>() else {
            return true;
        };
        // Changes waiting for their save are saved now, not after a delay;
        // the close then waits for that save like for any running one.
        app.saver().hurry(&app);
        let service = app.bank_service();
        let state = CloseState {
            pending: imp.pending_close.get(),
            discard_unsaved: imp.discard_unsaved.get(),
            bank_question_open: imp.bank_close_question_open.get(),
            bank_busy: service.is_busy(),
            bank_stops_silently: service.can_stop_silently(),
            save_busy: app.saver().is_busy(),
            unsaved_changes: app.saver().has_unsaved_changes(),
            dialog_visible: self.visible_dialog().is_some(),
        };
        match close_decision(state) {
            CloseAction::Close => return true,
            CloseAction::StopBankOperation => {
                imp.pending_close.set(PendingClose::BankOperation);
                service.cancel();
            }
            CloseAction::AskToCancelBankOperation => self.confirm_cancel_bank_operation(),
            CloseAction::WaitForSave => imp.pending_close.set(PendingClose::Save),
            CloseAction::AskAboutUnsavedChanges => self.confirm_close_with_unsaved_changes(),
            CloseAction::Refuse => {}
        }
        false
    }

    /// Completes a close that was postponed for a bank operation.
    pub(crate) fn close_if_waiting_for_bank_operation(&self) {
        let imp = self.imp();
        if imp.pending_close.get() == PendingClose::BankOperation {
            imp.pending_close.set(PendingClose::Nothing);
            self.close();
        }
    }

    fn confirm_cancel_bank_operation(&self) {
        let body = if self.app().bank_service().is_sending_order() {
            gettext(
                "Kontofux is still sending an order to your bank, which may already have received it. If you close Kontofux now, it can't tell whether the order will be carried out: check your account before you send it again.",
            )
        } else {
            gettext(
                "Kontofux is still communicating with your bank. If you close it now, the operation is cancelled and may remain incomplete.",
            )
        };
        let dialog = adw::AlertDialog::new(Some(&gettext("Cancel the Bank Operation?")), Some(&body));
        dialog.add_response("keep", &gettext("_Keep Running"));
        dialog.add_response("cancel-operation", &gettext("_Cancel Operation and Close"));
        dialog.set_response_appearance("cancel-operation", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("keep"));
        dialog.set_close_response("keep");
        self.imp().bank_close_question_open.set(true);

        let weak_win = self.downgrade();
        dialog.connect_response(None, move |_, response| {
            let Some(win) = weak_win.upgrade() else {
                return;
            };
            win.imp().bank_close_question_open.set(false);
            if response == "cancel-operation" {
                let app = win.app();
                if app.bank_service().is_busy() {
                    win.imp().pending_close.set(PendingClose::BankOperation);
                    app.bank_service().cancel();
                } else {
                    win.close();
                }
            }
        });
        // The operation's progress, due later, must not cover the question.
        self.app().bank_service().keep_progress_below(&dialog);
        dialog.present(Some(self));
    }

    /// Completes a close that was postponed for a running save, or — if
    /// that save failed — asks the user what to do instead of silently
    /// losing the changes.
    pub(crate) fn close_if_waiting_for_save(&self, save_succeeded: bool) {
        let imp = self.imp();
        if imp.pending_close.get() != PendingClose::Save {
            return;
        }
        imp.pending_close.set(PendingClose::Nothing);
        match close_after_save(save_succeeded, self.visible_dialog().is_some()) {
            CloseAction::Close => self.close(),
            CloseAction::AskAboutUnsavedChanges => self.confirm_close_with_unsaved_changes(),
            _ => {}
        }
    }

    fn confirm_close_with_unsaved_changes(&self) {
        let cause = self.app().saver().failure().unwrap_or(SaveFailure::Other).message();
        let body =
            gettext("{cause}. If you close Kontofux now, your latest changes will be lost.").replace("{cause}", &cause);
        let dialog = adw::AlertDialog::new(Some(&gettext("Unsaved Changes")), Some(&body));
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("discard", &gettext("Close _Without Saving"));
        dialog.add_response("retry", &gettext("_Try Again"));
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dialog.set_response_appearance("retry", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("retry"));
        dialog.set_close_response("cancel");

        let weak_win = self.downgrade();
        dialog.connect_response(None, move |_, response| {
            let Some(win) = weak_win.upgrade() else {
                return;
            };
            match response {
                "retry" => {
                    win.imp().pending_close.set(PendingClose::Save);
                    let app = win.app();
                    app.saver().retry(&app);
                }
                "discard" => {
                    win.imp().discard_unsaved.set(true);
                    win.close();
                }
                _ => {}
            }
        });
        dialog.present(Some(self));
    }
}

/// The body of the "Delete Account?" question: what goes with the account.
fn account_deletion_text(name: &str, deletion: &kontofux_core::AccountDeletion) -> String {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    let mut parts = Vec::new();
    if deletion.transactions > 0 {
        parts.push(
            ngettext("{n} transaction", "{n} transactions", count(deletion.transactions))
                .replace("{n}", &deletion.transactions.to_string()),
        );
    }
    if deletion.documents > 0 {
        parts.push(
            ngettext(
                "{n} stored document, such as a bank statement",
                "{n} stored documents, such as bank statements",
                count(deletion.documents),
            )
            .replace("{n}", &deletion.documents.to_string()),
        );
    }
    if deletion.linked {
        parts.push(gettext("its link to the bank account"));
    }
    if deletion.payment_orders > 0 {
        parts.push(
            ngettext("{n} payment order", "{n} payment orders", count(deletion.payment_orders))
                .replace("{n}", &deletion.payment_orders.to_string()),
        );
    }
    if deletion.security_entries > 0 {
        parts.push(
            ngettext(
                "{n} purchase, sale, transfer or split of securities",
                "{n} purchases, sales, transfers and splits of securities",
                count(deletion.security_entries),
            )
            .replace("{n}", &deletion.security_entries.to_string()),
        );
    }
    if deletion.depot_snapshots > 0 {
        parts.push(
            ngettext(
                "{n} record of its holdings and prices",
                "{n} records of its holdings and prices",
                count(deletion.depot_snapshots),
            )
            .replace("{n}", &deletion.depot_snapshots.to_string()),
        );
    }
    if parts.is_empty() {
        return gettext("“{name}” will be deleted. You can undo this right afterwards.").replace("{name}", name);
    }
    let list: String = parts.iter().map(|part| format!("\n• {part}")).collect();
    // Translators: {list} is a bulleted list, one item per line, e.g.
    // "• 4213 transactions".
    gettext("“{name}” will be deleted together with:{list}\n\nYou can undo this right afterwards.")
        .replace("{name}", name)
        .replace("{list}", &list)
}

/// Copies every field on `draft` beyond name/type/balance/group (which
/// `add_account`/`move_account_to_group` already handle) onto the account
/// with `id`. Shared by both the create and edit flows: a freshly created
/// account starts with these all `None`/default, so overwriting them
/// unconditionally is correct in both cases.
fn apply_account_draft_extras(db: &mut kontofux_core::Database, id: u64, draft: &AccountDraft, keeps_value: bool) {
    let Some(account) = db.account_mut(id) else {
        return;
    };
    if !keeps_value {
        account.available_balance =
            draft.available_balance.filter(|_| account.account_type != kontofux_core::AccountType::Depot);
        account.balance_date = draft.balance_date;
    }
    account.owner = draft.owner.clone();
    account.iban = draft.iban.clone();
    account.bic = draft.bic.clone();
    account.account_number = draft.account_number.clone();
    account.bank_code = draft.bank_code.clone();
    account.comment = draft.comment.clone();
}

/// Sets the reference account the dialog chose, for a type that has one.
fn apply_reference_account(db: &mut kontofux_core::Database, id: u64, draft: &AccountDraft) {
    if !kontofux_app::account_dialog::has_reference(draft.account_type) {
        return;
    }
    if let Err(error) = db.set_reference_account(id, draft.reference_account) {
        // The choices were valid when the dialog opened; one may have
        // changed since.
        log::warn!("The reference account was not set: {error}");
    }
}

/// The accounts the account dialog offers as reference accounts.
fn reference_candidates(database: &kontofux_core::Database) -> Vec<ReferenceCandidate> {
    database
        .account_groups
        .iter()
        .flat_map(|group| {
            group.accounts.iter().map(|account| ReferenceCandidate {
                id: account.id,
                label: format!("{} ({})", account.name, group.name),
                account_type: account.account_type,
            })
        })
        .collect()
}

/// Why an account's type wasn't changed.
fn account_type_error_text(error: kontofux_core::depot::AccountTypeError) -> String {
    use kontofux_core::depot::AccountTypeError;
    match error {
        AccountTypeError::UnknownAccount => gettext("This account no longer exists."),
        AccountTypeError::HasTransactions => {
            gettext("The type wasn’t changed: only an account without transactions can become a securities account.")
        }
        AccountTypeError::HasEntries => {
            gettext("The type wasn’t changed: a securities account with entries keeps its type.")
        }
    }
}

/// Every account across every group — the account picker every
/// transaction dialog offers.
fn account_options(database: &kontofux_core::Database) -> Vec<AccountChoice> {
    database
        .account_groups
        .iter()
        .flat_map(|group| {
            group.accounts.iter().map(|account| AccountChoice {
                id: account.id,
                label: format!("{} ({})", account.name, group.name),
                currency: account.currency(),
            })
        })
        .collect()
}

/// Overwrites the fields a transaction dialog edits on `base` — a fresh
/// `Transaction::default()` for a new one, the stored transaction for an
/// edit, so fields the dialog doesn't show survive. `id`/`account_id` are
/// assigned by `Database::add_transaction`/`update_transaction`.
fn apply_transaction_draft(base: kontofux_core::Transaction, draft: &TransactionDraft) -> kontofux_core::Transaction {
    kontofux_core::Transaction {
        status: base.status.with_booked(draft.booked),
        counterparty: draft.counterparty.clone(),
        purpose: draft.purpose.clone(),
        amount: draft.amount,
        booking_date: draft.booking_date,
        value_date: draft.value_date,
        checkmark: draft.checkmark,
        category_id: draft.category_id,
        comment: draft.comment.clone(),
        ..base
    }
}

/// Why a change to the database was refused.
fn money_error_message(error: MoneyError) -> String {
    match error {
        MoneyError::Overflow => gettext("This amount is too large."),
        MoneyError::CurrencyMismatch { .. } => gettext("Amounts in different currencies can’t be combined."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_core::{AccountDeletion, Money};

    #[test]
    fn apply_transaction_draft_keeps_fields_the_dialog_does_not_edit() {
        let mut extras = kontofux_core::BankExtras::builder();
        extras.text(kontofux_core::extras::keys::ULTIMATE_PARTY, "Shop");
        let extras = extras.build();
        let existing = kontofux_core::Transaction {
            id: 7,
            extras: extras.clone(),
            mandate_reference: Some("MNDT".to_string()),
            provenance: kontofux_core::TransactionProvenance {
                bank_ref: Some("ASR-1".to_string()),
                ..Default::default()
            },
            ..kontofux_core::Transaction::default()
        };
        let draft = TransactionDraft {
            account_id: 1,
            booking_date: kontofux_core::Date::new(2026, 5, 1).unwrap(),
            value_date: None,
            counterparty: "New".to_string(),
            purpose: "Edited".to_string(),
            amount: Money::from_minor(-500, kontofux_core::Currency::EUR),
            category_id: None,
            comment: None,
            booked: true,
            checkmark: true,
        };

        let edited = apply_transaction_draft(existing, &draft);

        assert_eq!(edited.counterparty, "New");
        assert_eq!(edited.amount, draft.amount);
        assert_eq!(edited.mandate_reference.as_deref(), Some("MNDT"));
        assert_eq!(edited.extras, extras);
        assert_eq!(edited.provenance.bank_ref.as_deref(), Some("ASR-1"));
    }

    #[test]
    fn apply_transaction_draft_keeps_a_future_entry_future_until_it_is_booked() {
        let future = kontofux_core::Transaction {
            status: kontofux_core::BookingStatus::Future,
            ..kontofux_core::Transaction::default()
        };
        let draft = |booked| TransactionDraft {
            account_id: 1,
            booking_date: kontofux_core::Date::new(2026, 5, 1).unwrap(),
            value_date: None,
            counterparty: "Insurance".to_string(),
            purpose: String::new(),
            amount: Money::from_minor(-500, kontofux_core::Currency::EUR),
            category_id: None,
            comment: None,
            booked,
            checkmark: false,
        };

        assert_eq!(apply_transaction_draft(future.clone(), &draft(false)).status, kontofux_core::BookingStatus::Future);
        assert_eq!(apply_transaction_draft(future, &draft(true)).status, kontofux_core::BookingStatus::Booked);
    }

    #[test]
    fn deleting_an_account_names_what_goes_with_it() {
        let everything = AccountDeletion {
            transactions: 4213,
            documents: 36,
            linked: true,
            payment_orders: 1,
            security_entries: 1,
            depot_snapshots: 52,
        };

        let text = account_deletion_text("Giro", &everything);

        assert!(text.starts_with("“Giro” will be deleted together with:"), "{text}");
        for part in [
            "• 4213 transactions",
            "• 36 stored documents",
            "• its link to the bank account",
            "• 1 payment order",
            "• 1 purchase, sale, transfer or split of securities",
            "• 52 records of its holdings and prices",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
        assert_eq!(
            account_deletion_text("Cash", &AccountDeletion::default()),
            "“Cash” will be deleted. You can undo this right afterwards."
        );
    }
}
