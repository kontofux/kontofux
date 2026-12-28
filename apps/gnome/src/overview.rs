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

// The Overview tab of `KontofuxWindow`, scoped to the sidebar's selection
// (the blocks and words are `kontofux_app::overview`'s):
//
// - What needs attention (one row, leading to Reports), only with an
//   everyday account.
// - The balance with how it changed since the period began, and the
//   period's parts (money moved, income, spending, securities, still being
//   booked). The balance shows at once; the change and the parts come from
//   the published report analysis, queried on a worker and kept per
//   analysis and selection. Their lines stay in place meanwhile, so nothing
//   jumps when they arrive.
// - The newest transactions, and what is still due or the largest
//   positions; a group of only securities accounts lists them instead.
// - The balance chart, at a fixed height. One securities account keeps its
//   own cards (`crate::depot_overview`).
//
// The chart pans horizontally (`crate::chart_pan`) and opens at the newest
// data: whenever the series or the period changes it shows the end, and it
// keeps following the end as long as the user hasn't panned away from it.

use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::{gio, glib};
use kontofux_core::reports::{needs_attention, Analysis, Attention, Outlook, PeriodChange, PeriodMode, ReportScope};
use kontofux_core::{Database, Date, MoneyError, Settings};

use crate::chart;
use crate::chart_pan::ChartPan;
use crate::plain_text;
use crate::side_by_side::in_whole_lines;
use crate::style;
use crate::window::KontofuxWindow;
use kontofux_app::accounts::{self, total_lines, AccountFilter, AmountLine, UNAVAILABLE};
use kontofux_app::depot_rows::{self, Pages, ScopeContent};
use kontofux_app::development::Development;
use kontofux_app::overview::{self as texts, Blocks, LowerRight, Selection};

/// What the Overview takes from the report analysis for one selection.
#[derive(Debug)]
pub(crate) struct Answer {
    change: Option<Result<PeriodChange, MoneyError>>,
    /// The most urgent of what needs attention.
    attention: Option<Attention>,
    /// Of the current period, with an everyday account.
    forecast: Option<Outlook>,
    salary_periods: bool,
    /// The last day of the current period, as the Reports name it.
    period_end: Date,
}

/// What an answer is for: the selection (and whether it has an everyday
/// account) and the analysis (by address: `Arc::as_ptr`, 0 without one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AnswerKey {
    scope: ReportScope,
    everyday: bool,
    analysis: usize,
}

/// The newest answer, for the analysis and selection it is of.
#[derive(Debug)]
pub(crate) struct OverviewCache {
    analysis: Arc<Analysis>,
    scope: ReportScope,
    everyday: bool,
    answer: Rc<Answer>,
}

/// The Overview's blocks, built once per window.
#[derive(Debug)]
pub(crate) struct OverviewCards {
    attention: gtk::ListBox,
    balance_card: gtk::Frame,
    balance_title: gtk::Label,
    balance_amounts: gtk::Box,
    change_lines: gtk::Box,
    change_reason: gtk::Label,
    /// The parts of a mixed selection's total (`line_row`s).
    split: gtk::Box,
    depot_list: gtk::ListBox,
    period_card: gtk::Frame,
    period_heading: gtk::Label,
    /// The period's parts (`fill_period_lines`).
    period_lines: gtk::Box,
    period_note: gtk::Label,
    latest_block: gtk::Box,
    latest_list: gtk::ListBox,
    /// The transaction of each row of `latest_list`.
    latest_ids: std::cell::RefCell<Vec<u64>>,
    lower_block: gtk::Box,
    lower_heading: gtk::Label,
    lower_button: gtk::Button,
    lower_list: gtk::ListBox,
    lower_note: gtk::Label,
}

/// A card: a frame with vertical content.
fn card(content: &gtk::Box) -> gtk::Frame {
    content.set_margin_start(20);
    content.set_margin_end(20);
    content.set_margin_top(20);
    content.set_margin_bottom(20);
    let frame = gtk::Frame::builder().child(content).build();
    frame.add_css_class("card");
    frame
}

fn label(classes: &[&str]) -> gtk::Label {
    let label = gtk::Label::builder().xalign(0.0).wrap(true).wrap_mode(gtk::pango::WrapMode::WordChar).build();
    for class in classes {
        label.add_css_class(class);
    }
    label
}

fn vertical(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

/// A list block: a heading with a link to the tab with the details, and a
/// boxed list.
fn list_block(heading: &gtk::Label, button: &gtk::Button, list: &gtk::ListBox) -> gtk::Box {
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    heading.set_hexpand(true);
    heading.set_valign(gtk::Align::Center);
    header.append(heading);
    button.add_css_class("flat");
    header.append(button);
    let block = vertical(6);
    block.append(&header);
    block.append(list);
    block
}

/// A link button to another tab: its words and an arrow.
fn link_button(text: &str) -> gtk::Button {
    let content = adw::ButtonContent::builder().label(text).icon_name("go-next-symbolic").build();
    gtk::Button::builder().child(&content).valign(gtk::Align::Center).build()
}

/// A row of a list with an amount at its end (red where `negative`).
pub(crate) fn amount_row(title: &str, subtitle: &str, amount: &str, development: Development) -> adw::ActionRow {
    let row = plain_text::action_row(title, subtitle);
    let value = row_figure_label(amount);
    value.add_css_class("numeric");
    style::mark_development(&value, development);
    row.add_suffix(&in_whole_lines(&value));
    row
}

/// An amount at the end of a card's line, for [`in_whole_lines`]; a long
/// one (a total in several currencies) breaks rather than widen the card
/// past a narrow window.
fn figure_label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(1.0)
        .justify(gtk::Justification::Right)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build()
}

/// A [`figure_label`] at the end of a list's row: a gain ("+123.456,78 € ·
/// +11,1 %") goes on in a second line rather than take the name's room.
fn row_figure_label(text: &str) -> gtk::Label {
    let label = figure_label(text);
    label.set_max_width_chars(18);
    label
}

/// "Worse" for a negative amount (red), else no colour: a level or flow.
fn negative(negative: bool) -> Development {
    if negative {
        Development::Worse
    } else {
        Development::Same
    }
}

impl KontofuxWindow {
    /// Builds the Overview's blocks into the page, once.
    pub(crate) fn build_overview_cards(&self) -> OverviewCards {
        let imp = self.imp();
        let attention = crate::widgets::boxed_list();
        imp.overview_attention.append(&attention);

        let balance_title = label(&["caption-heading"]);
        let balance_amounts = vertical(0);
        let change_lines = vertical(2);
        let change_reason = label(&["caption", "dim-label"]);
        let split = vertical(4);
        let balance = vertical(6);
        for child in [
            balance_title.upcast_ref::<gtk::Widget>(),
            balance_amounts.upcast_ref(),
            change_lines.upcast_ref(),
            change_reason.upcast_ref(),
            split.upcast_ref(),
        ] {
            balance.append(child);
        }
        let balance_card = card(&balance);
        imp.summary_cards.append(&balance_card);

        let period_heading = label(&["caption-heading"]);
        let period_lines = vertical(6);
        let period_note = label(&["caption", "dim-label"]);
        let period = vertical(10);
        period.append(&period_heading);
        period.append(&period_lines);
        period.append(&period_note);
        let period_card = card(&period);
        imp.summary_cards.append(&period_card);

        let depot_list = crate::widgets::boxed_list();
        depot_list.set_visible(false);
        imp.overview_lists.append(&depot_list);

        let latest_heading = label(&["heading"]);
        latest_heading.set_label(&gettext("Latest Transactions"));
        let latest_button = link_button(&gettext("All"));
        latest_button.set_tooltip_text(Some(&gettext("Show all transactions")));
        let latest_list = crate::widgets::boxed_list();
        let latest_block = list_block(&latest_heading, &latest_button, &latest_list);
        imp.overview_lists.append(&latest_block);

        let lower_heading = label(&["heading"]);
        let lower_button = link_button("");
        let lower_list = crate::widgets::boxed_list();
        let lower_block = list_block(&lower_heading, &lower_button, &lower_list);
        let lower_note = label(&["caption", "dim-label"]);
        lower_block.append(&lower_note);
        imp.overview_lists.append(&lower_block);

        let win = self.downgrade();
        let show = move |page: &'static str| {
            let win = win.clone();
            move || {
                if let Some(win) = win.upgrade() {
                    win.imp().view_stack.set_visible_child_name(page);
                }
            }
        };
        let to_transactions = show(depot_rows::TRANSACTIONS_PAGE);
        latest_button.connect_clicked(move |_| to_transactions());
        let to_reports = show(depot_rows::REPORTS_PAGE);
        attention.connect_row_activated(move |_, _| to_reports());
        let win = self.downgrade();
        lower_button.connect_clicked(move |button| {
            let Some(win) = win.upgrade() else { return };
            let page = button.widget_name();
            win.imp().view_stack.set_visible_child_name(&page);
        });
        let win = self.downgrade();
        latest_list.connect_row_activated(move |_, row| {
            let Some(win) = win.upgrade() else { return };
            let Some(cards) = win.imp().overview_cards.get() else { return };
            let id = usize::try_from(row.index()).ok().and_then(|index| cards.latest_ids.borrow().get(index).copied());
            if let Some(id) = id {
                win.reveal_transaction(id);
            }
        });

        OverviewCards {
            attention,
            balance_card,
            balance_title,
            balance_amounts,
            change_lines,
            change_reason,
            split,
            depot_list,
            period_card,
            period_heading,
            period_lines,
            period_note,
            latest_block,
            latest_list,
            latest_ids: std::cell::RefCell::default(),
            lower_block,
            lower_heading,
            lower_button,
            lower_list,
            lower_note,
        }
    }

    fn overview_cards(&self) -> &OverviewCards {
        self.imp().overview_cards.get().expect("built in constructed")
    }

    /// Recomputes the Overview from the session, scoped to the sidebar's
    /// selection, if it is stale and shown: what the database says at once,
    /// what the report analysis says when it is there.
    pub(crate) fn update_overview_if_needed(&self) {
        let imp = self.imp();
        if !imp.overview_dirty.get()
            || imp.view_stack.visible_child_name().as_deref() != Some(depot_rows::OVERVIEW_PAGE)
        {
            return;
        }
        let app = self.app();
        let settings = app.settings();
        let today = kontofux_app::dates::today();
        let (scope, everyday) = {
            let session = app.session();
            let Some(session) = session.as_ref() else {
                return;
            };
            imp.overview_dirty.set(false);
            let database = &session.database;
            let account_ids = self.selected_account_ids(database);
            let account_ids = account_ids.as_deref();
            let filter = imp.selected_filter.get();
            let content = imp.scope_content.borrow().clone();
            let selection = selection_of(database, account_ids, matches!(filter, AccountFilter::Account(_)));
            let blocks = texts::blocks(selection);
            self.show_depot_cards(database, &content, settings);
            let figures = database.overview_figures(account_ids, imp.selected_period.get(), today);
            let name = accounts::selection_name(database, filter);
            self.show_balance(&total_lines(figures.totals, settings), &name, filter);
            // The analysis' parts of the same selection stay until its new
            // answer replaces them (no flicker at every publish).
            let scope = self.selected_report_scope();
            let same = imp.overview_gate.borrow().showing().is_some_and(|shown| shown.scope == scope);
            self.show_blocks(database, account_ids, &content, blocks, today, same);
            self.show_chart(figures.history, database, settings);
            (scope, blocks.attention)
        };
        app.core().refresh_analysis_if_outdated(today);
        let analysis = app.analysis();
        let key = AnswerKey { scope, everyday, analysis: analysis.as_ref().map_or(0, |a| Arc::as_ptr(a) as usize) };
        let ticket = imp.overview_gate.borrow_mut().want(key);
        let Some(analysis) = analysis else {
            self.show_overview_waiting(key);
            return;
        };
        let cached = imp.overview_cache.borrow().as_ref().and_then(|cache| {
            (Arc::ptr_eq(&cache.analysis, &analysis) && cache.scope == scope && cache.everyday == everyday)
                .then(|| Rc::clone(&cache.answer))
        });
        match cached {
            Some(answer) => self.show_answer(&answer, key),
            None => self.query_overview(analysis, key, ticket),
        }
    }

    /// Queries what the Overview takes from the analysis on a worker; only
    /// the newest query's answer is shown.
    fn query_overview(&self, analysis: Arc<Analysis>, key: AnswerKey, ticket: u64) {
        self.show_overview_waiting(key);
        let weak = self.downgrade();
        let worker = Arc::clone(&analysis);
        let AnswerKey { scope, everyday, .. } = key;
        glib::spawn_future_local(async move {
            let answer = gio::spawn_blocking(move || query(&worker, scope, everyday)).await;
            let Some(win) = weak.upgrade() else { return };
            let imp = win.imp();
            // Only the newest request's answer, for what is selected now.
            if !imp.overview_gate.borrow().accepts(ticket, &key) || win.app().session().is_none() {
                return;
            }
            let Ok(answer) = answer else {
                log::error!("Computing the Overview failed: the worker thread panicked");
                return;
            };
            let answer = Rc::new(answer);
            imp.overview_cache.replace(Some(OverviewCache { analysis, scope, everyday, answer: Rc::clone(&answer) }));
            win.show_answer(&answer, key);
        });
    }

    /// Shows the balance, one line per currency (negative ones red), under
    /// its title.
    fn show_balance(&self, lines: &[AmountLine], name: &str, filter: AccountFilter) {
        let cards = self.overview_cards();
        cards.balance_title.set_label(&texts::balance_title(
            filter == AccountFilter::All,
            matches!(filter, AccountFilter::Account(_)),
            name,
        ));
        crate::widgets::remove_children(&cards.balance_amounts);
        for AmountLine { text, negative } in lines {
            let label = label(&["title-1", "numeric"]);
            label.set_label(text);
            style::mark_negative(&label, *negative);
            cards.balance_amounts.append(&label);
        }
    }

    /// Shows the blocks of the selection that need only the database.
    fn show_blocks(
        &self,
        database: &Database,
        account_ids: Option<&[u64]>,
        content: &ScopeContent,
        blocks: Blocks,
        today: Date,
        keep_answer: bool,
    ) {
        let settings = self.app().settings();
        let cards = self.overview_cards();
        cards.balance_card.set_visible(blocks.balance);
        cards.period_card.set_visible(blocks.balance);
        if !keep_answer {
            self.imp().overview_attention.set_visible(false);
        }

        // The parts of a mixed selection's total.
        crate::widgets::remove_children(&cards.split);
        cards.split.set_visible(blocks.split_total);
        if blocks.split_total {
            let ids: Vec<u64> = account_ids.map_or_else(
                || database.account_groups.iter().flat_map(|g| &g.accounts).map(|a| a.id).collect(),
                <[u64]>::to_vec,
            );
            fill_split_lines(&cards.split, texts::split_total(database, &ids, settings));
        }

        // One row per securities account of a group of only those.
        cards.depot_list.remove_all();
        cards.depot_list.set_visible(blocks.depot_rows);
        if blocks.depot_rows {
            for line in texts::depot_lines(database, &content.depots, today, settings) {
                cards.depot_list.append(&holding_row(&line));
            }
        }

        cards.latest_block.set_visible(blocks.latest);
        cards.latest_list.remove_all();
        if blocks.latest {
            let rows = texts::latest_transactions(database, account_ids, texts::LATEST_TRANSACTIONS, today, settings);
            if rows.is_empty() {
                cards.latest_list.append(&plain_text::action_row(&texts::no_transactions_text(), ""));
            }
            for row in &rows {
                let subtitle =
                    if row.pending { format!("{} · {}", row.day, gettext("Pending")) } else { row.day.clone() };
                let list_row = amount_row(&row.name, &subtitle, &row.amount, negative(row.negative));
                list_row.set_activatable(true);
                list_row.update_property(&[gtk::accessible::Property::Label(&row.spoken)]);
                cards.latest_list.append(&list_row);
            }
            cards.latest_ids.replace(rows.iter().map(|row| row.id).collect());
        }

        cards.lower_block.set_visible(blocks.lower_right != LowerRight::Nothing);
        let keep_coming_up = keep_answer && blocks.lower_right == LowerRight::ComingUp;
        if !keep_coming_up {
            cards.lower_list.remove_all();
            cards.lower_note.set_visible(false);
        }
        match blocks.lower_right {
            LowerRight::LargestPositions => {
                cards.lower_heading.set_label(&gettext("Largest Positions"));
                set_link(&cards.lower_button, &gettext("Holdings"), depot_rows::HOLDINGS_PAGE);
                let lines =
                    texts::largest_positions(database, &content.depots, texts::LARGEST_POSITIONS, today, settings);
                if lines.is_empty() {
                    cards.lower_list.append(&plain_text::action_row(&gettext("No positions with a value yet."), ""));
                }
                for line in &lines {
                    cards.lower_list.append(&holding_row(line));
                }
            }
            LowerRight::ComingUp => {
                cards.lower_heading.set_label(&gettext("Coming Up"));
                set_link(&cards.lower_button, &gettext("Forecast"), depot_rows::REPORTS_PAGE);
            }
            LowerRight::Nothing => {}
        }
        // The analysis' part keeps its place until its answer arrives.
        cards
            .lower_list
            .set_visible(blocks.lower_right != LowerRight::ComingUp || cards.lower_list.first_child().is_some());
    }

    /// The analysis' answer for `key` isn't there yet: its figures wait in
    /// their places, or those of the same selection stay until it comes.
    fn show_overview_waiting(&self, key: AnswerKey) {
        let same = self.imp().overview_gate.borrow().showing().is_some_and(|shown| shown.scope == key.scope);
        if same {
            return;
        }
        let cards = self.overview_cards();
        for amount in line_amounts(&cards.period_lines) {
            amount.set_label("…");
            style::mark_development(&amount, Development::Same);
        }
        for line in [&cards.change_reason, &cards.period_note] {
            line.set_visible(false);
        }
        crate::widgets::remove_children(&cards.change_lines);
        let waiting = label(&["dim-label"]);
        waiting.set_label("…");
        cards.change_lines.append(&waiting);
    }

    /// Shows what the analysis says for `key`.
    fn show_answer(&self, answer: &Answer, key: AnswerKey) {
        self.imp().overview_gate.borrow_mut().shown(key);
        let cards = self.overview_cards();
        let app = self.app();
        let settings = app.settings();
        let today = kontofux_app::dates::today();
        let session = app.session();
        let Some(session) = session.as_ref() else { return };
        let database = &session.database;
        let names = |id: u64| database.account(id).map(|account| account.name.clone()).unwrap_or_default();
        let content = self.imp().scope_content.borrow().clone();

        match &answer.change {
            Some(Ok(change)) => {
                let (lines, reason) = texts::change_lines(change, &names, settings);
                crate::widgets::remove_children(&cards.change_lines);
                for line in lines {
                    let text = label(&["numeric"]);
                    text.set_label(&line.text);
                    style::mark_development(&text, line.development);
                    text.update_property(&[gtk::accessible::Property::Label(&line.spoken)]);
                    cards.change_lines.append(&text);
                }
                cards.change_reason.set_visible(reason.is_some());
                cards.change_reason.set_label(reason.as_deref().unwrap_or_default());
                cards.period_heading.set_label(&texts::period_heading(&change.period));
                self.show_period_lines(&texts::period_lines(change, content.cash, &names, settings));
                let note = texts::period_note(change);
                cards.period_note.set_visible(note.is_some());
                cards.period_note.set_label(note.as_deref().unwrap_or_default());
            }
            Some(Err(error)) => {
                log::error!("Computing the Overview's change failed: {error}");
                self.show_overview_unavailable();
            }
            None => self.show_overview_unavailable(),
        }

        let attention = self.imp().overview_attention.get();
        cards.attention.remove_all();
        attention.set_visible(answer.attention.is_some());
        if let Some(item) = &answer.attention {
            let category = match item {
                Attention::Budget(status) => kontofux_app::categories::full_names(database.categories())
                    .remove(&status.category)
                    .unwrap_or_default(),
                _ => String::new(),
            };
            let words = kontofux_app::report_text::attention_text(
                item,
                &category,
                answer.salary_periods,
                answer.period_end,
                today,
                settings,
            );
            let row = plain_text::action_row(&words.title, &words.subtitle);
            row.set_activatable(true);
            let icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
            icon.add_css_class("warning");
            icon.set_accessible_role(gtk::AccessibleRole::Presentation);
            row.add_prefix(&icon);
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            cards.attention.append(&row);
        }

        if let Some(forecast) = &answer.forecast {
            cards.lower_heading.set_label(&texts::coming_up_heading(forecast));
            let (rows, summary) = texts::coming_up(forecast, answer.salary_periods, today, settings);
            cards.lower_list.remove_all();
            for row in &rows {
                cards.lower_list.append(&amount_row(&row.name, &row.day, &row.amount, negative(row.negative)));
            }
            cards.lower_list.set_visible(!rows.is_empty());
            cards.lower_note.set_visible(true);
            cards.lower_note.set_label(&summary);
        }
    }

    /// Fills the period card with `lines`: name, amount (in its colour) and
    /// why it isn't known.
    fn show_period_lines(&self, lines: &[texts::PeriodLine]) {
        fill_period_lines(&self.overview_cards().period_lines, lines);
    }

    /// The analysis' figures can't be computed.
    fn show_overview_unavailable(&self) {
        let cards = self.overview_cards();
        crate::widgets::remove_children(&cards.change_lines);
        cards.change_reason.set_visible(false);
        self.show_period_lines(&[]);
        cards.period_heading.set_label(UNAVAILABLE);
        cards.period_note.set_visible(false);
    }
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

    /// Shows the pages the selection has (see [`Pages`]), switching to the
    /// Overview if the page shown disappears, and keeps what the selection
    /// holds in `scope_content`.
    fn update_pages(&self, database: &kontofux_core::Database) {
        let imp = self.imp();
        let content = ScopeContent::of_filter(database, imp.selected_filter.get());
        // Without any account, the window shows "No Accounts Yet" instead.
        let page = if content.is_empty() { "empty-group" } else { "figures" };
        imp.overview_stack.set_visible_child_name(page);
        let pages = Pages::of(&content);
        imp.scope_content.replace(content);
        self.set_switcher_pages(pages.count());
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
    }

    /// Shows one securities account's own cards (value, gains,
    /// distribution) if that is what is selected, and names the chart.
    fn show_depot_cards(&self, database: &Database, content: &ScopeContent, settings: Settings) {
        let imp = self.imp();
        let depot = self.depot_overview();
        let selected_depot = content.selected_depot();
        depot.set_shown(selected_depot.is_some());
        if let Some(account_id) = selected_depot {
            depot.update(database, account_id, settings, kontofux_app::dates::today());
        }
        let (title, empty) = if content.cash {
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

    /// Empties the overview (the database locked): no figures stay on
    /// screen or in the chart's draw functions.
    pub(crate) fn clear_overview(&self) {
        let imp = self.imp();
        imp.overview_gate.borrow_mut().clear();
        imp.overview_cache.take();
        let cards = self.overview_cards();
        self.show_balance(&[AmountLine { text: UNAVAILABLE.to_string(), negative: false }], "", AccountFilter::All);
        crate::widgets::remove_children(&cards.change_lines);
        cards.change_reason.set_label("");
        cards.split.set_visible(false);
        crate::widgets::remove_children(&cards.split);
        self.show_period_lines(&[]);
        cards.period_heading.set_label("");
        cards.period_note.set_label("");
        for list in [&cards.attention, &cards.depot_list, &cards.latest_list, &cards.lower_list] {
            list.remove_all();
        }
        cards.latest_ids.take();
        cards.lower_note.set_label("");
        imp.overview_attention.set_visible(false);
        self.show_chart_notes(&[]);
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

    /// `balance_history` returns one series per currency; the chart itself
    /// only draws a single line today, so it shows one of them
    /// (`kontofux_app::chart::chart_currency`) as a stopgap until the chart
    /// gains proper per-currency rendering. Shows the newest data.
    fn draw_chart(
        &self,
        database: &kontofux_core::Database,
        account_ids: Option<&[u64]>,
        settings: kontofux_core::Settings,
    ) {
        let today = kontofux_app::dates::today();
        let history = database.balance_history(account_ids, self.imp().selected_period.get(), today);
        self.show_chart(history, database, settings);
    }

    /// Draws `balance_history` (of the selected period) in the chart, with
    /// what to know about its accounts below; see [`Self::draw_chart`].
    fn show_chart(
        &self,
        balance_history: Result<kontofux_core::BalanceHistory, kontofux_core::MoneyError>,
        database: &Database,
        settings: kontofux_core::Settings,
    ) {
        let imp = self.imp();
        let period = imp.selected_period.get();
        let history = balance_history.unwrap_or_else(|e| {
            log::error!("Failed to compute the balance history: {e}");
            Default::default()
        });
        let currency = kontofux_app::chart::chart_currency(&history);
        let names = |id: u64| database.account(id).map(|account| account.name.clone()).unwrap_or_default();
        self.show_chart_notes(&kontofux_app::chart::notes(&history, currency, &names, settings));
        let series: Vec<_> = history.points.into_iter().filter(|b| b.balance.currency() == currency).collect();
        imp.chart_stack.set_visible_child_name(if kontofux_app::chart::has_development(&series) {
            "chart"
        } else {
            "empty"
        });
        let Some(pan) = self.chart_pan() else { return };
        chart::draw_balance_chart(&imp.balance_chart_axis, &imp.balance_chart, pan, series, period, settings);
        pan.follow_end();
    }

    /// Says below the chart what it leaves out and what it counts with.
    fn show_chart_notes(&self, notes: &[String]) {
        let label = &self.imp().chart_notes_label;
        label.set_label(&notes.join("\n"));
        label.set_visible(!notes.is_empty());
    }
}

/// A line of a card: `name`, and `amount` at its end.
///
/// Rows of boxes rather than a `GtkGrid`: a grid of wrapping labels gives
/// as its least height the one at its least width, where each amount
/// breaks after every character. The cards stand side by side in a
/// horizontal box, which measures them for the height they get, far less
/// than that, and GTK warns ("Trying to measure GtkFrame for height of …,
/// but it needs at least …"). A box's least height is that of its lines
/// unbroken, which every width gives at least.
///
/// The amount is [`in_whole_lines`]: the name breaks first.
fn line_row(name: &gtk::Label, amount: &gtk::Label) -> gtk::Box {
    name.set_hexpand(true);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.append(name);
    row.append(&in_whole_lines(amount));
    row
}

/// The amounts of the `line_row`s in `lines`.
fn line_amounts(lines: &gtk::Box) -> impl Iterator<Item = gtk::Label> {
    let rows = std::iter::successors(lines.first_child(), gtk::Widget::next_sibling);
    let ends = rows.filter(|row| row.is::<gtk::Box>()).filter_map(|row| row.last_child());
    ends.filter_map(|end| end.first_child().and_downcast::<gtk::Label>())
}

/// Fills `lines` with the parts of a mixed selection's total: each name
/// and amount.
fn fill_split_lines(lines: &gtk::Box, parts: impl IntoIterator<Item = (String, String)>) {
    for (name, amount) in parts {
        let name_label = label(&["dim-label"]);
        name_label.set_label(&name);
        let amount_label = figure_label(&amount);
        amount_label.add_css_class("numeric");
        lines.append(&line_row(&name_label, &amount_label));
    }
}

/// Fills `container`, a vertical box, with the period's `lines`: name,
/// amount (in its colour) and why it isn't known.
pub(crate) fn fill_period_lines(container: &gtk::Box, lines: &[texts::PeriodLine]) {
    crate::widgets::remove_children(container);
    for line in lines {
        // In a narrow window it breaks, inside a word if need be, before
        // the amount does (`in_whole_lines`).
        let name = gtk::Label::builder()
            .label(&line.label)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        let amount = figure_label(&line.amount);
        amount.add_css_class("numeric");
        style::mark_development(&amount, line.development);
        amount.update_property(&[gtk::accessible::Property::Label(&texts::line_spoken(line))]);
        container.append(&line_row(&name, &amount));
        if let Some(reason) = &line.reason {
            let why = label(&["caption", "dim-label"]);
            why.set_label(reason);
            why.set_accessible_role(gtk::AccessibleRole::Presentation);
            container.append(&why);
        }
    }
}

/// What the selected accounts are (`account_ids`: `None` for all).
fn selection_of(database: &Database, account_ids: Option<&[u64]>, single: bool) -> Selection {
    let types: Vec<kontofux_core::AccountType> = database
        .account_groups
        .iter()
        .flat_map(|group| &group.accounts)
        .filter(|account| account_ids.is_none_or(|ids| ids.contains(&account.id)))
        .map(|account| account.account_type)
        .collect();
    Selection::of(&types, single)
}

/// Queries what the Overview takes from `analysis` for `scope`: the
/// current period's change, what needs attention and (with an everyday
/// account) what is still due. On a worker.
fn query(analysis: &Analysis, scope: ReportScope, everyday: bool) -> Answer {
    let index = analysis.current_period(scope);
    let change = analysis.period_change(scope, index);
    let forecast = if everyday {
        analysis.outlook(scope).unwrap_or_else(|error| {
            log::error!("Computing the forecast failed: {error}");
            None
        })
    } else {
        None
    };
    let attention = match (everyday, analysis.period_report(scope, index)) {
        (true, Some(Ok(report))) => {
            let budgets = match analysis.budgets(scope, index) {
                Some(Ok(budgets)) => budgets,
                _ => Vec::new(),
            };
            needs_attention(&report, &budgets, forecast.as_ref()).into_iter().next()
        }
        _ => None,
    };
    let salary_periods = analysis.period_mode(scope) == PeriodMode::Salary && analysis.next_salary(scope).is_some();
    let period_end = analysis.periods(scope).get(index).map_or(analysis.today(), |period| period.end);
    Answer { change, attention, forecast, salary_periods, period_end }
}

/// A position's or securities account's row: name, gain in its colour,
/// value.
fn holding_row(line: &texts::HoldingLine) -> adw::ActionRow {
    let row = plain_text::action_row(&line.name, "");
    let figures = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
    let value = row_figure_label(&line.value);
    value.add_css_class("numeric");
    figures.append(&value);
    if !line.gain.is_empty() {
        let gain = row_figure_label(&line.gain);
        gain.add_css_class("numeric");
        gain.add_css_class("caption");
        style::mark_development(&gain, line.development);
        figures.append(&gain);
    }
    row.add_suffix(&in_whole_lines(&figures));
    row.update_property(&[gtk::accessible::Property::Label(&line.spoken)]);
    row
}

/// Makes `button` lead to the tab `page`, saying `text`.
fn set_link(button: &gtk::Button, text: &str, page: &str) {
    if let Some(content) = button.child().and_downcast::<adw::ButtonContent>() {
        content.set_label(text);
    }
    button.set_widget_name(page);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// GNOME's least window, less the page's margins at that width.
    const LEAST_ROOM: i32 = 360 - 2 * 12;

    /// The text as shown in English, or in German (a message of the source,
    /// or made of such: see `display_test::german_text`).
    fn shown(text: &str, german: bool) -> String {
        if german {
            crate::display_test::german_text(text)
        } else {
            text.to_string()
        }
    }

    #[test]
    fn the_cards_and_lists_fit_the_least_window_with_large_text_and_long_amounts() {
        use kontofux_app::overview::{LineKind, PeriodLine};
        crate::display_test::with_gtk(|| {
            for (scale, german) in [1.0, 1.5, 2.0].into_iter().flat_map(|scale| [(scale, false), (scale, true)]) {
                let _scaled = crate::display_test::text_scale(scale);
                let line = |kind, label: &str, amount: &str, reason: Option<&str>| PeriodLine {
                    kind,
                    label: shown(label, german),
                    amount: amount.to_string(),
                    development: Development::Worse,
                    reason: reason.map(|reason| format!("Retirement Provision Depot: {}", shown(reason, german))),
                };
                let lines = vertical(6);
                fill_period_lines(
                    &lines,
                    &[
                        line(LineKind::MovedOut, "Moved Out", "1.234.567.890,12 €", None),
                        line(LineKind::StillBooking, "Still Being Booked", "-1.234.567,89 €", None),
                        line(
                            LineKind::Securities,
                            "Securities",
                            "—",
                            Some("the purchases and sales don’t explain how the holdings changed."),
                        ),
                        line(
                            LineKind::NotLinked,
                            "Trades Not Linked",
                            "-1.234.567,89 €",
                            Some("a payment of securities isn’t linked to its purchase or sale."),
                        ),
                    ],
                );
                let amount = label(&["title-1", "numeric"]);
                amount.set_label("-1.234.567.890,12 €");
                let change = label(&["numeric"]);
                change.set_label(&shown("+1.234.567.890,12 € since 28 Nov", german));
                let content = vertical(6);
                content.append(&amount);
                content.append(&change);
                content.append(&lines);
                let frame = card(&content);
                let least = frame.measure(gtk::Orientation::Horizontal, -1).0;
                assert!(least <= LEAST_ROOM, "card, text {scale}, German {german}: {least} of {LEAST_ROOM}");

                let line = texts::HoldingLine {
                    name: "iShares Core MSCI World UCITS ETF USD (Acc)".into(),
                    value: "1.234.567.890,12 €".into(),
                    gain: "+123.456.789,12 € · +1.234,5 %".into(),
                    development: Development::Better,
                    spoken: String::new(),
                };
                let rows = [
                    holding_row(&line).upcast::<gtk::Widget>(),
                    amount_row(
                        "Telekom Deutschland GmbH",
                        &shown("late, 28 Nov · Pending", german),
                        "-1.234.567,89 €",
                        Development::Worse,
                    )
                    .upcast(),
                ];
                for row in rows {
                    let list = crate::widgets::boxed_list();
                    list.append(&row);
                    let least = list.measure(gtk::Orientation::Horizontal, -1).0;
                    assert!(least <= LEAST_ROOM, "row, text {scale}, German {german}: {least} of {LEAST_ROOM}");
                }
            }
        });
    }

    /// The lists beside each other (as the cards: just beside the widest
    /// sidebar, and in the widest page), below each other, and as wide as
    /// the page gets.
    fn list_rooms(scale: f64) -> [i32; 4] {
        [room_for_one_of_two_cards(scale), (960 - 2 * 24 - 16) / 2, 640 - 2 * 24, 960 - 2 * 24]
    }

    /// Whether `amount`, shown by `label` (`row_figure_label` or
    /// `figure_label`), is narrow enough that `in_whole_lines` keeps it in
    /// one line whatever is beside it.
    fn always_whole(label: fn(&str) -> gtk::Label, amount: &str) -> bool {
        let label = label(amount);
        label.add_css_class("numeric");
        crate::side_by_side::always_whole(&label)
    }

    /// A row's or a card line's amount stays in one line, whatever its
    /// name: the name and the day give way. A wrapping label at the end of
    /// an `AdwActionRow` was asked how wide it wants to be for the row's
    /// height, two lines with a subtitle, and broke "-54,10 €" into "-54,"
    /// and "10 €" beside a name with room to spare.
    #[test]
    fn amounts_of_rows_and_lines_break_only_without_room() {
        use kontofux_app::overview::{LineKind, PeriodLine};
        crate::display_test::with_gtk(|| {
            for (scale, german) in [1.0, 1.5, 2.0].into_iter().flat_map(|scale| [(scale, false), (scale, true)]) {
                let _scaled = crate::display_test::text_scale(scale);
                let case = format!("text {scale}, German {german}");
                let rows = [
                    ("REWE Markt GmbH", shown("Yesterday", german), "-54,10 €"),
                    ("Telekom Deutschland GmbH", shown("late, 28 Nov · Pending", german), "-1.234,56 €"),
                    (
                        "Stadtwerke Musterstadt GmbH Abschlag Strom und Gas Vertragskonto 1234567890",
                        shown("28 Nov · Pending", german),
                        "-1.234.567,89 €",
                    ),
                ];
                for (name, day, amount) in rows {
                    let list = crate::widgets::boxed_list();
                    list.append(&amount_row(name, &day, amount, Development::Worse));
                    let least = list.measure(gtk::Orientation::Horizontal, -1).0;
                    assert!(least <= LEAST_ROOM, "{case}, {amount}: {least} of {LEAST_ROOM}");
                    if !always_whole(row_figure_label, amount) {
                        assert!(scale > 1.0, "{amount} is kept whole at the usual text size");
                        continue;
                    }
                    for room in [LEAST_ROOM].into_iter().chain(list_rooms(scale)) {
                        assert_eq!(
                            crate::display_test::lines_of(&list, amount, room),
                            1,
                            "{case}, {name}, {amount}, {room}"
                        );
                    }
                    // In the least window with large text, a long name's
                    // words break rather than the amount.
                    let least_room = if scale == 1.0 { &[LEAST_ROOM][..] } else { &[] };
                    for &room in least_room.iter().chain(&list_rooms(scale)) {
                        let needless = crate::display_test::needless_breaks(&list, room);
                        assert!(needless.is_empty(), "{case}, {amount}, {room}: {needless:#?}");
                    }
                }

                let position = texts::HoldingLine {
                    name: "iShares Core MSCI World UCITS ETF USD (Acc) Thesaurierend".into(),
                    value: "12.345,67 €".into(),
                    gain: String::new(),
                    development: Development::Same,
                    spoken: String::new(),
                };
                let list = crate::widgets::boxed_list();
                list.append(&holding_row(&position));
                assert!(scale > 1.0 || always_whole(row_figure_label, &position.value), "{case}: the position");
                if always_whole(row_figure_label, &position.value) {
                    for room in [LEAST_ROOM].into_iter().chain(list_rooms(scale)) {
                        assert_eq!(
                            crate::display_test::lines_of(&list, &position.value, room),
                            1,
                            "{case}, position, {room}"
                        );
                    }
                }

                // A total in several currencies, too, which isn't cut
                // short at a width (as a row's figures are at 18
                // characters): it takes one line wherever the card has
                // room for it.
                let total = "12.345,67 € / 1.234,56 $ / 789,00 CHF";
                let split = vertical(4);
                fill_split_lines(&split, [(shown("Accounts", german), total.into())]);
                for room in [LEAST_ROOM, 640, 960].map(|room| room - 2 * 24 - 2 * 20) {
                    let natural = split.measure(gtk::Orientation::Horizontal, -1).1;
                    if natural <= room {
                        let lines = crate::display_test::lines_of(&split, total, room);
                        assert_eq!(lines, 1, "{case}, {total}, {room}");
                    } else {
                        assert!(scale > 1.0 || room < 400, "{case}: {total} has room in {room}");
                    }
                }
                for amount in ["-1.234,56 €", "1.234,56 € / 789,00 $"] {
                    let split = vertical(4);
                    let name = shown("Retirement Provision Depot of the Family", german);
                    fill_split_lines(&split, [(name, amount.into())]);
                    let lines = vertical(6);
                    let line = PeriodLine {
                        kind: LineKind::StillBooking,
                        label: shown("Still Being Booked", german),
                        amount: amount.into(),
                        development: Development::Worse,
                        reason: None,
                    };
                    fill_period_lines(&lines, &[line]);
                    for (part, container) in [("split", split), ("period", lines)] {
                        let least = container.measure(gtk::Orientation::Horizontal, -1).0;
                        let room = LEAST_ROOM - 2 * 20;
                        assert!(least <= room, "{case}, {part}, {amount}: {least} of {room}");
                        if !always_whole(figure_label, amount) {
                            assert!(scale > 1.0, "{amount} is kept whole at the usual text size");
                            continue;
                        }
                        // In a card in the least window, and in one of two
                        // side by side beside the widest sidebar.
                        for room in [LEAST_ROOM, room_for_one_of_two_cards(scale)].map(|room| room - 2 * 20) {
                            let lines = crate::display_test::lines_of(&container, amount, room);
                            assert_eq!(lines, 1, "{case}, {part}, {amount}, {room}");
                        }
                    }
                }
            }
        });
    }

    /// The texts of the test above have German translations, so it measures
    /// them.
    #[test]
    fn the_texts_measured_have_german_translations() {
        for text in ["Moved Out", "Still Being Booked", "Securities", "Trades Not Linked", "Pending"] {
            assert!(crate::display_test::german(text).is_some(), "{text}");
        }
        assert_eq!(shown("late, 28 Nov · Pending", true), "überfällig, 28 Nov · Vorgemerkt");
        assert_eq!(shown("+1,00 € since 28 Nov", true), "+1,00 € seit 28 Nov");
    }

    /// Where two cards stand side by side: wider than the cards breakpoint
    /// (`window.ui`) beside the widest sidebar (280 px), less the
    /// page's margins (2 × 24) and the space between them (16).
    fn room_for_one_of_two_cards(scale: f64) -> i32 {
        let ui = include_str!("../resources/window.ui");
        let after = &ui[ui.find("id=\"cards_breakpoint\"").expect("the cards breakpoint")..];
        let width = after.split("max-width: ").nth(1).and_then(|rest| rest.split("sp").next()).unwrap();
        let width: f64 = width.parse().unwrap();
        ((width * scale) as i32 - 280 - 2 * 24 - 16) / 2
    }

    #[test]
    fn two_cards_fit_beside_the_sidebar_wherever_they_stand_side_by_side() {
        crate::display_test::with_gtk(|| {
            for (scale, german) in [1.0, 1.5, 2.0].into_iter().flat_map(|scale| [(scale, false), (scale, true)]) {
                let _scaled = crate::display_test::text_scale(scale);
                let amount = label(&["title-1", "numeric"]);
                amount.set_label("-1.234.567,89 €");
                let change = label(&["numeric"]);
                change.set_label(&shown("+123.456,78 € since 28 Nov", german));
                let content = vertical(6);
                content.append(&amount);
                content.append(&change);
                let frame = card(&content);
                let natural = frame.measure(gtk::Orientation::Horizontal, -1).1;
                let room = room_for_one_of_two_cards(scale);
                assert!(natural <= room, "text {scale}, German {german}: {natural} of {room}: the amount would break");
            }
        });
    }

    /// The horizontal box that sets the cards side by side measures them
    /// for the height they get there. That may not be less than the least
    /// height they give, or GTK warns ("Trying to measure GtkFrame for
    /// height of …, but it needs at least …"), as it did with the lines in
    /// grids, whose least height is the one with every amount broken after
    /// each character.
    #[test]
    fn cards_side_by_side_get_at_least_their_least_height() {
        use kontofux_app::overview::{LineKind, PeriodLine};
        crate::display_test::with_gtk(|| {
            let _scaled = crate::display_test::text_scale(1.0);
            let amount = label(&["title-1", "numeric"]);
            amount.set_label("-1.234.567,89 €");
            let split = vertical(4);
            let parts = [("Everyday", "-1.234.567,89 €"), ("Retirement Provision Depot", "123.456,78 €")];
            fill_split_lines(&split, parts.map(|(name, amount)| (name.to_string(), amount.to_string())));
            let balance = vertical(6);
            balance.append(&amount);
            balance.append(&split);

            let line = |kind, label: &str, amount: &str, reason: Option<&str>| PeriodLine {
                kind,
                label: label.to_string(),
                amount: amount.to_string(),
                development: Development::Worse,
                reason: reason.map(str::to_string),
            };
            let lines = vertical(6);
            fill_period_lines(
                &lines,
                &[
                    line(LineKind::MovedOut, "Moved Out", "-1.234.567,89 €", None),
                    line(LineKind::StillBooking, "Still Being Booked", "-123,45 €", None),
                    line(LineKind::Securities, "Securities", "—", Some("Depot: the holdings changed otherwise.")),
                ],
            );
            let period = vertical(10);
            period.append(&lines);

            // As `summary_cards` in `window.ui`.
            let cards = gtk::Box::builder().spacing(16).homogeneous(true).build();
            let balance_card = card(&balance);
            let period_card = card(&period);
            cards.append(&balance_card);
            cards.append(&period_card);
            // Just beside the sidebar, and as wide as the page gets.
            for width in [2 * room_for_one_of_two_cards(1.0) + 16, 960 - 2 * 24] {
                let height = cards.measure(gtk::Orientation::Vertical, width).0;
                for (name, card) in [("balance", &balance_card), ("period", &period_card)] {
                    let least = card.measure(gtk::Orientation::Vertical, -1).0;
                    assert!(least <= height, "{name} card, {width} wide: needs {least}, gets {height}");
                }
            }
        });
    }

    /// The amounts, which show "…" while the analysis' answer is on its
    /// way, and not why one isn't known.
    #[test]
    fn line_amounts_are_the_amounts_of_the_lines() {
        use kontofux_app::overview::{LineKind, PeriodLine};
        crate::display_test::with_gtk(|| {
            let line = |label: &str, amount: &str, reason: Option<&str>| PeriodLine {
                kind: LineKind::MovedOut,
                label: label.to_string(),
                amount: amount.to_string(),
                development: Development::Same,
                reason: reason.map(str::to_string),
            };
            let lines = vertical(6);
            fill_period_lines(
                &lines,
                &[line("Moved Out", "-1,00 €", Some("Not known.")), line("Income", "2,00 €", None)],
            );
            let amounts: Vec<String> = line_amounts(&lines).map(|amount| amount.label().into()).collect();
            assert_eq!(amounts, ["-1,00 €", "2,00 €"]);
        });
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
