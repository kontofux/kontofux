/* depot_rows.rs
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

// What the securities account views show, without widgets: which pages a
// sidebar selection has, how old prices are, the rows of the Holdings page
// (positions and movements) with their texts and accessible labels, the
// depot's header figures, its distribution by security type and a
// position's details. The widgets (`crate::holdings_view`,
// `crate::depot_overview`) only show what this computes.
//
// Every figure that isn't known is "—" (never a partial sum presented as
// the whole); a gain always carries its sign and, for assistive technology,
// the word "gain" or "loss"; losses are marked negative (red).

use std::collections::BTreeMap;

use gettextrs::{gettext, ngettext};
use kontofux_core::depot::calc::{self, CostSource, Gain, QuantityMatch};
use kontofux_core::depot::{EntryKind, EntrySource, EntryState, SecurityEntry, SecurityKind, SnapshotSource};
use kontofux_core::{
    AccountServices, AccountType, Availability, Currency, Database, Date, Decimal, Money, PriceUnit, Quantity,
    QuantityKind, SecurityPrice, Settings,
};

use crate::depot_bank_details;
use kontofux_app::dates;
use kontofux_app::detail_row::DetailTexts;
use kontofux_app::i18n;

/// Shown for a figure that isn't known.
pub(crate) const UNKNOWN: &str = "—";

/// Prices older than this many days are named in the sidebar.
pub(crate) const OLD_PRICE_DAYS: i64 = 3;
/// Prices older than this many days get a warning on the depot's Overview.
pub(crate) const STALE_PRICE_DAYS: i64 = 5;

/// The most purchases and sales a position's detail lists itself; the
/// Movements list shows all of them.
pub(crate) const DETAIL_ENTRIES: usize = 100;

// ---------------------------------------------------------------------------
// Pages per selection
// ---------------------------------------------------------------------------

/// What the sidebar's selection holds, as far as the pages care.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ScopeContent {
    /// One securities account.
    OneDepot(u64),
    /// Several accounts, all of them securities accounts.
    OnlyDepots,
    /// Anything with a cash account, or no account at all.
    #[default]
    Mixed,
}

/// What the selection holds: `accounts` are its accounts and their types,
/// `single` whether one account itself is selected.
pub(crate) fn scope_content(accounts: &[(u64, AccountType)], single: bool) -> ScopeContent {
    match accounts {
        [(id, AccountType::Depot)] if single => ScopeContent::OneDepot(*id),
        [] => ScopeContent::Mixed,
        _ if accounts.iter().all(|(_, account_type)| *account_type == AccountType::Depot) => ScopeContent::OnlyDepots,
        _ => ScopeContent::Mixed,
    }
}

/// The names of the main view's pages (see `window.ui`).
pub(crate) const OVERVIEW_PAGE: &str = "overview";
pub(crate) const HOLDINGS_PAGE: &str = "holdings";
pub(crate) const TRANSACTIONS_PAGE: &str = "transactions";
pub(crate) const REPORTS_PAGE: &str = "reports";

/// Which pages besides the Overview a selection has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pages {
    pub(crate) holdings: bool,
    pub(crate) transactions: bool,
    pub(crate) reports: bool,
}

impl Pages {
    /// One securities account: its holdings. Only securities accounts: the
    /// (empty) Transactions page, which says where purchases and sales
    /// are. Anything else: transactions and reports.
    pub(crate) fn of(content: ScopeContent) -> Pages {
        match content {
            ScopeContent::OneDepot(_) => Pages { holdings: true, transactions: false, reports: false },
            ScopeContent::OnlyDepots => Pages { holdings: false, transactions: true, reports: false },
            ScopeContent::Mixed => Pages { holdings: false, transactions: true, reports: true },
        }
    }

    pub(crate) fn shows(&self, page: &str) -> bool {
        match page {
            HOLDINGS_PAGE => self.holdings,
            TRANSACTIONS_PAGE => self.transactions,
            REPORTS_PAGE => self.reports,
            _ => true,
        }
    }

    /// The page to switch to when `shown` disappears: the Overview.
    pub(crate) fn fallback(&self, shown: &str) -> Option<&'static str> {
        (!self.shows(shown)).then_some(OVERVIEW_PAGE)
    }
}

// ---------------------------------------------------------------------------
// Price age
// ---------------------------------------------------------------------------

/// How old a depot's prices are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PriceAge {
    Current,
    /// Older than [`OLD_PRICE_DAYS`]: the sidebar names their day.
    Old,
    /// Older than [`STALE_PRICE_DAYS`]: the Overview warns.
    Stale,
}

pub(crate) fn price_age(as_of: Date, today: Date) -> PriceAge {
    let days = today.day_number() - as_of.day_number();
    if days > STALE_PRICE_DAYS {
        PriceAge::Stale
    } else if days > OLD_PRICE_DAYS {
        PriceAge::Old
    } else {
        PriceAge::Current
    }
}

/// A depot's sidebar subtitle: its value, with "prices from 2 Dec" when
/// they are old.
pub(crate) fn sidebar_subtitle(value: &str, prices_as_of: Option<Date>, today: Date) -> String {
    match prices_as_of {
        Some(as_of) if price_age(as_of, today) != PriceAge::Current => {
            // Translators: a securities account's value in the sidebar, e.g.
            // "24.512,30 € · prices from 2 Dec".
            gettext("{value} · prices from {day}")
                .replace("{value}", value)
                .replace("{day}", &dates::format_short_day(as_of))
        }
        _ => value.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Numbers
// ---------------------------------------------------------------------------

/// An amount with its currency symbol, e.g. "1.234,56 €".
pub(crate) fn money_text(amount: Money, settings: Settings) -> String {
    format!("{} {}", settings.format_money(amount), i18n::currency_symbol(amount.currency().as_str()))
}

/// An amount with its sign, also a plus, e.g. "+1.902,40 €" (a gain).
pub(crate) fn signed_money_text(amount: Money, settings: Settings) -> String {
    let text = money_text(amount, settings);
    if amount.is_negative() || amount.is_zero() {
        text
    } else {
        format!("+{text}")
    }
}

/// `value` in the user's number format, with at least `min_places`
/// decimals and no needless trailing zeros beyond them.
pub(crate) fn decimal_text(value: Decimal, min_places: u8, settings: Settings) -> String {
    let normalized = value.normalized();
    let (mantissa, scale) = if normalized.scale() < min_places {
        let widen = 10i64.checked_pow(u32::from(min_places - normalized.scale()));
        match widen.and_then(|factor| normalized.mantissa().checked_mul(factor)) {
            Some(mantissa) => (mantissa, min_places),
            None => (normalized.mantissa(), normalized.scale()),
        }
    } else {
        (normalized.mantissa(), normalized.scale())
    };
    settings.number_format().format_fixed(mantissa, u32::from(scale))
}

/// A percentage at one decimal place with its sign, e.g. "+11,7 %".
pub(crate) fn percent_text(percent: Decimal, settings: Settings) -> String {
    let tenths = round_to_tenths(percent);
    let text = format!("{} %", settings.number_format().format_fixed(tenths, 1));
    if tenths > 0 {
        format!("+{text}")
    } else {
        text
    }
}

/// `value` in tenths, rounded half away from zero.
fn round_to_tenths(value: Decimal) -> i64 {
    let mantissa = i128::from(value.mantissa());
    let tenths = match value.scale() {
        0 => mantissa * 10,
        scale => {
            let divisor = 10i128.pow(u32::from(scale) - 1);
            let quotient = mantissa / divisor;
            let remainder = (mantissa % divisor).abs();
            if remainder * 2 >= divisor {
                quotient + mantissa.signum()
            } else {
                quotient
            }
        }
    };
    i64::try_from(tenths).unwrap_or(if tenths < 0 { i64::MIN + 1 } else { i64::MAX })
}

/// A quantity: a number of units ("152,3417") or a nominal amount
/// ("2.000 €").
pub(crate) fn quantity_text(quantity: &Quantity, settings: Settings) -> String {
    match quantity.kind {
        QuantityKind::Units => decimal_text(quantity.value, 0, settings),
        QuantityKind::FaceAmount(currency) => {
            format!("{} {}", decimal_text(quantity.value, 0, settings), i18n::currency_symbol(currency.as_str()))
        }
    }
}

/// A price per unit ("119,50 €") or in percent of the nominal amount
/// ("109,91 %").
pub(crate) fn price_text(price: &SecurityPrice, settings: Settings) -> String {
    match price.unit {
        PriceUnit::PerUnit(currency) => {
            let places = u8::try_from(currency.exponent()).unwrap_or(2);
            format!("{} {}", decimal_text(price.value, places, settings), i18n::currency_symbol(currency.as_str()))
        }
        PriceUnit::PercentOfFace => format!("{} %", decimal_text(price.value, 2, settings)),
    }
}

/// "152,3417 × 119,50 €", or just the quantity without a price.
fn holding_text(quantity: &Quantity, price: Option<&SecurityPrice>, settings: Settings) -> String {
    match price {
        Some(price) => format!("{} × {}", quantity_text(quantity, settings), price_text(price, settings)),
        None => quantity_text(quantity, settings),
    }
}

/// A gain with its share of the cost: "+1.902,40 € · +11,7 %".
pub(crate) fn gain_text(gain: &Gain, settings: Settings) -> String {
    match gain.percent {
        Some(percent) => {
            format!("{} · {}", signed_money_text(gain.amount, settings), percent_text(percent, settings))
        }
        None => signed_money_text(gain.amount, settings),
    }
}

/// A gain for assistive technology, with the word instead of the sign:
/// "gain 1.902,40 € (11,7 %)", "loss 20,00 € (3,1 %)".
fn gain_words(gain: &Gain, settings: Settings) -> String {
    let amount = money_text(gain.amount.checked_abs().unwrap_or(gain.amount), settings);
    let percent =
        gain.percent.map(|percent| percent_text(percent, settings).trim_start_matches(['+', '-']).to_string());
    let text = match (gain.amount.is_negative(), percent) {
        // Translators: a position's gain read out by a screen reader, e.g.
        // "gain 1.902,40 € (11,7 %)".
        (false, Some(percent)) => gettext("gain {amount} ({percent})").replace("{percent}", &percent),
        (false, None) => gettext("gain {amount}"),
        // Translators: a position's loss read out by a screen reader, e.g.
        // "loss 20,00 € (3,1 %)".
        (true, Some(percent)) => gettext("loss {amount} ({percent})").replace("{percent}", &percent),
        (true, None) => gettext("loss {amount}"),
    };
    text.replace("{amount}", &amount)
}

// ---------------------------------------------------------------------------
// Security types
// ---------------------------------------------------------------------------

/// Every security type, in the order they are listed.
pub(crate) const KINDS: [SecurityKind; 9] = [
    SecurityKind::Stock,
    SecurityKind::Etf,
    SecurityKind::Fund,
    SecurityKind::Bond,
    SecurityKind::Certificate,
    SecurityKind::Warrant,
    SecurityKind::Etc,
    SecurityKind::Other,
    SecurityKind::Unknown,
];

fn kind_order(kind: SecurityKind) -> usize {
    KINDS.iter().position(|other| *other == kind).unwrap_or(KINDS.len())
}

/// The name of a group of securities of `kind` ("Stocks", "ETFs").
pub(crate) fn kind_label(kind: SecurityKind) -> String {
    match kind {
        SecurityKind::Stock => gettext("Stocks"),
        SecurityKind::Etf => gettext("ETFs"),
        SecurityKind::Fund => gettext("Funds"),
        SecurityKind::Bond => gettext("Bonds"),
        SecurityKind::Certificate => gettext("Certificates"),
        SecurityKind::Warrant => gettext("Warrants"),
        SecurityKind::Etc => gettext("ETCs and ETNs"),
        SecurityKind::Other => gettext("Other Securities"),
        SecurityKind::Unknown => gettext("Type Unknown"),
    }
}

// ---------------------------------------------------------------------------
// Positions
// ---------------------------------------------------------------------------

/// A position's realised gain in one year.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum YearGain {
    NoSales,
    Known(Money),
    /// A sale's gain isn't known.
    Unknown,
}

/// One security of a depot, as its row shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PositionRow {
    pub(crate) security_id: u64,
    pub(crate) name: String,
    pub(crate) kind: SecurityKind,
    /// The ISIN, else the WKN.
    pub(crate) identifier: Option<String>,
    /// The bank's quantity (for a bank statement), else the entries'.
    pub(crate) quantity: Option<Quantity>,
    pub(crate) price: Option<SecurityPrice>,
    /// The day of `price`, where it differs from the statement's.
    pub(crate) price_date: Option<Date>,
    pub(crate) value: Option<Money>,
    pub(crate) gain: Option<Gain>,
    pub(crate) cost_known: bool,
    /// The entries don't explain the bank's quantity (D.5).
    pub(crate) mismatch: bool,
    /// Nothing held any more.
    pub(crate) closed: bool,
    /// Its figures can't be computed (absurd amounts only).
    pub(crate) uncomputable: bool,
    /// The realised gain of every sale, if known and any.
    pub(crate) realised: Option<Money>,
    pub(crate) realised_this_year: YearGain,
}

impl PositionRow {
    fn bare(security_id: u64, database: &Database) -> Option<PositionRow> {
        let security = database.security(security_id)?;
        Some(PositionRow {
            security_id,
            name: security.name.clone(),
            kind: security.kind,
            identifier: security
                .isin
                .as_ref()
                .map(|isin| isin.as_str().to_string())
                .or_else(|| security.wkn.as_ref().map(|wkn| wkn.as_str().to_string())),
            quantity: None,
            price: None,
            price_date: None,
            value: None,
            gain: None,
            cost_known: false,
            mismatch: false,
            closed: false,
            uncomputable: false,
            realised: None,
            realised_this_year: YearGain::NoSales,
        })
    }
}

/// The positions of the depot `account_id`, in no particular order;
/// `year` is the current one (for its realised gain).
pub(crate) fn position_rows(database: &Database, account_id: u64, year: i32) -> Vec<PositionRow> {
    let snapshots = database.depot_snapshots(account_id);
    database
        .depot_position_ids(account_id)
        .into_iter()
        .filter_map(|security_id| {
            let mut row = PositionRow::bare(security_id, database)?;
            let Some(Ok(figures)) = database.depot_position(account_id, security_id) else {
                row.uncomputable = true;
                return Some(row);
            };
            let quantity_kind = database.security(security_id).map(|s| s.quantity_kind).unwrap_or(QuantityKind::Units);
            // The statement that tells about it: an incomplete one that
            // leaves it out doesn't say it was sold.
            let statement = database.position_statement(account_id, security_id);
            if statement.is_some_and(|snapshot| snapshot.source == SnapshotSource::Bank) {
                let listed =
                    statement.and_then(|snapshot| snapshot.positions.iter().find(|p| p.security_id == security_id));
                row.quantity =
                    Some(listed.map_or(Quantity { kind: quantity_kind, value: Decimal::ZERO }, |p| p.quantity));
                row.price = listed.and_then(|p| p.price);
                row.price_date = listed.and_then(|p| p.price_date);
            } else {
                row.quantity = figures.ledger.quantity().ok().map(|value| Quantity { kind: quantity_kind, value });
                let priced = snapshots.iter().rev().find_map(|snapshot| {
                    let position = snapshot.positions.iter().find(|p| p.security_id == security_id)?;
                    Some((position.price?, position.price_date.unwrap_or(snapshot.as_of)))
                });
                if let Some((price, day)) = priced {
                    row.price = Some(price);
                    row.price_date = snapshots.last().filter(|snapshot| snapshot.as_of != day).map(|_| day);
                }
            }
            row.closed = row.quantity.is_some_and(|quantity| quantity.value.is_zero());
            row.value = figures.value;
            row.gain = figures.unrealised.filter(|_| !row.closed);
            row.cost_known = figures.cost_basis.source != CostSource::Unknown;
            row.mismatch = figures.quantity_match.is_some_and(|matched| matched != QuantityMatch::Equal);
            row.realised = figures
                .ledger
                .realised_gain()
                .ok()
                .flatten()
                .filter(|_| figures.ledger.disposals.iter().any(|disposal| disposal.sale));
            row.realised_this_year = match figures.ledger.realised_gain_by_year() {
                Ok(years) => match years.get(&year) {
                    None => YearGain::NoSales,
                    Some(Some(gain)) => YearGain::Known(*gain),
                    Some(None) => YearGain::Unknown,
                },
                Err(_) => YearGain::Unknown,
            };
            Some(row)
        })
        .collect()
}

/// How the positions are ordered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum PositionSort {
    /// The most valuable first.
    #[default]
    Value,
    Name,
    /// The largest gain first.
    Gain,
}

impl PositionSort {
    /// The value of the "holdings.sort" action's state.
    pub(crate) fn name(self) -> &'static str {
        match self {
            PositionSort::Value => "value",
            PositionSort::Name => "name",
            PositionSort::Gain => "gain",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<PositionSort> {
        [PositionSort::Value, PositionSort::Name, PositionSort::Gain].into_iter().find(|sort| sort.name() == name)
    }
}

fn by_name(a: &PositionRow, b: &PositionRow) -> std::cmp::Ordering {
    a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.security_id.cmp(&b.security_id))
}

/// Orders `rows` by `sort`; unknown figures last, ties by name.
pub(crate) fn sort_positions(rows: &mut [PositionRow], sort: PositionSort) {
    // Larger first, `None` last.
    let descending = |a: Option<i64>, b: Option<i64>| b.is_some().cmp(&a.is_some()).then(b.cmp(&a));
    match sort {
        PositionSort::Value => {
            rows.sort_by(|a, b| descending(a.value.map(Money::minor), b.value.map(Money::minor)).then(by_name(a, b)))
        }
        PositionSort::Name => rows.sort_by(by_name),
        PositionSort::Gain => rows.sort_by(|a, b| {
            descending(a.gain.map(|gain| gain.amount.minor()), b.gain.map(|gain| gain.amount.minor()))
                .then(by_name(a, b))
        }),
    }
}

/// The security types the open positions in `rows` have, in [`KINDS`]
/// order.
pub(crate) fn kinds_present(rows: &[PositionRow]) -> Vec<SecurityKind> {
    KINDS.into_iter().filter(|kind| rows.iter().any(|row| !row.closed && row.kind == *kind)).collect()
}

/// One row of the positions list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HoldingsItem {
    Position(Box<PositionRow>),
    /// The heading of the closed positions, which follow it if expanded.
    ClosedHeading {
        count: usize,
        expanded: bool,
    },
}

/// The positions list: the open positions of type `kind` (all types for
/// `None`) ordered by `sort`, then the heading of the closed ones (of any
/// type) and, if `closed_expanded`, the closed ones by name.
pub(crate) fn holdings_items(
    mut rows: Vec<PositionRow>,
    sort: PositionSort,
    kind: Option<SecurityKind>,
    closed_expanded: bool,
) -> Vec<HoldingsItem> {
    let (mut closed, mut open): (Vec<PositionRow>, Vec<PositionRow>) = rows.drain(..).partition(|row| row.closed);
    open.retain(|row| kind.is_none_or(|kind| row.kind == kind));
    sort_positions(&mut open, sort);
    closed.sort_by(by_name);
    let mut items: Vec<HoldingsItem> = open.into_iter().map(|row| HoldingsItem::Position(Box::new(row))).collect();
    if !closed.is_empty() {
        items.push(HoldingsItem::ClosedHeading { count: closed.len(), expanded: closed_expanded });
        if closed_expanded {
            items.extend(closed.into_iter().map(|row| HoldingsItem::Position(Box::new(row))));
        }
    }
    items
}

/// What a position's row says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PositionTexts {
    pub(crate) title: String,
    pub(crate) subtitle: String,
    pub(crate) value: String,
    /// The gain (or what is known instead), empty if nothing.
    pub(crate) gain: String,
    /// Whether `gain` is a loss (shown red).
    pub(crate) loss: bool,
    /// Why the row has a warning icon.
    pub(crate) warning: Option<String>,
    /// The row for assistive technology.
    pub(crate) accessible: String,
}

/// The texts of a position's row; `statement_date` is the day of the
/// depot's newest snapshot.
pub(crate) fn position_texts(row: &PositionRow, statement_date: Option<Date>, settings: Settings) -> PositionTexts {
    let mut details: Vec<String> = row.identifier.iter().cloned().collect();
    if let Some(quantity) = row.quantity.filter(|_| !row.closed) {
        details.push(holding_text(&quantity, row.price.as_ref(), settings));
    }
    if let Some(day) = row.price_date.filter(|day| Some(*day) != statement_date && !row.closed) {
        // Translators: a position's price is older than the statement, e.g.
        // "price from 2 Dec".
        details.push(gettext("price from {day}").replace("{day}", &dates::format_short_day(day)));
    }
    let value = if row.closed {
        String::new()
    } else {
        row.value.map_or_else(|| UNKNOWN.to_string(), |value| money_text(value, settings))
    };
    let (gain, loss) = if row.closed {
        match row.realised {
            // Translators: what a sold position earned, e.g. "Realised +305,50 €".
            Some(gain) => (
                gettext("Realised {amount}").replace("{amount}", &signed_money_text(gain, settings)),
                gain.is_negative(),
            ),
            None => (String::new(), false),
        }
    } else {
        match &row.gain {
            Some(gain) => (gain_text(gain, settings), gain.amount.is_negative()),
            None if !row.cost_known && !row.uncomputable => (gettext("cost unknown"), false),
            None => (String::new(), false),
        }
    };
    let warning = if row.uncomputable {
        Some(gettext("The figures of this position can’t be computed."))
    } else if row.mismatch {
        Some(gettext("Your entries don’t match the quantity your bank reports."))
    } else {
        None
    };

    let mut spoken = vec![row.name.clone()];
    if !value.is_empty() {
        // Translators: read out by a screen reader, e.g. "value 18.204,11 €".
        spoken.push(gettext("value {amount}").replace("{amount}", &value));
    }
    match (&row.gain, row.closed) {
        (Some(gain), false) => spoken.push(gain_words(gain, settings)),
        _ if !gain.is_empty() => spoken.push(gain.clone()),
        _ => {}
    }
    if row.closed {
        spoken.push(gettext("closed"));
    }
    spoken.extend(warning.clone());
    PositionTexts {
        title: row.name.clone(),
        subtitle: details.join(" · "),
        value,
        gain,
        loss,
        warning,
        accessible: spoken.join(", "),
    }
}

/// "Closed Positions (2)".
pub(crate) fn closed_heading_text(count: usize) -> String {
    gettext("Closed Positions ({n})").replace("{n}", &count.to_string())
}

// ---------------------------------------------------------------------------
// The depot as a whole
// ---------------------------------------------------------------------------

/// A depot's header figures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DepotSummary {
    pub(crate) value: Option<Money>,
    /// The day (and time) of the valuation's prices, and who made it.
    pub(crate) prices: Option<(Date, Option<u16>, SnapshotSource)>,
    /// The bank's statement didn't arrive complete.
    pub(crate) incomplete: bool,
    /// The unrealised gain of the open positions whose gain is known.
    pub(crate) unrealised: Option<Gain>,
    /// Open positions whose gain isn't known (left out of `unrealised`).
    pub(crate) unrealised_left_out: usize,
    /// The realised gain this year of the positions whose gain is known.
    pub(crate) realised_this_year: Option<Money>,
    /// Positions with a sale this year whose gain isn't known.
    pub(crate) realised_left_out: usize,
}

/// The header figures of the depot `account_id` with the positions `rows`.
pub(crate) fn depot_summary(database: &Database, account_id: u64, rows: &[PositionRow]) -> DepotSummary {
    let valuation = database.depot_valuation(account_id);
    let open: Vec<&PositionRow> = rows.iter().filter(|row| !row.closed).collect();
    let known: Vec<&Gain> = open.iter().filter_map(|row| row.gain.as_ref()).collect();
    let unrealised = sum_gains(open.iter().filter_map(|row| Some((row.value?, row.gain?))));
    let mut realised: Option<Money> = None;
    let mut realised_left_out = 0;
    for row in rows {
        match row.realised_this_year {
            YearGain::NoSales => {}
            YearGain::Unknown => realised_left_out += 1,
            YearGain::Known(gain) => {
                realised = match realised {
                    None => Some(gain),
                    Some(sum) => sum.checked_add(gain).ok(),
                }
            }
        }
    }
    DepotSummary {
        value: valuation.and_then(|valuation| valuation.total),
        prices: valuation.map(|valuation| (valuation.as_of, valuation.as_of_minutes, valuation.source)),
        incomplete: valuation.is_some_and(|valuation| valuation.incomplete),
        unrealised,
        unrealised_left_out: open.len() - known.len(),
        realised_this_year: realised,
        realised_left_out,
    }
}

/// The gain of positions worth `(value, gain)` together; `None` without
/// any, or if they don't add up (another currency, an overflow).
fn sum_gains(positions: impl Iterator<Item = (Money, Gain)>) -> Option<Gain> {
    let mut total: Option<(Money, Money)> = None;
    for (value, gain) in positions {
        let cost = value.checked_sub(gain.amount).ok()?;
        total = Some(match total {
            None => (value, cost),
            Some((values, costs)) => (values.checked_add(value).ok()?, costs.checked_add(cost).ok()?),
        });
    }
    let (value, cost) = total?;
    calc::unrealised_gain(value, cost).ok().flatten()
}

/// "9 Dec 2026, 17:30" (the time if known).
fn day_and_time(day: Date, minutes: Option<u16>) -> String {
    match minutes.filter(|minutes| *minutes < 24 * 60) {
        Some(minutes) => {
            let time = format!("{:02}:{:02}", minutes / 60, minutes % 60);
            // Translators: a day and a time of day, e.g. "9 December 2026, 17:30".
            gettext("{day}, {time}").replace("{day}", &dates::format_long_date(day)).replace("{time}", &time)
        }
        None => dates::format_long_date(day),
    }
}

/// "Prices as of 9 December 2026, 17:30 · from your bank", or that there
/// are no prices yet.
pub(crate) fn prices_text(summary: &DepotSummary) -> String {
    let Some((day, minutes, source)) = summary.prices else {
        return gettext("No prices yet");
    };
    let when = day_and_time(day, minutes);
    let text = match source {
        // Translators: {when} is a day and maybe a time, e.g. "9 December 2026, 17:30".
        SnapshotSource::Bank => gettext("Prices as of {when} · from your bank"),
        // Translators: {when} is a day, e.g. "9 December 2026".
        SnapshotSource::Manual => gettext("Prices as of {when} · entered by you"),
    };
    text.replace("{when}", &when)
}

/// The warning that prices are stale, if they are.
pub(crate) fn stale_prices_text(summary: &DepotSummary, today: Date) -> Option<String> {
    let (day, ..) = summary.prices?;
    if price_age(day, today) != PriceAge::Stale {
        return None;
    }
    let days = today.day_number() - day.day_number();
    let n = u32::try_from(days).unwrap_or(u32::MAX);
    Some(ngettext("The prices are {n} day old.", "The prices are {n} days old.", n).replace("{n}", &days.to_string()))
}

/// "+2.310,12 € (+10,4 %)" or "—", and whether it is a loss.
pub(crate) fn unrealised_text(summary: &DepotSummary, settings: Settings) -> (String, bool) {
    match &summary.unrealised {
        Some(gain) => (gain_text(gain, settings), gain.amount.is_negative()),
        None => (UNKNOWN.to_string(), false),
    }
}

/// "+305,50 €" or "—" (no sales this year count as nothing realised), and
/// whether it is a loss.
pub(crate) fn realised_text(summary: &DepotSummary, currency: Currency, settings: Settings) -> (String, bool) {
    match summary.realised_this_year {
        Some(gain) => (signed_money_text(gain, settings), gain.is_negative()),
        None if summary.realised_left_out > 0 => (UNKNOWN.to_string(), false),
        None => (money_text(Money::zero(currency), settings), false),
    }
}

/// Why some positions are left out of the header's gains, if any are.
pub(crate) fn left_out_text(summary: &DepotSummary) -> Option<String> {
    let left_out = summary.unrealised_left_out.max(summary.realised_left_out);
    (left_out > 0).then(|| {
        ngettext(
            "Without {n} position whose gain isn’t known.",
            "Without {n} positions whose gain isn’t known.",
            u32::try_from(left_out).unwrap_or(u32::MAX),
        )
        .replace("{n}", &left_out.to_string())
    })
}

/// The heading of what was realised this year: "Realised in 2026".
pub(crate) fn realised_heading(year: i32) -> String {
    // Translators: {year} is the current year, e.g. "Realised in 2026".
    gettext("Realised in {year}").replace("{year}", &year.to_string())
}

/// Why a linked depot can't show what it should, if it can't: its bank
/// doesn't send statements of holdings, or asks for a TAN for them or for the
/// movements, so "Synchronize All" leaves them out.
pub(crate) fn bank_note(linked: bool, services: Option<&AccountServices>, movements_need_tan: bool) -> Option<String> {
    let services = services.filter(|_| linked)?;
    if services.holdings == Availability::NotOffered && services.depot_movements == Availability::NotOffered {
        return Some(gettext("Your bank doesn’t provide statements of this securities account to Kontofux."));
    }
    if services.holdings_tan_required {
        return Some(tan_note());
    }
    (movements_need_tan && services.depot_movements.is_usable()).then(movements_tan_note)
}

/// Says that "Synchronize All" leaves a securities account out.
pub(crate) fn tan_note() -> String {
    gettext(
        "Your bank asks for a TAN each time for this account’s holdings, so Synchronize All Accounts leaves it out. Synchronize it on its own from its menu.",
    )
}

/// Says that "Synchronize All" leaves a securities account's movements out.
pub(crate) fn movements_tan_note() -> String {
    gettext(
        "Your bank asks for a TAN each time for this account’s movements, so Synchronize All Accounts leaves them out. Synchronize it on its own from its menu.",
    )
}

// ---------------------------------------------------------------------------
// Distribution by security type
// ---------------------------------------------------------------------------

/// The value of one security type and its share of the depot's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KindShare {
    pub(crate) kind: SecurityKind,
    pub(crate) value: Money,
    /// In tenths of a percent, rounded.
    pub(crate) per_mille: i64,
}

/// How a depot's value is spread over security types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Distribution {
    /// The most valuable type first.
    pub(crate) shares: Vec<KindShare>,
    /// Open positions without a value in the depot's currency (left out).
    pub(crate) unknown: usize,
}

/// The distribution of the open positions `rows` of a depot in `currency`
/// over their types.
pub(crate) fn distribution(rows: &[PositionRow], currency: Currency) -> Distribution {
    let mut sums: BTreeMap<usize, i128> = BTreeMap::new();
    let mut unknown = 0;
    for row in rows.iter().filter(|row| !row.closed) {
        match row.value.filter(|value| value.currency() == currency) {
            Some(value) => *sums.entry(kind_order(row.kind)).or_default() += i128::from(value.minor()),
            None => unknown += 1,
        }
    }
    let total: i128 = sums.values().sum();
    let mut shares: Vec<KindShare> = sums
        .into_iter()
        .filter_map(|(order, sum)| {
            let per_mille = if total > 0 { rounded_share(sum, total) } else { 0 };
            Some(KindShare {
                kind: KINDS.get(order).copied()?,
                value: Money::from_minor_i128(sum, currency).ok()?,
                per_mille,
            })
        })
        .collect();
    shares.sort_by(|a, b| b.value.minor().cmp(&a.value.minor()).then(kind_order(a.kind).cmp(&kind_order(b.kind))));
    Distribution { shares, unknown }
}

/// `part / total` in tenths of a percent, rounded half up; `total` > 0.
fn rounded_share(part: i128, total: i128) -> i64 {
    let scaled = part.saturating_mul(2_000) / total;
    i64::try_from((scaled + scaled.signum()) / 2).unwrap_or(0)
}

/// "60,3 %".
pub(crate) fn share_text(per_mille: i64, settings: Settings) -> String {
    format!("{} %", settings.number_format().format_fixed(per_mille, 1))
}

/// A type's line for assistive technology: "ETFs, 18.204,11 €, 74,3 %".
pub(crate) fn share_accessible(share: &KindShare, settings: Settings) -> String {
    format!(
        "{}, {}, {}",
        kind_label(share.kind),
        money_text(share.value, settings),
        share_text(share.per_mille, settings)
    )
}

// ---------------------------------------------------------------------------
// Movements
// ---------------------------------------------------------------------------

/// One purchase, sale, transfer or split, as its row shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MovementRow {
    pub(crate) entry: SecurityEntry,
    pub(crate) security_name: String,
}

/// One row of the Movements list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MovementItem {
    Month(i32, u32),
    Entry(Box<MovementRow>),
}

/// The entries of the depot `account_id` (only of `security` if given),
/// newest first.
pub(crate) fn movement_rows(database: &Database, account_id: u64, security: Option<u64>) -> Vec<MovementRow> {
    let mut rows: Vec<MovementRow> = database
        .security_entries(account_id)
        .filter(|entry| security.is_none_or(|id| entry.security_id == id))
        .map(|entry| MovementRow {
            entry: entry.clone(),
            security_name: database.security(entry.security_id).map(|s| s.name.clone()).unwrap_or_default(),
        })
        .collect();
    rows.sort_by(|a, b| b.entry.date.cmp(&a.entry.date).then(b.entry.id.cmp(&a.entry.id)));
    rows
}

/// `rows` (newest first) under a heading per month.
pub(crate) fn movement_items(rows: Vec<MovementRow>) -> Vec<MovementItem> {
    let mut items = Vec::with_capacity(rows.len() + rows.len() / 4 + 1);
    let mut month = None;
    for row in rows {
        let this = (row.entry.date.year(), row.entry.date.month());
        if month != Some(this) {
            items.push(MovementItem::Month(this.0, this.1));
            month = Some(this);
        }
        items.push(MovementItem::Entry(Box::new(row)));
    }
    items
}

/// What an entry's row says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EntryTexts {
    pub(crate) title: String,
    pub(crate) subtitle: String,
    /// The cash it moved, if known: paid (negative) or received.
    pub(crate) amount: Option<Money>,
    /// It isn't counted, or the bank reversed it.
    pub(crate) status: Option<String>,
    pub(crate) linked: bool,
    pub(crate) accessible: String,
}

/// "Buy 1,2345 × 121,50 €", "Transfer In 10 · cost unknown", "Split 1:4".
pub(crate) fn action_text(kind: &EntryKind, settings: Settings) -> String {
    let trade_text =
        |trade: &kontofux_core::depot::Trade| holding_text(&trade.quantity, trade.price.as_ref(), settings);
    match kind {
        // Translators: a purchase of securities, e.g. "Buy 1,2345 × 121,50 €".
        EntryKind::Buy(trade) => gettext("Buy {holding}").replace("{holding}", &trade_text(trade)),
        // Translators: a sale of securities, e.g. "Sell 12 × 130,00 €".
        EntryKind::Sell(trade) => gettext("Sell {holding}").replace("{holding}", &trade_text(trade)),
        EntryKind::TransferIn { quantity, cost } => {
            // Translators: securities received without a purchase, e.g. "Transfer In 10".
            let moved = gettext("Transfer In {quantity}").replace("{quantity}", &quantity_text(quantity, settings));
            let cost = match cost {
                // Translators: what securities received cost originally, e.g. "cost 1.200,00 €".
                Some(cost) => gettext("cost {amount}").replace("{amount}", &money_text(*cost, settings)),
                None => gettext("cost unknown"),
            };
            format!("{moved} · {cost}")
        }
        // Translators: securities delivered without a sale, e.g. "Transfer Out 5".
        EntryKind::TransferOut { quantity } => {
            gettext("Transfer Out {quantity}").replace("{quantity}", &quantity_text(quantity, settings))
        }
        // Translators: a stock split, {old} units became {new}, e.g. "Split 1:4".
        EntryKind::Split { new, old } => {
            gettext("Split {old}:{new}").replace("{old}", &old.to_string()).replace("{new}", &new.to_string())
        }
    }
}

/// The texts of an entry's row; with the security's name in the title
/// (the Movements list) or without it (a position's detail).
pub(crate) fn entry_texts(row: &MovementRow, with_security: bool, settings: Settings) -> EntryTexts {
    let entry = &row.entry;
    let action = action_text(&entry.kind, settings);
    let source = match entry.source {
        EntrySource::Bank { .. } => gettext("from your bank"),
        EntrySource::Manual => gettext("entered by you"),
    };
    let day = dates::format_date(entry.date);
    let (title, subtitle) = if with_security {
        (row.security_name.clone(), [day, action, source].join(" · "))
    } else {
        (action, [day, source].join(" · "))
    };
    let amount = match &entry.kind {
        EntryKind::Buy(trade) => trade.settlement.and_then(|paid| paid.checked_neg().ok()),
        EntryKind::Sell(trade) => trade.settlement,
        _ => None,
    };
    let status = match entry.state {
        EntryState::Counted => None,
        EntryState::Excluded => Some(gettext("Not counted")),
        EntryState::Reversed => Some(gettext("Reversed by the bank")),
    };
    let linked = entry.payment.transaction().is_some();
    let mut spoken = vec![title.clone(), subtitle.clone()];
    spoken.extend(amount.map(|amount| money_text(amount, settings)));
    spoken.extend(status.clone());
    if linked {
        spoken.push(linked_text());
    }
    EntryTexts { title, subtitle, amount, status, linked, accessible: spoken.join(", ") }
}

/// Says that an entry is linked to its cash payment.
pub(crate) fn linked_text() -> String {
    gettext("Linked to its payment")
}

// ---------------------------------------------------------------------------
// A position's detail
// ---------------------------------------------------------------------------

/// What a position's detail says, line by line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PositionDetail {
    /// "ISIN IE00B0000007 · WKN A0DEMO · ETFs".
    pub(crate) identifiers: String,
    pub(crate) value: String,
    /// "152,3417 × 119,50 €".
    pub(crate) holding: String,
    /// "Price as of 9 December 2026".
    pub(crate) price_as_of: Option<String>,
    pub(crate) gain: String,
    pub(crate) loss: bool,
    /// "Cost 16.301,71 € · average 107,0094 €".
    pub(crate) cost: String,
    /// "Cost basis from your entries", or why it is unknown.
    pub(crate) cost_source: String,
    /// The mismatch banner's text (D.5).
    pub(crate) mismatch: Option<String>,
    /// "Your bank's average purchase price: … (not used: …)".
    pub(crate) bank_unused: Option<String>,
    /// "Realised +305,50 € (2026: +305,50 €) · Taxes withheld 50,00 €".
    pub(crate) realised: Option<String>,
    pub(crate) realised_loss: bool,
    /// Some sales count after taxes withheld.
    pub(crate) after_taxes: Option<String>,
    pub(crate) dividends: Option<String>,
    /// What else the bank says about the position and the security.
    pub(crate) bank: Vec<DetailTexts>,
}

/// The detail of the security `security_id` in the depot `account_id`;
/// `None` if it has no figures there. `year` is the current one.
pub(crate) fn position_detail(
    database: &Database,
    account_id: u64,
    security_id: u64,
    year: i32,
    settings: Settings,
) -> Option<PositionDetail> {
    let security = database.security(security_id)?;
    let row = position_rows(database, account_id, year).into_iter().find(|row| row.security_id == security_id)?;
    let figures = database.depot_position(account_id, security_id)?.ok();
    let statement = database.position_statement(account_id, security_id);
    let statement_date = statement.map(|snapshot| snapshot.as_of);
    let listed = statement.filter(|snapshot| snapshot.source == SnapshotSource::Bank);
    let listed = listed.and_then(|snapshot| snapshot.positions.iter().find(|p| p.security_id == security_id));
    let depot = database.account(account_id).map(kontofux_core::Account::currency);
    let bank = listed.map(|position| depot_bank_details::position_rows(security, position, depot, settings));
    let bank = bank.unwrap_or_default();

    let mut identifiers = Vec::new();
    if let Some(isin) = &security.isin {
        identifiers.push(format!("ISIN {}", isin.as_str()));
    }
    if let Some(wkn) = &security.wkn {
        identifiers.push(format!("WKN {}", wkn.as_str()));
    }
    identifiers.push(kind_label(security.kind));

    let holding = row.quantity.map(|q| holding_text(&q, row.price.as_ref(), settings)).unwrap_or_default();
    let price_as_of = row.price.and(row.price_date.or(statement_date)).map(|day| {
        // Translators: {day} is a date, e.g. "9 December 2026".
        gettext("Price as of {day}").replace("{day}", &dates::format_long_date(day))
    });
    let (gain, loss) = match &row.gain {
        Some(gain) => (gain_text(gain, settings), gain.amount.is_negative()),
        None => (UNKNOWN.to_string(), false),
    };
    let Some(figures) = figures else {
        return Some(PositionDetail {
            identifiers: identifiers.join(" · "),
            value: UNKNOWN.to_string(),
            holding,
            price_as_of,
            gain,
            loss,
            cost: String::new(),
            cost_source: gettext("The figures of this position can’t be computed."),
            mismatch: None,
            bank_unused: None,
            realised: None,
            realised_loss: false,
            after_taxes: None,
            dividends: None,
            bank,
        });
    };

    let cost = match figures.cost_basis.cost {
        Some(cost) => {
            let cost_text = money_text(cost, settings);
            let average = row.quantity.and_then(|quantity| calc::average_price(cost, quantity));
            match average {
                // Translators: a position's cost basis and its average price,
                // e.g. "Cost 16.301,71 € · average 107,0094 €".
                Some(average) => gettext("Cost {cost} · average {average}")
                    .replace("{cost}", &cost_text)
                    .replace("{average}", &price_text(&average, settings)),
                None => gettext("Cost {cost}").replace("{cost}", &cost_text),
            }
        }
        None => gettext("Cost unknown"),
    };
    let cost_source = match figures.cost_basis.source {
        CostSource::Entries => gettext("Cost basis from your entries"),
        CostSource::Bank => gettext("Cost basis from your bank’s average purchase price"),
        CostSource::Unknown => {
            let unknown = figures.ledger.unknown_cost_quantity().ok().filter(|quantity| quantity.is_positive());
            match (unknown, row.quantity) {
                (Some(value), Some(quantity)) => {
                    let quantity = Quantity { value, ..quantity };
                    // Translators: {quantity} is e.g. "10" or "2.000 €".
                    gettext("Unknown: the cost of {quantity} isn’t known.")
                        .replace("{quantity}", &quantity_text(&quantity, settings))
                }
                _ => gettext("Unknown: neither your entries nor your bank give the cost."),
            }
        }
    };
    let kind = security.quantity_kind;
    let mismatch = figures.quantity_match.and_then(|matched| mismatch_text(matched, kind, settings));
    let bank_unused = figures.cost_basis.bank_unused.map(|bank| {
        let average = row.quantity.and_then(|quantity| calc::average_price(bank, quantity));
        let figure = average.map_or_else(|| money_text(bank, settings), |price| price_text(&price, settings));
        gettext("Your bank’s average purchase price: {price} (not used: your entries explain the whole position)")
            .replace("{price}", &figure)
    });

    let sales = figures.ledger.disposals.iter().filter(|disposal| disposal.sale).count();
    let (realised, realised_loss) = if sales == 0 {
        (None, false)
    } else {
        let total = figures.ledger.realised_gain().ok().flatten();
        let total_text = total.map_or_else(|| UNKNOWN.to_string(), |gain| signed_money_text(gain, settings));
        let this_year = match row.realised_this_year {
            YearGain::NoSales => None,
            YearGain::Known(gain) => Some(signed_money_text(gain, settings)),
            YearGain::Unknown => Some(UNKNOWN.to_string()),
        };
        let mut text = match this_year {
            // Translators: e.g. "Realised +305,50 € (2026: +305,50 €)".
            Some(this_year) => gettext("Realised {total} ({year}: {this_year})")
                .replace("{year}", &year.to_string())
                .replace("{this_year}", &this_year),
            None => gettext("Realised {total}"),
        }
        .replace("{total}", &total_text);
        if let Ok(taxes) = figures.ledger.taxes_withheld() {
            if !taxes.is_zero() {
                text = format!(
                    "{text} · {}",
                    gettext("Taxes withheld {amount}").replace("{amount}", &money_text(taxes, settings))
                );
            }
        }
        (Some(text), total.is_some_and(|gain| gain.is_negative()))
    };
    let after_taxes = figures
        .ledger
        .disposals
        .iter()
        .any(calc::Disposal::proceeds_after_taxes)
        .then(|| gettext("Sales without known taxes count with what was paid out after taxes."));
    let dividends = database
        .depot_dividends(account_id, security_id)
        .ok()
        .flatten()
        .map(|sum| gettext("Dividends received {amount}").replace("{amount}", &money_text(sum, settings)));

    Some(PositionDetail {
        identifiers: identifiers.join(" · "),
        value: row.value.map_or_else(|| UNKNOWN.to_string(), |value| money_text(value, settings)),
        holding,
        price_as_of,
        gain,
        loss,
        cost,
        cost_source,
        mismatch,
        bank_unused,
        realised,
        realised_loss,
        after_taxes,
        dividends,
        bank,
    })
}

/// The mismatch banner's text (D.5), `None` if the quantities match.
pub(crate) fn mismatch_text(matched: QuantityMatch, kind: QuantityKind, settings: Settings) -> Option<String> {
    let quantity = |value: Decimal| quantity_text(&Quantity { kind, value }, settings);
    match matched {
        QuantityMatch::Equal => None,
        QuantityMatch::Fewer { entries, bank, split } => {
            // Translators: {entries} and {bank} are quantities, e.g. "140"
            // and "152,3417", or nominal amounts like "2.000 €".
            let mut text = gettext(
                "Your entries explain {entries} of the {bank} your bank reports. Older purchases, a transfer or a split may be missing.",
            )
            .replace("{entries}", &quantity(entries))
            .replace("{bank}", &quantity(bank));
            if let Some((new, old)) = split {
                // Translators: e.g. "A 1:4 split would explain the difference."
                let hint = gettext("A {old}:{new} split would explain the difference.")
                    .replace("{old}", &old.to_string())
                    .replace("{new}", &new.to_string());
                text = format!("{text} {hint}");
            }
            Some(text)
        }
        QuantityMatch::More { entries, bank } => {
            let surplus = entries.checked_sub(bank).ok()?;
            Some(
                gettext("Your entries hold {surplus} more than your bank reports: a sale or transfer out may be missing.")
                    .replace("{surplus}", &quantity(surplus)),
            )
        }
        QuantityMatch::NotListed { entries } => Some(
            gettext(
                "Your bank no longer lists this position, but your entries still hold {entries}: a sale or transfer out may be missing.",
            )
            .replace("{entries}", &quantity(entries)),
        ),
    }
}

/// The note below a position's figures.
pub(crate) fn tax_note() -> String {
    gettext("Gains before taxes; not a tax statement.")
}

/// The button that shows all of a position's entries, if the detail
/// doesn't list them all.
pub(crate) fn more_entries_text(total: usize) -> Option<String> {
    (total > DETAIL_ENTRIES).then(|| {
        ngettext(
            "Show All {n} Purchase and Sale",
            "Show All {n} Purchases and Sales",
            u32::try_from(total).unwrap_or(u32::MAX),
        )
        .replace("{n}", &total.to_string())
    })
}

#[cfg(test)]
mod tests;
