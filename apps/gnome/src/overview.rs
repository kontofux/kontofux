/* overview.rs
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

// The Overview tab of `KontofuxWindow`: the income/spending summary, the
// total balance and the balance chart, all scoped to the sidebar's
// selection.
//
// The chart pans horizontally (`crate::chart_pan`) and opens at the newest
// data: whenever the series or the period changes it shows the end, and it
// keeps following the end as long as the user hasn't panned away from it.

use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::prelude::*;
use kontofux_core::Money;

use crate::chart;
use crate::chart_pan::ChartPan;
use crate::window::KontofuxWindow;
use kontofux_app::accounts::AccountFilter;
use kontofux_app::depot_rows::{self, Pages, ScopeContent};

/// Shown instead of a figure that couldn't be computed (an overflow,
/// which only absurd amounts can cause).
const UNAVAILABLE: &str = "—";

impl KontofuxWindow {
    /// Wires the chart's panning once: redraw on panning (the visible
    /// slice decides the scale) and on style changes.
    pub(crate) fn setup_chart_scrolling(&self) {
        let imp = self.imp();
        chart::redraw_on_style_changes(&[&imp.balance_chart, &imp.balance_chart_axis]);
        let pan = ChartPan::new(&imp.balance_chart, &imp.balance_chart_axis, &imp.balance_chart_scrollbar);
        if imp.balance_chart_pan.set(pan).is_err() {
            log::warn!("The balance chart's panning was set up twice");
        }
    }

    /// The balance chart's pan (set up with the window).
    fn chart_pan(&self) -> Option<&ChartPan> {
        self.imp().balance_chart_pan.get()
    }

    /// Shows the pages the sidebar's selection has, and recomputes the
    /// Overview's figures for it, now if the Overview is shown, else once
    /// it is (see [`Self::update_overview_if_needed`]).
    pub(crate) fn refresh_overview(&self) {
        let app = self.app();
        {
            let session = app.session();
            let Some(session) = session.as_ref() else {
                return;
            };
            self.update_pages(&session.database);
        }
        self.imp().overview_dirty.set(true);
        self.update_overview_if_needed();
    }

    /// Recomputes the summary labels, the cards and the chart from the
    /// session, scoped to the sidebar's selection, if they are stale and
    /// the Overview is shown.
    pub(crate) fn update_overview_if_needed(&self) {
        let imp = self.imp();
        if !imp.overview_dirty.get()
            || imp.view_stack.visible_child_name().as_deref() != Some(depot_rows::OVERVIEW_PAGE)
        {
            return;
        }
        let app = self.app();
        let settings = app.settings();
        let session = app.session();
        let Some(session) = session.as_ref() else {
            return;
        };
        imp.overview_dirty.set(false);
        let database = &session.database;
        let account_ids = self.selected_account_ids(database);
        let account_ids = account_ids.as_deref();
        self.show_depot_cards(database, imp.scope_content.get(), settings);

        // Amounts in different currencies are never added together (see
        // `Database::overview_figures`); each currency present is rendered
        // side by side in the same label.
        let figures = database.overview_figures(account_ids, imp.selected_period.get(), kontofux_app::dates::today());
        match figures.summary {
            Ok(summary) => {
                let period_label = summary
                    .period
                    .map(|(year, month)| kontofux_app::dates::format_month(year, month))
                    .unwrap_or_default();
                imp.period_label.set_label(&period_label);
                imp.income_label
                    .set_label(&format_currency_amounts(summary.by_currency.iter().map(|c| c.income), settings));
                imp.spending_label
                    .set_label(&format_currency_amounts(summary.by_currency.iter().map(|c| c.spending), settings));
                // Spending is red; the heading says what it is.
                let spent = summary.by_currency.iter().any(|c| !c.spending.is_zero());
                crate::style::mark_negative(&*imp.spending_label, spent);
            }
            Err(e) => {
                log::error!("Failed to compute the financial summary: {e}");
                imp.period_label.set_label("");
                imp.income_label.set_label(UNAVAILABLE);
                imp.spending_label.set_label(UNAVAILABLE);
                crate::style::mark_negative(&*imp.spending_label, false);
            }
        }
        let totals = match figures.totals {
            Ok(totals) => amount_lines(totals, settings),
            Err(e) => {
                log::error!("Failed to compute the total balance: {e}");
                vec![(UNAVAILABLE.to_string(), false)]
            }
        };
        self.show_total(&totals);
        self.show_chart(figures.history, settings);
    }

    /// Shows the pages the selection has (see [`Pages`]), switching to the
    /// Overview if the page shown disappears, and keeps what the selection
    /// holds in `scope_content`.
    fn update_pages(&self, database: &kontofux_core::Database) {
        let imp = self.imp();
        let filter = imp.selected_filter.get();
        let accounts: Vec<(u64, kontofux_core::AccountType)> = database
            .account_groups
            .iter()
            .filter(|group| match filter {
                AccountFilter::Group(id) => group.id == id,
                AccountFilter::All | AccountFilter::Account(_) => true,
            })
            .flat_map(|group| &group.accounts)
            .filter(|account| !matches!(filter, AccountFilter::Account(id) if account.id != id))
            .map(|account| (account.id, account.account_type))
            .collect();
        let content = depot_rows::scope_content(&accounts, matches!(filter, AccountFilter::Account(_)));
        imp.scope_content.set(content);
        let pages = Pages::of(content);
        let stack = &imp.view_stack;
        if let Some(fallback) = stack.visible_child_name().and_then(|shown| pages.fallback(&shown)) {
            stack.set_visible_child_name(fallback);
        }
        for (name, child) in [
            (depot_rows::HOLDINGS_PAGE, imp.holdings_box.upcast_ref::<gtk::Widget>()),
            (depot_rows::TRANSACTIONS_PAGE, imp.transactions_box.upcast_ref()),
            (depot_rows::REPORTS_PAGE, imp.reports_view.upcast_ref()),
        ] {
            stack.page(child).set_visible(pages.shows(name));
        }
        self.transactions_view().set_only_depots(content == ScopeContent::OnlyDepots);
    }

    /// Shows the Overview's cards for what the selection holds: of one
    /// securities account its value, gain and distribution; no income and
    /// spending where there can't be any.
    fn show_depot_cards(
        &self,
        database: &kontofux_core::Database,
        content: ScopeContent,
        settings: kontofux_core::Settings,
    ) {
        let imp = self.imp();
        let depot = self.depot_overview();
        let one_depot = matches!(content, ScopeContent::OneDepot(_));
        imp.summary_cards.set_visible(!one_depot);
        imp.income_card.set_visible(content == ScopeContent::Mixed);
        depot.set_shown(one_depot);
        if let ScopeContent::OneDepot(account_id) = content {
            depot.update(database, account_id, settings, kontofux_app::dates::today());
        }
        let (title, empty) = if content == ScopeContent::Mixed {
            (
                gettext("Financial Development"),
                gettext("Your balance’s development shows here once there are transactions in at least two periods."),
            )
        } else {
            (
                gettext("Value Development"),
                gettext("The value’s development shows here once there are prices from at least two periods."),
            )
        };
        imp.chart_title_label.set_label(&title);
        imp.chart_empty_label.set_label(&empty);
    }

    /// Redraws just the balance chart (the period changed).
    pub(crate) fn refresh_chart(&self) {
        let app = self.app();
        let session = app.session();
        let Some(session) = session.as_ref() else {
            return;
        };
        let account_ids = self.selected_account_ids(&session.database);
        self.draw_chart(&session.database, account_ids.as_deref(), app.settings());
    }

    /// Empties the overview (the database locked): no figures stay on
    /// screen or in the chart's draw functions.
    pub(crate) fn clear_overview(&self) {
        let imp = self.imp();
        for label in [&*imp.period_label, &*imp.income_label, &*imp.spending_label] {
            label.set_label(UNAVAILABLE);
        }
        crate::style::mark_negative(&*imp.spending_label, false);
        self.show_total(&[(UNAVAILABLE.to_string(), false)]);
        if let Some(pan) = self.chart_pan() {
            chart::draw_balance_chart(
                &imp.balance_chart_axis,
                &imp.balance_chart,
                pan,
                Vec::new(),
                imp.selected_period.get(),
                kontofux_core::Settings::default(),
            );
        }
    }

    /// Shows the total balance, one line per currency (`amount_lines`),
    /// negative ones red.
    fn show_total(&self, lines: &[(String, bool)]) {
        let container = &self.imp().total_balance_box;
        crate::widgets::remove_children(container);
        for (text, negative) in lines {
            let label = gtk::Label::builder().label(text).halign(gtk::Align::Center).build();
            label.add_css_class("title-1");
            label.add_css_class("numeric");
            crate::style::mark_negative(&label, *negative);
            container.append(&label);
        }
    }

    /// `balance_history` returns one series per currency; the chart itself
    /// only draws a single line today, so this picks EUR (or, failing
    /// that, whichever currency sorts first) as a stopgap until the chart
    /// gains proper per-currency rendering. Shows the newest data.
    fn draw_chart(
        &self,
        database: &kontofux_core::Database,
        account_ids: Option<&[u64]>,
        settings: kontofux_core::Settings,
    ) {
        let history = database.balance_history(account_ids, self.imp().selected_period.get());
        self.show_chart(history, settings);
    }

    /// Draws `balance_history` (of the selected period) in the chart; see
    /// [`Self::draw_chart`].
    fn show_chart(
        &self,
        balance_history: Result<Vec<kontofux_core::BalancePoint>, kontofux_core::MoneyError>,
        settings: kontofux_core::Settings,
    ) {
        let imp = self.imp();
        let period = imp.selected_period.get();
        let balance_history = balance_history.unwrap_or_else(|e| {
            log::error!("Failed to compute the balance history: {e}");
            Vec::new()
        });
        let chart_currency = balance_history
            .iter()
            .map(|b| b.balance.currency())
            .min_by_key(|currency| (*currency != kontofux_core::Currency::EUR, *currency))
            .unwrap_or(kontofux_core::Currency::EUR);
        let chart_series: Vec<_> =
            balance_history.into_iter().filter(|b| b.balance.currency() == chart_currency).collect();
        imp.chart_stack.set_visible_child_name(if kontofux_app::chart::has_development(&chart_series) {
            "chart"
        } else {
            "empty"
        });
        let Some(pan) = self.chart_pan() else { return };
        chart::draw_balance_chart(&imp.balance_chart_axis, &imp.balance_chart, pan, chart_series, period, settings);
        pan.follow_end();
    }
}

/// Maps `period_toggle_group`'s `AdwToggle` `name` values (set in
/// `window.ui`) back to the [`kontofux_core::BalancePeriod`] they stand
/// for. `None` for anything unrecognized, which in practice only happens
/// while no toggle is active yet (`active-name` is `None`).
pub(crate) fn period_from_toggle_name(name: Option<&str>) -> Option<kontofux_core::BalancePeriod> {
    match name {
        Some("day") => Some(kontofux_core::BalancePeriod::Day),
        Some("week") => Some(kontofux_core::BalancePeriod::Week),
        Some("month") => Some(kontofux_core::BalancePeriod::Month),
        Some("quarter") => Some(kontofux_core::BalancePeriod::Quarter),
        Some("year") => Some(kontofux_core::BalancePeriod::Year),
        _ => None,
    }
}

/// Renders one formatted "amount symbol" pair per currency in `amounts`,
/// joined with " / " — a stopgap for showing several currencies in a single
/// label until the summary/total views get proper multi-currency layout.
/// Falls back to a plain "0.00 €" when there's nothing to show at all, so
/// an empty database still renders a sensible placeholder rather than a
/// blank label.
fn format_currency_amounts(amounts: impl Iterator<Item = Money>, settings: kontofux_core::Settings) -> String {
    let format = |amount: Money| {
        format!("{} {}", settings.format_money(amount), kontofux_app::i18n::currency_symbol(amount.currency().as_str()))
    };
    let rendered: Vec<String> = amounts.map(format).collect();

    if rendered.is_empty() {
        format(Money::zero(kontofux_core::Currency::EUR))
    } else {
        rendered.join(" / ")
    }
}

/// One formatted "amount symbol" line per currency in `amounts` and
/// whether it is negative (shown red); "0,00 €" without any, like
/// [`format_currency_amounts`].
fn amount_lines(amounts: Vec<Money>, settings: kontofux_core::Settings) -> Vec<(String, bool)> {
    let amounts = if amounts.is_empty() { vec![Money::zero(kontofux_core::Currency::EUR)] } else { amounts };
    amounts
        .into_iter()
        .map(|amount| (format_currency_amounts(std::iter::once(amount), settings), amount.is_negative()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_currency_of_the_total_gets_a_line_negative_ones_marked() {
        let settings = kontofux_core::Settings::default();
        let usd = kontofux_core::Currency::new("USD").unwrap();
        let totals = vec![Money::from_minor(123_456, kontofux_core::Currency::EUR), Money::from_minor(-5, usd)];

        assert_eq!(amount_lines(totals, settings), [("1.234,56 €".to_string(), false), ("-0,05 $".to_string(), true)]);
        assert_eq!(amount_lines(Vec::new(), settings), [("0,00 €".to_string(), false)]);
    }

    #[test]
    fn format_currency_amounts_lists_each_currency_and_falls_back_to_zero_euros() {
        let settings = kontofux_core::Settings::default();
        let usd = kontofux_core::Currency::new("USD").unwrap();
        let amounts = [Money::from_minor(123_456, kontofux_core::Currency::EUR), Money::from_minor(-5, usd)];

        assert_eq!(format_currency_amounts(amounts.into_iter(), settings), "1.234,56 € / -0,05 $");
        assert_eq!(format_currency_amounts(std::iter::empty(), settings), "0,00 €");
    }

    #[test]
    fn every_period_toggle_name_maps_to_its_period() {
        use kontofux_core::BalancePeriod;
        assert_eq!(period_from_toggle_name(Some("quarter")), Some(BalancePeriod::Quarter));
        assert_eq!(period_from_toggle_name(Some("day")), Some(BalancePeriod::Day));
        assert_eq!(period_from_toggle_name(None), None);
        assert_eq!(period_from_toggle_name(Some("decade")), None);
    }
}
