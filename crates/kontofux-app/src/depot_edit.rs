/* depot_edit.rs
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

// What editing a securities account decides, free of GTK so that it can be
// tested: the entry dialog's rows, locks, computed settlement and
// validation; the "+" menu of the Holdings tab; the actions of a
// position's mismatch banner and the duplicate hint; the security type
// choice; the Add Security and Update Prices forms; and the messages for
// refused changes. `crate::depot_dialogs` puts them on screen.
//
// Every number is read exactly (`NumberFormat::parse_decimal` and
// `parse_amount`) and never rounded silently; the settlement computed from
// quantity and price is rounded half away from zero to the cent, which the
// user sees and can override.

use gettextrs::gettext;
use kontofux_core::depot::calc::{self, QuantityMatch};
use kontofux_core::depot::{
    guess_kind, DepotError, EntryDraft, EntryKind, EntrySource, EntryState, IdentityLocks, KindSource, PaymentLink,
    Security, SecurityDraft, SecurityEntry, SecurityKind, TakenBy, Trade,
};
use kontofux_core::{
    AccountServices, Availability, Currency, Database, Date, Decimal, Isin, Money, NumberFormat, ParseDecimalError,
    PriceUnit, Quantity, QuantityKind, SecurityPrice, Settings, Wkn,
};

use crate::depot_rows::{self, decimal_text, KINDS};
use kontofux_app::amount_entry::{amount_error_message, parse_amount_text, parse_currency, strip_currency_symbol};
use kontofux_app::dates;
use kontofux_app::i18n;

// ---------------------------------------------------------------------------
// Kinds of entries
// ---------------------------------------------------------------------------

/// What an entry does, as the entry dialog offers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum EntryChoice {
    Buy,
    Sell,
    TransferIn,
    TransferOut,
    Split,
}

/// Every choice, in the order the dialog lists them.
pub(crate) const ENTRY_CHOICES: [EntryChoice; 5] =
    [EntryChoice::Buy, EntryChoice::Sell, EntryChoice::TransferIn, EntryChoice::TransferOut, EntryChoice::Split];

impl EntryChoice {
    pub(crate) fn of(kind: &EntryKind) -> EntryChoice {
        match kind {
            EntryKind::Buy(_) => EntryChoice::Buy,
            EntryKind::Sell(_) => EntryChoice::Sell,
            EntryKind::TransferIn { .. } => EntryChoice::TransferIn,
            EntryKind::TransferOut { .. } => EntryChoice::TransferOut,
            EntryKind::Split { .. } => EntryChoice::Split,
        }
    }

    pub(crate) fn index(self) -> u32 {
        ENTRY_CHOICES.iter().position(|choice| *choice == self).unwrap_or(0) as u32
    }

    pub(crate) fn from_index(index: u32) -> EntryChoice {
        ENTRY_CHOICES.get(index as usize).copied().unwrap_or(EntryChoice::Buy)
    }

    /// The name in action targets ("holdings.add-entry::buy").
    pub(crate) fn name(self) -> &'static str {
        match self {
            EntryChoice::Buy => "buy",
            EntryChoice::Sell => "sell",
            EntryChoice::TransferIn => "transfer-in",
            EntryChoice::TransferOut => "transfer-out",
            EntryChoice::Split => "split",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<EntryChoice> {
        ENTRY_CHOICES.iter().copied().find(|choice| choice.name() == name)
    }

    /// Its name in the dialog's Type row ("Purchase").
    pub(crate) fn label(self) -> String {
        match self {
            EntryChoice::Buy => gettext("Purchase"),
            EntryChoice::Sell => gettext("Sale"),
            EntryChoice::TransferIn => gettext("Transfer In"),
            EntryChoice::TransferOut => gettext("Transfer Out"),
            EntryChoice::Split => gettext("Split"),
        }
    }

    /// The menu item that adds one ("Add Purchase…").
    pub(crate) fn add_label(self) -> String {
        match self {
            EntryChoice::Buy => gettext("Add _Purchase…"),
            EntryChoice::Sell => gettext("Add _Sale…"),
            EntryChoice::TransferIn => gettext("Add Transfer _In…"),
            EntryChoice::TransferOut => gettext("Add Transfer _Out…"),
            EntryChoice::Split => gettext("Add Sp_lit…"),
        }
    }
}

/// The entry dialog's title.
pub(crate) fn entry_dialog_title(choice: EntryChoice, editing: bool) -> String {
    match (choice, editing) {
        (EntryChoice::Buy, false) => gettext("Add Purchase"),
        (EntryChoice::Sell, false) => gettext("Add Sale"),
        (EntryChoice::TransferIn, false) => gettext("Add Transfer In"),
        (EntryChoice::TransferOut, false) => gettext("Add Transfer Out"),
        (EntryChoice::Split, false) => gettext("Add Split"),
        (EntryChoice::Buy, true) => gettext("Edit Purchase"),
        (EntryChoice::Sell, true) => gettext("Edit Sale"),
        (EntryChoice::TransferIn, true) => gettext("Edit Transfer In"),
        (EntryChoice::TransferOut, true) => gettext("Edit Transfer Out"),
        (EntryChoice::Split, true) => gettext("Edit Split"),
    }
}

/// The rows the entry dialog shows for a choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EntryRows {
    pub(crate) quantity: bool,
    pub(crate) price: bool,
    pub(crate) fees: bool,
    pub(crate) taxes: bool,
    /// The amount paid or received.
    pub(crate) settlement: bool,
    /// The original cost of what was transferred in.
    pub(crate) cost: bool,
    pub(crate) split: bool,
}

pub(crate) fn entry_rows(choice: EntryChoice) -> EntryRows {
    let none = EntryRows {
        quantity: false,
        price: false,
        fees: false,
        taxes: false,
        settlement: false,
        cost: false,
        split: false,
    };
    match choice {
        EntryChoice::Buy => EntryRows { quantity: true, price: true, fees: true, settlement: true, ..none },
        EntryChoice::Sell => {
            EntryRows { quantity: true, price: true, fees: true, taxes: true, settlement: true, ..none }
        }
        EntryChoice::TransferIn => EntryRows { quantity: true, cost: true, ..none },
        EntryChoice::TransferOut => EntryRows { quantity: true, ..none },
        EntryChoice::Split => EntryRows { split: true, ..none },
    }
}

/// The title of the settlement row: what was paid for a purchase,
/// received for a sale.
pub(crate) fn settlement_title(choice: EntryChoice) -> String {
    match choice {
        EntryChoice::Sell => gettext("Amount Received"),
        _ => gettext("Amount Paid"),
    }
}

// ---------------------------------------------------------------------------
// What of a bank entry is locked
// ---------------------------------------------------------------------------

/// The parts of an entry the user can't change (D.6): of a bank entry its
/// security, kind, dates and quantity (a split's ratio), and the
/// settlement if the bank reported one. A manual entry has none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Locks {
    pub(crate) security: bool,
    pub(crate) kind: bool,
    pub(crate) dates: bool,
    pub(crate) quantity: bool,
    pub(crate) settlement: bool,
}

pub(crate) fn locks(entry: Option<&SecurityEntry>) -> Locks {
    let Some(entry) = entry.filter(|entry| matches!(entry.source, EntrySource::Bank { .. })) else {
        return Locks::default();
    };
    let settlement = match &entry.kind {
        EntryKind::Buy(trade) | EntryKind::Sell(trade) => trade.settlement.is_some(),
        _ => false,
    };
    Locks { security: true, kind: true, dates: true, quantity: true, settlement }
}

/// The note that explains the locks, `None` without any.
pub(crate) fn lock_note(locks: Locks) -> Option<String> {
    if !locks.kind {
        return None;
    }
    Some(if locks.settlement {
        gettext("From your bank: its security, type, dates, quantity and amount can’t be changed.")
    } else {
        gettext("From your bank: its security, type, dates and quantity can’t be changed.")
    })
}

/// What the entry dialog offers besides its form: for a bank entry the
/// switch whether it counts (a reversed one stays as it is), for a manual
/// one to delete it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryExtra {
    None,
    /// "Count This Entry", on while it counts; saved with the form.
    Count {
        counted: bool,
    },
    /// The bank reversed it: it doesn't count, and that can't change.
    Reversed,
    /// "Delete Entry".
    Delete,
}

pub(crate) fn entry_extra(entry: Option<&SecurityEntry>) -> EntryExtra {
    match entry {
        None => EntryExtra::None,
        Some(entry) if entry.source == EntrySource::Manual => EntryExtra::Delete,
        Some(entry) => match entry.state {
            EntryState::Counted => EntryExtra::Count { counted: true },
            EntryState::Excluded => EntryExtra::Count { counted: false },
            EntryState::Reversed => EntryExtra::Reversed,
        },
    }
}

/// Whether saving the entry also changes whether it counts: `Some` with
/// the new choice where the "Count This Entry" switch (`count_switch`)
/// differs from what the entry had.
pub(crate) fn counted_change(extra: EntryExtra, count_switch: bool) -> Option<bool> {
    match extra {
        EntryExtra::Count { counted } if counted != count_switch => Some(count_switch),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// The entry form
// ---------------------------------------------------------------------------

/// The texts of the entry dialog's rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct EntryForm {
    pub(crate) security_id: Option<u64>,
    pub(crate) date: String,
    pub(crate) settlement_date: String,
    pub(crate) quantity: String,
    pub(crate) price: String,
    pub(crate) fees: String,
    pub(crate) taxes: String,
    /// The amount paid or received; empty: the computed one.
    pub(crate) settlement: String,
    pub(crate) cost: String,
    pub(crate) split_old: String,
    pub(crate) split_new: String,
    pub(crate) note: String,
}

/// What the form is read in: the depot's currency, the security's kind of
/// quantity, the unit its prices are in, the number format and today.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EntryContext {
    pub(crate) currency: Currency,
    pub(crate) quantity_kind: QuantityKind,
    pub(crate) price_unit: PriceUnit,
    pub(crate) format: NumberFormat,
    pub(crate) today: Date,
}

impl EntryContext {
    /// For a security held as `quantity_kind` in a depot in `currency`;
    /// prices per unit are in `price_currency` (an existing entry's), else
    /// the depot's.
    pub(crate) fn new(
        currency: Currency,
        quantity_kind: QuantityKind,
        price_currency: Option<Currency>,
        format: NumberFormat,
        today: Date,
    ) -> EntryContext {
        let price_unit = match quantity_kind {
            QuantityKind::Units => PriceUnit::PerUnit(price_currency.unwrap_or(currency)),
            QuantityKind::FaceAmount(_) => PriceUnit::PercentOfFace,
        };
        EntryContext { currency, quantity_kind, price_unit, format, today }
    }

    /// The decimals a quantity usually has: none for units, the minor unit
    /// for a nominal amount.
    fn quantity_places(&self) -> u32 {
        match self.quantity_kind {
            QuantityKind::Units => 0,
            QuantityKind::FaceAmount(currency) => currency.exponent(),
        }
    }

    fn price_places(&self) -> u32 {
        match self.price_unit {
            PriceUnit::PerUnit(currency) => currency.exponent(),
            PriceUnit::PercentOfFace => 2,
        }
    }
}

/// The unit shown after the quantity: nothing for units, the currency's
/// symbol for a nominal amount.
pub(crate) fn quantity_unit(kind: QuantityKind) -> String {
    match kind {
        QuantityKind::Units => String::new(),
        QuantityKind::FaceAmount(currency) => i18n::currency_symbol(currency.as_str()),
    }
}

/// The unit shown after a price: "€" or "%".
pub(crate) fn price_unit_text(unit: PriceUnit) -> String {
    match unit {
        PriceUnit::PerUnit(currency) => i18n::currency_symbol(currency.as_str()),
        PriceUnit::PercentOfFace => "%".to_string(),
    }
}

/// The title of the price row: per unit, or in percent of the nominal
/// amount.
pub(crate) fn price_title(kind: QuantityKind) -> String {
    match kind {
        QuantityKind::Units => gettext("Price per Unit"),
        QuantityKind::FaceAmount(_) => gettext("Price in Percent"),
    }
}

/// A price as typed back into its row (without unit).
pub(crate) fn price_input(price: &SecurityPrice, settings: Settings) -> String {
    let places = match price.unit {
        PriceUnit::PerUnit(currency) => u8::try_from(currency.exponent()).unwrap_or(2),
        PriceUnit::PercentOfFace => 2,
    };
    decimal_text(price.value, places, settings)
}

/// A blank form for a new entry of `security` (if chosen) on `today`.
pub(crate) fn blank_form(security_id: Option<u64>, today: Date) -> EntryForm {
    EntryForm { security_id, date: dates::format_date(today), ..EntryForm::default() }
}

/// What a new entry starts with, besides its kind and security: from a
/// mismatch action (D.5), the bank's average price or a transaction
/// recorded as a purchase or sale.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct EntryPrefill {
    pub(crate) date: Option<Date>,
    pub(crate) settlement_date: Option<Date>,
    pub(crate) quantity: Option<Decimal>,
    pub(crate) cost: Option<Money>,
    pub(crate) split: Option<(u32, u32)>,
    pub(crate) note: Option<String>,
    /// The amount paid or received.
    pub(crate) settlement: Option<Money>,
    /// Its payment.
    pub(crate) payment: PaymentLink,
}

/// A form for a new entry of `security`, filled with `prefill`.
pub(crate) fn prefilled_form(
    security_id: Option<u64>,
    prefill: &EntryPrefill,
    today: Date,
    settings: Settings,
) -> EntryForm {
    let format = settings.number_format();
    let mut form = blank_form(security_id, today);
    if let Some(date) = prefill.date {
        form.date = dates::format_date(date);
    }
    form.settlement_date = prefill.settlement_date.map(dates::format_date).unwrap_or_default();
    form.quantity = prefill.quantity.map(|value| decimal_text(value, 0, settings)).unwrap_or_default();
    form.cost = prefill.cost.map(|cost| format.format_amount(cost)).unwrap_or_default();
    form.settlement = prefill.settlement.map(|settlement| format.format_amount(settlement)).unwrap_or_default();
    if let Some((new, old)) = prefill.split {
        form.split_old = old.to_string();
        form.split_new = new.to_string();
    }
    form.note = prefill.note.clone().unwrap_or_default();
    form
}

/// The form of the existing `entry`, read in `context`. The settlement is
/// left empty while it is what the entry's quantity, price, fees and taxes
/// compute to, so that it follows changes of them.
pub(crate) fn form_of(entry: &SecurityEntry, context: &EntryContext, settings: Settings) -> EntryForm {
    let format = context.format;
    let amount = |amount: Option<Money>| amount.map(|amount| format.format_amount(amount)).unwrap_or_default();
    let mut form = EntryForm {
        security_id: Some(entry.security_id),
        date: dates::format_date(entry.date),
        settlement_date: entry.settlement_date.map(dates::format_date).unwrap_or_default(),
        note: entry.note.clone().unwrap_or_default(),
        ..EntryForm::default()
    };
    if let Some(quantity) = entry.kind.quantity() {
        form.quantity = decimal_text(quantity.value, 0, settings);
    }
    match &entry.kind {
        EntryKind::Buy(trade) | EntryKind::Sell(trade) => {
            let sale = matches!(entry.kind, EntryKind::Sell(_));
            form.price = trade.price.map(|price| price_input(&price, settings)).unwrap_or_default();
            form.fees = amount(trade.fees);
            form.taxes = amount(trade.taxes);
            let computed = trade.price.and_then(|price| {
                calc::trade_settlement(sale, &trade.quantity, &price, trade.fees, trade.taxes, context.currency)
                    .ok()
                    .flatten()
            });
            let locked = locks(Some(entry)).settlement;
            if locked || trade.settlement != computed {
                form.settlement = amount(trade.settlement);
            }
        }
        EntryKind::TransferIn { cost, .. } => form.cost = amount(*cost),
        EntryKind::TransferOut { .. } => {}
        EntryKind::Split { new, old } => {
            form.split_old = old.to_string();
            form.split_new = new.to_string();
        }
    }
    form
}

/// A row of the entry dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryField {
    Security,
    Date,
    SettlementDate,
    Quantity,
    Price,
    Fees,
    Taxes,
    Settlement,
    Cost,
    Split,
    Note,
}

/// Why the form can't be saved, and the row to fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FieldError<F> {
    pub(crate) field: F,
    pub(crate) message: String,
}

fn field_error<F>(field: F, message: String) -> FieldError<F> {
    FieldError { field, message }
}

/// The message for a number that didn't parse; `field` names it
/// ("Quantity"), `example` is how one is written.
pub(crate) fn decimal_error_message(error: ParseDecimalError, field: &str, example: &str) -> String {
    match error {
        ParseDecimalError::Empty | ParseDecimalError::Invalid => {
            // Translators: {field} is e.g. "Quantity", {example} a number
            // like "1,5".
            gettext("{field}: enter a number like {example}.")
        }
        ParseDecimalError::MisplacedSeparator => {
            gettext("{field}: the separators don’t fit together. Write it like {example}.")
        }
        ParseDecimalError::Ambiguous => gettext(
            "{field}: this could be read as a thousands separator. Write the number like {example}, without zeros at its end.",
        ),
        ParseDecimalError::TooManyDecimals => gettext("{field}: use at most 18 decimal places."),
        ParseDecimalError::OutOfRange => gettext("{field}: this number is too large."),
    }
    .replace("{field}", field)
    .replace("{example}", example)
}

/// An example number with decimals in `format` ("1,5").
fn decimal_example(format: NumberFormat) -> String {
    format.format_fixed(15, 1)
}

/// The settlement the form's quantity, price, fees and taxes compute to
/// (purchases and sales), if they are given and valid.
pub(crate) fn computed_settlement(choice: EntryChoice, form: &EntryForm, context: &EntryContext) -> Option<Money> {
    let sale = match choice {
        EntryChoice::Buy => false,
        EntryChoice::Sell => true,
        _ => return None,
    };
    let quantity = read_quantity(&form.quantity, context).ok()?;
    let price = read_price(&form.price, context).ok()??;
    let fees = read_amount(&form.fees, context).ok()?;
    let taxes = if sale { read_amount(&form.taxes, context).ok()? } else { None };
    calc::trade_settlement(sale, &quantity, &price, fees, taxes, context.currency).ok().flatten()
}

/// The computed settlement as the dialog shows it next to the row
/// ("Computed: 151,50 €").
pub(crate) fn computed_text(computed: Option<Money>, settings: Settings) -> String {
    match computed {
        // Translators: the amount computed from quantity, price, fees and
        // taxes, e.g. "Computed: 151,50 €".
        Some(amount) => gettext("Computed: {amount}").replace("{amount}", &depot_rows::money_text(amount, settings)),
        None => String::new(),
    }
}

fn read_quantity(text: &str, context: &EntryContext) -> Result<Quantity, Option<ParseDecimalError>> {
    let text = match context.quantity_kind {
        QuantityKind::Units => text.to_string(),
        QuantityKind::FaceAmount(currency) => strip_currency_symbol(text, currency),
    };
    let value = context.format.parse_decimal(&text, context.quantity_places()).map_err(Some)?;
    if !value.is_positive() {
        return Err(None);
    }
    Ok(Quantity { kind: context.quantity_kind, value })
}

/// The price, `None` if left empty.
fn read_price(text: &str, context: &EntryContext) -> Result<Option<SecurityPrice>, Option<ParseDecimalError>> {
    let text = match context.price_unit {
        PriceUnit::PerUnit(currency) => strip_currency_symbol(text, currency),
        PriceUnit::PercentOfFace => text.trim().trim_end_matches('%').to_string(),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    let value = context.format.parse_decimal(&text, context.price_places()).map_err(Some)?;
    if value.is_negative() {
        return Err(None);
    }
    Ok(Some(SecurityPrice { value, unit: context.price_unit }))
}

/// An amount in the depot's currency, `None` if left empty.
fn read_amount(text: &str, context: &EntryContext) -> Result<Option<Money>, kontofux_core::ParseMoneyError> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    parse_amount_text(context.format, text, context.currency).map(Some)
}

/// A whole number of units of a split's ratio.
fn read_ratio(text: &str) -> Option<u32> {
    text.trim().parse::<u32>().ok().filter(|value| *value > 0)
}

/// The entry the form describes as `choice`, paid by `payment`. Of
/// `original` (the entry edited) what [`locks`] locks is kept as it is,
/// whatever the form says; a split has no payment.
pub(crate) fn entry_draft(
    choice: EntryChoice,
    form: &EntryForm,
    context: &EntryContext,
    original: Option<&SecurityEntry>,
    payment: PaymentLink,
) -> Result<EntryDraft, FieldError<EntryField>> {
    let locked = locks(original);
    let choice = match original.filter(|_| locked.kind) {
        Some(original) => EntryChoice::of(&original.kind),
        None => choice,
    };
    let today = context.today;
    let format = context.format;
    let currency = context.currency;

    let security_id = match (locked.security, original) {
        (true, Some(original)) => original.security_id,
        _ => form.security_id.ok_or_else(|| field_error(EntryField::Security, gettext("Choose a security.")))?,
    };
    let (date, settlement_date) = match (locked.dates, original) {
        (true, Some(original)) => (original.date, original.settlement_date),
        _ => read_dates(form, today)?,
    };

    let amount = |text: &str, row: AmountRow| match read_amount(text, context) {
        Ok(Some(amount)) if amount.is_negative() => match row.below_zero() {
            Some(message) => Err(field_error(row.field(), message)),
            None => Ok(Some(amount)),
        },
        Ok(amount) => Ok(amount),
        Err(error) => {
            Err(field_error(row.field(), amount_error_message(error, &row.not_an_amount(), format, currency)))
        }
    };
    let quantity = || -> Result<Quantity, FieldError<EntryField>> {
        if let Some(quantity) = original.filter(|_| locked.quantity).and_then(|entry| entry.kind.quantity()) {
            return Ok(*quantity);
        }
        let label = gettext("Quantity");
        read_quantity(&form.quantity, context).map_err(|error| {
            let message = match error {
                Some(error) => decimal_error_message(error, &label, &decimal_example(format)),
                None => gettext("The quantity must be above zero."),
            };
            field_error(EntryField::Quantity, message)
        })
    };

    let kind = match choice {
        EntryChoice::Buy | EntryChoice::Sell => {
            let sale = choice == EntryChoice::Sell;
            let quantity = quantity()?;
            let price = read_price(&form.price, context).map_err(|error| {
                let label = gettext("Price");
                let message = match error {
                    Some(error) => decimal_error_message(error, &label, &decimal_example(format)),
                    None => gettext("The price can’t be below zero."),
                };
                field_error(EntryField::Price, message)
            })?;
            let fees = amount(&form.fees, AmountRow::Fees)?;
            let taxes = if sale { amount(&form.taxes, AmountRow::Taxes)? } else { None };
            let original_trade = original.and_then(|entry| match &entry.kind {
                EntryKind::Buy(trade) | EntryKind::Sell(trade) => Some(trade),
                _ => None,
            });
            let settlement = match original_trade.filter(|_| locked.settlement) {
                Some(trade) => trade.settlement,
                None => {
                    let row = if sale { AmountRow::Received } else { AmountRow::Paid };
                    match amount(&form.settlement, row)? {
                        Some(settlement) => Some(settlement),
                        None => {
                            let computed = price.and_then(|price| {
                                calc::trade_settlement(sale, &quantity, &price, fees, taxes, currency).ok().flatten()
                            });
                            if computed.is_some_and(|computed| computed.is_negative()) {
                                return Err(field_error(
                                    EntryField::Settlement,
                                    gettext("The fees and taxes are more than the sale brought in. Enter the amount received."),
                                ));
                            }
                            computed
                        }
                    }
                }
            };
            let trade = Trade { quantity, price, settlement, fees, taxes };
            if sale {
                EntryKind::Sell(trade)
            } else {
                EntryKind::Buy(trade)
            }
        }
        EntryChoice::TransferIn => {
            let quantity = quantity()?;
            let cost = amount(&form.cost, AmountRow::Cost)?;
            EntryKind::TransferIn { quantity, cost }
        }
        EntryChoice::TransferOut => EntryKind::TransferOut { quantity: quantity()? },
        EntryChoice::Split => match (locked.quantity, original.map(|entry| &entry.kind)) {
            (true, Some(kind @ EntryKind::Split { .. })) => kind.clone(),
            _ => {
                if context.quantity_kind != QuantityKind::Units {
                    return Err(field_error(EntryField::Split, gettext("Only securities held in units can be split.")));
                }
                let (Some(old), Some(new)) = (read_ratio(&form.split_old), read_ratio(&form.split_new)) else {
                    return Err(field_error(
                        EntryField::Split,
                        gettext("Enter the units before and after the split as whole numbers above zero, for example 1 and 4."),
                    ));
                };
                if old == new {
                    return Err(field_error(EntryField::Split, gettext("A split changes the number of units.")));
                }
                EntryKind::Split { new, old }
            }
        },
    };
    let note = Some(form.note.trim().to_string()).filter(|note| !note.is_empty());
    let payment = match kind {
        EntryKind::Split { .. } => PaymentLink::Open,
        _ => payment,
    };
    Ok(EntryDraft { security_id, date, settlement_date, kind, payment, note })
}

/// A row of the entry dialog that takes an amount of money.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AmountRow {
    Fees,
    Taxes,
    /// What a purchase cost on the account that paid.
    Paid,
    /// What a sale brought in.
    Received,
    /// A transfer in's original cost.
    Cost,
}

impl AmountRow {
    fn field(self) -> EntryField {
        match self {
            AmountRow::Fees => EntryField::Fees,
            AmountRow::Taxes => EntryField::Taxes,
            AmountRow::Paid | AmountRow::Received => EntryField::Settlement,
            AmountRow::Cost => EntryField::Cost,
        }
    }

    /// Why the row's text isn't an amount, `{example}` for how one is
    /// written: one sentence per row (no row name in a sentence frame,
    /// which doesn't translate).
    fn not_an_amount(self) -> String {
        match self {
            AmountRow::Fees => gettext("Enter the fees like {example}."),
            AmountRow::Taxes => gettext("Enter the taxes withheld like {example}."),
            AmountRow::Paid => gettext("Enter the amount paid like {example}."),
            AmountRow::Received => gettext("Enter the amount received like {example}."),
            AmountRow::Cost => gettext("Enter the original cost like {example}."),
        }
    }

    /// Why an amount below zero is refused; `None` where one is fine
    /// (taxes refunded).
    fn below_zero(self) -> Option<String> {
        match self {
            AmountRow::Fees => Some(gettext("The fees can’t be below zero.")),
            AmountRow::Taxes => None,
            AmountRow::Paid => Some(gettext("The amount paid can’t be below zero.")),
            AmountRow::Received => Some(gettext("The amount received can’t be below zero.")),
            AmountRow::Cost => Some(gettext("The original cost can’t be below zero.")),
        }
    }
}

fn read_dates(form: &EntryForm, today: Date) -> Result<(Date, Option<Date>), FieldError<EntryField>> {
    let date = dates::parse_entry(&form.date, today).map_err(|error| {
        let too_late = gettext("The trade date can’t be in the future.");
        field_error(EntryField::Date, dates::entry_error_message(error, &gettext("Trade date"), &too_late, today))
    })?;
    let settlement_date = if form.settlement_date.trim().is_empty() {
        None
    } else {
        let latest = dates::latest_booking_date(today);
        let settled = dates::parse_entry(&form.settlement_date, latest).map_err(|error| {
            let too_late = gettext("The settlement date is too far in the future.");
            field_error(
                EntryField::SettlementDate,
                dates::entry_error_message(error, &gettext("Settlement date"), &too_late, today),
            )
        })?;
        if settled < date {
            return Err(field_error(
                EntryField::SettlementDate,
                gettext("The settlement date can’t be before the trade date."),
            ));
        }
        Some(settled)
    };
    Ok((date, settlement_date))
}

/// Why a change of depot data was refused, for the user.
pub(crate) fn depot_error_text(error: DepotError) -> String {
    match error {
        DepotError::UnknownAccount | DepotError::NotADepot => gettext("This securities account no longer exists."),
        DepotError::UnknownSecurity => gettext("This security no longer exists."),
        DepotError::UnknownEntry => gettext("This entry no longer exists."),
        DepotError::UnknownTransaction => gettext("Its payment no longer exists."),
        DepotError::NameEmpty => gettext("Please enter a name."),
        DepotError::NameTooLong => gettext("The name is too long."),
        DepotError::NameInvalid => gettext("The name can’t contain control characters."),
        DepotError::SecurityTaken => gettext("A security with this ISIN, WKN or name already exists."),
        DepotError::TooManySecurities => gettext("No more securities can be added."),
        DepotError::SecurityInUse => gettext("Entries or prices use this security, so this can’t change."),
        DepotError::QuantityKindMismatch => {
            gettext("The quantity doesn’t fit the security: it is held in units or as a nominal amount.")
        }
        DepotError::QuantityNotPositive => gettext("The quantity must be above zero."),
        DepotError::InvalidPrice => gettext("The price doesn’t fit the security."),
        DepotError::CurrencyMismatch => gettext("Amounts must be in the currency of the securities account."),
        DepotError::NegativeAmount => gettext("Amounts can’t be below zero."),
        DepotError::InvalidSplit => gettext("This isn’t a valid split."),
        DepotError::SettlementBeforeTrade => gettext("The settlement date can’t be before the trade date."),
        DepotError::NoteTooLong => gettext("The note is too long."),
        DepotError::NoteInvalid => gettext("The note can’t contain control characters."),
        DepotError::TooManyEntries => gettext("No more entries can be added."),
        DepotError::HoldingsUncomputable => gettext("The holdings would become too large to compute."),
        DepotError::InexactSplit => gettext(
            "This split doesn’t divide the units held exactly. Check the ratio, the date and the purchases before it.",
        ),
        DepotError::BankEntryLocked => gettext("This part of an entry from your bank can’t be changed."),
        DepotError::BankEntryNotRemovable => {
            gettext("An entry from your bank can’t be deleted, but you can choose not to count it.")
        }
        DepotError::EntryReversed => gettext("Your bank reversed this entry."),
        DepotError::TooManyPositions => gettext("Too many securities for one record of prices."),
        DepotError::DuplicatePosition => gettext("A security is listed twice."),
        DepotError::DividendTaken => gettext("This payment is already attributed to a security."),
        DepotError::TooManyDividendLinks => gettext("No more dividends can be attributed."),
        DepotError::PaymentTaken => gettext("This payment belongs to another entry already."),
        DepotError::TooManyRejectedPayments => gettext("No more payments can be turned down."),
        DepotError::SnapshotNotKept => gettext(
            "Prices of this day wouldn’t be kept: for days this far back, only the newest prices of each week or month are kept.",
        ),
        DepotError::PaymentDirectionMismatch => {
            gettext("This payment goes the other way: a purchase is paid out, a sale’s proceeds come in.")
        }
        DepotError::BankIdentifierLocked => {
            gettext("Your bank finds this security by its ISIN, WKN or name, so these can’t be changed.")
        }
    }
}

/// The row a refused change concerns, if one.
pub(crate) fn depot_error_field(error: DepotError) -> Option<EntryField> {
    match error {
        DepotError::UnknownSecurity => Some(EntryField::Security),
        DepotError::QuantityKindMismatch | DepotError::QuantityNotPositive => Some(EntryField::Quantity),
        DepotError::InvalidPrice => Some(EntryField::Price),
        DepotError::InvalidSplit | DepotError::InexactSplit => Some(EntryField::Split),
        DepotError::SettlementBeforeTrade => Some(EntryField::SettlementDate),
        DepotError::NoteTooLong | DepotError::NoteInvalid => Some(EntryField::Note),
        _ => None,
    }
}

/// The note of an entry estimated from the bank's average price.
pub(crate) fn estimate_note() -> String {
    gettext("Estimated from your bank’s average purchase price; replace it with the actual purchases if you know them.")
}

// ---------------------------------------------------------------------------
// The Holdings tab's "+" menu
// ---------------------------------------------------------------------------

/// What the "+" menu of a depot's Holdings tab offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HoldingsMenu {
    /// "Add Purchase…": once there is a security to buy.
    pub(crate) add_purchase: bool,
    pub(crate) add_security: bool,
    /// "Update Prices…": where the bank doesn't send prices (no link, or
    /// a bank without statements of holdings) and something is held.
    pub(crate) update_prices: bool,
    /// "Get Older Movements From Bank…": a linked depot whose bank may
    /// send movements.
    pub(crate) older_movements: bool,
}

pub(crate) fn holdings_menu(
    linked: bool,
    services: Option<&AccountServices>,
    has_securities: bool,
    has_held_positions: bool,
) -> HoldingsMenu {
    let bank_prices = linked && services.is_none_or(|services| services.holdings != Availability::NotOffered);
    HoldingsMenu {
        add_purchase: has_securities,
        add_security: true,
        update_prices: !bank_prices && has_held_positions,
        older_movements: linked && services.is_none_or(|services| services.depot_movements.is_usable()),
    }
}

// ---------------------------------------------------------------------------
// A position's mismatch banner and duplicate hint
// ---------------------------------------------------------------------------

/// What the mismatch banner (D.5) offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum MismatchAction {
    AddPurchase,
    AddSale,
    AddSplit,
    UseBankAverage,
}

impl MismatchAction {
    pub(crate) fn label(self) -> String {
        match self {
            MismatchAction::AddPurchase => gettext("Add Purchase"),
            MismatchAction::AddSale => gettext("Add Sale"),
            MismatchAction::AddSplit => gettext("Add Split"),
            MismatchAction::UseBankAverage => gettext("Use Bank’s Average Price"),
        }
    }
}

/// The banner's actions: for fewer entries than the bank's quantity a
/// purchase, a split where a simple one explains the difference, and the
/// bank's average price where it reports one (`can_estimate`); for more, a
/// sale.
pub(crate) fn mismatch_actions(matched: Option<QuantityMatch>, can_estimate: bool) -> Vec<MismatchAction> {
    match matched {
        Some(QuantityMatch::Fewer { split, .. }) => {
            let mut actions = vec![MismatchAction::AddPurchase];
            if split.is_some() {
                actions.push(MismatchAction::AddSplit);
            }
            if can_estimate {
                actions.push(MismatchAction::UseBankAverage);
            }
            actions
        }
        Some(QuantityMatch::More { .. } | QuantityMatch::NotListed { .. }) => vec![MismatchAction::AddSale],
        Some(QuantityMatch::Equal) | None => Vec::new(),
    }
}

/// The new entry a mismatch action starts: its kind and prefill; `None` if
/// the position no longer differs that way.
pub(crate) fn mismatch_entry(
    database: &Database,
    account_id: u64,
    security_id: u64,
    action: MismatchAction,
) -> Option<(EntryChoice, EntryPrefill)> {
    let figures = database.depot_position(account_id, security_id)?.ok()?;
    let statement = database.position_statement(account_id, security_id).map(|snapshot| snapshot.as_of);
    match (action, figures.quantity_match?) {
        (MismatchAction::AddPurchase, QuantityMatch::Fewer { entries, bank, .. }) => {
            let prefill = EntryPrefill {
                date: database.missing_entry_date(account_id, security_id),
                quantity: bank.checked_sub(entries).ok(),
                ..EntryPrefill::default()
            };
            Some((EntryChoice::Buy, prefill))
        }
        // Settled by the statement, so that it counts there.
        (MismatchAction::AddSale, QuantityMatch::More { entries, bank }) => {
            let prefill = EntryPrefill {
                date: statement,
                settlement_date: statement,
                quantity: entries.checked_sub(bank).ok(),
                ..EntryPrefill::default()
            };
            Some((EntryChoice::Sell, prefill))
        }
        (MismatchAction::AddSale, QuantityMatch::NotListed { entries }) => Some((
            EntryChoice::Sell,
            EntryPrefill {
                date: statement,
                settlement_date: statement,
                quantity: Some(entries),
                ..EntryPrefill::default()
            },
        )),
        (MismatchAction::AddSplit, QuantityMatch::Fewer { .. }) => {
            let (new, old, day) = database.suggested_split(account_id, security_id)?;
            Some((
                EntryChoice::Split,
                EntryPrefill { date: Some(day), split: Some((new, old)), ..EntryPrefill::default() },
            ))
        }
        (MismatchAction::UseBankAverage, QuantityMatch::Fewer { .. }) => {
            let estimate = database.bank_average_estimate(account_id, security_id)?;
            let EntryKind::TransferIn { quantity, cost } = estimate.kind else {
                return None;
            };
            Some((
                EntryChoice::TransferIn,
                EntryPrefill {
                    date: Some(estimate.date),
                    settlement_date: estimate.settlement_date,
                    quantity: Some(quantity.value),
                    cost,
                    note: Some(estimate_note()),
                    ..EntryPrefill::default()
                },
            ))
        }
        _ => None,
    }
}

/// The hint that an entry of the user's may describe the same movement as
/// one from the bank, and the user's entry to review; `None` if no entry
/// of the security looks like that.
pub(crate) fn duplicate_hint(database: &Database, account_id: u64, security_id: u64) -> Option<(String, u64)> {
    let (manual, bank) = database
        .possible_duplicate_entries(account_id)
        .into_iter()
        .find(|(manual, _)| database.security_entry(*manual).is_some_and(|entry| entry.security_id == security_id))?;
    let day = database.security_entry(bank)?.date;
    // Translators: {day} is a date, e.g. "4 December 2026".
    let text = gettext(
        "An entry of yours may describe the same movement as one from your bank on {day}. If so, delete yours: the bank’s stays.",
    )
    .replace("{day}", &dates::format_long_date(day));
    Some((text, manual))
}

// ---------------------------------------------------------------------------
// Security types
// ---------------------------------------------------------------------------

/// The name of one security's type ("ETF").
pub(crate) fn kind_name(kind: SecurityKind) -> String {
    match kind {
        SecurityKind::Stock => gettext("Stock"),
        SecurityKind::Etf => gettext("ETF"),
        SecurityKind::Fund => gettext("Fund"),
        SecurityKind::Bond => gettext("Bond"),
        SecurityKind::Certificate => gettext("Certificate"),
        SecurityKind::Warrant => gettext("Warrant"),
        SecurityKind::Etc => gettext("ETC or ETN"),
        SecurityKind::Other => gettext("Other"),
        SecurityKind::Unknown => gettext("Unknown"),
    }
}

/// The choices of a Security Type row: "Automatic (ETF)", the guess from
/// `name`, then every type.
pub(crate) fn kind_choices(name: &str) -> Vec<String> {
    // Translators: the security type guessed from its name, e.g.
    // "Automatic (ETF)".
    let automatic = gettext("Automatic ({kind})").replace("{kind}", &kind_name(guess_kind(name)));
    std::iter::once(automatic).chain(KINDS.iter().map(|kind| kind_name(*kind))).collect()
}

/// The choice of `security`'s type row: Automatic while it is a guess.
pub(crate) fn kind_selection(security: &Security) -> u32 {
    match security.kind_source {
        KindSource::Guessed => 0,
        KindSource::Bank | KindSource::User => {
            KINDS.iter().position(|kind| *kind == security.kind).map_or(0, |index| index as u32 + 1)
        }
    }
}

/// The type chosen in a type row: `None` for Automatic.
pub(crate) fn kind_of_selection(index: u32) -> Option<SecurityKind> {
    (index as usize).checked_sub(1).and_then(|index| KINDS.get(index).copied())
}

// ---------------------------------------------------------------------------
// Add Security
// ---------------------------------------------------------------------------

/// The texts of the Add Security dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SecurityForm {
    pub(crate) name: String,
    pub(crate) isin: String,
    pub(crate) wkn: String,
    /// Empty: the depot's currency.
    pub(crate) currency: String,
    /// Held as a nominal amount (bonds) rather than in units.
    pub(crate) nominal: bool,
    /// The type row's choice (see [`kind_of_selection`]).
    pub(crate) kind: u32,
}

/// A row of the Add Security dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SecurityField {
    Name,
    Isin,
    Wkn,
    Currency,
}

/// The security the form describes, in a depot in `currency`.
pub(crate) fn security_draft(
    form: &SecurityForm,
    depot_currency: Currency,
) -> Result<SecurityDraft, FieldError<SecurityField>> {
    let name = form.name.trim();
    if name.is_empty() {
        return Err(field_error(SecurityField::Name, gettext("Please enter a name.")));
    }
    let isin = match form.isin.trim() {
        "" => None,
        text => Some(Isin::parse(text).map_err(|_| {
            field_error(SecurityField::Isin, gettext("This ISIN isn’t valid: check its 12 letters and digits."))
        })?),
    };
    let wkn = match form.wkn.trim() {
        "" => None,
        text => Some(
            Wkn::parse(text)
                .map_err(|_| field_error(SecurityField::Wkn, gettext("A WKN has 6 letters and digits.")))?,
        ),
    };
    let currency = match form.currency.trim() {
        "" => depot_currency,
        text => parse_currency(text).ok_or_else(|| {
            field_error(SecurityField::Currency, gettext("Currency must be a 3-letter code, e.g. EUR."))
        })?,
    };
    let quantity_kind = if form.nominal { QuantityKind::FaceAmount(currency) } else { QuantityKind::Units };
    Ok(SecurityDraft {
        isin,
        wkn,
        name: name.to_string(),
        currency: Some(currency),
        quantity_kind,
        kind: kind_of_selection(form.kind),
    })
}

/// The Edit Security form of `security`, in a depot in `depot_currency`
/// (a security without its own currency shows the depot's).
pub(crate) fn security_form_of(security: &Security, depot_currency: Currency) -> SecurityForm {
    SecurityForm {
        name: security.name.clone(),
        isin: security.isin.as_ref().map(|isin| isin.as_str().to_string()).unwrap_or_default(),
        wkn: security.wkn.as_ref().map(|wkn| wkn.as_str().to_string()).unwrap_or_default(),
        currency: security.currency.unwrap_or(depot_currency).as_str().to_string(),
        nominal: matches!(security.quantity_kind, QuantityKind::FaceAmount(_)),
        kind: kind_selection(security),
    }
}

/// What saving the Edit Security form changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SecurityEdit {
    /// For `Database::update_security`, without a type (which keeps the
    /// type unless it is a guess).
    pub(crate) draft: SecurityDraft,
    /// The type chosen, if the user changed the choice (`Some(None)`:
    /// back to Automatic), for `Database::set_security_kind`.
    pub(crate) kind: Option<Option<SecurityKind>>,
}

/// How the security being edited is used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SecurityUsage {
    /// Entries, prices or dividends use it (`Database::security_in_use`).
    pub(crate) in_use: bool,
    /// What syncs find it by (`Database::security_locks`).
    pub(crate) locks: IdentityLocks,
}

/// What the Add or Edit Security dialog lets change, and why not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SecurityRows {
    pub(crate) name: bool,
    pub(crate) isin: bool,
    pub(crate) wkn: bool,
    /// Its currency and whether it is held as a nominal amount.
    pub(crate) held: bool,
    /// "Remove Security" is offered: nothing uses it.
    pub(crate) remove: bool,
    pub(crate) description: String,
}

/// The rows of Add Security (`editing` `None`) or of Edit Security for a
/// security used as `editing` says.
pub(crate) fn security_rows(editing: Option<SecurityUsage>) -> SecurityRows {
    let usage = editing.unwrap_or_default();
    let locks = usage.locks;
    let mut description = vec![gettext(
        "Securities are shared by all your securities accounts. The ISIN is checked; without ISIN or WKN, the name identifies the security.",
    )];
    if usage.in_use {
        description.push(gettext(
            "Entries or prices use this security, so its currency and whether it is held as a nominal amount stay as they are.",
        ));
    }
    description.extend(match (locks.isin, locks.wkn, locks.name) {
        (_, _, true) => vec![gettext(
            "Your bank reports this security without ISIN or WKN and finds it by its name, so these stay as they are.",
        )],
        (true, true, false) => {
            vec![gettext("Your bank finds this security by its ISIN and WKN, so they stay as they are.")]
        }
        (true, false, false) => vec![
            gettext("Your bank finds this security by its ISIN, so it stays as it is."),
            gettext("A WKN you add can’t be changed later."),
        ],
        (false, true, false) => vec![
            gettext("Your bank finds this security by its WKN, so it stays as it is."),
            gettext("An ISIN you add can’t be changed later."),
        ],
        (false, false, false) => Vec::new(),
    });
    SecurityRows {
        name: !locks.name,
        isin: !locks.isin,
        wkn: !locks.wkn,
        held: !usage.in_use,
        remove: editing.is_some_and(|usage| !usage.in_use),
        description: description.join("\n"),
    }
}

/// The change the Edit Security form describes for `security`. What
/// `usage` doesn't let change stays what it is, whatever the form says
/// (the dialog doesn't let it change).
pub(crate) fn security_edit(
    form: &SecurityForm,
    security: &Security,
    depot_currency: Currency,
    usage: SecurityUsage,
) -> Result<SecurityEdit, FieldError<SecurityField>> {
    let rows = security_rows(Some(usage));
    let form = SecurityForm {
        name: if rows.name { form.name.clone() } else { security.name.clone() },
        isin: if rows.isin { form.isin.clone() } else { security_form_of(security, depot_currency).isin },
        wkn: if rows.wkn { form.wkn.clone() } else { security_form_of(security, depot_currency).wkn },
        ..form.clone()
    };
    let mut draft = SecurityDraft { kind: None, ..security_draft(&form, depot_currency)? };
    if !rows.held {
        draft.currency = security.currency;
        draft.quantity_kind = security.quantity_kind;
    }
    let kind = (form.kind != kind_selection(security)).then(|| kind_of_selection(form.kind));
    Ok(SecurityEdit { draft, kind })
}

/// Why a security can't have what `other` (named `other_name`) has
/// already, and the row concerned.
pub(crate) fn taken_error(taken: TakenBy, other_name: &str) -> FieldError<SecurityField> {
    let (field, message) = match taken {
        // Translators: {name} is another security's name.
        TakenBy::Isin => (SecurityField::Isin, gettext("“{name}” has this ISIN already.")),
        // Translators: {name} is another security's name.
        TakenBy::Wkn => (SecurityField::Wkn, gettext("“{name}” has this WKN already.")),
        TakenBy::Name => (
            SecurityField::Name,
            // Translators: {name} is another security's name.
            gettext("“{name}” exists already without ISIN or WKN: add one to tell them apart."),
        ),
    };
    field_error(field, message.replace("{name}", other_name))
}

/// The row a refused security concerns.
pub(crate) fn security_error_field(error: DepotError) -> SecurityField {
    match error {
        DepotError::SecurityTaken | DepotError::BankIdentifierLocked => SecurityField::Isin,
        _ => SecurityField::Name,
    }
}

// ---------------------------------------------------------------------------
// Update Prices
// ---------------------------------------------------------------------------

/// One position of the Update Prices dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PriceRow {
    pub(crate) security_id: u64,
    pub(crate) name: String,
    pub(crate) unit: PriceUnit,
    /// Its newest price, as typed back.
    pub(crate) text: String,
}

/// The positions the depot `account_id` holds now, by name, each with its
/// newest price in the depot's currency (or in percent of a nominal
/// amount).
pub(crate) fn price_rows(database: &Database, account_id: u64, settings: Settings) -> Vec<PriceRow> {
    let Some(currency) = database.account(account_id).map(|account| account.currency()) else {
        return Vec::new();
    };
    let mut rows: Vec<PriceRow> = depot_rows::position_rows(database, account_id, 0)
        .into_iter()
        .filter(|row| !row.closed && !row.uncomputable)
        .filter_map(|row| {
            let security = database.security(row.security_id)?;
            let unit = match security.quantity_kind {
                QuantityKind::Units => PriceUnit::PerUnit(currency),
                QuantityKind::FaceAmount(_) => PriceUnit::PercentOfFace,
            };
            let text = row
                .price
                .filter(|price| price.unit == unit)
                .map(|price| price_input(&price, settings))
                .unwrap_or_default();
            Some(PriceRow { security_id: row.security_id, name: row.name, unit, text })
        })
        .collect();
    rows.sort_by_key(|row| row.name.to_lowercase());
    rows
}

/// Why the typed prices can't be saved: the first row that doesn't read
/// (`None`: no price at all) and the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PriceError {
    pub(crate) row: Option<usize>,
    pub(crate) message: String,
}

/// The prices typed for `rows` (one text each, empty: no new price).
pub(crate) fn read_prices(
    rows: &[PriceRow],
    texts: &[String],
    format: NumberFormat,
) -> Result<Vec<(u64, SecurityPrice)>, PriceError> {
    let mut prices = Vec::new();
    for (index, (row, text)) in rows.iter().zip(texts).enumerate() {
        let stripped = match row.unit {
            PriceUnit::PerUnit(currency) => strip_currency_symbol(text, currency),
            PriceUnit::PercentOfFace => text.trim().trim_end_matches('%').to_string(),
        };
        if stripped.trim().is_empty() {
            continue;
        }
        let places = match row.unit {
            PriceUnit::PerUnit(currency) => currency.exponent(),
            PriceUnit::PercentOfFace => 2,
        };
        match format.parse_decimal(&stripped, places) {
            Ok(value) if !value.is_negative() => {
                prices.push((row.security_id, SecurityPrice { value, unit: row.unit }))
            }
            Ok(_) => {
                let message = gettext("{field}: the price can’t be below zero.").replace("{field}", &row.name);
                return Err(PriceError { row: Some(index), message });
            }
            Err(error) => {
                let message = decimal_error_message(error, &row.name, &format.format_fixed(11950, 2));
                return Err(PriceError { row: Some(index), message });
            }
        }
    }
    if prices.is_empty() {
        return Err(PriceError { row: None, message: gettext("Enter at least one price.") });
    }
    Ok(prices)
}

#[cfg(test)]
mod tests;
