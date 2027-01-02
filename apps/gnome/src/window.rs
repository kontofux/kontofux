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
// (`crate::transactions`), the Holdings tab (`crate::holdings_view`), the
// Reports tab (`crate::reports`) and the Statements tab
// (`crate::statements_view`). This file
// wires them together: actions, the dialogs that change accounts, groups
// and transactions, how a change is shown, and closing.
//
// Every change goes through `kontofux_app::application::App::mutate` (or
// its variants), which saves it and tells the application's observer, which
// calls `database_changed` on every window;
// a window then refreshes only the views the change touched (see
// `kontofux_app::change`).
// How its account and transaction commands change the data, and their
// texts, are `kontofux_app::window`.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_banking_app::sync::SyncScope;
use kontofux_core::{AccountDeletion, BackupReason, MoneyError};

use crate::account_dialog::KontofuxAccountDialog;
use crate::accounts;
use crate::application::{KontofuxApplication, LockTrigger, UndoOutcome, UndoToken};
use crate::depot_overview::DepotOverview;
use crate::edit_group_dialog::KontofuxEditGroupDialog;
use crate::holdings_view::{DetailData, HoldingsView};
use crate::plain_text;
use crate::reports_view::{DrillDown, KontofuxReportsView};
use crate::statements_view::StatementsView;
use crate::transaction_dialog::KontofuxTransactionDialog;
use crate::transactions::{self, BatchEdit, TransactionsCallbacks, TransactionsView};
use crate::transfer_shortcut;
use kontofux_app::account_dialog::{next_debit, type_change_warning, AccountDraft, AccountFacts, NextDebit};
use kontofux_app::account_groups::{group_name_error_text, GroupDraft};
use kontofux_app::accounts::AccountFilter;
use kontofux_app::add_button::{requested_sender, AddOptions};
use kontofux_app::bank_facts::bank_facts;
use kontofux_app::change::{Change, Changed, Touched, Views};
use kontofux_app::depot_edit;
use kontofux_app::depot_rows::{self, ScopeContent};
use kontofux_app::lifecycle::{close_after_save, close_decision, CloseAction, CloseState, PendingClose};
use kontofux_app::row_list::Pending;
use kontofux_app::saver::{keep_my_version_question, SaveFailure, SaveRemedy};
use kontofux_app::sidebar_moves::{drop_at, step_move, Direction, Moved, SidebarItem, SidebarMove};
use kontofux_app::statement_export::Exported;
use kontofux_app::transaction_details::{transaction_details, DetailsContext, OtherSide, TransactionDetails};
use kontofux_app::transaction_rows::transfer_of;
use kontofux_app::window::{
    account_deletion_text, account_options, account_type_error_text, apply_account_draft_extras, apply_card_payment,
    apply_reference_account, apply_transaction_draft, money_error_message, reference_candidates,
};

/// The least width, in scaled pixels, of a window whose header has room for
/// the view switcher with `pages` pages and their names in full (German ones
/// are long).
fn least_header_switcher_width(pages: usize) -> f64 {
    200.0 + 172.0 * pages as f64
}

/// The condition of the breakpoint that moves the view switcher with `pages`
/// pages from the header to the bottom.
fn switcher_condition(pages: usize) -> adw::BreakpointCondition {
    let width = least_header_switcher_width(pages);
    adw::BreakpointCondition::new_length(adw::BreakpointConditionLengthType::MaxWidth, width, adw::LengthUnit::Sp)
}

/// Window actions that need the unlocked database.
const SESSION_ACTIONS: &[&str] = &[
    "import-statements",
    "import-history",
    "bank-connections",
    "add-bank-connection",
    "synchronize",
    "new-transfer",
    "payment-orders",
    "address-book",
    "change-password",
    "save-copy",
    "lock",
    "find",
    "add-account",
    "add-group",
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
        pub recover_status_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub recover_error_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub recover_restore_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub recover_start_over_button: TemplateChild<gtk::Button>,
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
        pub switcher_breakpoint: TemplateChild<adw::Breakpoint>,
        #[template_child]
        pub cards_breakpoint: TemplateChild<adw::Breakpoint>,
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
        pub account_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub drop_line: TemplateChild<gtk::Box>,
        #[template_child]
        pub overview_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub overview_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub summary_cards: TemplateChild<gtk::Box>,
        #[template_child]
        pub overview_attention: TemplateChild<gtk::Box>,
        #[template_child]
        pub overview_lists: TemplateChild<gtk::Box>,
        #[template_child]
        pub chart_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub chart_empty_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub chart_notes_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub holdings_box: TemplateChild<gtk::Box>,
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
        #[template_child]
        pub statements_box: TemplateChild<gtk::Box>,

        /// What the account sidebar is currently scoped to — drives both
        /// the Overview summary/chart and the Transactions tab.
        pub(crate) selected_filter: Cell<AccountFilter>,

        /// The account sidebar's rows, updated in place where they can be.
        pub(crate) sidebar_rows: RefCell<accounts::SidebarRows>,

        /// True while `refresh_sidebar` updates the account sidebar, so
        /// the selections that removing and restoring rows emit don't each
        /// refresh the view.
        pub(crate) rebuilding_sidebar: Cell<bool>,

        /// The toast of the last move in the account list, which the next
        /// one's replaces.
        pub(crate) move_toast: RefCell<glib::WeakRef<adw::Toast>>,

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
        /// The balances per day of the Transactions tab are of an earlier
        /// state or selection.
        pub(crate) day_balances_dirty: Cell<bool>,
        /// Whether that update should scroll to the top (a different
        /// account selection).
        pub(crate) transactions_scroll_to_top: Cell<bool>,
        /// Whether the Reports tab must catch up before it is next shown.
        pub(crate) reports_dirty: Cell<bool>,
        /// What the selection holds: decides the pages and the Overview's
        /// cards (see `kontofux_app::depot_rows::Pages`).
        pub(crate) scope_content: RefCell<ScopeContent>,
        /// The Holdings tab's content (one securities account), built once.
        pub(crate) holdings_view: OnceCell<Rc<HoldingsView>>,
        /// Whether the Holdings tab must catch up before it is next shown.
        pub(crate) holdings_dirty: Cell<bool>,
        /// The Statements tab's content, built once.
        pub(crate) statements_view: OnceCell<StatementsView>,
        /// Whether the Statements tab must catch up before it is next shown.
        pub(crate) statements_dirty: Cell<bool>,
        /// The Overview's cards of one securities account, built once.
        pub(crate) depot_overview: OnceCell<DepotOverview>,
        pub(crate) overview_cards: OnceCell<crate::overview::OverviewCards>,
        /// Which answer of the analysis the Overview may show.
        pub(crate) overview_gate: RefCell<kontofux_app::overview::AnswerGate<crate::overview::AnswerKey>>,
        pub(crate) overview_cache: RefCell<Option<crate::overview::OverviewCache>>,
        /// The Reports figure whose transactions the Transactions tab shows
        /// alone, if any.
        pub(crate) drill_down: RefCell<Option<DrillDown>>,
        /// The open "Categorise Transactions" dialog, refreshed with each
        /// new analysis.
        pub(crate) categorise: RefCell<std::rc::Weak<crate::categorise_dialog::Categorise>>,
        /// The open "Transfers Between Your Accounts" dialog, refreshed
        /// with each new analysis.
        pub(crate) transfers: RefCell<std::rc::Weak<crate::transfers_dialog::Transfers>>,
        /// The open "Edit Account" dialog, whose next debit is told anew
        /// with each new analysis.
        pub(crate) edited_account: glib::WeakRef<KontofuxAccountDialog>,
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
            crate::unfocus::install(&*obj);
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
            obj.connect_current_breakpoint_notify(|win| win.update_adaptive_chrome());
            self.overview_dirty.set(true);
            self.day_balances_dirty.set(true);
            let view = obj.build_transactions_view();
            self.transactions_box.append(view.widget());
            let _ = self.transactions_view.set(view);
            self.holdings_dirty.set(true);
            let holdings = obj.build_holdings_view();
            self.holdings_box.append(holdings.widget());
            let _ = self.holdings_view.set(holdings);
            self.statements_dirty.set(true);
            let statements = obj.build_statements_view();
            self.statements_box.append(statements.widget());
            let _ = self.statements_view.set(statements);
            let depot_overview = DepotOverview::new();
            self.overview_box.insert_child_after(&depot_overview.cards, Some(&*self.summary_cards));
            self.overview_box.append(&depot_overview.distribution);
            let _ = self.depot_overview.set(depot_overview);
            let _ = self.overview_cards.set(obj.build_overview_cards());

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

            let win = obj.downgrade();
            accounts::connect_move_keys(&self.account_list, move |item, direction| {
                win.upgrade().is_some_and(|win| win.step_sidebar_item(item, direction))
            });
            let (win, dropping) = (obj.downgrade(), obj.downgrade());
            // The list's parent is the overlay with the drop line, not the
            // viewport, which would give it its scrolling by itself (for
            // keeping the focused row in view, and scrolling while dragging).
            if let Some(scrolled) = self.account_list.ancestor(gtk::ScrolledWindow::static_type()) {
                let scrolled = scrolled.downcast::<gtk::ScrolledWindow>().expect("its type");
                self.account_list.set_adjustment(Some(&scrolled.vadjustment()));
            }
            crate::sidebar_drag::connect(
                &self.account_list,
                &*self.drop_line,
                move |item, rows, y| {
                    // Nothing while locked: there are no rows either.
                    let app = win.upgrade()?.app();
                    app.core().with_database(|db| drop_at(&db.account_groups, item, rows, y))?
                },
                move |change| {
                    if let Some(win) = dropping.upgrade() {
                        win.move_in_sidebar(change);
                    }
                },
            );

            // A tab catches up once it is shown.
            let win = obj.downgrade();
            self.view_stack.connect_visible_child_name_notify(move |_| {
                if let Some(win) = win.upgrade() {
                    win.update_overview_if_needed();
                    win.update_transactions_if_needed();
                    win.update_holdings_if_needed();
                    win.update_reports_if_needed();
                    win.update_statements_if_needed();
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
                win.set_save_failure(app.core().save_failure());
            });

            self.lock_refused_banner.connect_button_clicked(|banner| banner.set_revealed(false));
            let win = obj.downgrade();
            self.save_error_banner.connect_button_clicked(move |_| {
                let Some(win) = win.upgrade() else { return };
                let app = win.app();
                match app.core().save_failure().map(SaveFailure::remedy) {
                    Some(SaveRemedy::KeepMyVersion) => {
                        let weak = win.downgrade();
                        crate::widgets::ask(&win, &keep_my_version_question(), move || {
                            if let Some(win) = weak.upgrade() {
                                win.keep_my_version();
                            }
                        });
                    }
                    Some(SaveRemedy::TryAgain) | None => app.core().retry_save(),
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
        let window: Self = glib::Object::builder().property("application", application).build();
        // Needs the application, which isn't set yet while the window is
        // constructed.
        window.show_first_page();
        window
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
        let import_history_action = gio::ActionEntry::builder("import-history")
            .activate(move |win: &Self, _, _| crate::import_history::present(win))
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
        let new_transfer_action = gio::ActionEntry::builder("new-transfer")
            .activate(move |win: &Self, _, _| win.present_transfer_from_selection())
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
        let save_copy_action = gio::ActionEntry::builder("save-copy")
            .activate(move |win: &Self, _, _| crate::save_copy::present(win))
            .build();
        let lock_action = gio::ActionEntry::builder("lock")
            .activate(move |win: &Self, _, _| win.app().core().request_lock(LockTrigger::User))
            .build();
        let add_account_action = gio::ActionEntry::builder("add-account")
            .activate(move |win: &Self, _, _| win.open_add_account_dialog())
            .build();
        let add_group_action = gio::ActionEntry::builder("add-group")
            .activate(move |win: &Self, _, _| win.open_add_group_dialog())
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
            import_history_action,
            bank_connections_action,
            add_bank_connection_action,
            synchronize_action,
            new_transfer_action,
            new_transfer_from_action,
            transfer_to_action,
            payment_orders_action,
            address_book_action,
            change_password_action,
            save_copy_action,
            lock_action,
            find_action,
            add_account_action,
            add_group_action,
        ]);
    }

    /// Shows the view switcher in the header or, where a breakpoint says
    /// that it has no room there, at the bottom, only with the views; and
    /// the sidebar button where the sidebar is collapsed, on the main page
    /// whatever it shows (its groups stay when no account is left).
    pub(crate) fn update_adaptive_chrome(&self) {
        let imp = self.imp();
        let main = imp.stack.visible_child_name().as_deref() == Some("main");
        let views = main && imp.content_stack.visible_child_name().as_deref() == Some("views");
        // The switcher's own breakpoint, or the one of a narrow window.
        let at_the_bottom =
            self.current_breakpoint().is_some_and(|breakpoint| breakpoint != *self.imp().cards_breakpoint);
        imp.view_switcher.set_visible(views && !at_the_bottom);
        imp.switcher_bar.set_reveal(views && at_the_bottom);
        imp.sidebar_button.set_visible(main && imp.split_view.is_collapsed());
    }

    /// Has the view switcher move to the bottom of the window where the
    /// header has no room for its `pages` pages.
    pub(crate) fn set_switcher_pages(&self, pages: usize) {
        self.imp().switcher_breakpoint.set_condition(Some(&switcher_condition(pages)));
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
                // Also confirms a possible duplicate (see
                // `Database::set_transactions_reviewed`).
                let ids = HashSet::from([id]);
                let Some(change) = win.app().with_database(|db| Change::of_review(db, &ids, reviewed)) else { return };
                win.app().core().mutate(change.on([id]), |db| {
                    db.set_transactions_reviewed(&ids, reviewed);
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
        let on_suggestion_answered = Box::new(move |id, belongs| {
            if let Some(win) = weak.upgrade() {
                win.answer_suggestion(id, belongs);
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
        let on_return_debit_requested = Box::new(move |id| {
            if let Some(win) = weak.upgrade() {
                crate::returnable_debits_view::present_for_transaction(&win, id);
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
            on_suggestion_answered,
            on_transfer_changed,
            on_depot_record_requested,
            on_return_debit_requested,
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
            self.imp().day_balances_dirty.set(true);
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
        if views.statements {
            self.imp().statements_dirty.set(true);
            self.update_statements_if_needed();
        }
    }

    /// The sidebar's selection changed: the overview and the transactions
    /// show the new scope, the list from its top.
    fn refresh_selection(&self) {
        let imp = self.imp();
        self.update_add_button();
        self.refresh_overview();
        imp.day_balances_dirty.set(true);
        imp.transactions_pending.replace(Pending::reload());
        imp.transactions_scroll_to_top.set(true);
        self.apply_drill_down();
        self.update_transactions_if_needed();
        imp.holdings_dirty.set(true);
        self.update_holdings_if_needed();
        imp.reports_dirty.set(true);
        self.update_reports_if_needed();
        imp.statements_dirty.set(true);
        self.update_statements_if_needed();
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

        let marks = kontofux_app::accounts::AccountMarks {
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
        let totals = kontofux_app::accounts::group_totals(database, app.settings());
        let data = accounts::SidebarData {
            groups: &database.account_groups,
            totals: &totals,
            settings: app.settings(),
            marks: &marks,
        };
        // Removing and restoring rows emits `row-selected`; ignored here.
        imp.rebuilding_sidebar.set(true);
        let resolved =
            imp.sidebar_rows.borrow_mut().update(&imp.account_list, &data, previous, || self.sidebar_callbacks());
        imp.rebuilding_sidebar.set(false);
        imp.selected_filter.set(resolved);
        drop(session_ref);
        self.update_add_button();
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
        let on_delete = on(self, |win, (id, name)| win.confirm_delete_account(id, name, None));
        let on_group_total = on(self, |win, (id, show)| win.app().core().set_group_show_total(id, show));
        let on_step = on(self, |win, (item, direction)| {
            win.step_sidebar_item(item, direction);
        });
        let on_forget = on(self, |win, (id, name)| win.confirm_forget_dismissed(id, name));
        accounts::AccountsCallbacks {
            on_delete_requested: Box::new(move |id, name| on_delete((id, name))),
            on_edit_requested: on(self, |win, id| win.open_edit_account_dialog(id)),
            on_edit_group_requested: on(self, |win, id| win.open_edit_group_dialog(id)),
            on_group_total_toggled: Box::new(move |id, show| on_group_total((id, show))),
            on_delete_group_requested: on(self, |win, id| win.delete_group(id)),
            on_step_requested: Box::new(move |item, direction| on_step((item, direction))),
            on_move_requested: on(self, |win, change| {
                win.move_in_sidebar(change);
            }),
            on_move_to_new_group_requested: on(self, |win, id| win.open_move_to_new_group_dialog(id)),
            on_sync_requested: on(self, |win, id| win.synchronize(SyncScope::Account(id))),
            on_statements_requested: on(self, |win, id| win.show_statements(AccountFilter::Account(id))),
            on_transfer_requested: on(self, |win, id| crate::payment_dialog::present_transfer(win, Some(id), None)),
            transfer_targets: self.transfer_targets(),
            on_standing_orders_requested: on(self, crate::standing_orders_view::present),
            on_scheduled_transfers_requested: on(self, crate::scheduled_transfers_view::present),
            on_returnable_debits_requested: on(self, crate::returnable_debits_view::present),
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

    /// Has the transactions' "+" button offer what fits the selection.
    fn update_add_button(&self) {
        let filter = self.imp().selected_filter.get();
        let options = self.app().with_database(|database| AddOptions::of(database, filter)).unwrap_or_default();
        self.transactions_view().set_add_options(options);
    }

    /// Opens "New Transfer" from the selected account, or the first of the
    /// selection that sends transfers. The form says so if the selected account
    /// doesn't.
    fn present_transfer_from_selection(&self) {
        let filter = self.imp().selected_filter.get();
        let from = self.app().with_database(|database| requested_sender(database, filter)).flatten();
        crate::payment_dialog::present_transfer(self, from, None);
    }

    /// Which account ids `imp.selected_filter`'s current scope covers, for
    /// passing to `Database`'s filtering methods: `None` for "All Accounts"
    /// (no restriction), the account itself for a single-account selection,
    /// or every account belonging to a selected group.
    pub(crate) fn selected_account_ids(&self, database: &kontofux_core::Database) -> Option<Vec<u64>> {
        match self.imp().selected_filter.get() {
            AccountFilter::All => None,
            AccountFilter::Account(id) => Some(vec![id]),
            AccountFilter::Group(id) => Some(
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
            AccountFilter::All => ReportScope::All,
            AccountFilter::Account(id) => ReportScope::Account(id),
            AccountFilter::Group(id) => ReportScope::Group(id),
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
        if imp.day_balances_dirty.take() {
            let balances = database.balances_per_day(account_ids.as_deref(), kontofux_app::dates::today());
            self.transactions_view().set_balances(balances);
        }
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
            let figures = database.depot_position(account_id, security_id).and_then(Result::ok);
            let matched = figures.as_ref().and_then(|figures| figures.quantity_match);
            let can_estimate = database.bank_average_estimate(account_id, security_id).is_some();
            let actions = depot_edit::mismatch_actions(matched, detail.mismatch_warning, can_estimate);
            Some(DetailData {
                name: security.name.clone(),
                detail,
                entries: depot_rows::movement_rows(database, account_id, Some(security_id)),
                history: database.depot_position_history(account_id, security_id, kontofux_core::BalancePeriod::Week),
                kinds: depot_edit::kind_choices(&security.name),
                kind_selected: depot_edit::kind_selection(security),
                actions,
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
        let app = self.app();
        let session_ref = app.session();
        let Some(session) = session_ref.as_ref() else {
            return;
        };
        let database = &session.database;
        // From the database, not the pages' last state: a move in the
        // sidebar (`Change::Sidebar`) reorders the depots without
        // refreshing the Overview.
        let depots = kontofux_app::depot_rows::ScopeContent::of_filter(database, imp.selected_filter.get()).depots;
        if depots.is_empty() {
            return;
        }
        let name = kontofux_app::accounts::selection_name(database, imp.selected_filter.get());
        self.holdings_view().update(database, &depots, &name, app.settings(), kontofux_app::dates::today());
        imp.holdings_dirty.set(false);
    }

    fn statements_view(&self) -> &StatementsView {
        self.imp().statements_view.get().expect("built in constructed")
    }

    /// Brings the Statements tab up to date with the session, if it is
    /// stale and actually visible.
    pub(crate) fn update_statements_if_needed(&self) {
        let imp = self.imp();
        if !imp.statements_dirty.get()
            || imp.view_stack.visible_child_name().as_deref() != Some(depot_rows::STATEMENTS_PAGE)
        {
            return;
        }
        let filter = imp.selected_filter.get();
        if self.app().with_database(|database| self.statements_view().update(database, filter)).is_some() {
            imp.statements_dirty.set(false);
        }
    }

    /// Forgets everything the window shows of the database and shows the
    /// password page (the database is locking). Open dialogs close.
    pub(crate) fn show_locked(&self) {
        let imp = self.imp();
        // Before the search field (it may have the focus) is hidden and the
        // rows go: GTK would move the focus later, on its own (the password
        // page then takes it).
        if let Some(main) = imp.stack.child_by_name("main") {
            crate::widgets::release_focus_within(&main);
        }
        self.close_dialogs();
        imp.toast_overlay.dismiss_all();
        imp.rebuilding_sidebar.set(true);
        imp.sidebar_rows.borrow_mut().clear(&imp.account_list);
        imp.rebuilding_sidebar.set(false);
        imp.selected_filter.set(AccountFilter::All);
        self.transactions_view().clear();
        imp.transactions_pending.replace(Pending::reload());
        imp.day_balances_dirty.set(true);
        imp.overview_dirty.set(true);
        self.holdings_view().clear();
        imp.holdings_dirty.set(true);
        self.depot_overview().clear();
        imp.drill_down.take();
        imp.reports_view.clear();
        imp.reports_dirty.set(true);
        self.statements_view().clear();
        imp.statements_dirty.set(true);
        self.update_period_actions();
        self.clear_overview();
        self.set_save_failure(None);
        self.show_locked_page();
    }

    /// Closes the open dialogs.
    pub(crate) fn close_dialogs(&self) {
        // Each round closes the topmost dialog; bounded in case one
        // refuses to go.
        for _ in 0..32 {
            let Some(dialog) = self.visible_dialog() else {
                break;
            };
            dialog.force_close();
            if self.visible_dialog().as_ref() == Some(&dialog) {
                log::warn!("A dialog did not close when asked to");
                break;
            }
        }
    }

    /// Opens the "New Account" dialog, offering the currently known group
    /// names to pick from; a group selected in the sidebar is preselected.
    fn open_add_account_dialog(&self) {
        let app = self.app();
        let session_ref = app.session();
        let Some(session) = session_ref.as_ref() else {
            return;
        };
        let existing_groups: Vec<String> = session.database.account_groups.iter().map(|g| g.name.clone()).collect();
        let references = reference_candidates(&session.database);
        let selected_group = match self.imp().selected_filter.get() {
            AccountFilter::Group(id) => session.database.account_groups.iter().position(|group| group.id == id),
            AccountFilter::All | AccountFilter::Account(_) => None,
        };
        drop(session_ref);

        let number_format = app.settings().number_format();
        let dialog =
            KontofuxAccountDialog::new_for_create(&existing_groups, selected_group, &references, number_format);
        let weak_win = self.downgrade();
        dialog.connect_submit(move |draft| {
            if let Some(win) = weak_win.upgrade() {
                win.app().core().mutate(Change::Ledger, |db| {
                    let id = db.add_account(&draft.group, draft.name.clone(), draft.account_type, draft.balance);
                    apply_account_draft_extras(db, id, &draft, false);
                    apply_reference_account(db, id, &draft);
                    apply_card_payment(db, id, &draft);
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
            card_payment: account.card_payment(),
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
        self.imp().edited_account.set(Some(&dialog));
        dialog.connect_card_days(move |payer, payment| {
            let app = weak_win.upgrade().map(|win| win.app());
            let known = app.and_then(|app| {
                let stored = app.session().as_ref()?.database.account(id)?.account_type;
                Some((app.analysis()?, app.settings(), stored == kontofux_core::AccountType::CreditCard))
            });
            known.map_or_else(NextDebit::default, |(analysis, settings, is_saved)| {
                next_debit(&analysis, (id, is_saved), payer, payment, kontofux_app::dates::today(), settings)
            })
        });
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
        let refused = self.app().core().mutate(Change::Ledger, |db| {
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
            apply_card_payment(db, id, draft);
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
            AccountFilter::Account(id) => Some(id),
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
                let result = win.app().core().try_mutate(Change::Ledger, |db| {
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
        let automatic = kontofux_app::reports::automatic_category(app.analysis().as_deref(), id)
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
                let result = win.app().core().try_mutate(Change::Ledger.on([id]), |db| {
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
        let result = app.core().mutate_with_undo(Change::Ledger.on([id]), |db| db.remove_transaction(id));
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
                let change = self.app().with_database(|db| Change::of_review(db, &ids, reviewed));
                let change = change.unwrap_or(Change::TransactionMarks).on(ids.iter().copied());
                let result = self.app().core().mutate_with_undo(change, |db| {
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
            match win.app().core().mutate_with_undo(change, |db| db.remove_transactions(&ids)) {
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

    pub(crate) fn show_toast(&self, message: &str) {
        let toast = plain_text::toast(message);
        self.add_toast(toast);
    }

    pub(crate) fn add_toast(&self, toast: adw::Toast) {
        self.imp().toast_overlay.add_toast(toast);
    }

    /// Says until dismissed that an automatic lock was refused (the user
    /// may have been away); see `App::request_lock`.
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
            match win.app().core().undo(token) {
                UndoOutcome::Restored | UndoOutcome::Gone => {}
                UndoOutcome::Outdated => {
                    win.show_toast(&gettext("Can't undo: other changes were made since"));
                }
            }
        });
        let weak = self.downgrade();
        toast.connect_dismissed(move |_| {
            if let Some(win) = weak.upgrade() {
                win.app().core().forget_undo(token);
            }
        });
        toast
    }

    /// Opens the "New Account Group" dialog; the new group comes last and
    /// gets the keyboard focus.
    fn open_add_group_dialog(&self) {
        self.open_new_group_dialog(|win, draft| {
            let added = win.app().core().add_group(draft)?;
            Some(added.map(AccountFilter::Group).map_err(group_name_error_text))
        });
    }

    /// Opens the same dialog for a group the account `id` moves into.
    fn open_move_to_new_group_dialog(&self, id: u64) {
        self.open_new_group_dialog(move |win, draft| {
            let moved = win.app().core().move_to_new_group(id, draft)?;
            Some(moved.map_err(|message| message.body).map(|moved| {
                let row = moved.item.filter();
                win.show_moved(moved);
                row
            }))
        });
    }

    /// Opens the dialog for a new group. `save` gives the row to focus once
    /// the dialog closed, or why the group was refused; `None`: the session
    /// is gone, and the dialog with it.
    fn open_new_group_dialog(
        &self,
        save: impl Fn(&Self, &GroupDraft) -> Option<Result<AccountFilter, String>> + 'static,
    ) {
        let dialog = KontofuxEditGroupDialog::new_for_create();
        let row = Rc::new(Cell::new(None));
        let weak_win = self.downgrade();
        let to_focus = Rc::clone(&row);
        dialog.connect_save(move |draft| {
            let saved = weak_win.upgrade().and_then(|win| save(&win, draft));
            to_focus.set(saved.transpose()?);
            Ok(())
        });
        let weak_win = self.downgrade();
        dialog.connect_closed(move |_| {
            if let (Some(win), Some(filter)) = (weak_win.upgrade(), row.take()) {
                accounts::focus_row_soon(&win.imp().account_list, filter);
            }
        });
        dialog.present(Some(self));
    }

    /// Opens the "Edit Group" dialog filled in with the group's current
    /// name and setting.
    fn open_edit_group_dialog(&self, id: u64) {
        let current = self.app().core().with_database(|db| {
            db.group(id).map(|group| GroupDraft { name: group.name.clone(), show_total: group.show_total })
        });
        let Some(current) = current.flatten() else { return };
        let dialog = KontofuxEditGroupDialog::new_for_edit(&current);
        let weak_win = self.downgrade();
        dialog.connect_save(move |draft| {
            // The session is gone: nothing left to edit.
            let edited = weak_win.upgrade().and_then(|win| win.app().core().edit_group(id, draft));
            edited.unwrap_or(Ok(())).map_err(group_name_error_text)
        });
        dialog.present(Some(self));
    }

    /// Deletes a group without accounts right away; a toast offers to undo
    /// it.
    fn delete_group(&self, id: u64) {
        match self.app().core().delete_empty_group(id) {
            Some(Ok(deleted)) => self.show_undo_toast(&deleted.message, deleted.undo),
            // Its menu offers this only while it is empty.
            Some(Err(error)) => log::warn!("The group was not deleted: {error}"),
            None => {}
        }
    }

    /// Moves `item` one step up or down in the account list; whether there
    /// was a step to make.
    fn step_sidebar_item(&self, item: SidebarItem, direction: Direction) -> bool {
        let step = self.app().core().with_database(|db| step_move(&db.account_groups, item, direction));
        step.flatten().is_some_and(|change| self.move_in_sidebar(change))
    }

    /// Moves an account or a group; whether that changed anything.
    fn move_in_sidebar(&self, change: SidebarMove) -> bool {
        match self.app().core().move_in_sidebar(change) {
            Some(moved) => {
                self.show_moved(moved);
                true
            }
            None => false,
        }
    }

    /// Tells that an account or a group moved: a toast to undo it, in place
    /// of the last move's, and its new place for screen readers. Its row
    /// gets the keyboard focus, so that it can be moved on.
    fn show_moved(&self, moved: Moved) {
        let imp = self.imp();
        let toast = self.undo_toast(&moved.done.message, moved.done.undo);
        if let Some(earlier) = imp.move_toast.replace(toast.downgrade()).upgrade() {
            earlier.dismiss();
        }
        self.add_toast(toast);
        imp.account_list.announce(&moved.announcement, gtk::AccessibleAnnouncementPriority::Medium);
        accounts::focus_row_soon(&imp.account_list, moved.item.filter());
    }

    /// Asks before deleting an account, naming everything that goes with
    /// it; a toast then offers to undo it. If it has statements, the question
    /// offers to export them, and comes back afterwards with what became of
    /// them (`exported`): only its own "Delete" ever deletes the account.
    fn confirm_delete_account(&self, id: u64, name: String, exported: Option<Exported>) {
        let deletion = {
            let app = self.app();
            let session = app.session();
            let Some(deletion) = session.as_ref().and_then(|session| session.database.account_deletion(id)) else {
                return;
            };
            deletion
        };
        let dialog = delete_account_dialog(&name, &deletion, exported.as_ref());
        let (weak_win, account) = (self.downgrade(), name.clone());
        dialog.connect_response(Some("export"), move |_, _| {
            let Some(win) = weak_win.upgrade() else { return };
            let (name, before) = (account.clone(), exported.clone());
            glib::spawn_future_local(async move {
                let exported = crate::statement_export::export(&win, AccountFilter::Account(id)).await;
                // Asked again whatever the export brought, never deleted
                // without that.
                win.confirm_delete_account(id, name, exported.or(before));
            });
        });

        // Opened from the account's row (its menu): the focus would go back
        // to that row, which goes away, so the row now at its place gets it.
        let row = accounts::find_row(&self.imp().account_list, AccountFilter::Account(id));
        let from_row = row.filter(|row| self.focus().is_some_and(|focus| focus.is_ancestor(row)));
        let place = Rc::new(Cell::new(None));
        let weak_win = self.downgrade();
        let deleted_from = Rc::clone(&place);
        dialog.connect_response(Some("delete"), move |_, _| {
            let Some(win) = weak_win.upgrade() else {
                return;
            };
            // Before the deletion takes the row out of the list.
            let index = from_row.as_ref().map(gtk::ListBoxRow::index).filter(|index| *index >= 0);
            let deleted = win.app().core().with_backup(BackupReason::BeforeAccountDeletion, |core| {
                core.mutate_with_undo(Change::Ledger, |db| if db.remove_account(id) { Ok(()) } else { Err(()) })
            });
            if let Some(Ok(((), token))) = deleted {
                deleted_from.set(index);
                win.show_undo_toast(&gettext("“{name}” deleted").replace("{name}", &name), token);
            }
        });
        let weak_win = self.downgrade();
        dialog.connect_closed(move |_| {
            if let (Some(win), Some(index)) = (weak_win.upgrade(), place.take()) {
                accounts::focus_row_at_soon(&win.imp().account_list, index);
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
            "Kontofux keeps {n} transaction you deleted from “{name}” from being imported again from your bank or a statement file. If you allow it again, the next synchronization or import may bring it back; the next synchronization reads the last {days} days again for that.\n\nKontofux remembers up to {max} deleted transactions per account; beyond that, the oldest are forgotten.",
            "Kontofux keeps {n} transactions you deleted from “{name}” from being imported again from your bank or a statement file. If you allow them again, the next synchronization or import may bring them back; the next synchronization reads the last {days} days again for that.\n\nKontofux remembers up to {max} deleted transactions per account; beyond that, the oldest are forgotten.",
            n,
        )
        .replace("{n}", &count.to_string())
        .replace("{name}", &name)
        .replace("{max}", &kontofux_core::MAX_DISMISSED_PER_ACCOUNT.to_string())
        .replace("{days}", &kontofux_core::FIRST_SYNC_DAYS.to_string());
        let dialog = adw::AlertDialog::new(Some(&gettext("Allow Deleted Transactions Again?")), Some(&body));
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("allow", &gettext("_Allow Again"));
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let weak_win = self.downgrade();
        dialog.connect_response(Some("allow"), move |_, _| {
            if let Some(win) = weak_win.upgrade() {
                // Also how far back the balance is known may change.
                win.app().core().mutate(Change::Ledger, |db| db.forget_dismissed_bookings(id));
            }
        });
        dialog.present(Some(self));
    }

    /// Saves this session's version over a database file replaced from
    /// outside, keeping that one as a backup (the user agreed); says so if
    /// it can't. A close that waits for the save goes on once it is saved,
    /// and is given up if nothing could be saved.
    fn keep_my_version(&self) {
        let keeping = self.app().core().keep_my_version();
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let kept = keeping.await;
            let Some(win) = weak.upgrade() else { return };
            if let Err(error) = kept {
                if win.imp().pending_close.get() == PendingClose::Save {
                    win.imp().pending_close.set(PendingClose::Nothing);
                }
                let message = error.message();
                match message.heading {
                    Some(heading) => crate::widgets::alert(&win, &heading, &message.body),
                    None => win.show_toast(&message.body),
                }
            }
        });
    }

    /// Shows or hides the "changes could not be saved" banner, with the
    /// cause in its title and what can be done about it on its button.
    pub(crate) fn set_save_failure(&self, failure: Option<SaveFailure>) {
        let banner = &self.imp().save_error_banner;
        if let Some(failure) = failure {
            banner.set_title(&failure.message().body);
            banner.set_button_label(Some(&failure.remedy().banner_label()));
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
        app.core().hurry_save();
        let service = app.bank_service();
        let state = CloseState {
            pending: imp.pending_close.get(),
            discard_unsaved: imp.discard_unsaved.get(),
            bank_question_open: imp.bank_close_question_open.get(),
            bank_busy: service.is_busy(),
            bank_stops_silently: service.can_stop_silently(),
            save_busy: app.core().save_busy(),
            unsaved_changes: app.core().has_unsaved_changes(),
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
        crate::bank_service::keep_progress_below(&self.app(), &dialog);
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
        let failure = self.app().core().save_failure().unwrap_or(SaveFailure::Other);
        let remedy = failure.remedy();
        let body = gettext("{cause}. If you close Kontofux now, your latest changes will be lost.")
            .replace("{cause}", &failure.message().body);
        let dialog = adw::AlertDialog::new(Some(&gettext("Unsaved Changes")), Some(&body));
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("discard", &gettext("Close _Without Saving"));
        dialog.add_response("remedy", &remedy.response_label());
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dialog.set_response_appearance("remedy", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("remedy"));
        dialog.set_close_response("cancel");

        let weak_win = self.downgrade();
        dialog.connect_response(None, move |_, response| {
            let Some(win) = weak_win.upgrade() else {
                return;
            };
            match (response, remedy) {
                ("remedy", SaveRemedy::TryAgain) => {
                    win.imp().pending_close.set(PendingClose::Save);
                    let app = win.app();
                    app.core().retry_save();
                }
                ("remedy", SaveRemedy::KeepMyVersion) => {
                    let weak = win.downgrade();
                    crate::widgets::ask(&win, &keep_my_version_question(), move || {
                        if let Some(win) = weak.upgrade() {
                            win.imp().pending_close.set(PendingClose::Save);
                            win.keep_my_version();
                        }
                    });
                }
                ("discard", _) => {
                    win.imp().discard_unsaved.set(true);
                    win.close();
                }
                _ => {}
            }
        });
        dialog.present(Some(self));
    }
}

/// The question before an account is deleted, with what became of its
/// statements if they were `exported` just before: "cancel" (the default),
/// "delete" and, if the account has statements, "export".
fn delete_account_dialog(name: &str, deletion: &AccountDeletion, exported: Option<&Exported>) -> adw::AlertDialog {
    let text = account_deletion_text(name, deletion, exported);
    let dialog = adw::AlertDialog::new(Some(&gettext("Delete Account?")), Some(&text));
    // Names of accounts, folders and statements are plain text.
    dialog.set_body_use_markup(false);
    dialog.add_response("cancel", &gettext("_Cancel"));
    if deletion.statements > 0 {
        dialog.add_response("export", &gettext("_Export Statements…"));
    }
    dialog.add_response("delete", &gettext("_Delete"));
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleting_an_account_with_statements_offers_their_export_and_comes_back_to_the_question() {
        crate::display_test::with_gtk(|| {
            let without = delete_account_dialog("Giro", &AccountDeletion::default(), None);
            assert!(!without.has_response("export"));
            let deletion = AccountDeletion { statements: 36, ..AccountDeletion::default() };
            let exported = Exported { folder: "<b>".into(), written: 36, ..Exported::default() };
            for exported in [None, Some(&exported)] {
                let dialog = delete_account_dialog("Giro", &deletion, exported);
                assert!(dialog.has_response("export") && dialog.has_response("delete"));
                assert_eq!(dialog.response_appearance("delete"), adw::ResponseAppearance::Destructive);
                assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
                assert_eq!(dialog.close_response(), "cancel");
                assert!(dialog.body().contains("• 36 bank statements"));
                assert_eq!(dialog.body().contains("36 statements were exported to “<b>”."), exported.is_some());
            }
        });
    }

    /// The "+" menu above the account list: everything in it needs the
    /// unlocked database, so locking disables it.
    #[test]
    fn everything_in_the_add_menu_is_disabled_while_locked() {
        let ui = include_str!("../resources/window.ui");
        let menu = ui.split_once("<menu id=\"add_menu\">").unwrap().1.split_once("</menu>").unwrap().0;
        let actions: Vec<&str> =
            menu.split("<attribute name=\"action\">win.").skip(1).map(|rest| rest.split_once('<').unwrap().0).collect();
        assert_eq!(actions, ["add-account", "add-bank-connection", "add-group"]);
        for action in actions {
            assert!(SESSION_ACTIONS.contains(&action), "{action}");
        }
    }
    /// The switcher with the pages of each kind of selection (see
    /// `depot_rows::Pages`: securities accounts, cash accounts, both), in
    /// German and with large text: in the header its names aren't shortened,
    /// and in a window narrower than that it is at the bottom.
    #[test]
    fn the_view_switcher_is_in_the_header_only_where_it_fits() {
        crate::display_test::with_gtk(|| {
            let selections: [&[&str]; 3] = [
                &["Overview", "Holdings", "Statements"],
                &["Overview", "Transactions", "Reports", "Statements"],
                &["Overview", "Transactions", "Holdings", "Reports", "Statements"],
            ];
            // The switcher's own, short "Statements" (window.ui).
            let german = |title: &str| match title {
                "Statements" => crate::display_test::german_in("view switcher", title),
                _ => crate::display_test::german(title),
            };
            for scale in [1.0, 1.5, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                for titles in selections {
                    let pages = titles.len();
                    let stack = adw::ViewStack::new();
                    for title in titles {
                        let title = german(title).unwrap();
                        stack.add_titled_with_icon(&gtk::Box::default(), None, title, "reports-symbolic");
                    }
                    let switcher = adw::ViewSwitcher::builder().policy(adw::ViewSwitcherPolicy::Wide).stack(&stack);
                    let header = adw::HeaderBar::builder().title_widget(&switcher.build()).build();
                    header.pack_start(&gtk::Button::from_icon_name("view-refresh-symbolic"));
                    header.pack_end(&gtk::Button::from_icon_name("open-menu-symbolic"));
                    // The window's own buttons, at most three, which a header
                    // outside a window doesn't have.
                    let needed = header.measure(gtk::Orientation::Horizontal, -1).1 + 3 * 36;
                    let least = least_header_switcher_width(pages) * scale;
                    assert!(f64::from(needed) <= least, "{pages} pages, text {scale}: {needed} of {least}");
                }
            }
        });
    }

    /// Guards that a breakpoint is applied anew when its condition changes,
    /// with the selection's pages.
    #[test]
    fn a_window_s_breakpoint_follows_its_number_of_pages() {
        crate::display_test::with_gtk(|| {
            let bin = adw::BreakpointBin::builder().width_request(100).height_request(100).build();
            bin.set_child(Some(&gtk::Box::default()));
            let breakpoint = adw::Breakpoint::new(switcher_condition(4));
            bin.add_breakpoint(breakpoint.clone());
            let window = adw::ApplicationWindow::builder().content(&bin).build();
            // Fits four pages, not five.
            let width = (least_header_switcher_width(4) + 10.0) as i32;
            let at_the_bottom = || {
                bin.measure(gtk::Orientation::Horizontal, -1);
                bin.allocate(width, 400, -1, None);
                bin.current_breakpoint().is_some()
            };
            assert!(!at_the_bottom());
            breakpoint.set_condition(Some(&switcher_condition(5)));
            assert!(at_the_bottom());
            window.destroy();
        });
    }
}
