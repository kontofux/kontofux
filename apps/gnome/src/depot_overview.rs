/* depot_overview.rs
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

// The Overview of one securities account: instead of the income and
// spending (a depot has none) and the total balance, a Value card (with the
// day of its prices, and a warning when they are stale) and a Gain card;
// below the chart, how its value is spread over security types. The
// figures come from `kontofux_app::depot_rows`; `crate::overview` decides when
// these cards show.

use adw::prelude::*;
use gettextrs::{gettext, ngettext};
use kontofux_core::{Database, Date, Settings};

use crate::style;
use kontofux_app::depot_rows;

/// The depot cards of the Overview, built once per window.
#[derive(Debug)]
pub(crate) struct DepotOverview {
    /// The Value and Gain cards, side by side.
    pub(crate) cards: gtk::Box,
    /// The distribution by security type.
    pub(crate) distribution: gtk::Frame,
    value: gtk::Label,
    prices: gtk::Label,
    stale: gtk::Box,
    stale_label: gtk::Label,
    unrealised: gtk::Label,
    realised_heading: gtk::Label,
    realised: gtk::Label,
    left_out: gtk::Label,
    shares: gtk::Grid,
    shares_note: gtk::Label,
}

fn label(classes: &[&str]) -> gtk::Label {
    let label = gtk::Label::builder().xalign(0.0).wrap(true).build();
    for class in classes {
        label.add_css_class(class);
    }
    label
}

fn card(children: &[&gtk::Widget]) -> gtk::Frame {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_start(20)
        .margin_end(20)
        .margin_top(20)
        .margin_bottom(20)
        .build();
    for child in children {
        content.append(*child);
    }
    let frame = gtk::Frame::builder().child(&content).build();
    frame.add_css_class("card");
    frame
}

impl DepotOverview {
    pub(crate) fn new() -> Self {
        let value_heading = label(&["caption-heading"]);
        value_heading.set_label(&gettext("Value"));
        let value = label(&["title-1", "numeric"]);
        let prices = label(&["caption", "dim-label"]);
        let stale_icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
        stale_icon.add_css_class("warning");
        stale_icon.set_accessible_role(gtk::AccessibleRole::Presentation);
        let stale_label = label(&["caption"]);
        let stale = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        stale.append(&stale_icon);
        stale.append(&stale_label);
        let value_card =
            card(&[value_heading.upcast_ref(), value.upcast_ref(), prices.upcast_ref(), stale.upcast_ref()]);

        let gain_heading = label(&["caption-heading"]);
        gain_heading.set_label(&gettext("Gain"));
        let unrealised_heading = label(&["caption"]);
        unrealised_heading.set_label(&gettext("Unrealised"));
        let unrealised = label(&["title-2", "numeric"]);
        let realised_heading = label(&["caption"]);
        let realised = label(&["title-4", "numeric"]);
        let left_out = label(&["caption", "dim-label"]);
        let gain_card = card(&[
            gain_heading.upcast_ref(),
            unrealised_heading.upcast_ref(),
            unrealised.upcast_ref(),
            realised_heading.upcast_ref(),
            realised.upcast_ref(),
            left_out.upcast_ref(),
        ]);

        let cards = gtk::Box::builder().spacing(16).homogeneous(true).visible(false).build();
        cards.append(&value_card);
        cards.append(&gain_card);

        let distribution_heading = label(&["caption-heading"]);
        distribution_heading.set_label(&gettext("By Security Type"));
        let shares = gtk::Grid::builder().row_spacing(8).column_spacing(12).build();
        let shares_note = label(&["caption", "dim-label"]);
        let distribution = card(&[distribution_heading.upcast_ref(), shares.upcast_ref(), shares_note.upcast_ref()]);
        distribution.set_visible(false);

        DepotOverview {
            cards,
            distribution,
            value,
            prices,
            stale,
            stale_label,
            unrealised,
            realised_heading,
            realised,
            left_out,
            shares,
            shares_note,
        }
    }

    /// Shows the cards (or hides them): they are for one securities
    /// account only.
    pub(crate) fn set_shown(&self, shown: bool) {
        self.cards.set_visible(shown);
        self.distribution.set_visible(shown);
    }

    /// Shows the figures of the depot `account_id`.
    pub(crate) fn update(&self, database: &Database, account_id: u64, settings: Settings, today: Date) {
        let Some(account) = database.account(account_id) else {
            return;
        };
        let rows = depot_rows::position_rows(database, account_id, today.year());
        let summary = depot_rows::depot_summary(database, account_id, &rows, today.year());
        self.value.set_label(
            &summary.value.map_or_else(|| depot_rows::UNKNOWN.to_string(), |v| depot_rows::money_text(v, settings)),
        );
        style::mark_negative(&self.value, summary.value.is_some_and(|value| value.is_negative()));
        self.prices.set_label(&depot_rows::prices_text(&summary));
        let stale = depot_rows::stale_prices_text(&summary, today);
        self.stale.set_visible(stale.is_some());
        self.stale_label.set_label(stale.as_deref().unwrap_or_default());

        let unrealised = depot_rows::unrealised_text(&summary, settings);
        self.unrealised.set_label(&unrealised.text);
        style::mark_development(&self.unrealised, unrealised.development);
        self.unrealised.update_property(&[gtk::accessible::Property::Label(&unrealised.spoken)]);
        self.realised_heading.set_label(&depot_rows::realised_heading(today.year()));
        let realised = depot_rows::realised_text(&summary, account.currency(), settings);
        self.realised.set_label(&realised.text);
        style::mark_development(&self.realised, realised.development);
        self.realised.update_property(&[gtk::accessible::Property::Label(&realised.spoken)]);
        let left_out = depot_rows::left_out_text(&summary);
        self.left_out.set_visible(left_out.is_some());
        self.left_out.set_label(left_out.as_deref().unwrap_or_default());

        self.show_distribution(&depot_rows::distribution(&rows, account.currency()), settings);
    }

    fn show_distribution(&self, distribution: &depot_rows::Distribution, settings: Settings) {
        while let Some(child) = self.shares.first_child() {
            self.shares.remove(&child);
        }
        for (row, share) in (0..).zip(&distribution.shares) {
            let name = label(&[]);
            name.set_label(&depot_rows::kind_label(share.kind));
            let bar = gtk::LevelBar::builder()
                .min_value(0.0)
                .max_value(1000.0)
                .value(share.per_mille.clamp(0, 1000) as f64)
                .hexpand(true)
                .valign(gtk::Align::Center)
                .build();
            // A share, not a level that is too low or high: no colours.
            for offset in ["low", "high", "full"] {
                bar.remove_offset_value(Some(offset));
            }
            bar.update_property(&[gtk::accessible::Property::Label(&depot_rows::share_accessible(share, settings))]);
            let value = label(&["numeric"]);
            value.set_label(&depot_rows::money_text(share.value, settings));
            value.set_xalign(1.0);
            let percent = label(&["numeric", "dim-label"]);
            percent.set_label(&depot_rows::share_text(share.per_mille, settings));
            percent.set_xalign(1.0);
            self.shares.attach(&name, 0, row, 1, 1);
            self.shares.attach(&bar, 1, row, 1, 1);
            self.shares.attach(&value, 2, row, 1, 1);
            self.shares.attach(&percent, 3, row, 1, 1);
        }
        let note = if distribution.shares.is_empty() {
            Some(gettext("Shows once the positions have values."))
        } else if distribution.unknown > 0 {
            let n = u32::try_from(distribution.unknown).unwrap_or(u32::MAX);
            Some(
                ngettext(
                    "Without {n} position whose value isn’t known.",
                    "Without {n} positions whose value isn’t known.",
                    n,
                )
                .replace("{n}", &distribution.unknown.to_string()),
            )
        } else {
            None
        };
        self.shares_note.set_visible(note.is_some());
        self.shares_note.set_label(note.as_deref().unwrap_or_default());
    }

    /// Forgets the figures shown (the database locked).
    pub(crate) fn clear(&self) {
        for label in [&self.value, &self.prices, &self.unrealised, &self.realised, &self.left_out] {
            label.set_label("");
        }
        while let Some(child) = self.shares.first_child() {
            self.shares.remove(&child);
        }
        self.set_shown(false);
    }
}
