/* depot_bank_details.rs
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

// What a position's detail and an entry's dialog show of everything the bank
// says about a position, its security or a movement beyond their fields
// (`kontofux_core::extras`), free of GTK so that it can be tested. A row is
// only there for what the bank says. Stored, but not shown: the bank's codes
// for the industry and the place in its depot, and the positions and
// movements that aren't counted.

use crate::i18n::{gettext, ngettext};
use kontofux_core::depot::{Security, SecurityEntry, SnapshotPosition};
use kontofux_core::extras::{keys, ExactAmount, Record};
use kontofux_core::{BankExtras, Currency, Decimal, PriceUnit, Quantity, QuantityKind, SecurityPrice, Settings};

use crate::bank_details::{exact_text, joined, lines, percent, plain_row, row, RATE_PLACES};
use crate::dates::{format_date, format_moment};
use crate::depot_rows::{decimal_text, price_text, quantity_text};
use crate::detail_row::DetailTexts;

/// How many parts of a position are listed.
const MAX_PARTS: usize = 10;

/// The kind of a part of a position that is simply available.
const AVAILABLE_IN_TOTAL: i64 = 13;

/// What the bank says about a `position` of `security` in a depot account
/// of the currency `depot`.
pub(crate) fn position_rows(
    security: &Security,
    position: &SnapshotPosition,
    depot: Option<Currency>,
    settings: Settings,
) -> Vec<DetailTexts> {
    let extras = &position.extras;
    let depot = depot.or(position.value.map(|value| value.currency()));
    let mut rows: Vec<DetailTexts> = interest_row(extras, settings).into_iter().collect();
    rows.extend(value_rows(extras, depot, settings));
    rows.extend(price_row(extras));
    rows.extend(part_rows(extras.records(keys::SUB_BALANCES), settings));
    rows.extend(security_rows(&security.extras, settings));
    rows
}

/// What the bank says about the movement `entry`.
pub fn movement_rows(entry: &SecurityEntry, settings: Settings) -> Vec<DetailTexts> {
    let extras = &entry.extras;
    let reason = extras.get(keys::MOVEMENT_KIND).and_then(|kind| match kind {
        // Translators: why securities moved in an account: a split, an
        // exchange, a subscription right ("Kapitalmaßnahme").
        2 => Some(gettext("Corporate action")),
        3 => Some(gettext("Collateral")),
        4 => Some(gettext("Securities lending")),
        _ => None,
    });
    // Which way it went is in the entry's type.
    let settlement = extras.get(keys::SETTLEMENT).map(|amount| exact_text(amount.abs(), settings));
    [
        row(gettext("Reason"), reason.as_deref()),
        // Translators: the money a purchase or sale of securities moved, as
        // the bank says.
        row(gettext("Amount According to the Bank"), settlement.as_deref()),
        row(gettext("Price According to the Bank"), bank_price(extras, settings).as_deref()),
        interest_row(extras, settings),
        price_row(extras),
        // Translators: the day and time of a purchase or sale of securities.
        row(gettext("Traded On"), extras.get(keys::TRADED_AT).map(format_moment).as_deref()),
        row(gettext("Settled On"), extras.get(keys::SETTLED_AT).map(format_moment).as_deref()),
        row(gettext("Note From the Bank"), extras.text(keys::NOTES)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The accrued interest, and for how many days.
fn interest_row(extras: &BankExtras, settings: Settings) -> Option<DetailTexts> {
    let amounts: Vec<ExactAmount> = amounts(extras.records(keys::ACCRUED_INTEREST));
    let value = joined(amounts.iter().map(|amount| exact_text(*amount, settings)))?;
    let days = extras.get(keys::ACCRUED_DAYS).and_then(|days| u32::try_from(days).ok()).map(|days| {
        // Translators: accrued interest is for {n} days.
        ngettext("For {n} day", "For {n} days", days).replace("{n}", &days.to_string())
    });
    // Translators: the interest a bond earned since its last payment
    // ("Stückzinsen").
    let texts = DetailTexts::new(gettext("Accrued Interest"), &value).with_note(days);
    Some(texts.marked_negative(amounts.iter().any(|amount| amount.value.is_negative())))
}

/// The values the bank gives: in the `depot`'s currency where its own isn't
/// a whole number of cents, in other currencies with the rate it uses.
fn value_rows(extras: &BankExtras, depot: Option<Currency>, settings: Settings) -> Vec<DetailTexts> {
    let rate = extras.get(keys::EXCHANGE_RATE).map(|rate| {
        let value = decimal_text(rate, RATE_PLACES, settings);
        match (extras.get(keys::EXCHANGE_FROM), extras.get(keys::EXCHANGE_TO)) {
            (Some(from), Some(to)) => format!("{value} ({} → {})", from.as_str(), to.as_str()),
            _ => value,
        }
    });
    let (own, foreign): (Vec<ExactAmount>, Vec<ExactAmount>) =
        amounts(extras.records(keys::MARKET_VALUES)).into_iter().partition(|amount| Some(amount.currency) == depot);
    let values = |title: String, amounts: &[ExactAmount]| {
        let value = joined(amounts.iter().map(|amount| exact_text(*amount, settings)))?;
        let texts = DetailTexts::new(title, &value);
        Some(texts.marked_negative(amounts.iter().any(|amount| amount.value.is_negative())))
    };
    // Translators: the value of a position of securities as the bank says,
    // exactly.
    let own = values(gettext("Value According to the Bank"), &own);
    let foreign = match values(gettext("Value in Foreign Currency"), &foreign) {
        Some(texts) => {
            Some(texts.with_note(rate.map(|rate| gettext("Exchange rate: {rate}").replace("{rate}", &rate))))
        }
        None => row(gettext("Exchange Rate"), rate.as_deref()),
    };
    [own, foreign].into_iter().flatten().collect()
}

fn amounts(records: &[Record]) -> Vec<ExactAmount> {
    records.iter().filter_map(|record| record.get(keys::AMOUNT)).collect()
}

/// Where the price is from: the market, and what kind of price it is; with
/// when it was quoted.
fn price_row(extras: &BankExtras) -> Option<DetailTexts> {
    let source = extras.get(keys::PRICE_SOURCE).and_then(|source| match source {
        // Translators: where a security's price is from, followed by the
        // exchange's code, e.g. "Exchange XETR".
        1 => Some(gettext("Exchange")),
        // Translators: a security's price that was computed, not traded.
        2 => Some(gettext("Theoretical value")),
        // Translators: where a security's price is from, followed by the
        // vendor's code.
        3 => Some(gettext("Price vendor")),
        _ => None,
    });
    let market = extras.text(keys::PRICE_MARKET).map(|market| match &source {
        Some(source) => format!("{source} {market}"),
        None => market.to_owned(),
    });
    let indicative = (extras.get(keys::PRICE_KIND) == Some(2)).then(|| gettext("Indicative price"));
    let value = joined(market.or(source).into_iter().chain(indicative));
    let quoted = extras.get(keys::PRICE_QUOTED_AT).map(format_moment);
    // Translators: where the price of a security is from ("Kursquelle").
    let title = gettext("Price Source");
    match (value, quoted) {
        (Some(value), quoted) => Some(DetailTexts::new(title, &value).with_note(quoted)),
        (None, quoted) => row(gettext("Price Quoted On"), quoted.as_deref()),
    }
}

/// The price the bank gives beside the one of the entry.
fn bank_price(extras: &BankExtras, settings: Settings) -> Option<String> {
    let per_unit = |price: ExactAmount| SecurityPrice { value: price.value, unit: PriceUnit::PerUnit(price.currency) };
    let percent = |value: Decimal| SecurityPrice { value, unit: PriceUnit::PercentOfFace };
    let price = extras.get(keys::PRICE).map(per_unit).or_else(|| extras.get(keys::PRICE_PERCENT).map(percent))?;
    Some(price_text(&price, settings))
}

/// The parts of a position: what is blocked and until when, and how and
/// where each is kept.
fn part_rows(parts: &[Record], settings: Settings) -> Vec<DetailTexts> {
    if let [only] = parts {
        if only.get(keys::SUB_BALANCE_KIND) == Some(AVAILABLE_IN_TOTAL) && only.has(keys::AVAILABLE) {
            // All of it: only how it is kept says something.
            let notes = only.text(keys::NOTES).map(str::to_owned);
            // Translators: how and where securities are kept
            // ("Verwahrung").
            let row = plain_row(gettext("Safekeeping"), safekeeping(only).as_deref());
            return match row {
                Some(row) => vec![row.with_note(notes)],
                None => plain_row(gettext("Safekeeping"), notes.as_deref()).into_iter().collect(),
            };
        }
    }
    let mut rows: Vec<DetailTexts> = parts.iter().take(MAX_PARTS).map(|part| part_row(part, settings)).collect();
    if parts.len() > MAX_PARTS {
        let more = u32::try_from(parts.len() - MAX_PARTS).unwrap_or(u32::MAX);
        rows.push(DetailTexts::new(
            "",
            &ngettext("and {n} more", "and {n} more", more).replace("{n}", &more.to_string()),
        ));
    }
    rows
}

fn part_row(part: &Record, settings: Settings) -> DetailTexts {
    let title = match part.get(keys::SUB_BALANCE_KIND) {
        // Translators: a part of the units of a security in an account that
        // can't be sold ("gesperrt").
        Some(1) => gettext("Blocked"),
        Some(2) => gettext("Borrowed"),
        Some(3) => gettext("Received as Collateral"),
        Some(4) => gettext("Given as Collateral"),
        Some(5) => gettext("On Loan"),
        Some(6) => gettext("Held by a Nominee"),
        Some(7) => gettext("Pending Corporate Action"),
        Some(8) => gettext("Pending Delivery"),
        Some(9) => gettext("Pending Receipt"),
        Some(10) => gettext("Out for Registration"),
        Some(11) => gettext("Restricted"),
        Some(12) => gettext("Off-Exchange"),
        // Translators: a part of the units of a security in an account that
        // can be sold.
        Some(13) => gettext("Available"),
        Some(14) => gettext("In Transfer"),
        _ => gettext("Other Part"),
    };
    let quantity = part_quantity(part);
    let value = quantity
        .map(|quantity| quantity_text(&quantity, settings))
        .or_else(|| part.get(keys::FACE_VALUE).map(|value| decimal_text(value, 0, settings)));
    let until = part.get(keys::BLOCKED_UNTIL).map(|day| {
        // Translators: {date} is the last day securities can't be sold.
        gettext("Until {date}").replace("{date}", &format_date(day))
    });
    let notes = part.text(keys::NOTES).map(str::to_owned);
    let note = lines(until.into_iter().chain(safekeeping(part)).chain(notes));
    let negative = quantity.is_some_and(|quantity| quantity.value.is_negative());
    DetailTexts::new(title, &value.unwrap_or_default()).with_note(note).marked_negative(negative)
}

fn part_quantity(part: &Record) -> Option<Quantity> {
    let units = part.get(keys::UNITS).map(|value| Quantity { kind: QuantityKind::Units, value });
    units.or_else(|| {
        let face = part.get(keys::FACE_AMOUNT)?;
        Some(Quantity { kind: QuantityKind::FaceAmount(face.currency), value: face.value })
    })
}

/// "Collective custody · Clearstream Frankfurt · DE".
fn safekeeping(part: &Record) -> Option<String> {
    let custody = part.get(keys::CUSTODY).and_then(|custody| match custody {
        // Translators: how a bank keeps securities
        // ("Girosammelverwahrung").
        1 => Some(gettext("Collective custody")),
        // Translators: how a bank keeps securities, apart from those of its
        // other customers ("Streifbandverwahrung").
        2 => Some(gettext("Individual custody")),
        // Translators: how a bank keeps securities
        // ("Haussammelverwahrung").
        3 => Some(gettext("Collective custody at the bank")),
        // Translators: how a bank keeps securities, abroad, as a claim
        // ("Wertpapierrechnung").
        4 => Some(gettext("Securities account abroad")),
        _ => None,
    });
    let place = [part.text(keys::LOCATION), part.text(keys::COUNTRY)].into_iter().flatten().map(str::to_owned);
    joined(custody.into_iter().chain(place))
}

/// What the bank says about the security itself.
fn security_rows(extras: &BankExtras, settings: Settings) -> Vec<DetailTexts> {
    let contract = extras.get(keys::CONTRACT_KIND).and_then(|kind| match kind {
        // Translators: a kind of option: the right to buy.
        1 => Some(gettext("Call")),
        // Translators: a kind of option: the right to sell.
        2 => Some(gettext("Put")),
        3 => Some(gettext("Future")),
        _ => None,
    });
    let strike = extras.get(keys::STRIKE_PRICE).map(|strike| {
        let text = match extras.get(keys::STRIKE_CURRENCY) {
            Some(currency) => strike_text(strike, currency, settings),
            None => decimal_text(strike, 2, settings),
        };
        // Translators: the price at which an option lets one buy or sell.
        gettext("Strike price {price}").replace("{price}", &text)
    });
    // Translators: the month an option or a future ends, e.g. "Expires
    // 2027-06".
    let expiry = extras.text(keys::CONTRACT_EXPIRY).map(|month| gettext("Expires {month}").replace("{month}", month));
    let symbol = extras.text(keys::CONTRACT_SYMBOL).map(str::to_owned);
    let size = extras.get(keys::CONTRACT_SIZE).map(|size| {
        // Translators: how many units of a security one option is for.
        ngettext("{n} unit per contract", "{n} units per contract", u32::try_from(size).unwrap_or(u32::MAX))
            .replace("{n}", &size.to_string())
    });
    let contract =
        lines([joined([contract, symbol].into_iter().flatten()), strike, expiry, size].into_iter().flatten());
    let underlying = [("ISIN", keys::UNDERLYING_ISIN), ("WKN", keys::UNDERLYING_WKN)]
        .into_iter()
        .filter_map(|(name, key)| Some(format!("{name} {}", extras.text(key)?)));
    [
        // Translators: the day a bond is paid back ("Fälligkeit").
        row(gettext("Maturity"), extras.get(keys::MATURITY).map(format_date).as_deref()),
        row(gettext("Interest Rate"), extras.get(keys::INTEREST_RATE).map(|rate| percent(rate, settings)).as_deref()),
        // Translators: the country of who issued a security, as a code such
        // as "DE".
        row(gettext("Issuer’s Country"), extras.text(keys::ISSUER_COUNTRY)),
        // Translators: the terms of an option or a future.
        row(gettext("Contract"), contract.as_deref()),
        // Translators: the security an option or a future is for
        // ("Basiswert").
        plain_row(gettext("Underlying Security"), joined(underlying).as_deref()),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn strike_text(value: Decimal, currency: Currency, settings: Settings) -> String {
    exact_text(ExactAmount { value, currency }, settings)
}

// Samples for the tests here and the GNOME app's (feature `test-support`),
// which lay out these rows and show them in its views.
#[cfg(any(test, feature = "test-support"))]
pub mod samples {
    use kontofux_core::depot::{EntryKind, EntrySource, EntryState, PaymentLink, SecurityKind};
    use kontofux_core::extras::{ExtrasBuilder, Moment, RecordBuilder, TimeOfDay};
    use kontofux_core::{Date, Settings};

    use super::*;

    const DAY: Date = Date::new(2026, 12, 11).unwrap();

    pub(super) fn decimal(value: &str) -> Decimal {
        value.parse().unwrap()
    }

    fn amount(value: &str, currency: &str) -> ExactAmount {
        ExactAmount { value: decimal(value), currency: Currency::new(currency).unwrap() }
    }

    pub(super) fn record(set: impl FnOnce(&mut RecordBuilder)) -> Record {
        let mut record = Record::builder();
        set(&mut record);
        record.build().unwrap()
    }

    pub(super) fn said(set: impl FnOnce(&mut ExtrasBuilder)) -> BankExtras {
        let mut extras = BankExtras::builder();
        set(&mut extras);
        extras.build()
    }

    fn at_half_past_five(date: Date) -> Moment {
        Moment { date, time: TimeOfDay::new(63_000, None).ok() }
    }

    fn security(extras: BankExtras) -> Security {
        Security {
            id: 1,
            isin: None,
            wkn: None,
            name: "Example Bond".into(),
            currency: None,
            quantity_kind: QuantityKind::Units,
            kind: SecurityKind::Bond,
            kind_source: kontofux_core::depot::KindSource::Guessed,
            bank_type_code: None,
            extras,
        }
    }

    pub(super) fn of_position(extras: BankExtras, security_extras: BankExtras) -> Vec<DetailTexts> {
        let position = SnapshotPosition {
            security_id: 1,
            quantity: Quantity { kind: QuantityKind::Units, value: decimal("10") },
            price: None,
            price_date: None,
            value: None,
            bank_cost_price: None,
            bank_purchase_date: None,
            extras,
        };
        position_rows(&security(security_extras), &position, Some(Currency::EUR), Settings::default())
    }

    pub(super) fn of_movement(extras: BankExtras) -> Vec<DetailTexts> {
        let quantity = Quantity { kind: QuantityKind::Units, value: decimal("10") };
        let entry = SecurityEntry {
            id: 1,
            account_id: 1,
            security_id: 1,
            date: DAY,
            settlement_date: None,
            kind: EntryKind::TransferIn { quantity, cost: None },
            payment: PaymentLink::Open,
            source: EntrySource::Bank { key: [0; 16], occurrence: 0 },
            state: EntryState::Counted,
            note: None,
            extras,
        };
        movement_rows(&entry, Settings::default())
    }

    fn money(value: &str, currency: &str) -> Record {
        record(|record| _ = record.put(keys::AMOUNT, amount(value, currency)))
    }

    pub(super) fn blocked() -> Record {
        record(|part| {
            part.put(keys::SUB_BALANCE_KIND, 1)
                .put(keys::UNITS, decimal("5"))
                .put(keys::BLOCKED_UNTIL, DAY)
                .put(keys::CUSTODY, 1)
                .text(keys::LOCATION, "Clearstream Frankfurt")
                .text(keys::COUNTRY, "DE")
                .text(keys::DEPOT_KEY, "DK-0002")
                .text(keys::NOTES, "Verpfaendet fuer Darlehen");
        })
    }

    pub(super) fn available(units: &str) -> Record {
        record(|part| {
            part.put(keys::SUB_BALANCE_KIND, 13)
                .mark(keys::AVAILABLE, true)
                .put(keys::UNITS, decimal(units))
                .put(keys::CUSTODY, 4)
                .text(keys::COUNTRY, "LU");
        })
    }

    pub(super) fn bond() -> BankExtras {
        said(|extras| {
            extras
                .put(keys::ACCRUED_DAYS, 117)
                .records(keys::ACCRUED_INTEREST, vec![money("68.12", "EUR"), money("72.2", "USD")])
                .records(keys::MARKET_VALUES, vec![money("5372.875", "USD"), money("5063.875", "EUR")])
                .put(keys::EXCHANGE_RATE, decimal("0.94248"))
                .put(keys::EXCHANGE_FROM, Currency::new("USD").ok())
                .put(keys::EXCHANGE_TO, Currency::EUR)
                .put(keys::PRICE_KIND, 2)
                .put(keys::PRICE_SOURCE, 1)
                .text(keys::PRICE_MARKET, "XETR")
                .put(keys::PRICE_QUOTED_AT, at_half_past_five(DAY))
                .records(keys::SUB_BALANCES, vec![available("20.5"), blocked()]);
        })
    }

    pub(super) fn terms() -> BankExtras {
        said(|extras| {
            extras
                .put(keys::MATURITY, Date::new(2031, 3, 1))
                .put(keys::INTEREST_RATE, decimal("4.25"))
                .text(keys::ISSUER_COUNTRY, "DE")
                .text(keys::INDUSTRY, "00024")
                .put(keys::CONTRACT_KIND, 2)
                .text(keys::CONTRACT_SYMBOL, "BTX")
                .put(keys::STRIKE_PRICE, decimal("17.5"))
                .put(keys::STRIKE_CURRENCY, Currency::EUR)
                .text(keys::CONTRACT_EXPIRY, "2027-06")
                .put(keys::CONTRACT_SIZE, 100)
                .text(keys::UNDERLYING_ISIN, "DE0005140008")
                .text(keys::UNDERLYING_WKN, "514000");
        })
    }

    pub(super) fn movement() -> BankExtras {
        said(|extras| {
            extras
                .put(keys::MOVEMENT_KIND, 2)
                .put(keys::SETTLEMENT, amount("-1060", "USD"))
                .put(keys::PRICE_PERCENT, decimal("98.5"))
                .put(keys::ACCRUED_DAYS, 1)
                .records(keys::ACCRUED_INTEREST, vec![money("-0.4", "EUR")])
                .put(keys::PRICE_QUOTED_AT, Moment { date: DAY, time: None })
                .put(keys::TRADED_AT, at_half_past_five(DAY))
                .put(keys::SETTLED_AT, at_half_past_five(DAY))
                .text(keys::NOTES, "Kauf ueber XETRA\nOrdernummer 4711");
        })
    }

    /// Rows for everything a bank may say, their titles translated.
    pub fn everything(translate: &dyn Fn(&str) -> String) -> Vec<DetailTexts> {
        let rows = of_position(bond(), terms()).into_iter().chain(of_movement(movement()));
        let rows = rows.chain(of_position(said(|e| _ = e.records(keys::SUB_BALANCES, vec![available("1")])), terms()));
        rows.map(|row| DetailTexts { title: translate(&row.title), ..row }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::samples::*;
    use super::*;

    /// "title: value (note)" of each row, "-" before a negative one.
    fn shown(rows: Vec<DetailTexts>) -> Vec<String> {
        let text = |row: DetailTexts| {
            let note = row.note.map(|note| format!(" ({note})")).unwrap_or_default();
            let negative = if row.negative { "red " } else { "" };
            format!("{negative}{}: {}{note}", row.title, row.value.text)
        };
        rows.into_iter().map(text).collect()
    }

    #[test]
    fn a_position_shows_what_the_bank_says() {
        assert_eq!(
            shown(of_position(bond(), BankExtras::default())),
            [
                "Accrued Interest: 68,12 € · 72,20 $ (For 117 days)",
                "Value According to the Bank: 5.063,875 €",
                "Value in Foreign Currency: 5.372,875 $ (Exchange rate: 0,94248 (USD → EUR))",
                "Price Source: Exchange XETR · Indicative price (2026-12-11 17:30)",
                "Available: 20,5 (Securities account abroad · LU)",
                "Blocked: 5 (Until 2026-12-11\nCollective custody · Clearstream Frankfurt · DE\nVerpfaendet fuer Darlehen)",
            ]
        );
    }

    #[test]
    fn the_terms_of_a_security_are_shown() {
        assert_eq!(
            shown(of_position(BankExtras::default(), terms())),
            [
                "Maturity: 2031-03-01",
                "Interest Rate: 4,25 %",
                "Issuer’s Country: DE",
                "Contract: Put · BTX\nStrike price 17,50 €\nExpires 2027-06\n100 units per contract",
                "Underlying Security: ISIN DE0005140008 · WKN 514000",
            ],
            "not the bank's code for the industry"
        );
    }

    #[test]
    fn a_movement_shows_what_its_fields_dont_say() {
        assert_eq!(
            shown(of_movement(movement())),
            [
                "Reason: Corporate action",
                "Amount According to the Bank: 1.060,00 $",
                "Price According to the Bank: 98,50 %",
                "red Accrued Interest: -0,40 € (For 1 day)",
                "Price Quoted On: 2026-12-11",
                "Traded On: 2026-12-11 17:30",
                "Settled On: 2026-12-11 17:30",
                "Note From the Bank: Kauf ueber XETRA\nOrdernummer 4711",
            ]
        );
    }

    #[test]
    fn nothing_is_shown_where_the_bank_says_nothing_more() {
        assert!(of_position(BankExtras::default(), BankExtras::default()).is_empty());
        assert!(of_movement(BankExtras::default()).is_empty());
        let trade = said(|extras| _ = extras.put(keys::MOVEMENT_KIND, 1));
        assert!(of_movement(trade).is_empty(), "the entry says that it is one");
    }

    #[test]
    fn a_position_that_is_all_available_shows_only_how_it_is_kept() {
        let one =
            |part| shown(of_position(said(|e| _ = e.records(keys::SUB_BALANCES, vec![part])), BankExtras::default()));
        assert_eq!(one(available("10")), ["Safekeeping: Securities account abroad · LU"]);
        let plain = record(|part| _ = part.put(keys::SUB_BALANCE_KIND, 13).mark(keys::AVAILABLE, true));
        assert!(one(plain).is_empty());
        assert_eq!(one(blocked()).len(), 1, "a blocked one says how much");
    }

    #[test]
    fn many_parts_are_not_all_listed_and_unknown_codes_have_a_name() {
        let parts =
            vec![record(|part| _ = part.put(keys::SUB_BALANCE_KIND, 99).put(keys::FACE_VALUE, decimal("-2"))); 12];
        let rows = shown(of_position(said(|e| _ = e.records(keys::SUB_BALANCES, parts)), BankExtras::default()));
        assert_eq!((rows.len(), &*rows[0], &*rows[10]), (11, "Other Part: -2", ": and 2 more"));
    }
}
