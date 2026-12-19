/* mapping.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Applying a mapping to a table: each data row becomes a proposed booking
//! ([`RemoteTransaction`], as a bank sync reports them, so a file and a
//! sync of the same bookings are recognised as duplicates of each other),
//! is left out (a status that says so), or fails with its reason, its row
//! and its column. [`Mapping::preview`] maps the first rows for the
//! dialog's live preview; [`Mapping::map_table`] maps every row, on a
//! worker, into one account's data for the import.
//!
//! Nothing is guessed here: what the mapping doesn't say how to read is an
//! error of the row, never a value.

use std::collections::HashMap;

use kontofux_banking::types::{AccountData, AccountRef, Balance, ImportedAccount, RemoteTransaction};
use kontofux_banking::validate::{MAX_LONG_TEXT, MAX_SHORT_TEXT};
use kontofux_banking::{TableRead, TableRow};
use kontofux_model::extras::{keys, ExactAmount};
use kontofux_model::import_profile::{
    ColumnRole, DateFormat, NumberFormat, PreambleField, PreambleValue, SignRule, StatusMeaning, StatusValue,
};
use kontofux_model::{BankExtras, BookingStatus, Currency, Date, ImportProfile, Money};

use crate::header::{normalize_cell, preamble_label, token};
use crate::values::{find_iban, parse_amount, parse_currency, parse_date, parse_iban, CellAmount, SollHaben};

/// How many rows the dialog's preview shows.
pub const PREVIEW_ROWS: usize = 50;

/// How to read a table's rows: which rows hold bookings, what each column
/// holds and how its values are written. Built from a
/// [`crate::Detection`], then changed by the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mapping {
    /// The header's row, if the table has one.
    pub header_row: Option<usize>,
    /// The first row with a booking.
    pub first_row: usize,
    /// The row after the last booking: the rows from here on are a footer.
    pub end_row: usize,
    /// What each column holds, by its index; columns beyond are ignored.
    pub columns: Vec<ColumnRole>,
    /// `None` until it is known (the user picks it when the dates leave
    /// the order of day and month open).
    pub date_format: Option<DateFormat>,
    /// `None` until it is known (the user picks it when amounts read
    /// differently with either decimal mark and none decides).
    pub number_format: Option<NumberFormat>,
    pub sign: SignRule,
    pub status_values: Vec<StatusValue>,
    /// Which preamble rows hold what, by their labels.
    pub metadata: Vec<PreambleValue>,
    /// The currency of amounts whose row names none: the account's.
    pub currency: Currency,
    /// The day of the import, for two-digit years.
    pub today: Date,
}

/// Why a mapping can't read any row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MappingProblem {
    /// No column is the booking date.
    NoDateColumn,
    /// The date format isn't chosen yet.
    NoDateFormat,
    /// The number format isn't chosen yet.
    NoNumberFormat,
    /// No column holds the amount the sign rule reads.
    NoAmountColumn,
    /// The sign rule reads a direction column, and none is chosen.
    NoDirectionColumn,
    /// The sign rule reads a fee column, and none is chosen.
    NoFeeColumn,
    /// The first row is after the end, or the rows lie beyond the table.
    NoRows,
}

/// Why a row can't be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowProblem {
    /// The booking date is empty.
    MissingDate,
    /// A date isn't one of the date format.
    InvalidDate,
    /// No amount: the amount column is empty (or both debit and credit).
    MissingAmount,
    /// An amount isn't one of the number format, or has more decimals than
    /// its currency.
    InvalidAmount,
    /// Both the debit and the credit column hold an amount.
    DebitAndCredit,
    /// The direction (a direction text, a Soll/Haben letter) is missing or
    /// unknown.
    UnknownDirection,
    /// A status text the mapping doesn't know.
    UnknownStatus,
    /// The currency cell isn't a currency.
    InvalidCurrency,
    /// The amount names another currency than the row's.
    OtherCurrency,
    /// The amount is too large to be held, with its fee.
    AmountTooLarge,
}

/// A row that can't be read: which, where, why. The value is the table's
/// cell at (row, column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowError {
    pub row: usize,
    pub column: Option<usize>,
    pub problem: RowProblem,
}

/// What a row became.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowOutcome {
    Booking(Box<RemoteTransaction>),
    /// Left out: its status says it is no booking.
    Skipped,
    Failed(RowError),
}

/// What a preamble says about the account, for this import only (a profile
/// never keeps it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileMetadata {
    pub iban: Option<String>,
    /// The first and last day the file covers.
    pub period: Option<(Date, Date)>,
    pub balance: Option<Balance>,
}

/// Every row of a table, mapped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedTable {
    /// The account's data as a statement file's: the IBAN of the preamble,
    /// the bookings, and the balance the file gives (the running balance
    /// after its newest booking, else the preamble's).
    pub account: ImportedAccount,
    /// The rows that can't be read, in their order.
    pub errors: Vec<RowError>,
    /// Rows left out by their status.
    pub skipped: usize,
}

type RowResult<T> = Result<T, RowError>;

impl Mapping {
    /// The columns of `role`, in their order.
    fn columns_of(&self, role: ColumnRole) -> impl Iterator<Item = usize> + '_ {
        self.columns.iter().enumerate().filter(move |(_, r)| **r == role).map(|(index, _)| index)
    }

    fn column_of(&self, role: ColumnRole) -> Option<usize> {
        self.columns_of(role).next()
    }

    fn has(&self, role: ColumnRole) -> bool {
        self.column_of(role).is_some()
    }

    /// Whether the mapping can read rows at all.
    ///
    /// # Errors
    ///
    /// The first thing missing.
    pub fn check(&self) -> Result<(), MappingProblem> {
        if !self.has(ColumnRole::BookingDate) {
            return Err(MappingProblem::NoDateColumn);
        }
        if self.date_format.is_none() {
            return Err(MappingProblem::NoDateFormat);
        }
        if self.number_format.is_none() {
            return Err(MappingProblem::NoNumberFormat);
        }
        let amount = match self.sign {
            SignRule::DebitCredit => self.has(ColumnRole::Debit) || self.has(ColumnRole::Credit),
            _ => self.has(ColumnRole::Amount),
        };
        if !amount {
            return Err(MappingProblem::NoAmountColumn);
        }
        if matches!(self.sign, SignRule::Direction { .. }) && !self.has(ColumnRole::Direction) {
            return Err(MappingProblem::NoDirectionColumn);
        }
        if self.sign == SignRule::AmountPlusFee && !self.has(ColumnRole::Fee) {
            return Err(MappingProblem::NoFeeColumn);
        }
        if self.first_row >= self.end_row {
            return Err(MappingProblem::NoRows);
        }
        Ok(())
    }

    /// The first `limit` rows from [`Self::first_row`] (at most up to
    /// [`Self::end_row`]), each with its index and outcome.
    ///
    /// # Errors
    ///
    /// What [`Self::check`] finds missing.
    pub fn preview(&self, table: &TableRead, limit: usize) -> Result<Vec<(usize, RowOutcome)>, MappingProblem> {
        self.check()?;
        Ok(self.data_rows(table).take(limit).map(|(index, row)| (index, self.map_row(index, row))).collect())
    }

    /// Every booking row in `table`, with what the preamble says.
    ///
    /// # Errors
    ///
    /// What [`Self::check`] finds missing.
    pub fn map_table(&self, table: &TableRead) -> Result<MappedTable, MappingProblem> {
        self.check()?;
        let mut transactions = Vec::new();
        let mut balances = Vec::new();
        let mut errors = Vec::new();
        let mut skipped = 0;
        for (index, row) in self.data_rows(table) {
            match self.map_row(index, row) {
                RowOutcome::Booking(tx) => {
                    if tx.status == BookingStatus::Booked {
                        let balance = self.running_balance(row, tx.amount.currency());
                        balances.push((tx.booking_date, tx.amount, balance));
                    }
                    transactions.push(*tx);
                }
                RowOutcome::Skipped => skipped += 1,
                RowOutcome::Failed(error) => errors.push(error),
            }
        }
        forget_shared_references(&mut transactions);
        let metadata = self.file_metadata(table);
        let booked_balance = newest_balance(&balances).or(metadata.balance);
        let account = ImportedAccount {
            account: AccountRef { iban: metadata.iban, ..AccountRef::default() },
            bic: None,
            currency: Some(self.currency),
            owner: None,
            data: AccountData { booked_balance, transactions: Some(transactions), ..AccountData::default() },
        };
        Ok(MappedTable { account, errors, skipped })
    }

    /// The rows between [`Self::first_row`] and [`Self::end_row`], with
    /// their indexes.
    fn data_rows<'t>(&self, table: &'t TableRead) -> impl Iterator<Item = (usize, &'t TableRow)> + 't {
        let end = self.end_row.min(table.rows.len());
        let start = self.first_row.min(end);
        table.rows[start..end].iter().enumerate().map(move |(offset, row)| (start + offset, row))
    }

    /// The balance after a booking, from its row's balance column.
    fn running_balance(&self, row: &TableRow, currency: Currency) -> Option<Money> {
        let cell = row.cell(self.column_of(ColumnRole::Balance)?)?;
        let amount = parse_amount(cell, self.number_format?, currency)?;
        (amount.money.currency() == currency && amount.soll_haben.is_none()).then_some(amount.money)
    }

    /// Row `index` of the table, `row`. Assumes [`Self::check`] passes; a
    /// mapping that doesn't fails every row.
    pub fn map_row(&self, index: usize, row: &TableRow) -> RowOutcome {
        match self.read_row(index, row) {
            Ok(Some(tx)) => RowOutcome::Booking(Box::new(tx)),
            Ok(None) => RowOutcome::Skipped,
            Err(error) => RowOutcome::Failed(error),
        }
    }

    fn read_row(&self, index: usize, row: &TableRow) -> RowResult<Option<RemoteTransaction>> {
        let fail = |column: Option<usize>, problem| RowError { row: index, column, problem };
        let cell = |column: usize| row.cell(column).map(str::trim).filter(|text| !text.is_empty());
        let first = |role: ColumnRole| self.column_of(role).and_then(|column| cell(column).map(|text| (column, text)));

        // An empty status cell means what the mapping says it means (a
        // status text ""), never "booked" by default.
        let status = match self.column_of(ColumnRole::Status) {
            None => BookingStatus::Booked,
            Some(column) => match self.status_meaning(row.cell(column).unwrap_or_default()) {
                Some(StatusMeaning::Booked) => BookingStatus::Booked,
                Some(StatusMeaning::Pending) => BookingStatus::Pending,
                Some(StatusMeaning::Skip) => return Ok(None),
                None => return Err(fail(Some(column), RowProblem::UnknownStatus)),
            },
        };

        let date_format = self.date_format.ok_or_else(|| fail(None, RowProblem::InvalidDate))?;
        let read_date = |role: ColumnRole| -> RowResult<Option<Date>> {
            match first(role) {
                None => Ok(None),
                Some((column, text)) => parse_date(text, date_format, self.today)
                    .map(Some)
                    .ok_or_else(|| fail(Some(column), RowProblem::InvalidDate)),
            }
        };
        let value_date = read_date(ColumnRole::ValueDate)?;
        let booking_date = match (read_date(ColumnRole::BookingDate)?, value_date) {
            (Some(date), _) => date,
            // A pending entry may not have a booking day yet.
            (None, Some(date)) if status == BookingStatus::Pending => date,
            (None, _) => return Err(fail(self.column_of(ColumnRole::BookingDate), RowProblem::MissingDate)),
        };

        let currency = match first(ColumnRole::Currency) {
            None => self.currency,
            Some((column, text)) => {
                parse_currency(text).ok_or_else(|| fail(Some(column), RowProblem::InvalidCurrency))?
            }
        };
        let amount = self.read_amount(row, currency, &fail)?;

        let text = |role: ColumnRole| first(role).map(|(_, text)| cut(text, MAX_SHORT_TEXT));
        let purpose: Vec<&str> = self.columns_of(ColumnRole::Purpose).filter_map(cell).collect();
        let by_direction = if amount.is_negative() { text(ColumnRole::Payee) } else { text(ColumnRole::Payer) };
        let counterparty = by_direction.or_else(|| text(ColumnRole::Counterparty));
        let counterparty_iban = first(ColumnRole::CounterpartyIban).and_then(|(_, text)| parse_iban(text));
        let counterparty_bic = first(ColumnRole::CounterpartyBic)
            .filter(|(_, text)| crate::values::is_bic(text))
            .map(|(_, text)| text.to_ascii_uppercase());

        Ok(Some(RemoteTransaction {
            booking_date,
            value_date,
            amount,
            status,
            counterparty_name: counterparty,
            counterparty_iban,
            counterparty_bic,
            purpose: cut(&purpose.join(" "), MAX_LONG_TEXT),
            end_to_end_reference: text(ColumnRole::EndToEndReference),
            customer_reference: None,
            mandate_reference: text(ColumnRole::MandateReference),
            creditor_id: text(ColumnRole::CreditorId),
            purpose_code: None,
            transaction_code: None,
            booking_key: None,
            booking_text: text(ColumnRole::BookingText),
            text_key_extension: None,
            primanota_number: None,
            batch_reference: None,
            return_reason: None,
            bank_ref: text(ColumnRole::Reference),
            external_id: None,
            extras: self.extras(row, amount),
        }))
    }

    fn status_meaning(&self, text: &str) -> Option<StatusMeaning> {
        self.status_values.iter().find(|value| same_status(&value.text, text)).map(|value| value.meaning)
    }

    /// The amount the account moved, by the sign rule.
    fn read_amount(
        &self,
        row: &TableRow,
        currency: Currency,
        fail: &dyn Fn(Option<usize>, RowProblem) -> RowError,
    ) -> RowResult<Money> {
        let read = |role: ColumnRole| -> RowResult<Option<(usize, CellAmount)>> {
            let Some(column) = self.column_of(role) else { return Ok(None) };
            let Some(text) = row.cell(column).map(str::trim).filter(|text| !text.is_empty()) else { return Ok(None) };
            let format = self.number_format.ok_or_else(|| fail(Some(column), RowProblem::InvalidAmount))?;
            let amount =
                parse_amount(text, format, currency).ok_or_else(|| fail(Some(column), RowProblem::InvalidAmount))?;
            if amount.money.currency() != currency {
                return Err(fail(Some(column), RowProblem::OtherCurrency));
            }
            let letter_allowed = self.sign == SignRule::SollHabenSuffix && role == ColumnRole::Amount;
            if amount.soll_haben.is_some() && !letter_allowed {
                return Err(fail(Some(column), RowProblem::InvalidAmount));
            }
            Ok(Some((column, amount)))
        };
        let too_large = |column| fail(Some(column), RowProblem::AmountTooLarge);
        let magnitude =
            |(column, amount): (usize, CellAmount)| amount.money.checked_abs().map_err(|_| too_large(column));
        let negate = |(column, money): (usize, Money)| money.checked_neg().map_err(|_| too_large(column));
        let amount_column = self.column_of(ColumnRole::Amount);
        let required =
            |found: Option<(usize, CellAmount)>| found.ok_or_else(|| fail(amount_column, RowProblem::MissingAmount));

        match &self.sign {
            SignRule::Signed => Ok(required(read(ColumnRole::Amount)?)?.1.money),
            SignRule::Reversed => {
                let (column, amount) = required(read(ColumnRole::Amount)?)?;
                negate((column, amount.money))
            }
            SignRule::DebitCredit => {
                let (debit, credit) = (read(ColumnRole::Debit)?, read(ColumnRole::Credit)?);
                let filled = |side: &Option<(usize, CellAmount)>| side.is_some_and(|(_, a)| !a.money.is_zero());
                match (debit, credit) {
                    (Some(_), Some(credit)) if filled(&debit) && filled(&Some(credit)) => {
                        Err(fail(Some(credit.0), RowProblem::DebitAndCredit))
                    }
                    // A zero on one side and an amount on the other: the
                    // amount; zeros on both: zero.
                    (Some(debit), credit) if filled(&Some(debit)) || !filled(&credit) => {
                        negate((debit.0, magnitude(debit)?))
                    }
                    (_, Some(credit)) => magnitude(credit),
                    (None, None) => Err(fail(
                        self.column_of(ColumnRole::Debit).or(self.column_of(ColumnRole::Credit)),
                        RowProblem::MissingAmount,
                    )),
                    (Some(debit), None) => negate((debit.0, magnitude(debit)?)),
                }
            }
            SignRule::Direction { outgoing, incoming } => {
                let found = required(read(ColumnRole::Amount)?)?;
                let column = self.column_of(ColumnRole::Direction);
                let text = column.and_then(|c| row.cell(c)).map(token).unwrap_or_default();
                let is = |texts: &[String]| texts.iter().any(|t| token(t) == text);
                let size = magnitude(found)?;
                let explicitly_positive = found.1.signed && !found.1.money.is_negative() && !found.1.money.is_zero();
                match (is(outgoing), is(incoming)) {
                    // "+3,00" that the direction says went out contradicts
                    // itself, like a negative amount that came in.
                    (true, false) if explicitly_positive => Err(fail(column, RowProblem::UnknownDirection)),
                    (true, false) => negate((found.0, size)),
                    // A negative amount that the direction says came in
                    // contradicts itself.
                    (false, true) if found.1.money.is_negative() => Err(fail(column, RowProblem::UnknownDirection)),
                    (false, true) => Ok(size),
                    _ => Err(fail(column, RowProblem::UnknownDirection)),
                }
            }
            SignRule::SollHabenSuffix => {
                let found = required(read(ColumnRole::Amount)?)?;
                if found.1.signs_conflict() {
                    return Err(fail(Some(found.0), RowProblem::UnknownDirection));
                }
                let size = magnitude(found)?;
                match found.1.soll_haben {
                    Some(SollHaben::Soll) => negate((found.0, size)),
                    Some(SollHaben::Haben) => Ok(size),
                    None => Err(fail(Some(found.0), RowProblem::UnknownDirection)),
                }
            }
            SignRule::AmountPlusFee => {
                let (column, amount) = required(read(ColumnRole::Amount)?)?;
                let fee = match read(ColumnRole::Fee)? {
                    Some(fee) => magnitude(fee)?,
                    None => Money::zero(currency),
                };
                amount.money.checked_sub(fee).map_err(|_| too_large(column))
            }
        }
    }

    /// What the row says beyond the fields: the card holder, the original
    /// amount and the fee, where they say something.
    fn extras(&self, row: &TableRow, amount: Money) -> BankExtras {
        let mut extras = BankExtras::builder();
        let cell =
            |role: ColumnRole| self.column_of(role).and_then(|c| row.cell(c)).map(str::trim).filter(|t| !t.is_empty());
        // Cut to the key's limit by the builder.
        extras.text(keys::CARD_HOLDER, cell(ColumnRole::CardHolder));
        let Some(format) = self.number_format else { return extras.build() };
        let original_currency = cell(ColumnRole::OriginalCurrency).and_then(parse_currency);
        if let Some(text) = cell(ColumnRole::OriginalAmount) {
            let original = original_currency
                .and_then(|currency| parse_amount(text, format, currency))
                .or_else(|| parse_amount(text, format, amount.currency()).filter(|a| a.currency.is_some()));
            let original = original
                .filter(|o| original_currency.is_none_or(|c| o.money.currency() == c))
                .and_then(|o| ExactAmount::of(o.money))
                .map(ExactAmount::abs);
            let booked = ExactAmount::of(amount).map(ExactAmount::abs);
            if original.is_some_and(|o| !o.value.is_zero()) && original != booked {
                extras.put(keys::ORIGINAL_AMOUNT, original);
            }
        }
        if let Some(fee) = cell(ColumnRole::Fee).and_then(|text| parse_amount(text, format, amount.currency())) {
            if fee.money.currency() == amount.currency() && !fee.money.is_zero() && fee.soll_haben.is_none() {
                extras.put(keys::CHARGES, ExactAmount::of(fee.money).map(ExactAmount::abs));
            }
        }
        extras.build()
    }

    /// What the preamble rows (those before the header, or before the first
    /// booking) say: the first IBAN of an IBAN row, the earliest and
    /// latest day of the period rows, the balance of a balance row.
    pub fn file_metadata(&self, table: &TableRead) -> FileMetadata {
        let end = self.header_row.unwrap_or(self.first_row).min(table.rows.len());
        let mut metadata = FileMetadata::default();
        let mut days: Vec<Date> = Vec::new();
        for row in &table.rows[..end] {
            let Some(field) = self.preamble_field(row) else { continue };
            match field {
                PreambleField::Iban => {
                    if metadata.iban.is_none() {
                        metadata.iban = row.cells().skip(1).chain(row.cell(0)).find_map(find_iban);
                    }
                }
                PreambleField::Period => days.extend(row.cells().flat_map(|cell| self.dates_in(cell))),
                PreambleField::Balance => {
                    if metadata.balance.is_none() {
                        metadata.balance = self.balance_in(row);
                    }
                }
            }
        }
        metadata.period = days.iter().min().zip(days.iter().max()).map(|(first, last)| (*first, *last));
        metadata
    }

    fn preamble_field(&self, row: &TableRow) -> Option<PreambleField> {
        let label = token(&preamble_label(row.cells().find(|cell| !cell.trim().is_empty())?)?);
        self.metadata.iter().find(|value| token(&value.label) == label).map(|value| value.field)
    }

    /// The dates in a cell: the cell, or its words (`01.11.2026 -
    /// 30.11.2026`, `Kontostand vom 31.12.2026:`), in the mapping's format
    /// or one that can't be misread (a preamble may write years in full
    /// where the rows have two digits).
    fn dates_in(&self, cell: &str) -> Vec<Date> {
        use kontofux_model::import_profile::DateSeparator;
        let formats = [
            self.date_format,
            Some(DateFormat::DayMonthYear(DateSeparator::Dot)),
            Some(DateFormat::YearMonthDay(DateSeparator::Dash)),
        ];
        let words = cell.split(|c: char| c.is_whitespace() || c == ':' || c == ';').filter(|w| !w.is_empty());
        std::iter::once(cell)
            .chain(words)
            .take(32)
            .filter_map(|text| formats.iter().flatten().find_map(|format| parse_date(text, *format, self.today)))
            .collect()
    }

    /// A balance row's amount (in the currency a cell names, else the
    /// mapping's) and the date its label or a cell gives.
    fn balance_in(&self, row: &TableRow) -> Option<Balance> {
        let format = self.number_format?;
        let named = row.cells().skip(1).find_map(parse_currency);
        let currency = named.unwrap_or(self.currency);
        let amount = row.cells().skip(1).find_map(|cell| {
            parse_amount(cell, format, currency)
                .filter(|a| a.soll_haben.is_none() && cell.contains(|c: char| c.is_ascii_digit()))
        })?;
        let date = row.cells().flat_map(|cell| self.dates_in(cell)).next();
        Some(Balance { amount: amount.money, date })
    }

    /// The profile of this mapping, named `name`: the header row's cells,
    /// the known labels of the preamble rows (never a value, nor a label
    /// Kontofux doesn't know: a preamble row might start with a name), the
    /// formats and rules, and the encoding and delimiter the table was read
    /// with.
    ///
    /// # Errors
    ///
    /// [`MappingProblem`] if the mapping can't read rows, or
    /// [`MappingProblem::NoRows`] if the table has no header (a profile
    /// recognises files by it).
    pub fn to_profile(&self, table: &TableRead, name: &str) -> Result<ImportProfile, MappingProblem> {
        self.check()?;
        let header = self.header_row.and_then(|row| table.rows.get(row)).ok_or(MappingProblem::NoRows)?;
        let header: Vec<String> = header.cells().map(normalize_cell).collect();
        let mut columns = self.columns.clone();
        columns.resize(header.len(), ColumnRole::Ignore);
        let preamble_labels = table.rows[..self.header_row.unwrap_or(0).min(table.rows.len())]
            .iter()
            .filter_map(|row| preamble_label(row.cells().find(|cell| !cell.trim().is_empty())?))
            .filter(|label| crate::header::known_preamble_label(label).is_some())
            .fold(Vec::new(), |mut labels: Vec<String>, label| {
                if !labels.iter().any(|known| token(known) == token(&label)) {
                    labels.push(label);
                }
                labels
            });
        let metadata = self
            .metadata
            .iter()
            .filter(|value| preamble_labels.iter().any(|l| token(l) == token(&value.label)))
            .cloned()
            .collect();
        Ok(ImportProfile {
            name: normalize_cell(name),
            header,
            preamble_labels,
            encoding: Some(table.encoding),
            delimiter: Some(table.dialect.delimiter),
            date_format: self.date_format.ok_or(MappingProblem::NoDateFormat)?,
            number_format: self.number_format.ok_or(MappingProblem::NoNumberFormat)?,
            sign: self.sign.clone(),
            columns,
            status_values: self.status_values.clone(),
            metadata,
        })
    }
}

/// Whether two status texts are the same: their words compared as
/// [`token`]s, or, for texts without any (an empty cell, a dash), the
/// texts themselves.
pub fn same_status(a: &str, b: &str) -> bool {
    match (token(a), token(b)) {
        (a_words, b_words) if !a_words.is_empty() || !b_words.is_empty() => a_words == b_words,
        _ => a.trim() == b.trim(),
    }
}

/// `text` cut to at most `max` bytes at a character boundary.
fn cut(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// A reference that several rows give is no booking's own: it is dropped
/// from all of them, so duplicate detection doesn't take them for one.
fn forget_shared_references(transactions: &mut [RemoteTransaction]) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for reference in transactions.iter().filter_map(|tx| tx.bank_ref.as_ref()) {
        *counts.entry(reference.clone()).or_default() += 1;
    }
    for tx in transactions.iter_mut() {
        if tx.bank_ref.as_ref().is_some_and(|reference| counts.get(reference).copied().unwrap_or(0) > 1) {
            tx.bank_ref = None;
        }
    }
}

/// The running balance after the newest booked row: the latest booking
/// day's, and of several rows on that day the one the file lists last in
/// its order of time. That order is the balances' own: each follows from
/// the one before by its amount (oldest first) or from the one after
/// (newest first). Where they don't tell (no two balances follow from each
/// other), the booking days do, and else the file is taken as oldest first.
fn newest_balance(balances: &[(Date, Money, Option<Money>)]) -> Option<Balance> {
    let newest = balances.iter().map(|(date, ..)| *date).max()?;
    let (mut oldest_first, mut newest_first) = (0usize, 0usize);
    for pair in balances.windows(2) {
        let [(_, a0, Some(b0)), (_, a1, Some(b1))] = pair else { continue };
        let (a0, a1, b0, b1) =
            (i128::from(a0.minor()), i128::from(a1.minor()), i128::from(b0.minor()), i128::from(b1.minor()));
        oldest_first += usize::from(b1 == b0 + a1);
        newest_first += usize::from(b0 == b1 + a0);
    }
    let listed_newest_first = match newest_first.cmp(&oldest_first) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => balances.first()?.0 > balances.last()?.0,
    };
    let mut on_newest = balances.iter().filter(|(date, ..)| *date == newest);
    let pick = if listed_newest_first { on_newest.next() } else { on_newest.next_back() }?;
    pick.2.map(|amount| Balance { amount, date: Some(pick.0) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_banking::{Dialect, EncodingSource};
    use kontofux_model::import_profile::{DateSeparator, Delimiter, TextEncoding};

    const TODAY: Date = Date::new(2026, 12, 19).unwrap();

    fn table(rows: &[&[&str]]) -> TableRead {
        TableRead {
            encoding: TextEncoding::Utf8,
            encoding_source: EncodingSource::ValidUtf8,
            dialect: Dialect { delimiter: Delimiter::Semicolon, quoted: true },
            delimiter_requested: false,
            candidates: vec![],
            rows: rows.iter().map(|cells| TableRow::from_cells(cells.iter())).collect(),
        }
    }

    fn mapping(columns: &[ColumnRole], rows: usize) -> Mapping {
        Mapping {
            header_row: Some(0),
            first_row: 1,
            end_row: rows,
            columns: columns.to_vec(),
            date_format: Some(DateFormat::DayMonthYear(DateSeparator::Dot)),
            number_format: Some(NumberFormat::DecimalComma),
            sign: SignRule::Signed,
            status_values: vec![],
            metadata: vec![],
            currency: Currency::EUR,
            today: TODAY,
        }
    }

    use ColumnRole::{
        Amount, BookingDate, Credit, Currency as CurrencyColumn, Debit, Direction, Fee, Purpose, Reference, Status,
    };

    fn outcomes(mapping: &Mapping, table: &TableRead) -> Vec<Result<i64, (Option<usize>, RowProblem)>> {
        mapping
            .preview(table, PREVIEW_ROWS)
            .unwrap()
            .into_iter()
            .map(|(_, outcome)| match outcome {
                RowOutcome::Booking(tx) => Ok(tx.amount.minor()),
                RowOutcome::Skipped => Ok(i64::MIN),
                RowOutcome::Failed(error) => Err((error.column, error.problem)),
            })
            .collect()
    }

    #[test]
    fn rows_that_cant_be_read_say_where_and_why() {
        let t = table(&[
            &["Datum", "Betrag", "Währung"],
            &["01.12.2026", "-1,50", "EUR"],
            &["", "1,00", "EUR"],
            &["32.12.2026", "1,00", "EUR"],
            &["01.12.2026", "", "EUR"],
            &["01.12.2026", "1.5", "EUR"],
            &["01.12.2026", "1,005", "EUR"],
            &["01.12.2026", "1,00", "Euro"],
            &["01.12.2026", "$1,00", "EUR"],
            &["01.12.2026", "1,00 S", "EUR"],
            &["01.12.2026", "2,00"],
        ]);
        let m = mapping(&[BookingDate, Amount, CurrencyColumn], t.rows.len());
        use RowProblem::*;
        assert_eq!(
            outcomes(&m, &t),
            [
                Ok(-150),
                Err((Some(0), MissingDate)),
                Err((Some(0), InvalidDate)),
                Err((Some(1), MissingAmount)),
                Err((Some(1), InvalidAmount)),
                Err((Some(1), InvalidAmount)),
                Err((Some(2), InvalidCurrency)),
                Err((Some(1), OtherCurrency)),
                Err((Some(1), InvalidAmount)),
                Ok(200),
            ]
        );
        let mapped = m.map_table(&t).unwrap();
        assert_eq!(mapped.errors.len(), 8);
        assert_eq!(mapped.errors[0], RowError { row: 2, column: Some(0), problem: MissingDate });
        assert_eq!(mapped.account.data.transactions.unwrap().len(), 2);
    }

    /// An account with cards in several names: each booking keeps whose
    /// card paid it, within the protocol's limits.
    #[test]
    fn the_card_holder_is_kept_with_the_booking() {
        let long = "Erika Mustermann ".repeat(80);
        let t = table(&[
            &["Datum", "Betrag", "Karteninhaber"],
            &["01.12.2026", "-1,50", " Erika Mustermann "],
            &["01.12.2026", "-2,50", ""],
            &["01.12.2026", "-3,50", &long],
        ]);
        let m = mapping(&[BookingDate, Amount, ColumnRole::CardHolder], t.rows.len());
        let mapped = m.map_table(&t).unwrap().account.data.transactions.unwrap();
        let holders: Vec<Option<&str>> = mapped.iter().map(|tx| tx.extras.text(keys::CARD_HOLDER)).collect();
        assert_eq!(&holders[..2], [Some("Erika Mustermann"), None]);
        assert_eq!(holders[2].map(str::len), Some(MAX_SHORT_TEXT));
        for tx in &mapped {
            assert_eq!(kontofux_banking::validate::Validate::validate(tx), Ok(()), "{tx:?}");
        }
    }

    #[test]
    fn a_row_in_another_currency_is_read_in_it() {
        let t = table(&[
            &["Datum", "Betrag", "Währung"],
            &["01.12.2026", "1.500", "JPY"],
            &["01.12.2026", "1,50 USD", "USD"],
        ]);
        let m = mapping(&[BookingDate, Amount, CurrencyColumn], t.rows.len());
        let mapped = m.map_table(&t).unwrap();
        let amounts: Vec<Money> = mapped.account.data.transactions.unwrap().iter().map(|tx| tx.amount).collect();
        assert_eq!(
            amounts,
            [
                Money::from_minor(1500, Currency::new("JPY").unwrap()),
                Money::from_minor(150, Currency::new("USD").unwrap())
            ]
        );
    }

    #[test]
    fn every_sign_rule() {
        let rows: &[&[&str]] =
            &[&["D", "A", "B", "C"], &["01.12.2026", "12,50", "", "S"], &["01.12.2026", "-3,00", "0,25", "H"]];
        let t = table(rows);
        let with = |sign: SignRule, columns: &[ColumnRole]| {
            let mut m = mapping(columns, t.rows.len());
            m.sign = sign;
            outcomes(&m, &t)
        };
        let amount = [BookingDate, Amount, Fee, Direction];
        assert_eq!(with(SignRule::Signed, &amount), [Ok(1250), Ok(-300)]);
        assert_eq!(with(SignRule::Reversed, &amount), [Ok(-1250), Ok(300)]);
        assert_eq!(with(SignRule::AmountPlusFee, &amount), [Ok(1250), Ok(-325)], "a fee always costs");
        let direction = SignRule::Direction { outgoing: vec!["s".into()], incoming: vec!["H".into()] };
        // -3,00 coming in contradicts itself.
        let conflict = Err((Some(3), RowProblem::UnknownDirection));
        assert_eq!(with(direction.clone(), &amount), [Ok(-1250), conflict], "the direction decides, case aside");
        let unknown = SignRule::Direction { outgoing: vec!["X".into()], incoming: vec!["H".into()] };
        assert_eq!(with(unknown, &amount), [Err((Some(3), RowProblem::UnknownDirection)), conflict]);
        let positive = table(&[
            &["D", "A", "B", "C"],
            &["01.12.2026", "3,00", "", "H"],
            &["01.12.2026", "-3,00", "", "S"],
            &["01.12.2026", "+3,00", "", "S"],
            &["01.12.2026", "+3,00", "", "H"],
        ]);
        let mut m = mapping(&amount, positive.rows.len());
        m.sign = direction;
        assert_eq!(outcomes(&m, &positive), [Ok(300), Ok(-300), conflict, Ok(300)], "a sign the direction repeats");
        // Debit and credit: one side holds the amount, a zero on the other
        // doesn't count.
        let sides = [BookingDate, Debit, Credit, ColumnRole::Ignore];
        assert_eq!(with(SignRule::DebitCredit, &sides), [Ok(-1250), Err((Some(2), RowProblem::DebitAndCredit))]);
        let t2 = table(&[
            &["D", "S", "H"],
            &["01.12.2026", "0,00", "5,00"],
            &["01.12.2026", "", ""],
            &["01.12.2026", "0,00", ""],
        ]);
        let mut m = mapping(&[BookingDate, Debit, Credit], t2.rows.len());
        m.sign = SignRule::DebitCredit;
        assert_eq!(outcomes(&m, &t2), [Ok(500), Err((Some(1), RowProblem::MissingAmount)), Ok(0)]);
        // Soll/Haben letters only with their rule.
        let t3 = table(&[
            &["D", "A"],
            &["01.12.2026", "12,50 S"],
            &["01.12.2026", "1,00 H"],
            &["01.12.2026", "1,00"],
            &["01.12.2026", "-12,50 S"],
            &["01.12.2026", "-12,50 H"],
            &["01.12.2026", "+12,50 S"],
        ]);
        let mut m = mapping(&[BookingDate, Amount], t3.rows.len());
        m.sign = SignRule::SollHabenSuffix;
        let unknown = Err((Some(1), RowProblem::UnknownDirection));
        assert_eq!(outcomes(&m, &t3), [Ok(-1250), Ok(100), unknown, Ok(-1250), unknown, unknown]);
    }

    #[test]
    fn the_largest_amounts_dont_overflow() {
        let t = table(&[&["D", "A", "F"], &["01.12.2026", "-92.233.720.368.547.758,08", "1,00"]]);
        let mut m = mapping(&[BookingDate, Amount, Fee], t.rows.len());
        m.sign = SignRule::AmountPlusFee;
        assert_eq!(outcomes(&m, &t), [Err((Some(1), RowProblem::AmountTooLarge))]);
        m.sign = SignRule::Reversed;
        assert_eq!(outcomes(&m, &t), [Err((Some(1), RowProblem::AmountTooLarge))]);
    }

    #[test]
    fn statuses_decide_booked_pending_and_left_out() {
        let t = table(&[
            &["D", "A", "S"],
            &["01.12.2026", "1,00", "Gebucht"],
            &["01.12.2026", "2,00", " VORGEMERKT "],
            &["01.12.2026", "3,00", "Abgelehnt"],
            &["01.12.2026", "4,00", "Unbekannt"],
            &["01.12.2026", "5,00", ""],
            &["01.12.2026", "6,00", "-"],
        ]);
        let mut m = mapping(&[BookingDate, Amount, Status], t.rows.len());
        m.status_values = vec![
            StatusValue { text: "Gebucht".into(), meaning: StatusMeaning::Booked },
            StatusValue { text: "Vorgemerkt".into(), meaning: StatusMeaning::Pending },
            StatusValue { text: "Abgelehnt".into(), meaning: StatusMeaning::Skip },
        ];
        let mapped = m.map_table(&t).unwrap();
        let statuses: Vec<BookingStatus> =
            mapped.account.data.transactions.unwrap().iter().map(|tx| tx.status).collect();
        assert_eq!(statuses, [BookingStatus::Booked, BookingStatus::Pending]);
        assert_eq!(mapped.skipped, 1);
        // An empty cell is asked about like any other text, never taken as
        // booked.
        let unknown = |row| RowError { row, column: Some(2), problem: RowProblem::UnknownStatus };
        assert_eq!(mapped.errors, [unknown(4), unknown(5), unknown(6)]);
        // Once the user said what it means, it is read so; a dash is
        // another text than an empty cell.
        m.status_values.push(StatusValue { text: String::new(), meaning: StatusMeaning::Pending });
        let mapped = m.map_table(&t).unwrap();
        assert_eq!(mapped.account.data.transactions.unwrap()[2].status, BookingStatus::Pending);
        assert_eq!(mapped.errors, [unknown(4), unknown(6)]);
    }

    #[test]
    fn a_mapping_that_reads_nothing_says_why() {
        let t = table(&[&["D", "A"], &["01.12.2026", "1,00"]]);
        let complete = mapping(&[BookingDate, Amount], 2);
        assert_eq!(complete.check(), Ok(()));
        type Breaks = fn(&mut Mapping);
        let broken: [(Breaks, MappingProblem); 7] = [
            (|m| m.columns = vec![ColumnRole::Ignore, Amount], MappingProblem::NoDateColumn),
            (|m| m.date_format = None, MappingProblem::NoDateFormat),
            (|m| m.number_format = None, MappingProblem::NoNumberFormat),
            (|m| m.columns = vec![BookingDate, Purpose], MappingProblem::NoAmountColumn),
            (
                |m| m.sign = SignRule::Direction { outgoing: vec![], incoming: vec![] },
                MappingProblem::NoDirectionColumn,
            ),
            (|m| m.sign = SignRule::AmountPlusFee, MappingProblem::NoFeeColumn),
            (|m| m.first_row = 2, MappingProblem::NoRows),
        ];
        for (breaks, problem) in broken {
            let mut m = complete.clone();
            breaks(&mut m);
            assert_eq!(m.check(), Err(problem));
            assert_eq!(m.preview(&t, 50), Err(problem));
            assert_eq!(m.map_table(&t).map(|_| ()), Err(problem));
        }
        let mut debit_only = complete.clone();
        debit_only.columns = vec![BookingDate, Debit];
        debit_only.sign = SignRule::DebitCredit;
        assert_eq!(debit_only.check(), Ok(()));
        // Rows beyond the table are none, never a panic.
        let beyond = Mapping { first_row: 5, end_row: 9, ..complete };
        assert_eq!(beyond.preview(&t, 50), Ok(vec![]));
    }

    #[test]
    fn the_preview_shows_the_first_rows_only() {
        let mut rows: Vec<Vec<String>> = vec![vec!["D".into(), "A".into()]];
        rows.extend((0..120).map(|i| vec!["01.12.2026".to_owned(), format!("{i},00")]));
        let rows: Vec<Vec<&str>> = rows.iter().map(|row| row.iter().map(String::as_str).collect()).collect();
        let rows: Vec<&[&str]> = rows.iter().map(Vec::as_slice).collect();
        let t = table(&rows);
        let m = Mapping { end_row: 100, ..mapping(&[BookingDate, Amount], 121) };
        let preview = m.preview(&t, PREVIEW_ROWS).unwrap();
        assert_eq!(preview.len(), PREVIEW_ROWS);
        assert_eq!((preview[0].0, preview[49].0), (1, 50));
        assert_eq!(m.map_table(&t).unwrap().account.data.transactions.unwrap().len(), 99, "up to the footer");
    }

    #[test]
    fn a_reference_several_rows_share_is_none_s() {
        let t = table(&[
            &["D", "A", "R"],
            &["01.12.2026", "1,00", "X"],
            &["01.12.2026", "2,00", "X"],
            &["01.12.2026", "3,00", "Y"],
        ]);
        let m = mapping(&[BookingDate, Amount, Reference], t.rows.len());
        let references: Vec<Option<String>> =
            m.map_table(&t).unwrap().account.data.transactions.unwrap().into_iter().map(|tx| tx.bank_ref).collect();
        assert_eq!(references, [None, None, Some("Y".into())]);
    }

    #[test]
    fn long_texts_are_cut_to_the_protocol_s_limits() {
        let long = "ä".repeat(2000);
        let t = table(&[&["D", "A", "N", "P", "P"], &["01.12.2026", "1,00", &long, &long, &long]]);
        let m = mapping(&[BookingDate, Amount, ColumnRole::Counterparty, Purpose, Purpose], t.rows.len());
        let tx = m.map_table(&t).unwrap().account.data.transactions.unwrap().remove(0);
        assert_eq!(tx.counterparty_name.as_ref().map(String::len), Some(MAX_SHORT_TEXT));
        assert_eq!(tx.purpose.len(), 2 * long.len() + 1);
        use kontofux_banking::Validate;
        assert_eq!(tx.validate(), Ok(()));
    }

    #[test]
    fn the_preamble_gives_iban_period_and_balance() {
        let t = table(&[
            &["Kontonummer:", "DE89 3704 0044 0532 0130 00 / Girokonto"],
            &["Von:", "01.12.2026"],
            &["Bis:", "19.12.2026"],
            &["Kontostand vom 19.12.2026:", "-1.234,56 EUR"],
            &["Kunde", "Erika Mustermann"],
            &["D", "A"],
            &["18.12.2026", "1,00"],
        ]);
        let mut m = mapping(&[BookingDate, Amount], t.rows.len());
        (m.header_row, m.first_row) = (Some(5), 6);
        let label = |label: &str, field| PreambleValue { label: label.into(), field };
        m.metadata = vec![
            label("Kontonummer", PreambleField::Iban),
            label("Von", PreambleField::Period),
            label("bis", PreambleField::Period),
            label("Kontostand vom", PreambleField::Balance),
        ];
        let metadata = m.file_metadata(&t);
        assert_eq!(metadata.iban.as_deref(), Some("DE89370400440532013000"));
        assert_eq!(metadata.period, Some((Date::new(2026, 12, 1).unwrap(), Date::new(2026, 12, 19).unwrap())));
        let balance = metadata.balance.unwrap();
        assert_eq!((balance.amount.minor(), balance.date), (-123_456, Date::new(2026, 12, 19)));
        // Without a balance column, the import takes the preamble's.
        assert_eq!(m.map_table(&t).unwrap().account.data.booked_balance, Some(balance));

        // A profile keeps the known labels, never a value or another label.
        let profile = m.to_profile(&t, " Meine  Bank ").unwrap();
        assert_eq!(profile.name, "Meine Bank");
        assert_eq!(profile.preamble_labels, ["Kontonummer", "Von", "Bis", "Kontostand vom", "Kunde"]);
        assert_eq!(profile.metadata.len(), 4);
        assert!(profile.texts().all(|text| !text.contains("Mustermann") && !text.contains("DE89")));
        let headerless = Mapping { header_row: None, ..m.clone() };
        assert_eq!(headerless.to_profile(&t, "x"), Err(MappingProblem::NoRows));
    }

    #[test]
    fn the_balance_is_the_newest_booking_s() {
        let newest_first = table(&[
            &["D", "A", "S"],
            &["02.12.2026", "1,00", "11,00"],
            &["02.12.2026", "1,00", "10,00"],
            &["01.12.2026", "1,00", "9,00"],
        ]);
        let m = mapping(&[BookingDate, Amount, ColumnRole::Balance], 4);
        let balance = m.map_table(&newest_first).unwrap().account.data.booked_balance.unwrap();
        assert_eq!((balance.amount.minor(), balance.date), (1100, Date::new(2026, 12, 2)));
        let oldest_first = table(&[
            &["D", "A", "S"],
            &["01.12.2026", "1,00", "9,00"],
            &["02.12.2026", "1,00", "10,00"],
            &["02.12.2026", "1,00", "11,00"],
        ]);
        assert_eq!(m.map_table(&oldest_first).unwrap().account.data.booked_balance.unwrap().amount.minor(), 1100);
        // All on one day: the balances tell the order.
        let closing = |rows: &[&[&str]]| {
            let t = table(rows);
            let m = mapping(&[BookingDate, Amount, ColumnRole::Balance], t.rows.len());
            m.map_table(&t).unwrap().account.data.booked_balance.unwrap().amount.minor()
        };
        let one_day_newest_first: &[&[&str]] = &[
            &["D", "A", "S"],
            &["02.12.2026", "-5,00", "6,00"],
            &["02.12.2026", "1,00", "11,00"],
            &["02.12.2026", "1,00", "10,00"],
        ];
        assert_eq!(closing(one_day_newest_first), 600);
        let one_day_oldest_first: &[&[&str]] = &[
            &["D", "A", "S"],
            &["02.12.2026", "1,00", "10,00"],
            &["02.12.2026", "1,00", "11,00"],
            &["02.12.2026", "-5,00", "6,00"],
        ];
        assert_eq!(closing(one_day_oldest_first), 600);
        // Balances that don't follow from each other: the file's last row.
        let unrelated: &[&[&str]] =
            &[&["D", "A", "S"], &["02.12.2026", "1,00", "50,00"], &["02.12.2026", "1,00", "70,00"]];
        assert_eq!(closing(unrelated), 7000);
    }
}
