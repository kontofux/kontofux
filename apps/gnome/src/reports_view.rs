/* reports_view.rs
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

// The Reports tab's content (template `reports-view.ui`): one period at a
// time, from the published analysis (`kontofux_app::analysis`) in the sidebar's
// scope. Top to bottom: the period bar, a salary hint when one applies,
// what needs attention (current period: the most urgent warnings, each
// leading to its row), the summary (with "since your salary you spent…"
// in the current salary period), the forecast (current period: until its end
// and over the next one, and of each checking account of a group), a hint
// when many transactions have no category, the budgets, spending and
// income by category, where money was moved, income and spending over all
// periods, one category over all periods, and the recurring payments. Warnings are badges
// (`style::badge`), amber when approaching a limit and red when over it;
// red text alone only ever means a negative amount or spending.
//
// The figures of a period are queried on a worker thread (they scan the
// period's transactions and, for the charts, all of them); a counter drops
// answers to requests that were superseded meanwhile. The charts' figures
// and the recurring payments don't depend on the period shown: they are
// kept per analysis and scope (`QueryCache`) and computed once (the
// recurring payments' rows are kept too, so stepping through periods
// leaves their groups open). The window decides when the view shows
// what (`crate::reports`) and performs what rows ask for through its
// actions (`win.edit-budget`, `win.remove-budget`, `win.categorise`) and
// callbacks (drill-downs, decisions about recurring payments); the view
// only renders.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::{gettext, ngettext};
use gtk::{gio, glib};
use kontofux_core::reports::{
    needs_attention, AccountOutlook, AlertLevel, Analysis, Attention, BudgetStatus, CategoryColor, CategoryLine,
    CategoryRole, CategoryTrendPoint, Direction, LineKind, Outlook, PausedBudget, Period, PeriodChange, PeriodMode,
    PeriodReport, RecurringDecision, RecurringReport, RecurringSeries, ReportScope, Selection, SeriesKey, SeriesStatus,
    TransferCounterpart, TrendPoint, Usual,
};
use kontofux_core::{Date, Money, MoneyError, Settings};

use crate::chart_style::{self, ChartStyle};
use crate::forecast_chart::ForecastChart;
use crate::plain_text;
use crate::report_charts::PeriodChart;
use crate::style;
use kontofux_app::development::Development;
use kontofux_app::forecast_text::{self, LeadsTo};
use kontofux_app::report_charts::{Bar, BarValues, Decor};
use kontofux_app::report_text::{self, money_text, Badge, Comparison, ReportList};

/// How many periods the chart's description and footer look at.
const RECENT_PERIODS: usize = 12;
/// The charts show from this many complete periods on: as many as what is
/// usual (and an average) needs, so the chart never appears without them.
const MIN_TREND_PERIODS: usize = kontofux_core::reports::MIN_USUAL_PERIODS;
/// Shown instead of a figure that couldn't be computed.
const UNAVAILABLE: &str = "—";
/// How many category trends are kept per analysis and scope.
const CACHED_CATEGORY_TRENDS: usize = 8;

/// How a category shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CategoryDisplay {
    pub(crate) name: String,
    pub(crate) color: CategoryColor,
    pub(crate) role: CategoryRole,
}

/// What the view shows: an analysis in a scope.
#[derive(Clone)]
pub(crate) struct ReportInput {
    pub(crate) analysis: Arc<Analysis>,
    /// The sidebar's selection.
    pub(crate) scope: ReportScope,
    /// Every category by id.
    pub(crate) categories: Rc<HashMap<u64, CategoryDisplay>>,
    /// Every category in tree order with its full name, for choosing the
    /// category trend.
    pub(crate) trend_choices: Rc<Vec<(u64, String)>>,
    /// The categories with a budget.
    pub(crate) budgeted: Rc<std::collections::HashSet<u64>>,
    /// The user's accounts by how transfers name them.
    pub(crate) accounts: Rc<HashMap<TransferCounterpart, String>>,
    pub(crate) settings: Settings,
    /// The selection has an everyday account: without one, the savings
    /// rate, "more spent than received", the pace, what needs attention,
    /// budgets and salary hints are left out (see
    /// `kontofux_app::reports::everyday_figures`).
    pub(crate) everyday: bool,
}

/// The transactions behind a figure the user asked to see.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DrillDown {
    pub(crate) target: DrillTarget,
    /// What they are, e.g. "Groceries · 28 Oct – 27 Nov".
    pub(crate) label: String,
}

/// Which transactions a drill-down shows.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum DrillTarget {
    /// Those of a period that `selection` picks.
    Period { period: Period, selection: Selection },
    /// Those of a recurring payment.
    Series(SeriesKey),
    /// These (e.g. a suggestion's).
    Transactions(Vec<u64>),
}

/// A decision about a recurring payment the user made.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RecurringChoice {
    pub(crate) key: SeriesKey,
    /// `None` takes an earlier decision back.
    pub(crate) decision: Option<RecurringDecision>,
    /// The payee, for the toast.
    pub(crate) name: String,
}

/// A change to a recurring payment's settings the user asked for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SeriesEdit {
    /// Change its cadence, amount or next date ("Edit…").
    Change(SeriesKey),
    /// Forget that the user marked it (the key of the marked series).
    Unmark { key: SeriesKey, name: String },
}

/// How the view reports what the user asked for.
pub(crate) struct ReportsCallbacks {
    /// Show these transactions.
    pub(crate) on_drill_down: Box<dyn Fn(DrillDown)>,
    /// Another period was selected (the window updates its actions).
    pub(crate) on_period_changed: Box<dyn Fn()>,
    /// The user decided about a recurring payment.
    pub(crate) on_recurring: Box<dyn Fn(RecurringChoice)>,
    /// The user wants to change or unmark a recurring payment.
    pub(crate) on_series_edit: Box<dyn Fn(SeriesEdit)>,
    /// The user said whether a payment (by id) belongs to the recurring payment
    /// it was suggested for.
    pub(crate) on_suggestion: Box<dyn Fn(u64, bool)>,
    /// Select this account.
    pub(crate) on_account: Box<dyn Fn(u64)>,
}

/// Where a "Needs Attention" row leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttentionTarget {
    /// The forecast (its payments still due).
    Forecast,
    /// Spending by category (more spent than received).
    Spending,
    /// A budget's row.
    Budget(u64),
}

impl AttentionTarget {
    fn of(item: &Attention) -> Self {
        match item {
            Attention::Shortfall(_) | Attention::NextShortfall(_) => AttentionTarget::Forecast,
            Attention::Overspent { .. } => AttentionTarget::Spending,
            Attention::Budget(status) => AttentionTarget::Budget(status.budget_id),
        }
    }
}

/// The income and spending of every period and what is usual by now, shared
/// between the worker and the cache.
type SharedTrend = Arc<Result<(Vec<TrendPoint>, Option<Usual>), MoneyError>>;
/// One category's amount in every period.
type SharedCategoryTrend = Arc<Result<Vec<CategoryTrendPoint>, MoneyError>>;
/// The recurring payments of the scope.
type SharedRecurring = Arc<Result<RecurringReport, MoneyError>>;
/// Picks the recurring payments of one group.
type SeriesFilter = fn(&RecurringSeries) -> bool;
/// The recurring payments, category names and settings rows were made from.
type RecurringShown = (SharedRecurring, Rc<HashMap<u64, CategoryDisplay>>, Settings);

/// The forecast of the scope, and of each of its checking accounts if there
/// are several to spend from.
struct Forecast {
    outlook: Outlook,
    accounts: Vec<AccountOutlook>,
}

impl Forecast {
    fn of(analysis: &Analysis, scope: ReportScope) -> Result<Option<Forecast>, MoneyError> {
        let Some(outlook) = analysis.outlook(scope)? else { return Ok(None) };
        Ok(Some(Forecast { outlook, accounts: analysis.account_outlooks(scope)? }))
    }
}

/// One period's figures, the budgets and the trends, as queried on a
/// worker.
struct Answer {
    report: Option<Result<PeriodReport, MoneyError>>,
    budgets: Option<Result<Vec<BudgetStatus>, MoneyError>>,
    trend: SharedTrend,
    /// The trend of the category the card shows, if any.
    category_trend: Option<(u64, SharedCategoryTrend)>,
    /// For the current period.
    forecast: Option<Result<Option<Forecast>, MoneyError>>,
    recurring: SharedRecurring,
    /// What the securities did, with a securities account in the scope.
    change: Option<Result<PeriodChange, MoneyError>>,
}

/// The trends of one analysis in one scope, which every period shown
/// shares (see the module documentation).
#[derive(Default)]
pub(crate) struct QueryCache {
    key: Option<(Arc<Analysis>, ReportScope)>,
    trend: Option<SharedTrend>,
    recurring: Option<SharedRecurring>,
    /// The newest last, at most [`CACHED_CATEGORY_TRENDS`].
    category_trends: Vec<(u64, SharedCategoryTrend)>,
}

impl QueryCache {
    /// Makes the cache hold `analysis` in `scope`, forgetting another's.
    pub(crate) fn use_input(&mut self, analysis: &Arc<Analysis>, scope: ReportScope) {
        if !self.holds(analysis, scope) {
            *self = QueryCache { key: Some((Arc::clone(analysis), scope)), ..QueryCache::default() };
        }
    }

    /// Whether the cache holds `analysis` in `scope`.
    pub(crate) fn holds(&self, analysis: &Arc<Analysis>, scope: ReportScope) -> bool {
        self.key.as_ref().is_some_and(|(cached, cached_scope)| Arc::ptr_eq(cached, analysis) && *cached_scope == scope)
    }

    pub(crate) fn category_trend(&self, category: u64) -> Option<SharedCategoryTrend> {
        self.category_trends.iter().find(|(id, _)| *id == category).map(|(_, trend)| Arc::clone(trend))
    }

    pub(crate) fn store_category_trend(&mut self, category: u64, trend: SharedCategoryTrend) {
        self.category_trends.retain(|(id, _)| *id != category);
        if self.category_trends.len() == CACHED_CATEGORY_TRENDS {
            self.category_trends.remove(0);
        }
        self.category_trends.push((category, trend));
    }
}

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/io/github/kontofux/Kontofux/reports-view.ui")]
    pub struct KontofuxReportsView {
        #[template_child]
        pub stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub report_menu: TemplateChild<gio::Menu>,
        #[template_child]
        pub period_title: TemplateChild<gtk::Label>,
        #[template_child]
        pub period_subtitle: TemplateChild<gtk::Label>,
        #[template_child]
        pub salary_hint: TemplateChild<gtk::Box>,
        #[template_child]
        pub salary_hint_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub salary_choose_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub salary_confirm_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub report_viewport: TemplateChild<gtk::Viewport>,
        #[template_child]
        pub attention_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub attention_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub headline_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub income_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub income_note: TemplateChild<gtk::Label>,
        #[template_child]
        pub spending_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub spending_note: TemplateChild<gtk::Label>,
        #[template_child]
        pub income_comparison: TemplateChild<gtk::Label>,
        #[template_child]
        pub spending_comparison: TemplateChild<gtk::Label>,
        #[template_child]
        pub left_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub left_badge_slot: TemplateChild<gtk::Box>,
        #[template_child]
        pub left_note: TemplateChild<gtk::Label>,
        #[template_child]
        pub details_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub uncategorised_hint: TemplateChild<gtk::Box>,
        #[template_child]
        pub uncategorised_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub transfers_hint: TemplateChild<gtk::Box>,
        #[template_child]
        pub transfers_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub budget_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub budget_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub spending_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub income_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub moved_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub summary_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub income_expander: TemplateChild<gtk::Expander>,
        #[template_child]
        pub securities_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub securities_lines: TemplateChild<gtk::Box>,
        #[template_child]
        pub chart_title: TemplateChild<gtk::Label>,
        #[template_child]
        pub chart_empty_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub trend_empty_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub moved_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub chart_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub chart_legend: TemplateChild<gtk::Box>,
        #[template_child]
        pub chart_axis: TemplateChild<gtk::DrawingArea>,
        #[template_child]
        pub chart_scrollbar: TemplateChild<gtk::Scrollbar>,
        #[template_child]
        pub chart_plot: TemplateChild<gtk::DrawingArea>,
        #[template_child]
        pub chart_footer: TemplateChild<gtk::Label>,
        #[template_child]
        pub trend_dropdown: TemplateChild<gtk::DropDown>,
        #[template_child]
        pub trend_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub trend_legend: TemplateChild<gtk::Box>,
        #[template_child]
        pub trend_axis: TemplateChild<gtk::DrawingArea>,
        #[template_child]
        pub trend_scrollbar: TemplateChild<gtk::Scrollbar>,
        #[template_child]
        pub trend_plot: TemplateChild<gtk::DrawingArea>,
        #[template_child]
        pub trend_footer: TemplateChild<gtk::Label>,
        #[template_child]
        pub forecast_section: TemplateChild<gtk::Box>,
        #[template_child]
        pub forecast_badge_slot: TemplateChild<gtk::Box>,
        #[template_child]
        pub forecast_periods: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub forecast_details: TemplateChild<gtk::Box>,
        #[template_child]
        pub forecast_chart_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub forecast_legend: TemplateChild<gtk::Box>,
        #[template_child]
        pub forecast_marks: TemplateChild<gtk::Box>,
        #[template_child]
        pub forecast_plot: TemplateChild<gtk::DrawingArea>,
        #[template_child]
        pub forecast_note: TemplateChild<gtk::Label>,
        #[template_child]
        pub forecast_accounts: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub forecast_due_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub recurring_summary: TemplateChild<gtk::Label>,
        #[template_child]
        pub recurring_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub recurring_other_list: TemplateChild<gtk::ListBox>,

        pub(super) chart: OnceCell<Rc<PeriodChart>>,
        pub(super) trend_chart: OnceCell<Rc<PeriodChart>>,
        pub(super) forecast_chart: OnceCell<Rc<ForecastChart>>,
        /// The budgets' rows by budget id, for "Needs Attention".
        pub(super) budget_rows: RefCell<HashMap<u64, glib::WeakRef<adw::ActionRow>>>,
        /// Whether the trend card's legend has a budget entry.
        pub(super) trend_legend_budget: Cell<Option<bool>>,
        /// What the recurring payments' rows show (they don't depend on
        /// the period).
        pub(super) recurring_shown: RefCell<Option<RecurringShown>>,
        pub(super) callbacks: OnceCell<ReportsCallbacks>,
        pub(super) input: RefCell<Option<ReportInput>>,
        /// The start of the period the user selected; `None` follows the
        /// current period.
        pub(super) selected_start: Cell<Option<Date>>,
        /// The period section shown in the Reports menu.
        pub(super) period_menu: RefCell<Option<crate::reports::PeriodMenu>>,
        /// The index of the period shown (or being queried).
        pub(super) selected_index: Cell<usize>,
        /// Counts queries; only the newest one's answer is shown.
        pub(super) request: Cell<u64>,
        /// A query runs on a worker; at most one does at a time.
        pub(super) query_running: Cell<bool>,
        /// Another period was selected while it ran: query once it ends.
        pub(super) query_wanted: Cell<bool>,
        /// The trends of the analysis and scope shown.
        pub(super) cache: RefCell<QueryCache>,
        /// The category the trend card shows; `None` follows the largest
        /// spending of the period shown.
        pub(super) trend_category: Cell<Option<u64>>,
        /// The trend card's choices (category ids in the dropdown's order).
        pub(super) trend_choices: RefCell<Rc<Vec<(u64, String)>>>,
        /// Whether the dropdown begins with an item that asks to choose one
        /// (see [`trend_selection`]).
        pub(super) trend_asks: Cell<bool>,
        /// The category the dropdown names, if a trend is shown.
        pub(super) trend_shown: Cell<Option<u64>>,
        /// Set while the view itself changes the dropdown.
        pub(super) trend_syncing: Cell<bool>,
        /// Counts category trend queries; only the newest one's answer is
        /// shown.
        pub(super) trend_request: Cell<u64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for KontofuxReportsView {
        const NAME: &'static str = "KontofuxReportsView";
        type Type = super::KontofuxReportsView;
        type ParentType = adw::BreakpointBin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for KontofuxReportsView {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            for label in [&*self.chart_empty_label, &*self.trend_empty_label] {
                label.set_label(&report_text::trends_empty_text());
            }
            let select = |weak: glib::WeakRef<super::KontofuxReportsView>| {
                move |index| {
                    if let Some(view) = weak.upgrade() {
                        view.select_period(index);
                    }
                }
            };
            let chart =
                PeriodChart::new(&self.chart_axis, &self.chart_plot, &self.chart_scrollbar, select(obj.downgrade()));
            let _ = self.chart.set(chart);
            let trend =
                PeriodChart::new(&self.trend_axis, &self.trend_plot, &self.trend_scrollbar, select(obj.downgrade()));
            let _ = self.trend_chart.set(trend);
            build_legend(
                &self.chart_legend,
                &[
                    (gettext("Income"), LegendMark::Income),
                    (gettext("Spending"), LegendMark::Spending),
                    (gettext("Left over"), LegendMark::LeftOver),
                ],
            );
            let _ = self.forecast_chart.set(ForecastChart::new(&self.forecast_plot));
            build_legend(
                &self.forecast_legend,
                &[
                    (gettext("Balance"), LegendMark::Balance),
                    (gettext("Expected"), LegendMark::Expected),
                    (gettext("Likely range"), LegendMark::Range),
                ],
            );
            build_legend(
                &self.forecast_marks,
                &[
                    (gettext("Payment due"), LegendMark::Due),
                    // Translators: a mark in the forecast chart: the lowest
                    // balance of a period.
                    (gettext("Lowest balance"), LegendMark::Lowest),
                ],
            );
            self.trend_dropdown.set_expression(Some(crate::widgets::string_expression()));
            let weak = obj.downgrade();
            self.trend_dropdown.connect_selected_notify(move |dropdown| {
                let Some(view) = weak.upgrade() else { return };
                let imp = view.imp();
                if imp.trend_syncing.get() {
                    return;
                }
                let position = (dropdown.selected() as usize).checked_sub(usize::from(imp.trend_asks.get()));
                let id = position.and_then(|position| Some(imp.trend_choices.borrow().get(position)?.0));
                if let Some(id) = id {
                    view.show_trend(id, false);
                } else if let Some(shown) = imp.trend_category.get().or(imp.trend_shown.get()) {
                    // The item that asks for one, while the chart shows one.
                    let choices = Rc::clone(&imp.trend_choices.borrow());
                    view.set_trend_choices(choices, Some(shown));
                }
            });
            let actions = gio::SimpleActionGroup::new();
            let show_trend = gio::SimpleAction::new("show-trend", Some(glib::VariantTy::UINT64));
            let weak = obj.downgrade();
            show_trend.connect_activate(move |_, value| {
                if let (Some(view), Some(id)) = (weak.upgrade(), value.and_then(u64::from_variant)) {
                    view.show_trend(id, true);
                }
            });
            actions.add_action(&show_trend);
            obj.insert_action_group("reports", Some(&actions));
            self.stack.set_visible_child_name("loading");
        }
    }

    impl WidgetImpl for KontofuxReportsView {}
    impl BreakpointBinImpl for KontofuxReportsView {}
}

glib::wrapper! {
    pub struct KontofuxReportsView(ObjectSubclass<imp::KontofuxReportsView>)
        @extends gtk::Widget, adw::BreakpointBin,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl KontofuxReportsView {
    /// Sets how the view reports what the user asked for (once).
    pub(crate) fn set_callbacks(&self, callbacks: ReportsCallbacks) {
        let _ = self.imp().callbacks.set(callbacks);
    }

    /// Shows `input`, keeping the selected period if it still exists.
    pub(crate) fn show(&self, input: ReportInput) {
        let imp = self.imp();
        let analysis = &input.analysis;
        let current = analysis.current_period(input.scope);
        let index = imp
            .selected_start
            .get()
            .and_then(|start| analysis.period_containing(input.scope, start))
            .filter(|&index| index < current)
            .unwrap_or(current);
        if index == current {
            imp.selected_start.set(None);
        }
        imp.selected_index.set(index);
        if imp.trend_category.get().is_some_and(|id| !input.categories.contains_key(&id)) {
            // Deleted: follow the largest spending again.
            imp.trend_category.set(None);
        }
        let empty = analysis.transaction_count(input.scope) == 0;
        imp.input.replace(Some(input));
        if empty {
            imp.request.set(imp.request.get() + 1);
            imp.query_wanted.set(false);
            imp.stack.set_visible_child_name("empty");
        } else {
            self.query();
        }
        self.notify_period_changed();
    }

    /// Shows `menu` as the period section of the Reports menu, replacing
    /// another scope's.
    pub(crate) fn set_period_menu(&self, menu: &crate::reports::PeriodMenu) {
        let imp = self.imp();
        let shown =
            imp.period_menu.borrow().as_ref().map(|shown| shown.title == menu.title && shown.inherit == menu.inherit);
        match shown {
            Some(true) => return,
            Some(false) => imp.report_menu.remove(0),
            None => {}
        }
        imp.report_menu.prepend_section(Some(&menu.title), &crate::reports::period_menu_section(menu));
        imp.period_menu.replace(Some(menu.clone()));
    }

    /// Waits for the first analysis of a session.
    pub(crate) fn show_loading(&self) {
        self.imp().stack.set_visible_child_name("loading");
    }

    /// Forgets every figure (the database locked).
    pub(crate) fn clear(&self) {
        let imp = self.imp();
        // No other selection's securities figures stay behind.
        imp.securities_section.set_visible(false);
        crate::overview::fill_period_lines(&imp.securities_lines, &[]);
        imp.request.set(imp.request.get() + 1);
        imp.trend_request.set(imp.trend_request.get() + 1);
        imp.query_wanted.set(false);
        imp.input.take();
        imp.cache.take();
        imp.trend_category.set(None);
        imp.selected_start.set(None);
        imp.selected_index.set(0);
        for label in [
            &*imp.period_title,
            &*imp.period_subtitle,
            &*imp.salary_hint_label,
            &*imp.headline_label,
            &*imp.income_label,
            &*imp.income_note,
            &*imp.spending_label,
            &*imp.spending_note,
            &*imp.left_label,
            &*imp.left_note,
            &*imp.details_label,
            &*imp.uncategorised_label,
            &*imp.transfers_label,
            &*imp.chart_footer,
            &*imp.trend_footer,
            &*imp.forecast_note,
            &*imp.recurring_summary,
        ] {
            label.set_label("");
        }
        for label in [&*imp.income_comparison, &*imp.spending_comparison] {
            show_comparison(label, None, Development::Same, Settings::default());
        }
        imp.budget_list.remove_all();
        imp.budget_rows.take();
        imp.spending_list.remove_all();
        imp.income_list.remove_all();
        imp.moved_list.remove_all();
        crate::widgets::remove_children(&imp.forecast_details);
        for list in [&*imp.forecast_periods, &*imp.forecast_accounts, &*imp.forecast_due_list] {
            list.remove_all();
        }
        self.clear_warnings();
        imp.recurring_list.remove_all();
        imp.recurring_other_list.remove_all();
        imp.recurring_shown.take();
        imp.forecast_section.set_visible(false);
        for chart in [imp.chart.get(), imp.trend_chart.get()].into_iter().flatten() {
            chart.clear();
        }
        if let Some(chart) = imp.forecast_chart.get() {
            chart.clear();
        }
        self.set_trend_choices(Rc::default(), None);
        imp.stack.set_visible_child_name("loading");
    }

    /// Whether there is a period `delta` periods from the shown one
    /// (never past the current one).
    pub(crate) fn can_step(&self, delta: isize) -> bool {
        let imp = self.imp();
        let input = imp.input.borrow();
        let Some(input) = input.as_ref() else { return false };
        let target = imp.selected_index.get().checked_add_signed(delta);
        target.is_some_and(|target| target <= input.analysis.current_period(input.scope))
            && imp.stack.visible_child_name().as_deref() == Some("report")
    }

    /// Shows the period `delta` periods from the shown one.
    pub(crate) fn step(&self, delta: isize) {
        if self.can_step(delta) {
            if let Some(index) = self.imp().selected_index.get().checked_add_signed(delta) {
                self.select_period(index);
            }
        }
    }

    /// Shows period `index`.
    pub(crate) fn select_period(&self, index: usize) {
        let imp = self.imp();
        let start = {
            let input = imp.input.borrow();
            let Some(input) = input.as_ref() else { return };
            let current = input.analysis.current_period(input.scope);
            match input.analysis.periods(input.scope).get(index) {
                Some(_) if index == current => None,
                Some(period) => Some(period.start),
                None => return,
            }
        };
        if index == imp.selected_index.get() {
            return;
        }
        imp.selected_start.set(start);
        imp.selected_index.set(index);
        self.query();
        self.notify_period_changed();
    }

    fn notify_period_changed(&self) {
        if let Some(callbacks) = self.imp().callbacks.get() {
            (callbacks.on_period_changed)();
        }
    }

    fn drill_down(&self, drill_down: DrillDown) {
        if let Some(callbacks) = self.imp().callbacks.get() {
            (callbacks.on_drill_down)(drill_down);
        }
    }

    /// Queries the selected period's figures on a worker and shows them.
    /// One query runs at a time: stepping through periods quickly (a held
    /// Alt+Left) queries only the newest selection once the running one
    /// ends, instead of queueing a worker job per step.
    fn query(&self) {
        let imp = self.imp();
        imp.request.set(imp.request.get() + 1);
        if imp.query_running.get() {
            imp.query_wanted.set(true);
            return;
        }
        self.start_query();
    }

    fn start_query(&self) {
        let imp = self.imp();
        let Some(input) = imp.input.borrow().clone() else { return };
        let request = imp.request.get();
        imp.query_running.set(true);
        let index = imp.selected_index.get();
        let analysis = Arc::clone(&input.analysis);
        let scope = input.scope;
        let wanted_category = imp.trend_category.get();
        let (cached_trend, cached_recurring, cached_categories) = {
            let mut cache = imp.cache.borrow_mut();
            cache.use_input(&analysis, scope);
            (cache.trend.clone(), cache.recurring.clone(), cache.category_trends.clone())
        };
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let answer = gio::spawn_blocking(move || -> Answer {
                let report = analysis.period_report(scope, index);
                let change = match &report {
                    Some(Ok(report)) if report.with_depots => analysis.period_change(scope, index),
                    _ => None,
                };
                // Without a choice, the card shows the largest spending.
                let category = wanted_category.or_else(|| match &report {
                    Some(Ok(report)) => report.spending_by_category.iter().find_map(|line| match line.kind {
                        LineKind::Category(id) => Some(id),
                        _ => None,
                    }),
                    _ => None,
                });
                let category_trend = category.map(|id| {
                    let cached = cached_categories.into_iter().find(|(cached, _)| *cached == id);
                    cached.unwrap_or_else(|| (id, Arc::new(analysis.category_trend(scope, id, usize::MAX))))
                });
                Answer {
                    budgets: analysis.budgets(scope, index),
                    trend: cached_trend.unwrap_or_else(|| {
                        Arc::new(
                            analysis.trend(scope, usize::MAX).and_then(|trend| Ok((trend, analysis.usual(scope)?))),
                        )
                    }),
                    report,
                    category_trend,
                    forecast: (index == analysis.current_period(scope)).then(|| Forecast::of(&analysis, scope)),
                    change,
                    recurring: cached_recurring.unwrap_or_else(|| Arc::new(analysis.recurring(scope))),
                }
            })
            .await;
            let Some(view) = weak.upgrade() else { return };
            let imp = view.imp();
            imp.query_running.set(false);
            if imp.request.get() != request {
                if imp.query_wanted.replace(false) {
                    view.start_query();
                }
                return;
            }
            let Ok(answer) = answer else {
                log::error!("Computing the report failed: the worker thread panicked");
                view.render_unavailable();
                return;
            };
            {
                let mut cache = imp.cache.borrow_mut();
                if cache.holds(&input.analysis, input.scope) {
                    cache.trend = Some(Arc::clone(&answer.trend));
                    cache.recurring = Some(Arc::clone(&answer.recurring));
                    if let Some((id, trend)) = &answer.category_trend {
                        cache.store_category_trend(*id, Arc::clone(trend));
                    }
                }
            }
            match &answer.report {
                Some(Ok(report)) => view.render(&input, report, &answer),
                Some(Err(error)) => {
                    log::error!("Computing the report failed: {error}");
                    view.render_unavailable();
                }
                None => view.render_unavailable(),
            }
        });
    }

    /// Shows `category` on the trend card (`scroll`: and moves there), from
    /// the cache or a worker.
    fn show_trend(&self, category: u64, scroll: bool) {
        let imp = self.imp();
        imp.trend_category.set(Some(category));
        let Some(input) = imp.input.borrow().clone() else { return };
        if scroll {
            imp.trend_dropdown.grab_focus();
        }
        let request = imp.trend_request.get() + 1;
        imp.trend_request.set(request);
        let cached = {
            let mut cache = imp.cache.borrow_mut();
            cache.use_input(&input.analysis, input.scope);
            cache.category_trend(category)
        };
        if let Some(trend) = cached {
            self.render_category_trend(&input, category, &trend);
            return;
        }
        let analysis = Arc::clone(&input.analysis);
        let scope = input.scope;
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let trend = gio::spawn_blocking(move || analysis.category_trend(scope, category, usize::MAX)).await;
            let Some(view) = weak.upgrade() else { return };
            let imp = view.imp();
            if imp.trend_request.get() != request || imp.trend_category.get() != Some(category) {
                return;
            }
            let Ok(trend) = trend else {
                log::error!("Computing the category trend failed: the worker thread panicked");
                return;
            };
            let trend = Arc::new(trend);
            {
                let mut cache = imp.cache.borrow_mut();
                if !cache.holds(&input.analysis, input.scope) {
                    return;
                }
                cache.store_category_trend(category, Arc::clone(&trend));
            }
            view.render_category_trend(&input, category, &trend);
        });
    }

    fn render_unavailable(&self) {
        let imp = self.imp();
        // No other selection's securities figures stay behind.
        imp.securities_section.set_visible(false);
        crate::overview::fill_period_lines(&imp.securities_lines, &[]);
        // Nothing of the period shown before stays.
        let title = imp.input.borrow().as_ref().and_then(|input| {
            let analysis = &input.analysis;
            analysis
                .periods(input.scope)
                .get(imp.selected_index.get())
                .map(|period| report_text::period_title(period, analysis.today()))
        });
        imp.period_title.set_label(title.as_deref().unwrap_or(UNAVAILABLE));
        imp.period_subtitle.set_label("");
        imp.headline_label.set_visible(false);
        imp.salary_hint.set_visible(false);
        imp.uncategorised_hint.set_visible(false);
        imp.transfers_hint.set_visible(false);
        for label in [&*imp.income_label, &*imp.spending_label, &*imp.left_label] {
            label.set_label(UNAVAILABLE);
        }
        for label in [&*imp.income_note, &*imp.spending_note, &*imp.left_note, &*imp.details_label] {
            label.set_label("");
        }
        for label in [&*imp.income_comparison, &*imp.spending_comparison] {
            show_comparison(label, None, Development::Same, Settings::default());
        }
        imp.budget_list.remove_all();
        imp.budget_rows.take();
        imp.spending_list.remove_all();
        imp.income_list.remove_all();
        imp.moved_list.remove_all();
        imp.forecast_section.set_visible(false);
        self.clear_warnings();
        imp.recurring_list.remove_all();
        imp.recurring_other_list.remove_all();
        imp.recurring_shown.take();
        imp.recurring_summary.set_label("");
        imp.trend_stack.set_visible_child_name("empty");
        imp.trend_footer.set_visible(false);
        if let Some(chart) = imp.trend_chart.get() {
            chart.clear();
        }
        imp.stack.set_visible_child_name("report");
        self.notify_period_changed();
    }

    fn render(&self, input: &ReportInput, report: &PeriodReport, answer: &Answer) {
        let imp = self.imp();
        let analysis = &input.analysis;
        let today = analysis.today();
        let settings = input.settings;
        let period = report.period;
        let title = report_text::period_title(&period, today);

        imp.period_title.set_label(&title);
        imp.period_subtitle.set_label(&report_text::period_subtitle(
            &period,
            report.is_current,
            today,
            analysis.next_salary(input.scope),
        ));
        self.render_salary_hint(input, report.is_current);
        let names = |id: u64| input.accounts.get(&TransferCounterpart::Account(id)).cloned().unwrap_or_default();
        self.render_summary(report, input.everyday, &names, settings);

        // Many transactions without a category: offer to categorise them.
        let uncategorised = report.uncategorised_count;
        let show_hint = uncategorised > 0 && uncategorised * 10 > report.transaction_count * 3;
        imp.uncategorised_hint.set_visible(show_hint);
        if show_hint {
            imp.uncategorised_label.set_label(
                &ngettext(
                    "Teach Kontofux your categories: {n} transaction in this period has none.",
                    "Teach Kontofux your categories: {n} transactions in this period have none.",
                    u32::try_from(uncategorised).unwrap_or(u32::MAX),
                )
                .replace("{n}", &uncategorised.to_string()),
            );
        }

        // Possible transfers between the user's accounts and payments of
        // securities trades to confirm.
        let hint = kontofux_app::depot_payments::suggestions_hint(
            analysis.transfer_suggestions(),
            analysis.depot_payment_suggestions().len(),
            settings,
        );
        imp.transfers_hint.set_visible(hint.is_some());
        if let Some(hint) = hint {
            imp.transfers_label.set_label(&hint);
        }

        let context =
            RowContext { view: self.downgrade(), input, period, is_current: report.is_current, title: &title };
        let forecast = match (&answer.forecast, report.is_current) {
            (Some(Ok(forecast)), true) => forecast.as_ref(),
            (Some(Err(error)), _) => {
                log::error!("Computing the forecast failed: {error}");
                None
            }
            _ => None,
        };
        self.render_forecast(forecast, &context);
        let budgets = match &answer.budgets {
            Some(Ok(budgets)) => budgets.as_slice(),
            Some(Err(error)) => {
                log::error!("Computing the budgets failed: {error}");
                &[]
            }
            None => &[],
        };
        // Without an everyday account: no budgets and nothing to warn about.
        let budgets = if input.everyday { budgets } else { &[] };
        imp.budget_section.set_visible(input.everyday);
        let paused = if input.everyday { analysis.paused_budgets() } else { Vec::new() };
        let budget_rows = fill_budgets(&imp.budget_list, budgets, &paused, &context);
        imp.budget_rows.replace(budget_rows);
        let attention = if input.everyday {
            needs_attention(report, budgets, forecast.map(|forecast| &forecast.outlook))
        } else {
            Vec::new()
        };
        self.render_attention(&attention, &context);
        fill_list(
            &imp.spending_list,
            &report.spending_by_category,
            &context,
            ReportList::Spending,
            &gettext("No spending in this period."),
        );
        fill_list(
            &imp.income_list,
            &report.income_by_category,
            &context,
            ReportList::Income,
            &gettext("No income in this period."),
        );
        self.render_moved(report, &context);
        self.render_securities(input, answer.change.as_ref());
        // A savings group's money moved comes first: it is what it gets.
        let content = imp.moved_section.parent().and_downcast::<gtk::Box>();
        if let Some(content) = content {
            let after = if input.everyday {
                imp.income_expander.upcast_ref::<gtk::Widget>().clone()
            } else {
                imp.summary_section.upcast_ref::<gtk::Widget>().clone()
            };
            content.reorder_child_after(&*imp.moved_section, Some(&after));
        }
        self.render_chart(input, report.period_index, report.with_depots, &answer.trend);
        let trend_category = imp.trend_category.get().or(answer.category_trend.as_ref().map(|(id, _)| *id));
        self.set_trend_choices(Rc::clone(&input.trend_choices), trend_category);
        match (&answer.category_trend, imp.trend_category.get()) {
            // The user chose another category while this was computed.
            (Some((id, _)), Some(wanted)) if *id != wanted => self.show_trend(wanted, false),
            (Some((id, trend)), _) => self.render_category_trend(input, *id, trend),
            (None, _) => self.render_category_trend_empty(),
        }
        let shown: RecurringShown = (Arc::clone(&answer.recurring), Rc::clone(&input.categories), settings);
        let unchanged = imp.recurring_shown.borrow().as_ref().is_some_and(|(recurring, categories, format)| {
            Arc::ptr_eq(recurring, &shown.0) && Rc::ptr_eq(categories, &shown.1) && *format == shown.2
        });
        match answer.recurring.as_ref() {
            _ if unchanged => {}
            Ok(recurring) => {
                self.render_recurring(recurring, &context);
                imp.recurring_shown.replace(Some(shown));
            }
            Err(error) => {
                log::error!("Computing the recurring payments failed: {error}");
                imp.recurring_list.remove_all();
                imp.recurring_other_list.remove_all();
                imp.recurring_summary.set_label(UNAVAILABLE);
            }
        }
        imp.stack.set_visible_child_name("report");
        // Navigation is possible once a report shows.
        self.notify_period_changed();
    }

    /// Fills the trend card's dropdown with `choices` (when they changed)
    /// and selects `selected`.
    fn set_trend_choices(&self, choices: Rc<Vec<(u64, String)>>, selected: Option<u64>) {
        let imp = self.imp();
        imp.trend_syncing.set(true);
        let same = **imp.trend_choices.borrow() == *choices;
        let (asks, position) = trend_selection(&choices, selected, same && imp.trend_asks.get());
        if !same || asks != imp.trend_asks.get() {
            // Translators: in place of the category whose spending over time
            // is shown.
            let choose = asks.then(|| gettext("Choose a Category"));
            let names = choose.iter().chain(choices.iter().map(|(_, name)| name)).map(String::as_str);
            imp.trend_dropdown.set_model(Some(&gtk::StringList::new(&names.collect::<Vec<_>>())));
            imp.trend_choices.replace(Rc::clone(&choices));
            imp.trend_asks.set(asks);
        }
        imp.trend_shown.set(selected);
        imp.trend_dropdown.set_selected(position);
        imp.trend_syncing.set(false);
    }

    fn render_category_trend_empty(&self) {
        let imp = self.imp();
        imp.trend_stack.set_visible_child_name("empty");
        imp.trend_footer.set_visible(false);
        if let Some(chart) = imp.trend_chart.get() {
            chart.clear();
        }
    }

    /// Shows `category`'s `trend` on the trend card.
    fn render_category_trend(&self, input: &ReportInput, category: u64, trend: &SharedCategoryTrend) {
        let imp = self.imp();
        let Some(chart) = imp.trend_chart.get() else { return };
        let points = match trend.as_ref() {
            Ok(points) => points,
            Err(error) => {
                log::error!("Computing the category trend failed: {error}");
                self.render_category_trend_empty();
                return;
            }
        };
        self.set_trend_choices(Rc::clone(&input.trend_choices), Some(category));
        let analysis = &input.analysis;
        let settings = input.settings;
        let today = analysis.today();
        if points.iter().filter(|point| point.complete).count() < MIN_TREND_PERIODS {
            self.render_category_trend_empty();
            return;
        }
        let average = report_text::category_trend_average(points);
        let display = input.categories.get(&category);
        let name = display.map_or_else(|| gettextrs::pgettext("category", "Unnamed"), |d| d.name.clone());
        let color = display.map_or(CategoryColor::Slate, |d| d.color);
        let with_periods: Vec<(CategoryTrendPoint, Period)> = points
            .iter()
            .filter_map(|point| analysis.periods(input.scope).get(point.period_index).map(|period| (*point, *period)))
            .collect();
        let recent = &with_periods[with_periods.len().saturating_sub(RECENT_PERIODS)..];
        let description = report_text::category_trend_summary(&name, recent, average, today, settings);
        let bars =
            with_periods.iter().map(|(point, period)| category_bar(&name, point, period, today, settings)).collect();
        imp.trend_stack.set_visible_child_name("chart");
        let budget = with_periods.last().and_then(|(point, _)| point.budget);
        let has_budget = with_periods.iter().any(|(point, _)| point.budget.is_some());
        if imp.trend_legend_budget.replace(Some(has_budget)) != Some(has_budget) {
            let mut entries = vec![(gettext("Average"), LegendMark::Average)];
            if has_budget {
                entries.push((gettext("Budget"), LegendMark::LeftOver));
            }
            build_legend(&imp.trend_legend, &entries);
        }
        imp.trend_footer.set_label(&report_text::category_trend_footer(average, budget, settings));
        imp.trend_footer.set_visible(true);
        let decor = Decor { color, average: average.map(|average| average.amount.to_major_f64()) };
        chart.set(bars, imp.selected_index.get(), description.as_deref(), settings.number_format(), decor);
    }

    fn decide(&self, choice: RecurringChoice) {
        if let Some(callbacks) = self.imp().callbacks.get() {
            (callbacks.on_recurring)(choice);
        }
    }

    fn edit_series(&self, edit: SeriesEdit) {
        if let Some(callbacks) = self.imp().callbacks.get() {
            (callbacks.on_series_edit)(edit);
        }
    }

    fn answer_suggestion(&self, transaction: u64, belongs: bool) {
        if let Some(callbacks) = self.imp().callbacks.get() {
            (callbacks.on_suggestion)(transaction, belongs);
        }
    }

    /// Lists where money was moved, below the categories; hidden if none
    /// was.
    fn render_moved(&self, report: &PeriodReport, context: &RowContext<'_>) {
        let imp = self.imp();
        imp.moved_list.remove_all();
        for (lines, list) in
            [(&report.moved_out_by_account, ReportList::MovedOut), (&report.moved_in_by_account, ReportList::MovedIn)]
        {
            for line in lines {
                imp.moved_list.append(&category_row(line, context, list));
            }
        }
        imp.moved_section.set_visible(imp.moved_list.first_child().is_some());
    }

    /// Shows the forecast (hidden without one: past periods, no account
    /// money is spent from).
    fn render_forecast(&self, forecast: Option<&Forecast>, context: &RowContext<'_>) {
        let imp = self.imp();
        imp.forecast_section.set_visible(forecast.is_some());
        let Some(Forecast { outlook, accounts }) = forecast else { return };
        let input = context.input;
        let settings = input.settings;
        let today = input.analysis.today();
        let salary_periods = salary_periods(input);
        let badge = forecast_text::forecast_badge(outlook, salary_periods, today, settings);
        show_badge(&imp.forecast_badge_slot, badge.as_ref());

        imp.forecast_periods.remove_all();
        for balance in forecast_text::period_rows(outlook, salary_periods, today, settings) {
            let row = plain_text::action_row(&balance.title, &balance.subtitle);
            style::mark_negative(&row, balance.subtitle_negative);
            row.add_suffix(&figures(balance.balance, None, settings));
            imp.forecast_periods.append(&row);
        }

        crate::widgets::remove_children(&imp.forecast_details);
        let details = forecast_text::details(outlook, salary_periods, today, settings);
        imp.forecast_details.set_visible(!details.is_empty());
        for line in details {
            let label = gtk::Label::builder().label(&line.text).wrap(true).xalign(0.0).build();
            style::mark_negative(&label, line.negative);
            imp.forecast_details.append(&label);
        }
        imp.forecast_note.set_label(&forecast_text::note(outlook));
        let series = kontofux_app::forecast_chart::forecast_series(outlook, today, settings);
        imp.forecast_chart_box.set_visible(series.is_some());
        if let (Some(chart), Some(series)) = (imp.forecast_chart.get(), series) {
            let description = forecast_text::chart_summary(outlook, salary_periods, today, settings);
            chart.set(series, description.as_deref(), settings.number_format());
        }

        // A sum can hide that one of the accounts runs dry.
        imp.forecast_accounts.remove_all();
        imp.forecast_accounts.set_visible(!accounts.is_empty());
        for account in accounts {
            let text = forecast_text::account_row(account, today);
            let name = input.accounts.get(&TransferCounterpart::Account(text.account)).cloned().unwrap_or_default();
            let row = plain_text::action_row(&name, &text.subtitle);
            let [current, next] = text.lowest;
            row.add_suffix(&figures(current, Some(next), settings));
            let arrow = gtk::Image::from_icon_name("go-next-symbolic");
            arrow.set_accessible_role(gtk::AccessibleRole::Presentation);
            row.add_suffix(&arrow);
            row.set_activatable(true);
            row.set_tooltip_text(Some(&gettext("Show This Account")));
            let view = self.downgrade();
            row.connect_activated(move |_| {
                let Some(view) = view.upgrade() else { return };
                if let Some(callbacks) = view.imp().callbacks.get() {
                    (callbacks.on_account)(text.account);
                }
            });
            imp.forecast_accounts.append(&row);
        }

        imp.forecast_due_list.remove_all();
        for group in forecast_text::due_groups(outlook, salary_periods, today, settings) {
            if group.rows.is_empty() {
                imp.forecast_due_list.append(&plain_text::action_row(&group.title, &group.summary));
                continue;
            }
            let row = plain_text::expander_row(&group.title, &group.summary);
            for due in &group.rows {
                let child = due_row(due, settings);
                let drill_down = match &due.leads_to {
                    LeadsTo::Nothing => None,
                    LeadsTo::Entry { transaction } => {
                        let target = DrillTarget::Transactions(vec![*transaction]);
                        Some(DrillDown { target, label: due.name.clone() })
                    }
                    LeadsTo::Recurring { key, cadence } => Some(context.series_drill_down(key, &due.name, cadence)),
                };
                if let Some(drill_down) = drill_down {
                    context.connect(&child, drill_down, None);
                }
                row.add_row(&child);
            }
            imp.forecast_due_list.append(&row);
        }
    }

    /// Fills the recurring payments card: fixed costs and subscriptions,
    /// then regular savings and income, possibly ended and ended ones in groups.
    fn render_recurring(&self, report: &RecurringReport, context: &RowContext<'_>) {
        let imp = self.imp();
        let settings = context.input.settings;
        imp.recurring_summary.set_label(
            &report_text::recurring_summary(report, settings)
                .unwrap_or_else(|| gettext("Regular payments show here once they have repeated a few times.")),
        );
        let active = |s: &&RecurringSeries| s.status == SeriesStatus::Active;
        let fixed: Vec<&RecurringSeries> =
            report.series.iter().filter(active).filter(|s| s.direction() == Direction::Out && !s.saving).collect();
        imp.recurring_list.remove_all();
        if fixed.is_empty() {
            imp.recurring_list.append(&placeholder_row(&gettext("No fixed costs or subscriptions found yet.")));
        }
        for series in fixed {
            imp.recurring_list.append(&series_row(series, context));
            if let Some(row) = suggestion_row(series, context) {
                imp.recurring_list.append(&row);
            }
        }

        let other = &imp.recurring_other_list;
        other.remove_all();
        let groups: [(String, SeriesFilter); 4] = [
            (gettext("Regular Savings"), |s| s.status == SeriesStatus::Active && s.saving),
            (gettext("Regular Income"), |s| {
                s.status == SeriesStatus::Active && s.direction() == Direction::In && !s.saving
            }),
            (gettext("Possibly Ended"), |s| s.status == SeriesStatus::PossiblyEnded),
            (gettext("Ended"), |s| s.status == SeriesStatus::Ended),
        ];
        for (title, picks) in groups {
            let members: Vec<&RecurringSeries> = report.series.iter().filter(|s| picks(s)).collect();
            if members.is_empty() {
                continue;
            }
            let count = u32::try_from(members.len()).unwrap_or(u32::MAX);
            let row = plain_text::expander_row(
                &title,
                &ngettext("{n} payment", "{n} payments", count).replace("{n}", &members.len().to_string()),
            );
            for series in members {
                row.add_row(&series_row(series, context));
                if let Some(suggestion) = suggestion_row(series, context) {
                    row.add_row(&suggestion);
                    // A question isn't asked where nobody sees it.
                    row.set_expanded(true);
                }
            }
            other.append(&row);
        }
        other.set_visible(other.first_child().is_some());
    }

    fn render_salary_hint(&self, input: &ReportInput, viewing_current: bool) {
        let imp = self.imp();
        let analysis = &input.analysis;
        // Salary hints are about everyday accounts; a savings group keeps
        // the periods its setting says.
        let hint = report_text::salary_hint(
            analysis.period_mode(input.scope),
            analysis.salary(),
            analysis.next_salary(input.scope),
            viewing_current,
        )
        .filter(|_| input.everyday);
        imp.salary_hint.set_visible(hint.is_some());
        let Some(hint) = hint else { return };
        imp.salary_hint_label.set_label(&hint.text());
        let (choose, confirm) = match hint {
            report_text::SalaryHint::Unconfirmed { .. } => (Some(gettext("C_hange…")), true),
            report_text::SalaryHint::NoneFound | report_text::SalaryHint::ConfirmedMissing => {
                (Some(gettext("C_hoose Salary…")), false)
            }
            report_text::SalaryHint::Overdue { .. } => (None, false),
        };
        imp.salary_choose_button.set_visible(choose.is_some());
        if let Some(label) = choose {
            imp.salary_choose_button.set_label(&label);
        }
        imp.salary_confirm_button.set_visible(confirm);
    }

    fn render_summary(&self, report: &PeriodReport, everyday: bool, names: &dyn Fn(u64) -> String, settings: Settings) {
        let imp = self.imp();
        match report_text::salary_headline(report, settings) {
            Some(headline) => {
                imp.headline_label.set_label(&headline);
                imp.headline_label.set_visible(true);
            }
            None => imp.headline_label.set_visible(false),
        }

        imp.income_label.set_label(&money_text(settings, report.income));
        imp.spending_label.set_label(&money_text(settings, report.spending));
        // Spending is red (its heading says what it is).
        style::mark_negative(&*imp.spending_label, !report.spending.is_zero());
        imp.left_label.set_label(&money_text(settings, report.left_over));
        // A negative amount (red with its minus); the badge warns in words
        // when more was spent than received (not for money moved to savings).
        style::mark_negative(&*imp.left_label, report.left_over.is_negative());
        show_badge(
            &imp.left_badge_slot,
            report
                .overspent()
                .filter(|_| everyday)
                .map(|amount| report_text::overspent_badge(amount, settings))
                .as_ref(),
        );

        let usual = report.usual;
        imp.income_note.set_label(&report_text::usual_note(usual.map(|usual| usual.income), None, settings));
        imp.spending_note.set_label(&report_text::usual_note(usual.map(|usual| usual.spending), None, settings));
        // Only the totals of complete periods are coloured (single
        // categories stay neutral): more income is better, more spending
        // worse.
        let income = report_text::income_comparison(report);
        show_comparison(&imp.income_comparison, income, Development::income_change(income), settings);
        let spending = report_text::spending_comparison(report);
        show_comparison(&imp.spending_comparison, spending, Development::spending_change(spending), settings);
        imp.left_note.set_label(&report_text::left_over_note(report, everyday, settings));

        let mut details = Vec::new();
        if let Some(pace) = report.pace.filter(|_| everyday) {
            details.push(report_text::pace_text(pace, settings));
        }
        details.extend(report_text::composition_lines(report, settings));
        if let Some(gap) = &report.moved_gap {
            details.push(report_text::moved_gap_note(gap, names));
        }
        if report.pending_count > 0 {
            details.push(
                ngettext(
                    "Includes {n} pending transaction.",
                    "Includes {n} pending transactions.",
                    u32::try_from(report.pending_count).unwrap_or(u32::MAX),
                )
                .replace("{n}", &report.pending_count.to_string()),
            );
        }
        if !report.excluded_currencies.is_empty() {
            let codes: Vec<&str> = report.excluded_currencies.iter().map(|c| c.as_str()).collect();
            // Translators: {currencies} e.g. "USD, CHF"; {currency} e.g. "EUR".
            details.push(
                gettext("Transactions in {currencies} are left out: reports show {currency} only.")
                    .replace("{currencies}", &codes.join(", "))
                    .replace("{currency}", report.currency.as_str()),
            );
        }
        details.push(report_text::usual_explanation(report));
        imp.details_label.set_label(&details.join("\n"));
    }

    /// Shows what needs attention (`items`, the most urgent first), each
    /// row leading to the row it is about; hidden without any.
    fn render_attention(&self, items: &[Attention], context: &RowContext<'_>) {
        let imp = self.imp();
        let list = &imp.attention_list;
        list.remove_all();
        imp.attention_section.set_visible(!items.is_empty());
        let input = context.input;
        let salary_periods = salary_periods(input);
        let today = input.analysis.today();
        for item in items {
            let category = match item {
                Attention::Budget(status) => context.name(Some(status.category)),
                _ => String::new(),
            };
            let text =
                report_text::attention_text(item, &category, salary_periods, context.period.end, today, input.settings);
            let row = plain_text::action_row(&text.title, &text.subtitle);
            row.set_subtitle_lines(0);
            let level = item.level();
            let icon = gtk::Image::from_icon_name(style::alert_icon_name(level));
            icon.add_css_class(match level {
                AlertLevel::Approaching => "warning",
                AlertLevel::Over => "error",
            });
            icon.set_accessible_role(gtk::AccessibleRole::Presentation);
            row.add_prefix(&icon);
            let arrow = gtk::Image::from_icon_name("go-next-symbolic");
            arrow.set_accessible_role(gtk::AccessibleRole::Presentation);
            row.add_suffix(&arrow);
            row.set_activatable(true);
            let target = AttentionTarget::of(item);
            let view = self.downgrade();
            row.connect_activated(move |_| {
                if let Some(view) = view.upgrade() {
                    view.reveal(target);
                }
            });
            list.append(&row);
        }
    }

    /// Scrolls to the row `target` is about and moves the focus there.
    fn reveal(&self, target: AttentionTarget) {
        let imp = self.imp();
        let (shown, focused): (Option<gtk::Widget>, Option<gtk::Widget>) = match target {
            AttentionTarget::Budget(id) => {
                let row = imp.budget_rows.borrow().get(&id).and_then(glib::WeakRef::upgrade).map(Cast::upcast);
                (row.clone(), row)
            }
            // The forecast's top, its payments still due focused.
            AttentionTarget::Forecast => {
                (Some(imp.forecast_section.get().upcast()), imp.forecast_due_list.row_at_index(0).map(Cast::upcast))
            }
            AttentionTarget::Spending => {
                let row = imp.spending_list.row_at_index(0).map(Cast::upcast);
                (row.clone(), row)
            }
        };
        if let Some(shown) = shown {
            imp.report_viewport.scroll_to(&shown, None);
        }
        if let Some(focused) = focused {
            focused.grab_focus();
        }
    }

    /// Hides every warning outside the rows (the lock, nothing to show).
    fn clear_warnings(&self) {
        let imp = self.imp();
        imp.attention_list.remove_all();
        imp.attention_section.set_visible(false);
        show_badge(&imp.left_badge_slot, None);
        show_badge(&imp.forecast_badge_slot, None);
    }

    /// Shows what the securities did in the period (hidden without a
    /// securities account).
    fn render_securities(&self, input: &ReportInput, change: Option<&Result<PeriodChange, MoneyError>>) {
        let imp = self.imp();
        let lines = match change {
            Some(Ok(change)) => {
                let names =
                    |id: u64| input.accounts.get(&TransferCounterpart::Account(id)).cloned().unwrap_or_default();
                kontofux_app::overview::securities_lines(change, &names, input.settings)
            }
            Some(Err(error)) => {
                log::error!("Computing what the securities did failed: {error}");
                Vec::new()
            }
            None => Vec::new(),
        };
        imp.securities_section.set_visible(!lines.is_empty());
        crate::overview::fill_period_lines(&imp.securities_lines, &lines);
    }

    fn render_chart(&self, input: &ReportInput, selected: usize, with_depots: bool, trend: &SharedTrend) {
        let imp = self.imp();
        let Some(chart) = imp.chart.get() else { return };
        let settings = input.settings;
        let today = input.analysis.today();
        let periods = input.analysis.periods(input.scope);
        let (trend, usual): (&[TrendPoint], Option<&Usual>) = match trend.as_ref() {
            Ok((trend, usual)) => (trend, usual.as_ref()),
            Err(error) => {
                log::error!("Computing the trend failed: {error}");
                (&[], None)
            }
        };
        if trend.iter().filter(|point| point.complete).count() < MIN_TREND_PERIODS {
            imp.chart_stack.set_visible_child_name("empty");
            imp.chart_footer.set_visible(false);
            chart.clear();
            return;
        }
        imp.chart_stack.set_visible_child_name("chart");
        imp.chart_footer.set_visible(true);
        imp.chart_legend.set_visible(input.everyday);
        if !input.everyday {
            // A savings group: what came in per period, against what is usual.
            imp.chart_title.set_label(&gettext("Moved In per Period"));
            let footer = kontofux_app::overview::moved_trend_footer(usual, settings);
            imp.chart_footer.set_label(&footer);
            let bars = trend
                .iter()
                .filter_map(|point| Some(moved_bar(point, periods.get(point.period_index)?, today, settings)))
                .collect();
            let decor =
                Decor { color: CategoryColor::Teal, average: usual.map(|usual| usual.moved.amount.to_major_f64()) };
            chart.set(bars, selected, Some(&footer), settings.number_format(), decor);
            return;
        }
        imp.chart_title.set_label(&gettext("Income and Spending"));
        imp.chart_footer.set_label(&report_text::trend_footer(usual, with_depots, settings));

        let with_periods: Vec<(TrendPoint, Period)> =
            trend.iter().filter_map(|point| periods.get(point.period_index).map(|period| (*point, *period))).collect();
        let recent = &with_periods[with_periods.len().saturating_sub(RECENT_PERIODS)..];
        let description = report_text::trend_summary(recent, today, settings);
        let bars = with_periods.iter().map(|(point, period)| bar(point, period, today, settings)).collect();
        chart.set(bars, selected, description.as_deref(), settings.number_format(), Decor::default());
    }
}

/// Whether the scope's current period ends when the next salary arrives.
fn salary_periods(input: &ReportInput) -> bool {
    let analysis = &input.analysis;
    analysis.period_mode(input.scope) == PeriodMode::Salary && analysis.next_salary(input.scope).is_some()
}

/// Shows `comparison` ("18 % more than usual") on `label` in the colour of
/// its `development`; hides the label without one.
fn show_comparison(label: &gtk::Label, comparison: Option<Comparison>, development: Development, settings: Settings) {
    label.set_visible(comparison.is_some());
    label.set_label(&comparison.map(|c| c.usual_text(settings.number_format())).unwrap_or_default());
    style::mark_development(label, development);
}

/// `amount` at the end of a row, below it the balance expected `then`;
/// negative ones in red.
fn figures(amount: Money, then: Option<Money>, settings: Settings) -> gtk::Box {
    let figures = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
    let label = |text: &str, negative: bool| {
        let label = gtk::Label::builder().label(text).xalign(1.0).css_classes(["numeric"]).build();
        style::mark_negative(&label, negative);
        label
    };
    figures.append(&label(&money_text(settings, amount), amount.is_negative()));
    if let Some(balance) = then {
        let then = label(&forecast_text::balance_after_text(balance, settings), balance.is_negative());
        then.add_css_class("caption");
        if !balance.is_negative() {
            then.add_css_class("dim-label");
        }
        figures.append(&then);
    }
    figures
}

/// A payment to come: its amount, below it the balance it leaves.
fn due_row(due: &forecast_text::DueRow, settings: Settings) -> adw::ActionRow {
    let row = plain_text::action_row(&due.name, &due.subtitle);
    row.add_suffix(&figures(due.amount, due.balance_after, settings));
    row
}

/// Shows `badge` in `slot` (hidden without one).
fn show_badge(slot: &gtk::Box, badge: Option<&Badge>) {
    crate::widgets::remove_children(slot);
    slot.set_visible(badge.is_some());
    if let Some(badge) = badge {
        slot.append(&style::badge(badge));
    }
}

/// Fills `legend` with a mark and a label per entry (replacing what it
/// showed).
fn build_legend(legend: &gtk::Box, entries: &[(String, LegendMark)]) {
    crate::widgets::remove_children(legend);
    for (label, mark) in entries {
        let item = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        item.append(&legend_mark(*mark));
        let text = gtk::Label::new(Some(label));
        text.add_css_class("caption");
        item.append(&text);
        legend.append(&item);
    }
}

/// "Groceries · 28 Oct – 27 Nov".
fn drill_label(what: &str, period: &str) -> String {
    // Translators: what a filtered transaction list shows, e.g. "Groceries
    // · 28 Oct – 27 Nov".
    gettext("{what} · {period}").replace("{what}", what).replace("{period}", period)
}

fn bar(point: &TrendPoint, period: &Period, today: Date, settings: Settings) -> Bar {
    // Translators: a period's figures in the chart's tooltip.
    let tooltip = gettext("{period}\nIncome: {income}\nSpending: {spending}\nLeft over: {left}")
        .replace("{period}", &report_text::period_title(period, today))
        .replace("{income}", &money_text(settings, point.income))
        .replace("{spending}", &money_text(settings, point.spending))
        .replace("{left}", &money_text(settings, point.left_over));
    Bar {
        period_index: point.period_index,
        values: BarValues::IncomeSpending {
            income: point.income.to_major_f64(),
            spending: point.spending.to_major_f64(),
            left_over: point.left_over.to_major_f64(),
        },
        label: report_text::chart_label(period),
        tooltip,
    }
}

/// A period's bar of a savings group's chart: what came in (less what went
/// out).
fn moved_bar(point: &TrendPoint, period: &Period, today: Date, settings: Settings) -> Bar {
    // Translators: a period's figure in the chart's tooltip.
    let tooltip = gettext("{period}\nMoved in: {amount}")
        .replace("{period}", &report_text::period_title(period, today))
        .replace("{amount}", &money_text(settings, point.moved));
    Bar {
        period_index: point.period_index,
        values: BarValues::Category { amount: point.moved.to_major_f64(), budget: None },
        label: report_text::chart_label(period),
        tooltip,
    }
}

fn category_bar(name: &str, point: &CategoryTrendPoint, period: &Period, today: Date, settings: Settings) -> Bar {
    // Translators: a period's figure in the category trend's tooltip.
    let mut tooltip = gettext("{period}\n{category}: {amount}")
        .replace("{period}", &report_text::period_title(period, today))
        .replace("{category}", name)
        .replace("{amount}", &money_text(settings, point.amount));
    if let Some(budget) = point.budget {
        tooltip.push('\n');
        tooltip.push_str(&gettext("Budget {amount}").replace("{amount}", &money_text(settings, budget)));
    }
    Bar {
        period_index: point.period_index,
        values: BarValues::Category {
            amount: point.amount.to_major_f64(),
            budget: point.budget.map(Money::to_major_f64),
        },
        label: report_text::chart_label(period),
        tooltip,
    }
}

#[derive(Debug, Clone, Copy)]
enum LegendMark {
    Income,
    Spending,
    /// A solid line (left over, budget).
    LeftOver,
    /// A dashed line.
    Average,
    /// A solid line in the accent colour.
    Balance,
    /// A dashed line in the accent colour.
    Expected,
    /// A shaded band in the accent colour.
    Range,
    /// A dot.
    Due,
    /// A ring.
    Lowest,
}

fn legend_mark(mark: LegendMark) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder()
        .content_width(14)
        .content_height(10)
        .valign(gtk::Align::Center)
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    area.set_draw_func(move |area, cr, width, height| {
        let style = ChartStyle::of(area);
        let (width, height) = (f64::from(width), f64::from(height));
        match mark {
            LegendMark::Income => {
                cr.rectangle(0.0, 0.0, width, height);
                style.positive(cr, 1.0);
                let _ = cr.fill();
            }
            LegendMark::Spending => {
                cr.rectangle(0.0, 0.0, width, height);
                style.negative(cr, 1.0);
                let _ = cr.fill();
            }
            LegendMark::LeftOver => {
                cr.set_line_width(2.0);
                cr.move_to(0.0, height / 2.0);
                cr.line_to(width, height / 2.0);
                style.text(cr, 1.0);
                let _ = cr.stroke();
            }
            LegendMark::Average => {
                cr.set_line_width(1.5);
                cr.set_dash(&[4.0, 3.0], 0.0);
                cr.move_to(0.0, height / 2.0);
                cr.line_to(width, height / 2.0);
                style.text(cr, 0.8);
                let _ = cr.stroke();
            }
            LegendMark::Balance | LegendMark::Expected => {
                cr.set_line_width(2.0);
                if matches!(mark, LegendMark::Expected) {
                    cr.set_dash(&[4.0, 3.0], 0.0);
                }
                cr.move_to(0.0, height / 2.0);
                cr.line_to(width, height / 2.0);
                style.accent(cr, 1.0);
                let _ = cr.stroke();
            }
            LegendMark::Range => {
                cr.rectangle(0.0, 0.0, width, height);
                style.accent(cr, 0.18);
                let _ = cr.fill();
            }
            LegendMark::Due => {
                cr.arc(width / 2.0, height / 2.0, 3.5, 0.0, std::f64::consts::TAU);
                style.text(cr, 1.0);
                let _ = cr.fill();
            }
            LegendMark::Lowest => {
                cr.set_line_width(2.0);
                cr.arc(width / 2.0, height / 2.0, 4.0, 0.0, std::f64::consts::TAU);
                style.text(cr, 1.0);
                let _ = cr.stroke();
            }
        }
    });
    crate::chart::redraw_on_style_changes(&[&area]);
    area
}

/// What the rows of a category list need.
struct RowContext<'a> {
    view: glib::WeakRef<KontofuxReportsView>,
    input: &'a ReportInput,
    period: Period,
    /// The period still runs.
    is_current: bool,
    /// The period's title, for drill-down labels.
    title: &'a str,
}

/// What a row's menu offers besides showing its transactions.
#[derive(Debug, Clone, PartialEq)]
enum RowMenu {
    /// A category: its trend, and a budget for spending.
    Category { id: u64, budget: bool },
    /// Without a category: categorise them.
    Uncategorised,
    /// A budget: change or remove it.
    Budget { category: u64, budget_id: u64 },
    /// A recurring payment: say it isn't one, or that it ended (or take
    /// that back).
    Series {
        key: SeriesKey,
        name: String,
        status: SeriesStatus,
        /// The key of the user's decision that ended it.
        decided: Option<SeriesKey>,
        /// The latest payment ("Has Ended" ends it with this one).
        last: Date,
        /// The key the user marked it as recurring with.
        manual: Option<Box<SeriesKey>>,
    },
}

impl RowContext<'_> {
    /// The name of a line of money in or out (`direction`).
    fn line_name(&self, kind: LineKind, direction: Direction) -> String {
        match kind {
            LineKind::Category(id) => self.name(Some(id)),
            _ => report_text::line_name(kind, direction, &self.input.accounts).unwrap_or_default(),
        }
    }

    /// The colour of a line: its category's, else a fixed one per kind.
    fn line_color(&self, kind: LineKind) -> CategoryColor {
        match kind {
            LineKind::Category(id) => self.color(Some(id)),
            LineKind::Refunds => CategoryColor::Green,
            LineKind::Savings => CategoryColor::Teal,
            LineKind::OtherAccounts | LineKind::Account(_) => CategoryColor::Blue,
            LineKind::Uncategorised => CategoryColor::Slate,
        }
    }

    fn name(&self, category: Option<u64>) -> String {
        match category {
            Some(id) => self
                .input
                .categories
                .get(&id)
                // Deleted since the analysis was made; the next one drops it.
                .map_or_else(|| gettextrs::pgettext("category", "Unnamed"), |category| category.name.clone()),
            None => gettext("Without category"),
        }
    }

    fn color(&self, category: Option<u64>) -> CategoryColor {
        category.and_then(|id| self.input.categories.get(&id)).map_or(CategoryColor::Slate, |c| c.color)
    }

    /// The menu of a category list's line, if it has more than showing its
    /// transactions.
    fn line_menu(&self, line: &CategoryLine) -> Option<RowMenu> {
        match line.kind {
            LineKind::Category(id) => {
                let spending = self.input.categories.get(&id).is_some_and(|c| c.role == CategoryRole::Spending);
                Some(RowMenu::Category { id, budget: spending })
            }
            LineKind::Uncategorised => Some(RowMenu::Uncategorised),
            LineKind::Refunds | LineKind::Savings | LineKind::OtherAccounts | LineKind::Account(_) => None,
        }
    }

    fn drill_down(&self, selection: Selection, name: &str) -> DrillDown {
        DrillDown {
            target: DrillTarget::Period { period: self.period, selection },
            label: drill_label(name, self.title),
        }
    }

    /// The transactions of a recurring payment.
    fn series_drill_down(&self, key: &SeriesKey, name: &str, cadence: &str) -> DrillDown {
        DrillDown { target: DrillTarget::Series(key.clone()), label: drill_label(name, cadence) }
    }

    /// Makes `row` show `drill_down`'s transactions when activated, with a
    /// menu offering that and what `menu` adds.
    fn connect(&self, row: &impl IsA<gtk::Widget>, drill_down: DrillDown, menu: Option<RowMenu>) {
        if let Some(row) = row.dynamic_cast_ref::<adw::ActionRow>() {
            row.set_activatable(true);
            row.set_tooltip_text(Some(&gettext("Show Transactions")));
            let view = self.view.clone();
            let shown = drill_down.clone();
            row.connect_activated(move |_| {
                if let Some(view) = view.upgrade() {
                    view.drill_down(shown.clone());
                }
            });
        }
        if let Some(menu) = menu {
            self.attach_menu(row, drill_down, menu);
        } else if let Some(row) = row.dynamic_cast_ref::<adw::ActionRow>() {
            let arrow = gtk::Image::from_icon_name("go-next-symbolic");
            arrow.set_accessible_role(gtk::AccessibleRole::Presentation);
            row.add_suffix(&arrow);
        }
    }

    /// Adds a menu button to `row`: "Show Transactions" (`drill_down`) and
    /// what `menu` offers.
    fn attach_menu(&self, row: &impl IsA<gtk::Widget>, drill_down: DrillDown, menu: RowMenu) {
        let actions = gio::SimpleActionGroup::new();
        let show = gio::SimpleAction::new("show", None);
        let view = self.view.clone();
        show.connect_activate(move |_, _| {
            if let Some(view) = view.upgrade() {
                view.drill_down(drill_down.clone());
            }
        });
        actions.add_action(&show);
        if let RowMenu::Series { key, name, last, decided, manual, .. } = &menu {
            for (action, edit) in [
                ("edit", SeriesEdit::Change(key.clone())),
                ("unmark", SeriesEdit::Unmark { key: manual.as_deref().unwrap_or(key).clone(), name: name.clone() }),
            ] {
                let entry = gio::SimpleAction::new(action, None);
                let view = self.view.clone();
                entry.connect_activate(move |_, _| {
                    if let Some(view) = view.upgrade() {
                        view.edit_series(edit.clone());
                    }
                });
                actions.add_action(&entry);
            }
            for (action, key, decision) in [
                ("not-recurring", key, Some(RecurringDecision::NotRecurring)),
                ("ended", key, Some(RecurringDecision::Ended { last: *last })),
                // Takes the decision back, by its own key.
                ("active", decided.as_ref().unwrap_or(key), None),
            ] {
                let entry = gio::SimpleAction::new(action, None);
                let view = self.view.clone();
                let choice = RecurringChoice { key: key.clone(), decision, name: name.clone() };
                entry.connect_activate(move |_, _| {
                    if let Some(view) = view.upgrade() {
                        view.decide(choice.clone());
                    }
                });
                actions.add_action(&entry);
            }
        }
        row.insert_action_group("row", Some(&actions));

        let model = gio::Menu::new();
        let item = |label: String, action: &str, target: Option<u64>| {
            let item = gio::MenuItem::new(Some(&label), None);
            item.set_action_and_target_value(Some(action), target.map(|id| id.to_variant()).as_ref());
            item
        };
        match menu {
            RowMenu::Category { id, budget } => {
                model.append_item(&item(gettext("Show _Transactions"), "row.show", None));
                model.append_item(&item(gettext("Show T_rend"), "reports.show-trend", Some(id)));
                if budget {
                    let label = if self.input.budgeted.contains(&id) {
                        gettext("_Edit Budget…")
                    } else {
                        gettext("Set _Budget…")
                    };
                    model.append_item(&item(label, "win.edit-budget", Some(id)));
                }
            }
            RowMenu::Uncategorised => {
                model.append_item(&item(gettext("Show _Transactions"), "row.show", None));
                model.append_item(&item(gettext("_Categorise…"), "win.categorise", None));
            }
            RowMenu::Budget { category, budget_id } => {
                model.append_item(&item(gettext("_Edit Budget…"), "win.edit-budget", Some(category)));
                model.append_item(&item(gettext("Show _Transactions"), "row.show", None));
                model.append_item(&item(gettext("Show T_rend"), "reports.show-trend", Some(category)));
                let remove = gio::Menu::new();
                remove.append_item(&item(gettext("_Remove Budget"), "win.remove-budget", Some(budget_id)));
                model.append_section(None, &remove);
            }
            RowMenu::Series { status, decided, manual, .. } => {
                model.append_item(&item(gettext("Show _Transactions"), "row.show", None));
                model.append_item(&item(gettext("_Change…"), "row.edit", None));
                let decide = gio::Menu::new();
                if status == SeriesStatus::Ended && decided.is_some() {
                    decide.append_item(&item(gettext("_Still Active"), "row.active", None));
                } else if status != SeriesStatus::Ended {
                    decide.append_item(&item(gettext("Has _Ended"), "row.ended", None));
                }
                // Marked by the user: taking the mark back, not "not
                // recurring", which the mark would override.
                if manual.is_some() {
                    decide.append_item(&item(gettext("Remove _Mark"), "row.unmark", None));
                } else {
                    decide.append_item(&item(gettext("_Not Recurring"), "row.not-recurring", None));
                }
                model.append_section(None, &decide);
            }
        }
        let button = crate::context_menu::attach(row, model.upcast_ref(), &gettext("More Options"));
        if let Some(row) = row.dynamic_cast_ref::<adw::ActionRow>() {
            row.add_suffix(&button);
        } else if let Some(row) = row.dynamic_cast_ref::<adw::ExpanderRow>() {
            row.add_suffix(&button);
        }
    }
}

/// Fills `list` with one row per line of `kind`; `empty` if there are none.
fn fill_list(list: &gtk::ListBox, lines: &[CategoryLine], context: &RowContext<'_>, kind: ReportList, empty: &str) {
    list.remove_all();
    if lines.is_empty() {
        list.append(&placeholder_row(empty));
        return;
    }
    for line in lines {
        list.append(&category_row(line, context, kind));
    }
}

/// A dim row saying that a list is empty.
fn placeholder_row(text: &str) -> adw::ActionRow {
    let row = plain_text::action_row(text, "");
    row.add_css_class("dim-label");
    row
}

fn category_row(line: &CategoryLine, context: &RowContext<'_>, list: ReportList) -> gtk::Widget {
    let settings = context.input.settings;
    let format = settings.number_format();
    let name = context.line_name(line.kind, list.direction());
    let color = context.line_color(line.kind);
    let subtitle = report_text::category_subtitle(line, context.is_current, format);
    let amount = amount_suffix(line, color, list, settings);
    let menu = context.line_menu(line);

    if line.children.is_empty() {
        let row = plain_text::action_row(&name, &subtitle);
        row.add_prefix(&chart_style::color_dot(color));
        row.add_suffix(&amount);
        context.connect(&row, context.drill_down(line_selection(line.kind, list), &name), menu);
        return row.upcast();
    }

    let row = plain_text::expander_row(&name, &subtitle);
    row.add_prefix(&chart_style::color_dot(color));
    row.add_suffix(&amount);
    if let Some(menu) = menu {
        context.attach_menu(&row, context.drill_down(line_selection(line.kind, list), &name), menu);
    }
    for child in &line.children {
        let child_name = context.line_name(child.kind, list.direction());
        let child_row =
            plain_text::action_row(&child_name, &report_text::category_subtitle(child, context.is_current, format));
        let child_color = match child.kind {
            LineKind::Account(_) => color,
            kind => context.line_color(kind),
        };
        child_row.add_suffix(&amount_suffix(child, child_color, list, settings));
        let full_name = drill_label_name(&name, &child_name);
        let child_menu = context.line_menu(child);
        context.connect(&child_row, context.drill_down(line_selection(child.kind, list), &full_name), child_menu);
        row.add_row(&child_row);
    }
    let all_label = match line.kind {
        LineKind::Category(_) => gettext("All Transactions of This Category"),
        _ => gettext("All of These Transactions"),
    };
    let all = plain_text::action_row(&all_label, "");
    context.connect(&all, context.drill_down(line_selection(line.kind, list), &name), None);
    row.add_row(&all);
    row.upcast()
}

/// Fills the budgets card: a row per budget of the period shown, then the
/// paused ones, or a hint without any. Returns the budgets' rows by id.
fn fill_budgets(
    list: &gtk::ListBox,
    budgets: &[BudgetStatus],
    paused: &[PausedBudget],
    context: &RowContext<'_>,
) -> HashMap<u64, glib::WeakRef<adw::ActionRow>> {
    list.remove_all();
    let mut rows = HashMap::new();
    if budgets.is_empty() && paused.is_empty() {
        list.append(&placeholder_row(&gettext("Set a limit for a category to see how you’re doing.")));
        return rows;
    }
    for status in budgets {
        let row = budget_row(status, context);
        rows.insert(status.budget_id, row.downgrade());
        list.append(&row);
    }
    for budget in paused {
        list.append(&paused_budget_row(budget, context));
    }
    rows
}

/// A budget whose category no longer counts as spending: it explains
/// itself and can only be removed.
fn paused_budget_row(budget: &PausedBudget, context: &RowContext<'_>) -> adw::ActionRow {
    let name = context.name(Some(budget.category));
    let row = plain_text::action_row(&name, &report_text::paused_budget_text());
    row.set_subtitle_lines(0);
    row.add_prefix(&chart_style::color_dot(context.color(Some(budget.category))));
    let remove = gtk::Button::builder()
        .icon_name("user-trash-symbolic")
        .tooltip_text(gettext("Remove Budget"))
        .valign(gtk::Align::Center)
        .action_name("win.remove-budget")
        .action_target(&budget.budget_id.to_variant())
        .build();
    remove.add_css_class("flat");
    // Translators: the accessible name of a paused budget's remove button,
    // e.g. "Remove Budget of Groceries".
    remove.update_property(&[gtk::accessible::Property::Label(
        &gettext("Remove Budget of {category}").replace("{category}", &name),
    )]);
    row.add_suffix(&remove);
    row
}

fn budget_row(status: &BudgetStatus, context: &RowContext<'_>) -> adw::ActionRow {
    let settings = context.input.settings;
    let name = context.name(Some(status.category));
    let row = plain_text::action_row(&name, &report_text::budget_subtitle(status, settings));
    row.set_subtitle_lines(0);
    row.set_activatable(true);
    row.set_tooltip_text(Some(&gettext("Edit Budget")));
    row.add_prefix(&chart_style::color_dot(context.color(Some(status.category))));
    // The bar (neutral, amber when approaching the limit, red with the
    // limit marked when over) and a badge saying a warning in words.
    let suffix = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .valign(gtk::Align::Center)
        .halign(gtk::Align::End)
        .build();
    // Translators: the accessible name of a budget's level bar, e.g.
    // "Budget of Groceries".
    let label = gettext("Budget of {category}").replace("{category}", &name);
    let value = report_text::budget_value_text(status, settings);
    let shape = chart_style::budget_bar_shape(status.spent, status.available, status.pace.level());
    let bar = chart_style::budget_bar(shape, &label, &value);
    bar.set_halign(gtk::Align::End);
    suffix.append(&bar);
    if let Some(badge) = report_text::budget_badge(status, settings) {
        let badge = style::badge(&badge);
        badge.set_halign(gtk::Align::End);
        suffix.append(&badge);
    }
    row.add_suffix(&suffix);
    let category = status.category;
    row.connect_activated(move |row| {
        let _ = row.activate_action("win.edit-budget", Some(&category.to_variant()));
    });
    let menu = RowMenu::Budget { category, budget_id: status.budget_id };
    // Its money out and refunds: what the budget counts.
    let selection = Selection::Category { id: category, direction: None };
    context.attach_menu(&row, context.drill_down(selection, &name), menu);
    row
}

/// A recurring payment: payee, category, cadence and next date, the
/// expected amount (and a recent price change), and a menu.
fn series_row(series: &RecurringSeries, context: &RowContext<'_>) -> adw::ActionRow {
    let settings = context.input.settings;
    let today = context.input.analysis.today();
    let category = series.category.map(|id| context.name(Some(id)));
    let row = plain_text::action_row(&series.name, &report_text::series_subtitle(series, category.as_deref(), today));
    row.add_prefix(&chart_style::color_dot(context.color(series.category)));
    let suffix =
        gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(2).valign(gtk::Align::Center).build();
    let amount = gtk::Label::builder().label(money_text(settings, series.expected_amount)).xalign(1.0).build();
    amount.add_css_class("numeric");
    // A magnitude: payments out are spending.
    style::mark_negative(&amount, series.direction() == Direction::Out);
    suffix.append(&amount);
    if let Some(change) = series.price_change {
        let (text, spoken) = report_text::price_change_text(change, settings);
        let was = gtk::Label::builder().label(text).xalign(1.0).build();
        was.add_css_class("caption");
        was.update_property(&[gtk::accessible::Property::Label(&spoken)]);
        let development = report_text::price_change_development(series);
        if development == Development::Same {
            was.add_css_class("dim-label");
        }
        style::mark_development(&was, development);
        suffix.append(&was);
    }
    row.add_suffix(&suffix);
    let cadence = report_text::cadence_text(series.cadence);
    let menu = RowMenu::Series {
        key: series.key.clone(),
        name: series.name.clone(),
        status: series.status,
        decided: series.decision.as_ref().map(|decision| decision.key.clone()),
        last: series.last_date,
        manual: series.manual.as_ref().map(|manual| Box::new(manual.key.clone())),
    };
    context.connect(&row, context.series_drill_down(&series.key, &series.name, &cadence), Some(menu));
    row
}

/// The question whether another payment is the missing one of `series`.
fn suggestion_row(series: &RecurringSeries, context: &RowContext<'_>) -> Option<gtk::ListBoxRow> {
    let transaction = series.suggested.as_ref()?.transaction;
    let texts = report_text::suggested_payment(series, context.input.analysis.today(), context.input.settings)?;
    let [yes, no] = crate::transactions::suggestion_buttons(&series.name);
    for (button, belongs) in [(&yes, true), (&no, false)] {
        let view = context.view.clone();
        button.connect_clicked(move |_| {
            if let Some(view) = view.upgrade() {
                view.answer_suggestion(transaction, belongs);
            }
        });
    }
    Some(crate::detail_row::detail_row(&texts, &[&yes, &no]))
}

/// "Groceries › Supermarket".
fn drill_label_name(parent: &str, child: &str) -> String {
    format!("{parent} › {child}")
}

/// Which transactions a line of `kind` in `list` stands for: income and
/// spending are net, so both directions of a category.
fn line_selection(kind: LineKind, list: ReportList) -> Selection {
    let direction = list.direction();
    let one_way = matches!(list, ReportList::MovedIn | ReportList::MovedOut).then_some(direction);
    match kind {
        LineKind::Category(id) => Selection::Category { id, direction: one_way },
        LineKind::Uncategorised => Selection::Uncategorised(direction),
        LineKind::Refunds => Selection::Refunds,
        LineKind::Savings => Selection::Savings(direction),
        LineKind::OtherAccounts => Selection::OtherAccounts(direction),
        LineKind::Account(account) => Selection::Account { account, direction },
    }
}

/// The amount and, with a share, a bar showing it.
fn amount_suffix(line: &CategoryLine, color: CategoryColor, list: ReportList, settings: Settings) -> gtk::Box {
    let suffix =
        gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).valign(gtk::Align::Center).build();
    let (text, negative) = report_text::line_amount_text(line.amount, list, settings);
    let amount = gtk::Label::builder().label(text).xalign(1.0).build();
    amount.add_css_class("numeric");
    style::mark_negative(&amount, negative);
    suffix.append(&amount);
    if let Some(share) = line.share_permille {
        let bar = chart_style::share_bar(color, share);
        bar.set_halign(gtk::Align::End);
        suffix.append(&bar);
    }
    suffix
}

/// Whether the trend card's dropdown begins with an item that asks to choose a
/// category, and the position of its selected item. A dropdown always has an
/// item selected: without that one it would name the first category where none
/// is shown, and choosing that would do nothing. One that `asks` already goes on
/// so with the same `choices`: its items don't change under the user's hand.
fn trend_selection(choices: &[(u64, String)], selected: Option<u64>, asks: bool) -> (bool, u32) {
    let position = selected.and_then(|id| choices.iter().position(|(choice, _)| *choice == id));
    let asks = !choices.is_empty() && (asks || position.is_none());
    (asks, position.map_or(0, |position| position as u32 + u32::from(asks)))
}

#[cfg(test)]
mod tests {
    use kontofux_app::detail_row::DetailTexts;
    use kontofux_core::{Database, Date};

    use super::*;

    fn analysis() -> Arc<Analysis> {
        Arc::new(Analysis::build(&Database::default(), Date::new(2026, 3, 20).unwrap()))
    }

    #[test]
    fn a_payment_to_come_fits_the_least_window_with_large_text() {
        use kontofux_core::Currency;
        crate::display_test::with_gtk(|| {
            for scale in [1.0, 1.5, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                let due = forecast_text::DueRow {
                    name: "Hausverwaltung Musterstadt GmbH & Co. KG".to_string(),
                    subtitle: "Dec 1, 2026 · Standing order, monthly · It isn’t known whether it was ordered"
                        .to_string(),
                    amount: Money::from_minor(-1_234_567, Currency::EUR),
                    balance_after: Some(Money::from_minor(-12_345_678, Currency::EUR)),
                    leads_to: LeadsTo::Nothing,
                };
                let row = due_row(&due, Settings::default());
                // GNOME's least window, less the page's margins at that width.
                let (least, ..) = row.measure(gtk::Orientation::Horizontal, -1);
                assert!(least <= 360 - 2 * 12, "{least} pixels at {scale}");
            }
        });
    }

    #[test]
    fn a_question_about_a_payment_fits_the_least_window_with_large_text() {
        crate::display_test::with_gtk(|| {
            for scale in [1.0, 1.5, 2.0] {
                let _scaled = crate::display_test::text_scale(scale);
                let value = "Hausverwaltung Musterstadt GmbH & Co. KG · 4 Dec 2026";
                let texts = DetailTexts::new("Does this payment belong to it?", value);
                let [yes, no] = crate::transactions::suggestion_buttons("Hausverwaltung Musterstadt GmbH & Co. KG");
                let row = crate::detail_row::detail_row(&texts, &[&yes, &no]);
                let (least, ..) = row.measure(gtk::Orientation::Horizontal, -1);
                assert!(least <= 360 - 2 * 12, "{least} pixels at {scale}");
            }
        });
    }

    fn trend() -> SharedCategoryTrend {
        Arc::new(Ok(Vec::new()))
    }

    #[test]
    fn the_trend_card_never_names_a_category_it_does_not_show() {
        let choices = [(7, "Food".to_owned()), (3, "Rent".to_owned())];
        assert_eq!(trend_selection(&choices, Some(3), false), (false, 1));
        assert_eq!(trend_selection(&choices, None, false), (true, 0));
        assert_eq!(trend_selection(&choices, Some(4), false), (true, 0), "one that is gone");
        assert_eq!(trend_selection(&choices, Some(7), true), (true, 1), "the first category, once chosen");
        assert_eq!(trend_selection(&[], None, true), (false, 0));
    }

    #[test]
    fn the_cache_holds_one_analysis_in_one_scope() {
        let (first, second) = (analysis(), analysis());
        let mut cache = QueryCache::default();
        cache.use_input(&first, ReportScope::All);
        cache.trend = Some(Arc::new(Ok((Vec::new(), None))));
        cache.store_category_trend(7, trend());

        cache.use_input(&first, ReportScope::All);
        assert!(cache.holds(&first, ReportScope::All) && cache.trend.is_some() && cache.category_trend(7).is_some());
        cache.use_input(&first, ReportScope::Account(1));
        assert!(cache.trend.is_none() && cache.category_trend(7).is_none(), "another scope");
        assert!(!cache.holds(&first, ReportScope::All));
        cache.store_category_trend(7, trend());
        cache.use_input(&second, ReportScope::Account(1));
        assert!(cache.category_trend(7).is_none(), "another analysis");
    }

    #[test]
    fn the_cache_keeps_the_newest_category_trends() {
        let mut cache = QueryCache::default();
        cache.use_input(&analysis(), ReportScope::All);
        for id in 0..CACHED_CATEGORY_TRENDS as u64 {
            cache.store_category_trend(id, trend());
        }
        cache.store_category_trend(0, trend());
        cache.store_category_trend(100, trend());

        assert!(cache.category_trend(0).is_some(), "stored again, so newer");
        assert!(cache.category_trend(1).is_none(), "the oldest went");
        assert!(cache.category_trend(100).is_some());
        assert_eq!(cache.category_trends.len(), CACHED_CATEGORY_TRENDS);
    }

    #[test]
    fn every_line_shows_its_own_transactions() {
        use kontofux_core::reports::TransferCounterpart;

        let depot = TransferCounterpart::OtherAccount(4);
        assert_eq!(
            line_selection(LineKind::Category(7), ReportList::Spending),
            Selection::Category { id: 7, direction: None },
            "its refunds too: the amount is net of them"
        );
        assert_eq!(
            line_selection(LineKind::Category(7), ReportList::MovedOut),
            Selection::Category { id: 7, direction: Some(Direction::Out) }
        );
        assert_eq!(line_selection(LineKind::Refunds, ReportList::Income), Selection::Refunds);
        assert_eq!(line_selection(LineKind::Savings, ReportList::MovedOut), Selection::Savings(Direction::Out));
        assert_eq!(
            line_selection(LineKind::OtherAccounts, ReportList::MovedIn),
            Selection::OtherAccounts(Direction::In)
        );
        assert_eq!(
            line_selection(LineKind::Account(depot), ReportList::MovedOut),
            Selection::Account { account: depot, direction: Direction::Out }
        );
        assert_eq!(
            line_selection(LineKind::Uncategorised, ReportList::Spending),
            Selection::Uncategorised(Direction::Out)
        );
    }
}
