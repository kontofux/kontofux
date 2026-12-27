/* import_table.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// What the "Columns" page of the import of a table file (CSV) decides and
// says; the GNOME app's `import_columns` shows it. The bank helper decoded
// the file into text cells (`TableRead`); detection proposes how to read
// them (`kontofux_import::detect`), recognising the user's saved profiles
// first, then the built-in ones; the user changes what is wrong and answers
// what detection leaves open: the order of day and month, how decimals are
// written, what the texts of a status or direction column mean. Nothing is
// guessed past that: a row that can't be read is shown with its reason
// (always, whatever detection's confidence), and an import leaves it out
// and counts it. The preview maps the first `PREVIEW_ROWS` rows on every
// change (cheap: at most 50 rows); the whole table is mapped on a worker
// (`TableJob`).

use std::sync::Arc;

use kontofux_banking::{ReadHints, TableRead};
use kontofux_banking_app::import::table_statement;
use kontofux_core::import_profile::{
    ColumnRole, DateFormat, DateSeparator, Delimiter, NumberFormat, SignRule, StatusMeaning, StatusValue, TextEncoding,
    MAX_DIRECTION_TEXTS, MAX_STATUS_VALUES,
};
use kontofux_core::{Currency, Date, ImportFormat, ParsedStatement, ProfileUsed, SavedImportProfile, Settings};
use kontofux_import::header::{known_direction, known_status, token};
use kontofux_import::{
    booking_end, builtin_candidates, same_status, Detection, Mapping, MappingProblem, ProfileCandidate, ProfileMatch,
    ProfileOrigin, RowError, RowOutcome, RowProblem, PREVIEW_ROWS,
};

use crate::dates::format_date;
use crate::i18n::{gettext, ngettext, pgettext};
use crate::import_dialog::ProfileSave;
use crate::transaction_rows::amount_text;

/// The roles a column can be given, in the order the list offers them.
pub const ROLES: [ColumnRole; 25] = [
    ColumnRole::Ignore,
    ColumnRole::BookingDate,
    ColumnRole::ValueDate,
    ColumnRole::Amount,
    ColumnRole::Debit,
    ColumnRole::Credit,
    ColumnRole::Direction,
    ColumnRole::Currency,
    ColumnRole::Counterparty,
    ColumnRole::Payer,
    ColumnRole::Payee,
    ColumnRole::CounterpartyIban,
    ColumnRole::CounterpartyBic,
    ColumnRole::Purpose,
    ColumnRole::BookingText,
    ColumnRole::EndToEndReference,
    ColumnRole::MandateReference,
    ColumnRole::CreditorId,
    ColumnRole::Reference,
    ColumnRole::Status,
    ColumnRole::Balance,
    ColumnRole::Fee,
    ColumnRole::OriginalAmount,
    ColumnRole::OriginalCurrency,
    ColumnRole::CardHolder,
];

/// The date formats offered, written as they show the last day of 2026.
pub const DATE_FORMATS: [DateFormat; 16] = {
    use DateFormat::*;
    use DateSeparator::{Dash, Dot, Slash};
    [
        DayMonthYear(Dot),
        DayMonthYear(Dash),
        DayMonthYear(Slash),
        DayMonthShortYear(Dot),
        DayMonthShortYear(Dash),
        DayMonthShortYear(Slash),
        MonthDayYear(Slash),
        MonthDayYear(Dash),
        MonthDayYear(Dot),
        MonthDayShortYear(Slash),
        MonthDayShortYear(Dash),
        MonthDayShortYear(Dot),
        YearMonthDay(Dash),
        YearMonthDay(Dot),
        YearMonthDay(Slash),
        IsoTimestamp,
    ]
};

const NUMBER_FORMATS: [NumberFormat; 2] = [NumberFormat::DecimalComma, NumberFormat::DecimalPoint];

const ENCODINGS: [TextEncoding; 5] = [
    TextEncoding::Utf8,
    TextEncoding::Windows1252,
    TextEncoding::Iso8859_15,
    TextEncoding::Utf16Le,
    TextEncoding::Utf16Be,
];

const DELIMITERS: [Delimiter; 4] = [Delimiter::Semicolon, Delimiter::Comma, Delimiter::Tab, Delimiter::Pipe];

/// The sign rules offered, by their position in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignChoice {
    Signed,
    Reversed,
    DebitCredit,
    Direction,
    SollHaben,
    AmountLessFee,
}

const SIGNS: [SignChoice; 6] = [
    SignChoice::Signed,
    SignChoice::Reversed,
    SignChoice::DebitCredit,
    SignChoice::Direction,
    SignChoice::SollHaben,
    SignChoice::AmountLessFee,
];

impl SignChoice {
    fn of(rule: &SignRule) -> Self {
        match rule {
            SignRule::Signed => SignChoice::Signed,
            SignRule::Reversed => SignChoice::Reversed,
            SignRule::DebitCredit => SignChoice::DebitCredit,
            SignRule::Direction { .. } => SignChoice::Direction,
            SignRule::SollHabenSuffix => SignChoice::SollHaben,
            SignRule::AmountPlusFee => SignChoice::AmountLessFee,
        }
    }
}

/// One text of a status or direction column and what the user (or
/// Kontofux, for a text it knows) says it means; `None` until known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueText<M> {
    pub text: String,
    pub meaning: Option<M>,
}

/// Which way a direction text says the money went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Out,
    In,
}

/// What a row of the preview shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewRow {
    /// Its row in the file, counted from 1 as a spreadsheet shows it.
    pub row: usize,
    pub title: String,
    pub subtitle: String,
    /// The amount, `None` for a row that isn't imported.
    pub amount: Option<String>,
    pub negative: bool,
    /// Why it can't be read.
    pub error: Option<String>,
}

/// How many of the rows left out at the end the preview shows.
const SHOWN_FOOTER_ROWS: usize = 10;

/// The preview of the first rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub rows: Vec<PreviewRow>,
    /// What the preview's heading says: how many rows it shows and how
    /// many of them can't be read.
    pub description: String,
    /// The rows at the end that aren't read as bookings (a total, a
    /// closing line, a booking whose date doesn't read), at most
    /// `SHOWN_FOOTER_ROWS`, and what is said about them.
    pub footer: Vec<PreviewRow>,
    pub footer_text: Option<String>,
}

/// The proposal for reading one table file and the user's changes to it.
#[derive(Debug, Clone)]
pub struct TableImport {
    table: Arc<TableRead>,
    /// What the helper was asked to read the file with.
    hints: ReadHints,
    detection: Detection,
    mapping: Mapping,
    /// The user changed something detection proposed.
    changed: bool,
    /// Whether the lists of date and number formats start with "Choose…"
    /// (detection left them open).
    date_open: bool,
    number_open: bool,
    statuses: Vec<ValueText<StatusMeaning>>,
    directions: Vec<ValueText<Way>>,
    /// A status or direction column has more texts than such a column
    /// can (it is something else).
    too_many_texts: Option<ColumnRole>,
}

/// The candidates detection recognises a table by: the user's saved
/// profiles first, then the built-in ones.
fn candidates_of<'a>(origins: &'a [ProfileOrigin], saved: &'a [SavedImportProfile]) -> Vec<ProfileCandidate<'a>> {
    let mut candidates: Vec<ProfileCandidate<'a>> =
        origins.iter().zip(saved).map(|(origin, saved)| ProfileCandidate { origin, profile: &saved.profile }).collect();
    candidates.extend(builtin_candidates());
    candidates
}

impl TableImport {
    /// Detects how to read `table`, which the helper read with `hints`;
    /// amounts whose row names no currency are in `currency` (the file's,
    /// else the account's, else euros) until [`Self::set_currency`].
    pub fn new(
        table: TableRead,
        hints: ReadHints,
        saved: &[SavedImportProfile],
        currency: Option<Currency>,
        today: Date,
    ) -> Self {
        let origins: Vec<ProfileOrigin> = saved.iter().map(|saved| ProfileOrigin::Saved(saved.id)).collect();
        let detection = kontofux_import::detect(&table, &candidates_of(&origins, saved), today);
        let currency = detection.currency.or(currency).unwrap_or(Currency::EUR);
        let mapping = detection.mapping(currency, today);
        let mut import = TableImport {
            table: Arc::new(table),
            hints,
            date_open: detection.date_format.is_none(),
            number_open: detection.number_format.is_none(),
            detection,
            mapping,
            changed: false,
            statuses: Vec::new(),
            directions: Vec::new(),
            too_many_texts: None,
        };
        import.read_value_texts();
        import
    }

    pub fn table(&self) -> &Arc<TableRead> {
        &self.table
    }

    pub fn mapping(&self) -> &Mapping {
        &self.mapping
    }

    /// The profile the table was recognised by.
    pub fn profile(&self) -> Option<&ProfileMatch> {
        self.detection.profile.as_ref()
    }

    /// The hints to read the file again with once, if detection says that
    /// may read it better (the encoding of the profile it matched, another
    /// delimiter where nothing was found) and the file wasn't read with
    /// them already.
    pub fn better_hints(&self) -> Option<ReadHints> {
        let reread = self.detection.reread?;
        let hints = ReadHints {
            encoding: reread.encoding.or(self.hints.encoding),
            delimiter: reread.delimiter.or(self.hints.delimiter),
            ..self.hints
        };
        (hints != self.hints).then_some(hints)
    }

    /// What the banner says about how the table was recognised.
    pub fn banner(&self) -> String {
        match &self.detection.profile {
            // Translators: {name} is the name of an import profile, e.g.
            // "Sparkasse CSV-CAMT V2" or one the user saved.
            Some(found) if found.exact => {
                gettext("Recognised as “{name}”: its settings are applied.").replace("{name}", &found.name)
            }
            Some(found) => gettext("Similar to “{name}”: its settings are applied. Check the columns.")
                .replace("{name}", &found.name),
            None => gettext("Unknown format: check the columns."),
        }
    }

    // -----------------------------------------------------------------
    // The file
    // -----------------------------------------------------------------

    pub fn encoding_labels() -> Vec<String> {
        ENCODINGS.iter().map(|encoding| encoding_label(*encoding)).collect()
    }

    pub fn encoding_position(&self) -> u32 {
        position_of(&ENCODINGS, &self.table.encoding)
    }

    /// The hints to read the file again with in the encoding at `position`;
    /// `None` if it is the one it was read in.
    pub fn hints_for_encoding(&self, position: u32) -> Option<ReadHints> {
        let encoding = *ENCODINGS.get(position as usize)?;
        (encoding != self.table.encoding).then_some(ReadHints { encoding: Some(encoding), ..self.hints })
    }

    pub fn delimiter_labels() -> Vec<String> {
        DELIMITERS.iter().map(|delimiter| delimiter_label(*delimiter)).collect()
    }

    pub fn delimiter_position(&self) -> u32 {
        position_of(&DELIMITERS, &self.table.dialect.delimiter)
    }

    /// The hints to read the file again with, split at the delimiter at
    /// `position`; `None` if it is the one it was split at.
    pub fn hints_for_delimiter(&self, position: u32) -> Option<ReadHints> {
        let delimiter = *DELIMITERS.get(position as usize)?;
        (delimiter != self.table.dialect.delimiter).then_some(ReadHints { delimiter: Some(delimiter), ..self.hints })
    }

    /// How many rows the file has.
    pub fn row_count(&self) -> usize {
        self.table.rows.len()
    }

    /// The header's row, counted from 1; 0 for none.
    pub fn header_row(&self) -> usize {
        self.mapping.header_row.map_or(0, |row| row + 1)
    }

    /// Sets the header to row `row` (counted from 1; 0: no header). The
    /// first booking row follows it if it was before.
    pub fn set_header_row(&mut self, row: usize) {
        let header = row.checked_sub(1).filter(|row| *row < self.table.rows.len());
        if header == self.mapping.header_row {
            return;
        }
        self.mapping.header_row = header;
        if let Some(header) = header {
            self.mapping.first_row = self.mapping.first_row.max(header + 1);
        }
        self.changed = true;
        self.find_end();
        self.read_value_texts();
    }

    /// The first row with a booking, counted from 1.
    pub fn first_row(&self) -> usize {
        self.mapping.first_row + 1
    }

    /// Makes row `row` (counted from 1, after the header) the first with a
    /// booking.
    pub fn set_first_row(&mut self, row: usize) {
        let least = self.mapping.header_row.map_or(0, |header| header + 1);
        let first = row.saturating_sub(1).max(least).min(self.table.rows.len());
        if first == self.mapping.first_row {
            return;
        }
        self.mapping.first_row = first;
        self.changed = true;
        self.find_end();
        self.read_value_texts();
    }

    // -----------------------------------------------------------------
    // The columns
    // -----------------------------------------------------------------

    pub fn column_count(&self) -> usize {
        self.mapping.columns.len()
    }

    pub fn role_labels() -> Vec<String> {
        ROLES.iter().map(|role| role_label(*role)).collect()
    }

    /// The name of column `column`: its header, else its number.
    pub fn column_title(&self, column: usize) -> String {
        let header = self.mapping.header_row.and_then(|row| self.table.rows.get(row)).and_then(|row| row.cell(column));
        match header.map(str::trim).filter(|header| !header.is_empty()) {
            Some(header) => header.to_owned(),
            // Translators: a column of a table file without a header.
            None => gettext("Column {n}").replace("{n}", &(column + 1).to_string()),
        }
    }

    /// What the row of column `column` says below its name: a value of it
    /// from the file and, for detection's proposal, how sure it is.
    pub fn column_subtitle(&self, column: usize) -> String {
        let sample = self
            .data_rows()
            .take(20)
            .filter_map(|row| row.cell(column))
            .map(str::trim)
            .find(|cell| !cell.is_empty())
            .map(|cell| quoted(cell, 32));
        let guess = self.detection.columns.get(column).filter(|guess| guess.role == self.mapping.columns[column]);
        let confidence = guess.and_then(|guess| confidence_label(guess.confidence));
        [sample, confidence].into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }

    pub fn role_position(&self, column: usize) -> u32 {
        self.mapping.columns.get(column).map_or(0, |role| position_of(&ROLES, role))
    }

    /// Gives column `column` the role at `position`. A role a table has
    /// one column of is taken from the column that had it; returns those
    /// columns, whose rows must show it.
    pub fn set_role(&mut self, column: usize, position: u32) -> Vec<usize> {
        let (Some(&role), true) = (ROLES.get(position as usize), column < self.mapping.columns.len()) else {
            return Vec::new();
        };
        if self.mapping.columns[column] == role {
            return Vec::new();
        }
        let mut others = Vec::new();
        if !matches!(role, ColumnRole::Purpose | ColumnRole::Ignore) {
            for (index, other) in self.mapping.columns.iter_mut().enumerate() {
                if index != column && *other == role {
                    *other = ColumnRole::Ignore;
                    others.push(index);
                }
            }
        }
        let date_column = |roles: &[ColumnRole]| roles.iter().position(|role| *role == ColumnRole::BookingDate);
        let before = date_column(&self.mapping.columns);
        self.mapping.columns[column] = role;
        self.changed = true;
        if date_column(&self.mapping.columns) != before {
            self.find_end();
        }
        self.read_value_texts();
        others
    }

    // -----------------------------------------------------------------
    // The values
    // -----------------------------------------------------------------

    /// The date formats offered; the first is "Choose…" where detection
    /// left the order of day and month open.
    pub fn date_format_labels(&self) -> Vec<String> {
        let placeholder = self.date_open.then(choose_label);
        placeholder.into_iter().chain(DATE_FORMATS.iter().map(|format| date_format_label(*format))).collect()
    }

    pub fn date_format_position(&self) -> u32 {
        let offset = u32::from(self.date_open);
        match self.mapping.date_format {
            Some(format) => position_of(&DATE_FORMATS, &format) + offset,
            None => 0,
        }
    }

    pub fn set_date_format(&mut self, position: u32) {
        let format = match position.checked_sub(u32::from(self.date_open)) {
            Some(index) => DATE_FORMATS.get(index as usize).copied(),
            None => None,
        };
        if format != self.mapping.date_format {
            self.mapping.date_format = format;
            self.changed = true;
            self.find_end();
            self.read_value_texts();
        }
    }

    /// Why the user must choose the date format; `None` once chosen.
    pub fn date_format_hint(&self) -> Option<String> {
        self.mapping.date_format.is_none().then(|| {
            gettext("The dates don’t tell whether the day or the month comes first. Choose the format they have.")
        })
    }

    pub fn number_format_labels(&self) -> Vec<String> {
        let placeholder = self.number_open.then(choose_label);
        placeholder.into_iter().chain(NUMBER_FORMATS.iter().map(|format| number_format_label(*format))).collect()
    }

    pub fn number_format_position(&self) -> u32 {
        let offset = u32::from(self.number_open);
        match self.mapping.number_format {
            Some(format) => position_of(&NUMBER_FORMATS, &format) + offset,
            None => 0,
        }
    }

    pub fn set_number_format(&mut self, position: u32) {
        let format = match position.checked_sub(u32::from(self.number_open)) {
            Some(index) => NUMBER_FORMATS.get(index as usize).copied(),
            None => None,
        };
        if format != self.mapping.number_format {
            self.mapping.number_format = format;
            self.changed = true;
        }
    }

    /// Why the user must choose the number format; `None` once chosen.
    pub fn number_format_hint(&self) -> Option<String> {
        self.mapping
            .number_format
            .is_none()
            .then(|| gettext("Amounts like “1,500” can be read either way. Choose how the file writes decimals."))
    }

    pub fn sign_labels() -> Vec<String> {
        SIGNS.iter().map(|sign| sign_label(*sign)).collect()
    }

    pub fn sign_position(&self) -> u32 {
        position_of(&SIGNS, &SignChoice::of(&self.mapping.sign))
    }

    pub fn set_sign(&mut self, position: u32) {
        let Some(&choice) = SIGNS.get(position as usize) else { return };
        if choice == SignChoice::of(&self.mapping.sign) {
            return;
        }
        self.mapping.sign = match choice {
            SignChoice::Signed => SignRule::Signed,
            SignChoice::Reversed => SignRule::Reversed,
            SignChoice::DebitCredit => SignRule::DebitCredit,
            SignChoice::Direction => SignRule::Direction { outgoing: Vec::new(), incoming: Vec::new() },
            SignChoice::SollHaben => SignRule::SollHabenSuffix,
            SignChoice::AmountLessFee => SignRule::AmountPlusFee,
        };
        self.changed = true;
        self.read_value_texts();
    }

    /// The texts of the status column, with what each means.
    pub fn status_texts(&self) -> &[ValueText<StatusMeaning>] {
        &self.statuses
    }

    /// "Choose…", then the meanings a status text can have.
    pub fn status_meaning_labels() -> Vec<String> {
        [choose_label(), gettext("Booked"), gettext("Pending"), gettext("Not a Booking (Left Out)")].into()
    }

    pub fn status_meaning_position(&self, index: usize) -> u32 {
        match self.statuses.get(index).and_then(|text| text.meaning) {
            None => 0,
            Some(StatusMeaning::Booked) => 1,
            Some(StatusMeaning::Pending) => 2,
            Some(StatusMeaning::Skip) => 3,
        }
    }

    pub fn set_status_meaning(&mut self, index: usize, position: u32) {
        let meaning = match position {
            1 => Some(StatusMeaning::Booked),
            2 => Some(StatusMeaning::Pending),
            3 => Some(StatusMeaning::Skip),
            _ => None,
        };
        let Some(text) = self.statuses.get_mut(index) else { return };
        if text.meaning != meaning {
            text.meaning = meaning;
            self.changed = true;
            self.apply_statuses();
        }
    }

    /// The texts of the direction column, with which way each says.
    pub fn direction_texts(&self) -> &[ValueText<Way>] {
        &self.directions
    }

    pub fn direction_labels() -> Vec<String> {
        [choose_label(), gettext("Money Out"), gettext("Money In")].into()
    }

    pub fn direction_position(&self, index: usize) -> u32 {
        match self.directions.get(index).and_then(|text| text.meaning) {
            None => 0,
            Some(Way::Out) => 1,
            Some(Way::In) => 2,
        }
    }

    pub fn set_direction(&mut self, index: usize, position: u32) {
        let way = match position {
            1 => Some(Way::Out),
            2 => Some(Way::In),
            _ => None,
        };
        let Some(text) = self.directions.get_mut(index) else { return };
        if text.meaning != way {
            text.meaning = way;
            self.changed = true;
            self.apply_directions();
        }
    }

    /// A text of a status or direction column as its row shows it.
    pub fn value_title(text: &str) -> String {
        if text.trim().is_empty() {
            // Translators: a cell of a table file without a text.
            gettext("Empty cell")
        } else {
            quoted(text, 48)
        }
    }

    /// Reads the texts of the status column and (for the direction rule)
    /// of the direction column again, keeping what is known of them.
    fn read_value_texts(&mut self) {
        self.too_many_texts = None;
        let status = self.mapping.columns.iter().position(|role| *role == ColumnRole::Status);
        self.statuses = match status.map(|column| self.texts_of(column, MAX_STATUS_VALUES)) {
            Some(Some(texts)) => texts
                .into_iter()
                .map(|text| {
                    let known = self.mapping.status_values.iter().find(|value| same_status(&value.text, &text));
                    let meaning = known.map(|value| value.meaning).or_else(|| known_status(&text));
                    ValueText { text, meaning }
                })
                .collect(),
            Some(None) => {
                self.too_many_texts = Some(ColumnRole::Status);
                Vec::new()
            }
            None => Vec::new(),
        };
        self.apply_statuses();

        let direction = self.mapping.columns.iter().position(|role| *role == ColumnRole::Direction);
        let SignRule::Direction { outgoing, incoming } = &self.mapping.sign else {
            self.directions = Vec::new();
            return;
        };
        let is_in = |texts: &[String], text: &str| texts.iter().any(|t| token(t) == token(text));
        self.directions = match direction.map(|column| self.texts_of(column, 2 * MAX_DIRECTION_TEXTS)) {
            Some(Some(texts)) => texts
                .into_iter()
                .filter(|text| !token(text).is_empty())
                .map(|text| {
                    let meaning = if is_in(outgoing, &text) {
                        Some(Way::Out)
                    } else if is_in(incoming, &text) {
                        Some(Way::In)
                    } else {
                        known_direction(&text).map(|out| if out { Way::Out } else { Way::In })
                    };
                    ValueText { text, meaning }
                })
                .collect(),
            Some(None) => {
                self.too_many_texts = Some(ColumnRole::Direction);
                Vec::new()
            }
            None => Vec::new(),
        };
        self.apply_directions();
    }

    /// The different texts of column `column` in the booking rows, in the
    /// order they first come; `None` if there are more than `most`.
    fn texts_of(&self, column: usize, most: usize) -> Option<Vec<String>> {
        let mut texts: Vec<String> = Vec::new();
        for row in self.data_rows() {
            let text = row.cell(column).unwrap_or_default().trim();
            if !texts.iter().any(|known| same_status(known, text)) {
                if texts.len() == most {
                    return None;
                }
                texts.push(text.to_owned());
            }
        }
        Some(texts)
    }

    /// The mapping's status texts: those of the file the user (or
    /// Kontofux) gave a meaning, and those a profile knows that this file
    /// doesn't have.
    fn apply_statuses(&mut self) {
        let in_file = |text: &str| self.statuses.iter().any(|known| same_status(&known.text, text));
        let mut values: Vec<StatusValue> =
            self.mapping.status_values.iter().filter(|value| !in_file(&value.text)).cloned().collect();
        values.extend(
            self.statuses
                .iter()
                .filter_map(|text| Some(StatusValue { text: text.text.clone(), meaning: text.meaning? })),
        );
        values.truncate(MAX_STATUS_VALUES);
        self.mapping.status_values = values;
    }

    fn apply_directions(&mut self) {
        let SignRule::Direction { outgoing, incoming } = &mut self.mapping.sign else { return };
        let of = |way: Way| -> Vec<String> {
            self.directions
                .iter()
                .filter(|text| text.meaning == Some(way))
                .map(|text| text.text.clone())
                .take(MAX_DIRECTION_TEXTS)
                .collect()
        };
        (*outgoing, *incoming) = (of(Way::Out), of(Way::In));
    }

    /// Where the booking rows end, for the mapping as it is now.
    fn find_end(&mut self) {
        self.mapping.end_row = booking_end(&self.mapping, &self.table);
    }

    fn data_rows(&self) -> impl Iterator<Item = &kontofux_banking::TableRow> + '_ {
        let end = self.mapping.end_row.min(self.table.rows.len());
        self.table.rows[self.mapping.first_row.min(end)..end].iter()
    }

    /// The currency of amounts whose row names none.
    pub fn currency(&self) -> Currency {
        self.mapping.currency
    }

    /// Whether the file says which currency its amounts are in (else they
    /// are read in the account's).
    pub fn names_currency(&self) -> bool {
        self.detection.currency.is_some() || self.mapping.columns.contains(&ColumnRole::Currency)
    }

    pub fn set_currency(&mut self, currency: Currency) {
        self.mapping.currency = currency;
    }

    // -----------------------------------------------------------------
    // Ready, preview, import
    // -----------------------------------------------------------------

    /// What keeps the table from being imported; `None` if nothing does.
    pub fn problem(&self) -> Option<String> {
        if let Err(problem) = self.mapping.check() {
            return Some(mapping_problem_text(problem));
        }
        if let Some(role) = self.too_many_texts {
            return Some(
                gettext("The column “{role}” has too many different texts. Choose another column for it.")
                    .replace("{role}", &role_label(role)),
            );
        }
        if self.statuses.iter().any(|text| text.meaning.is_none()) {
            return Some(gettext("Choose what each status of the file means."));
        }
        if matches!(self.mapping.sign, SignRule::Direction { .. })
            && (self.directions.is_empty() || self.directions.iter().any(|text| text.meaning.is_none()))
        {
            return Some(gettext("Choose which way each text of the direction column says the money went."));
        }
        None
    }

    /// The first rows as they would be imported (on every change).
    pub fn preview(&self, settings: Settings) -> Preview {
        let (footer, footer_text) = self.footer();
        let rows = match self.mapping.preview(&self.table, PREVIEW_ROWS) {
            Ok(rows) => rows,
            Err(problem) => {
                return Preview { rows: Vec::new(), description: mapping_problem_text(problem), footer, footer_text }
            }
        };
        let shown: Vec<PreviewRow> =
            rows.into_iter().map(|(index, outcome)| self.preview_row(index, outcome, settings)).collect();
        let failed = shown.iter().filter(|row| row.error.is_some()).count();
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        let mut description =
            ngettext("The first row of the file", "The first {n} rows of the file", count(shown.len()))
                .replace("{n}", &shown.len().to_string());
        if failed > 0 {
            description = format!(
                "{description}. {}",
                ngettext("{n} of them can’t be read.", "{n} of them can’t be read.", count(failed))
                    .replace("{n}", &failed.to_string())
            );
        }
        Preview { rows: shown, description, footer, footer_text }
    }

    /// The rows after the bookings, as the preview shows them.
    fn footer(&self) -> (Vec<PreviewRow>, Option<String>) {
        let start = self.mapping.end_row.max(self.mapping.first_row).min(self.table.rows.len());
        let left_out = self.table.rows.len() - start;
        if left_out == 0 {
            return (Vec::new(), None);
        }
        let rows = self.table.rows[start..]
            .iter()
            .enumerate()
            .take(SHOWN_FOOTER_ROWS)
            .map(|(offset, row)| {
                let cells: Vec<&str> = row.cells().map(str::trim).filter(|cell| !cell.is_empty()).collect();
                let shown: String = cells.join(" · ").chars().take(120).collect();
                PreviewRow {
                    row: start + offset + 1,
                    title: gettext("Row {n}").replace("{n}", &(start + offset + 1).to_string()),
                    subtitle: shown,
                    amount: None,
                    negative: false,
                    error: None,
                }
            })
            .collect();
        let text = ngettext(
            "The last row of the file isn’t read as a booking and is left out: a total, a closing line, or a booking whose date doesn’t read.",
            "The last {n} rows of the file aren’t read as bookings and are left out: totals, closing lines, or bookings whose date doesn’t read.",
            u32::try_from(left_out).unwrap_or(u32::MAX),
        )
        .replace("{n}", &left_out.to_string());
        (rows, Some(text))
    }

    fn preview_row(&self, index: usize, outcome: RowOutcome, settings: Settings) -> PreviewRow {
        let row = index + 1;
        // Translators: a row of a table file, counted from 1.
        let row_title = || gettext("Row {n}").replace("{n}", &row.to_string());
        match outcome {
            RowOutcome::Booking(tx) => {
                let purpose = tx.purpose.trim();
                let name = tx.counterparty_name.as_deref().or(tx.booking_text.as_deref()).map(str::trim);
                let (title, purpose) = match name.filter(|name| !name.is_empty()) {
                    Some(name) => (name.to_owned(), (!purpose.is_empty()).then_some(purpose)),
                    None if !purpose.is_empty() => (purpose.to_owned(), None),
                    None => (row_title(), None),
                };
                let pending = (tx.status == kontofux_core::BookingStatus::Pending).then(|| gettext("Pending"));
                let subtitle = [Some(format_date(tx.booking_date)), purpose.map(str::to_owned), pending]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ");
                PreviewRow {
                    row,
                    title,
                    subtitle,
                    amount: Some(amount_text(tx.amount, settings)),
                    negative: tx.amount.is_negative(),
                    error: None,
                }
            }
            RowOutcome::Skipped => PreviewRow {
                row,
                title: row_title(),
                subtitle: gettext("Not a booking by its status: left out"),
                amount: None,
                negative: false,
                error: None,
            },
            RowOutcome::Failed(error) => {
                let text = self.row_error_text(&error);
                PreviewRow {
                    row,
                    title: row_title(),
                    subtitle: text.clone(),
                    amount: None,
                    negative: false,
                    error: Some(text),
                }
            }
        }
    }

    /// Why a row can't be read, naming its column and value.
    pub fn row_error_text(&self, error: &RowError) -> String {
        let value = error
            .column
            .and_then(|column| self.table.rows.get(error.row).and_then(|row| row.cell(column)))
            .map(str::trim)
            .unwrap_or_default();
        let column = error.column.map(|column| self.column_title(column)).unwrap_or_default();
        row_problem_text(error.problem, &quoted(value, 32), &column)
    }

    /// The mapping and the table, to map every row on a worker.
    pub fn job(&self) -> TableJob {
        TableJob { table: Arc::clone(&self.table), mapping: self.mapping.clone() }
    }

    /// The profile the import records it was read with: the recognised
    /// one, unless the user changed what it proposed.
    pub fn profile_used(&self) -> Option<ProfileUsed> {
        if self.changed {
            return None;
        }
        Some(match &self.detection.profile.as_ref()?.origin {
            ProfileOrigin::Saved(id) => ProfileUsed::Saved(*id),
            ProfileOrigin::BuiltIn { id, version } => ProfileUsed::BuiltIn { id: id.clone(), version: *version },
        })
    }

    /// The user's saved profile the table was recognised by, if any.
    pub fn saved_profile(&self) -> Option<u64> {
        match self.detection.profile.as_ref()?.origin {
            ProfileOrigin::Saved(id) => Some(id),
            ProfileOrigin::BuiltIn { .. } => None,
        }
    }

    /// Whether the mapping can be saved as a profile: a profile recognises
    /// files by their header.
    pub fn can_save_profile(&self) -> bool {
        self.mapping.header_row.is_some()
    }

    /// The name a saved profile gets unless the user gives another: the
    /// recognised profile's.
    pub fn profile_name(&self) -> String {
        self.detection.profile.as_ref().map(|found| found.name.clone()).unwrap_or_default()
    }

    /// The text of the switch that saves the mapping: it updates the
    /// user's profile the table was recognised by, else saves a new one.
    pub fn save_title(&self) -> String {
        match self.saved_profile() {
            Some(_) => gettext("Update the Profile"),
            None => gettext("Save as Profile"),
        }
    }

    /// What the import does with profiles: saves the mapping as `name` if
    /// `save`, else notes the account for the user's recognised profile.
    ///
    /// # Errors
    ///
    /// What keeps the mapping from being saved, as the dialog says it.
    pub fn profile_save(&self, save: bool, name: &str) -> Result<Option<ProfileSave>, String> {
        if !save {
            return Ok(self.saved_profile().filter(|_| !self.changed).map(ProfileSave::LastAccount));
        }
        let name = name.trim();
        if name.is_empty() {
            return Err(gettext("Enter a name for the profile."));
        }
        let profile = self.mapping.to_profile(&self.table, name).map_err(|problem| match problem {
            MappingProblem::NoRows if self.mapping.header_row.is_none() => {
                gettext("Without a header row the columns can’t be saved as a profile.")
            }
            problem => mapping_problem_text(problem),
        })?;
        profile.check().map_err(|_| gettext("These settings can’t be saved as a profile."))?;
        Ok(Some(match self.saved_profile() {
            Some(id) => ProfileSave::Update { id, profile },
            None => ProfileSave::New(profile),
        }))
    }
}

/// The table and mapping of an import, to map every row on a worker.
#[derive(Debug, Clone)]
pub struct TableJob {
    table: Arc<TableRead>,
    mapping: Mapping,
}

/// Every row of a table, mapped, as the statement to import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableStatement {
    pub statement: ParsedStatement,
    /// The rows that can't be read: left out and counted.
    pub unreadable: Vec<RowError>,
}

impl TableJob {
    /// Maps every row (on a worker: up to 200 000 rows).
    ///
    /// # Errors
    ///
    /// What the mapping misses to read any row.
    pub fn run(self) -> Result<TableStatement, MappingProblem> {
        let mapped = self.mapping.map_table(&self.table)?;
        let mut statement = table_statement(mapped.account, ImportFormat::Csv);
        statement.skipped_entries = mapped.errors.len();
        Ok(TableStatement { statement, unreadable: mapped.errors })
    }
}

/// What the dialog says about rows of a file that can't be read, before
/// importing the others.
pub fn unreadable_text(unreadable: usize) -> Option<String> {
    (unreadable > 0).then(|| {
        ngettext(
            "{n} row of the file can’t be read and is left out.",
            "{n} rows of the file can’t be read and are left out.",
            u32::try_from(unreadable).unwrap_or(u32::MAX),
        )
        .replace("{n}", &unreadable.to_string())
    })
}

fn position_of<T: PartialEq>(list: &[T], item: &T) -> u32 {
    list.iter().position(|known| known == item).map_or(0, |index| index as u32)
}

/// `text` in quotes, cut after `most` characters.
fn quoted(text: &str, most: usize) -> String {
    let mut shown: String = text.chars().take(most).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    // Translators: a value from a file, quoted.
    gettext("“{text}”").replace("{text}", &shown)
}

fn choose_label() -> String {
    // Translators: the first entry of a list nothing is chosen in yet.
    gettext("Choose…")
}

fn confidence_label(confidence: u8) -> Option<String> {
    match confidence {
        0 => None,
        // Translators: how sure Kontofux is about what a column of a file
        // holds.
        80.. => Some(pgettext("column", "Certain")),
        50.. => Some(pgettext("column", "Likely")),
        _ => Some(pgettext("column", "Uncertain")),
    }
}

pub fn role_label(role: ColumnRole) -> String {
    match role {
        ColumnRole::Ignore => gettext("Not Imported"),
        ColumnRole::BookingDate => gettext("Booking Date"),
        ColumnRole::ValueDate => gettext("Value Date"),
        ColumnRole::Amount => gettext("Amount"),
        ColumnRole::Debit => gettext("Money Out (Debit)"),
        ColumnRole::Credit => gettext("Money In (Credit)"),
        ColumnRole::Direction => gettext("Direction (Out or In)"),
        ColumnRole::Currency => gettext("Currency"),
        ColumnRole::Counterparty => gettext("Payer or Payee"),
        ColumnRole::Payer => gettext("Payer"),
        ColumnRole::Payee => gettext("Payee"),
        ColumnRole::CounterpartyIban => gettext("Payer’s or Payee’s IBAN"),
        ColumnRole::CounterpartyBic => gettext("Payer’s or Payee’s BIC"),
        ColumnRole::Purpose => gettext("Purpose"),
        ColumnRole::BookingText => gettext("Booking Text"),
        ColumnRole::EndToEndReference => gettext("End-to-End Reference"),
        ColumnRole::MandateReference => gettext("Mandate Reference"),
        ColumnRole::CreditorId => gettext("Creditor ID"),
        // Translators: the bank's own reference of each booking.
        ColumnRole::Reference => gettext("Booking Reference"),
        ColumnRole::Status => gettext("Status"),
        ColumnRole::Balance => gettext("Balance After the Booking"),
        ColumnRole::Fee => gettext("Fee"),
        ColumnRole::OriginalAmount => gettext("Original Amount"),
        ColumnRole::OriginalCurrency => gettext("Original Currency"),
        ColumnRole::CardHolder => gettext("Card Holder"),
    }
}

/// A date format as it writes the last day of 2026.
pub fn date_format_label(format: DateFormat) -> String {
    let separator = |separator: DateSeparator| match separator {
        DateSeparator::Dot => '.',
        DateSeparator::Dash => '-',
        DateSeparator::Slash => '/',
    };
    match format {
        DateFormat::DayMonthYear(s) => format!("31{0}12{0}2026", separator(s)),
        DateFormat::DayMonthShortYear(s) => format!("31{0}12{0}26", separator(s)),
        DateFormat::MonthDayYear(s) => format!("12{0}31{0}2026", separator(s)),
        DateFormat::MonthDayShortYear(s) => format!("12{0}31{0}26", separator(s)),
        DateFormat::YearMonthDay(s) => format!("2026{0}12{0}31", separator(s)),
        // Translators: a date with a time, as files write it.
        DateFormat::IsoTimestamp => gettext("2026-12-31T10:15 (with time)"),
    }
}

fn number_format_label(format: NumberFormat) -> String {
    match format {
        // Translators: how a file writes amounts.
        NumberFormat::DecimalComma => gettext("1.234,56 (Decimal Comma)"),
        NumberFormat::DecimalPoint => gettext("1,234.56 (Decimal Point)"),
    }
}

fn sign_label(sign: SignChoice) -> String {
    match sign {
        SignChoice::Signed => gettext("Minus Means Money Out"),
        // Translators: e.g. credit card statements, which show charges as
        // positive amounts.
        SignChoice::Reversed => gettext("Minus Means Money In"),
        SignChoice::DebitCredit => gettext("Separate Columns for Out and In"),
        SignChoice::Direction => gettext("A Column Says Out or In"),
        // Translators: "S" (Soll) and "H" (Haben) after an amount, as
        // German banks write them.
        SignChoice::SollHaben => gettext("S or H After the Amount"),
        SignChoice::AmountLessFee => gettext("Amount Less the Fee"),
    }
}

fn encoding_label(encoding: TextEncoding) -> String {
    match encoding {
        TextEncoding::Utf8 => "UTF-8".to_owned(),
        TextEncoding::Utf16Le => gettext("UTF-16 (Little Endian)"),
        TextEncoding::Utf16Be => gettext("UTF-16 (Big Endian)"),
        TextEncoding::Windows1252 => gettext("Western (Windows-1252)"),
        TextEncoding::Iso8859_15 => gettext("Western (ISO 8859-15)"),
    }
}

fn delimiter_label(delimiter: Delimiter) -> String {
    match delimiter {
        Delimiter::Semicolon => gettext("Semicolon"),
        Delimiter::Comma => gettext("Comma"),
        Delimiter::Tab => gettext("Tab"),
        Delimiter::Pipe => gettext("Vertical Bar"),
    }
}

/// What a mapping misses, as the dialog says it.
pub fn mapping_problem_text(problem: MappingProblem) -> String {
    match problem {
        MappingProblem::NoDateColumn => gettext("Choose the column with the booking date."),
        MappingProblem::NoDateFormat => gettext("Choose the date format."),
        MappingProblem::NoNumberFormat => gettext("Choose how the file writes decimals."),
        MappingProblem::NoAmountColumn => gettext("Choose the column with the amount."),
        MappingProblem::NoDirectionColumn => gettext("Choose the column that says whether money went out or came in."),
        MappingProblem::NoFeeColumn => gettext("Choose the column with the fee."),
        MappingProblem::NoRows => gettext("There are no booking rows: check the header and the first booking row."),
    }
}

/// Why a row can't be read: `value` is its cell (quoted), `column` its
/// column's name.
fn row_problem_text(problem: RowProblem, value: &str, column: &str) -> String {
    let text = match problem {
        RowProblem::MissingDate => gettext("No booking date"),
        // Translators: {value} is a quoted cell of a file, {column} the
        // name of its column.
        RowProblem::InvalidDate => gettext("{value} in “{column}” is not a date of the chosen format"),
        RowProblem::MissingAmount => gettext("No amount"),
        RowProblem::InvalidAmount => gettext("{value} in “{column}” is not an amount of the chosen format"),
        RowProblem::DebitAndCredit => gettext("Amounts both for money out and for money in"),
        RowProblem::UnknownDirection => gettext("{value} in “{column}” doesn’t say whether money went out or came in"),
        RowProblem::UnknownStatus => gettext("The status {value} has no meaning chosen"),
        RowProblem::InvalidCurrency => gettext("{value} in “{column}” is not a currency"),
        RowProblem::OtherCurrency => gettext("{value} in “{column}” is in another currency than the row"),
        RowProblem::AmountTooLarge => gettext("The amount is too large"),
    };
    text.replace("{value}", value).replace("{column}", column)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_banking::{Dialect, EncodingSource, TableRow};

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

    fn import(rows: &[&[&str]]) -> TableImport {
        TableImport::new(table(rows), ReadHints::default(), &[], None, TODAY)
    }

    /// An unknown bank's file, read by detection alone.
    fn unknown_bank() -> TableImport {
        import(&[
            &["Buchungstag", "Empfänger", "Verwendungszweck", "Betrag"],
            &["01.12.2026", "REWE Markt", "Einkauf", "-54,10"],
            &["02.12.2026", "Arbeitgeber GmbH", "Gehalt", "2.500,00"],
        ])
    }

    fn settings() -> Settings {
        Settings::default()
    }

    #[test]
    fn an_unknown_format_is_proposed_by_its_cells_and_previewed() {
        let import = unknown_bank();
        assert_eq!(import.banner(), "Unknown format: check the columns.");
        assert_eq!(import.problem(), None);
        assert_eq!(import.column_title(1), "Empfänger");
        assert_eq!(import.role_position(0), position_of(&ROLES, &ColumnRole::BookingDate));
        assert!(import.column_subtitle(0).starts_with("“01.12.2026”"), "{}", import.column_subtitle(0));

        let preview = import.preview(settings());
        assert_eq!(preview.description, "The first 2 rows of the file");
        let first = &preview.rows[0];
        assert_eq!((first.row, first.title.as_str(), first.negative), (2, "REWE Markt", true));
        assert_eq!(first.subtitle, format!("{} · Einkauf", format_date(Date::new(2026, 12, 1).unwrap())));
        assert!(first.amount.as_deref().is_some_and(|amount| amount.starts_with("-54")), "{first:?}");
        assert!(!preview.rows[1].negative);
    }

    /// Detection's confidence never hides a row it can't read: the preview
    /// shows each one with its reason, and the import counts them.
    #[test]
    fn rows_that_cant_be_read_are_always_shown_with_their_reason() {
        let good: Vec<[String; 2]> = (10..20).map(|day| [format!("{day}.12.2026"), "-1,00".to_owned()]).collect();
        let mut rows: Vec<&[&str]> =
            vec![&["Buchungstag", "Betrag"], &["31.13.2026", "-2,00"], &["16.12.2026", "zwei"]];
        let good: Vec<[&str; 2]> = good.iter().map(|[day, amount]| [day.as_str(), amount.as_str()]).collect();
        rows.extend(good.iter().map(|row| &row[..]));
        let import = import(&rows);
        let preview = import.preview(settings());
        assert_eq!(preview.description, "The first 12 rows of the file. 2 of them can’t be read.");
        let error = |row: usize| preview.rows[row].error.as_deref();
        assert_eq!(error(0), Some("“31.13.2026” in “Buchungstag” is not a date of the chosen format"));
        assert_eq!(preview.rows[0].title, "Row 2");
        assert_eq!(error(1), Some("“zwei” in “Betrag” is not an amount of the chosen format"));

        let mapped = import.job().run().unwrap();
        assert_eq!((mapped.statement.transactions.len(), mapped.unreadable.len()), (10, 2));
        assert_eq!(mapped.statement.skipped_entries, 2, "recorded as unreadable");
        assert_eq!(unreadable_text(2).as_deref(), Some("2 rows of the file can’t be read and are left out."));
        assert_eq!(unreadable_text(0), None);
    }

    /// Rows left out at the end are shown and said; changing the date
    /// format finds the end again (review of slice 5, 6).
    #[test]
    fn rows_left_out_at_the_end_are_shown_and_follow_the_date_format() {
        let mut import = import(&[
            &["Buchungstag", "Betrag"],
            &["15.12.2026", "-1,00"],
            &["16.12.2026", "-2,00"],
            &["Summe", "-3,00"],
        ]);
        let preview = import.preview(settings());
        assert_eq!(preview.rows.len(), 2);
        assert_eq!(preview.footer.len(), 1);
        assert_eq!((preview.footer[0].row, preview.footer[0].subtitle.as_str()), (4, "Summe · -3,00"));
        assert!(preview.footer_text.as_deref().is_some_and(|text| text.starts_with("The last row")));

        // A format none of the dates has: no row is a booking by its date.
        let iso =
            position_of(&DATE_FORMATS, &DateFormat::YearMonthDay(DateSeparator::Dash)) + u32::from(import.date_open);
        import.set_date_format(iso);
        assert_eq!(import.mapping().end_row, 4, "a table of no booking keeps its rows, to show why");
        assert!(import.preview(settings()).footer.is_empty());
        import.set_date_format(
            position_of(&DATE_FORMATS, &DateFormat::DayMonthYear(DateSeparator::Dot)) + u32::from(import.date_open),
        );
        assert_eq!(import.mapping().end_row, 3);
    }

    #[test]
    fn a_role_a_table_has_one_column_of_moves() {
        let mut import = unknown_bank();
        let amount = position_of(&ROLES, &ColumnRole::Amount);
        let purpose = position_of(&ROLES, &ColumnRole::Purpose);

        assert_eq!(import.set_role(2, amount), [3], "the old amount column");
        assert_eq!(import.mapping().columns[3], ColumnRole::Ignore);
        assert_eq!(
            import.preview(settings()).rows[0].error.as_deref(),
            Some("“Einkauf” in “Verwendungszweck” is not an amount of the chosen format")
        );
        // Purposes may be several.
        assert_eq!(import.set_role(3, purpose), Vec::<usize>::new());
        assert_eq!(import.set_role(1, purpose), Vec::<usize>::new());
        assert_eq!(import.problem(), None, "the amount stays where it went");
        import.set_role(2, 0);
        assert_eq!(import.problem().as_deref(), Some("Choose the column with the amount."));
        assert!(import.profile_used().is_none());
    }

    /// Slash dates whose days are all at most 12 leave the order open: the
    /// user chooses, from a list that starts with "Choose…".
    #[test]
    fn what_detection_leaves_open_is_asked() {
        let mut import = import(&[&["Date", "Amount"], &["01/02/2026", "-1.50"], &["03/04/2026", "2.00"]]);
        assert_eq!(import.date_format_position(), 0);
        assert_eq!(import.date_format_labels()[0], "Choose…");
        assert!(import.date_format_hint().is_some());
        assert_eq!(import.problem().as_deref(), Some("Choose the date format."));
        assert!(import.preview(settings()).rows.is_empty());

        let month_first = position_of(&DATE_FORMATS, &DateFormat::MonthDayYear(DateSeparator::Slash)) + 1;
        import.set_date_format(month_first);
        assert_eq!(import.date_format_position(), month_first);
        assert_eq!(import.date_format_hint(), None);
        assert_eq!(import.problem(), None);
        let preview = import.preview(settings());
        assert_eq!(preview.rows[0].subtitle, format_date(Date::new(2026, 1, 2).unwrap()));
        import.set_date_format(0);
        assert_eq!(import.mapping().date_format, None, "back to open");

        // "1,500" with a comma delimiter: either decimal mark reads it.
        let mut import = TableImport::new(
            TableRead {
                dialect: Dialect { delimiter: Delimiter::Comma, quoted: true },
                ..table(&[&["Date", "Amount"], &["2026-12-01", "1,500"], &["2026-12-02", "-2,250"]])
            },
            ReadHints::default(),
            &[],
            None,
            TODAY,
        );
        assert_eq!(import.mapping().number_format, None);
        assert_eq!(import.number_format_labels()[0], "Choose…");
        assert!(import.number_format_hint().is_some());
        import.set_number_format(2);
        assert_eq!(import.mapping().number_format, Some(NumberFormat::DecimalPoint));
        assert_eq!(import.number_format_hint(), None);
    }

    /// Every text of a status column is asked once, an empty cell too; one
    /// Kontofux knows is preset.
    #[test]
    fn the_meaning_of_each_status_text_is_asked() {
        let mut import = import(&[
            &["Buchungstag", "Betrag", "Info"],
            &["01.12.2026", "-1,00", "Gebucht"],
            &["02.12.2026", "-2,00", "Vorgemerkt"],
            &["03.12.2026", "-3,00", "Ausstehend X"],
            &["04.12.2026", "-4,00", ""],
        ]);
        let status = position_of(&ROLES, &ColumnRole::Status);
        import.set_role(2, status);
        let texts: Vec<(&str, Option<StatusMeaning>)> =
            import.status_texts().iter().map(|text| (text.text.as_str(), text.meaning)).collect();
        assert_eq!(
            texts,
            [
                ("Gebucht", Some(StatusMeaning::Booked)),
                ("Vorgemerkt", Some(StatusMeaning::Pending)),
                ("Ausstehend X", None),
                ("", None),
            ]
        );
        assert_eq!(TableImport::value_title(""), "Empty cell");
        assert_eq!(import.problem().as_deref(), Some("Choose what each status of the file means."));
        let failed = import.preview(settings()).rows.iter().filter(|row| row.error.is_some()).count();
        assert_eq!(failed, 2);

        import.set_status_meaning(2, 2);
        import.set_status_meaning(3, 3);
        assert_eq!(import.problem(), None);
        let preview = import.preview(settings());
        assert!(preview.rows[2].subtitle.ends_with("Pending"), "{:?}", preview.rows[2]);
        assert_eq!(preview.rows[3].amount, None, "left out");
        assert_eq!(import.job().run().unwrap().statement.transactions.len(), 3);

        // More texts than a status column has: it is something else.
        let rows: Vec<Vec<String>> = std::iter::once(vec!["Datum".to_owned(), "Betrag".into(), "Notiz".into()])
            .chain((0..40).map(|i| vec!["15.12.2026".to_owned(), "1,00".into(), format!("text {i}")]))
            .collect();
        let rows: Vec<Vec<&str>> = rows.iter().map(|row| row.iter().map(String::as_str).collect()).collect();
        let rows: Vec<&[&str]> = rows.iter().map(Vec::as_slice).collect();
        let mut wide = import_rows(&rows);
        wide.set_role(2, status);
        assert_eq!(wide.mapping().date_format.map(|_| ()), Some(()), "{:?}", wide.problem());
        assert!(wide.problem().is_some_and(|text| text.contains("too many different texts")));
    }

    /// A column detection didn't take for a status (it reads only the first
    /// rows): the texts Kontofux knows are preset once the user makes it one.
    #[test]
    fn known_status_texts_are_preset_in_a_column_the_user_chose() {
        let mut rows: Vec<[&str; 3]> = vec![["Buchungstag", "Betrag", "Notiz"]];
        rows.extend(std::iter::repeat_n(["01.12.2026", "-1,00", "Abc"], kontofux_import::detect::SAMPLE_ROWS + 10));
        rows.push(["02.12.2026", "-2,00", "Gebucht"]);
        let rows: Vec<&[&str]> = rows.iter().map(|row| &row[..]).collect();
        let mut import = import(&rows);
        assert_eq!((import.mapping().columns[2], import.mapping().status_values.len()), (ColumnRole::Ignore, 0));
        import.set_role(2, position_of(&ROLES, &ColumnRole::Status));
        let meanings: Vec<Option<StatusMeaning>> = import.status_texts().iter().map(|text| text.meaning).collect();
        assert_eq!(meanings, [None, Some(StatusMeaning::Booked)]);
    }

    fn import_rows(rows: &[&[&str]]) -> TableImport {
        import(rows)
    }

    #[test]
    fn a_direction_column_s_texts_say_which_way() {
        let mut import = import(&[
            &["Datum", "Betrag", "Richtung"],
            &["01.12.2026", "1,00", "Ausgang"],
            &["02.12.2026", "2,00", "Rein"],
        ]);
        import.set_role(2, position_of(&ROLES, &ColumnRole::Direction));
        import.set_sign(position_of(&SIGNS, &SignChoice::Direction));
        let ways: Vec<Option<Way>> = import.direction_texts().iter().map(|text| text.meaning).collect();
        assert_eq!(ways, [Some(Way::Out), None]);
        assert!(import.problem().is_some());
        import.set_direction(1, 2);
        assert_eq!(import.problem(), None);
        let amounts: Vec<i64> =
            import.job().run().unwrap().statement.transactions.iter().map(|tx| tx.amount.minor()).collect();
        assert_eq!(amounts, [-100, 200]);
    }

    #[test]
    fn a_built_in_profile_is_named_and_recorded_unless_changed() {
        let builtin = kontofux_import::builtin_profile("ing-giro").expect("a built-in ING profile");
        let profile = &builtin.file.profile;
        let mut header: Vec<&str> = profile.header.iter().map(String::as_str).collect();
        header.truncate(profile.columns.len());
        let row: Vec<&str> = profile
            .columns
            .iter()
            .map(|role| match role {
                ColumnRole::BookingDate | ColumnRole::ValueDate => "01.12.2026",
                ColumnRole::Amount | ColumnRole::Balance => "-1,00",
                ColumnRole::Currency => "EUR",
                _ => "x",
            })
            .collect();
        let import = import(&[&header, &row]);
        let Some(found) = import.profile() else { panic!("recognised: {:?}", import.banner()) };
        assert!(import.banner().contains(&found.name), "{}", import.banner());
        assert!(matches!(import.profile_used(), Some(ProfileUsed::BuiltIn { .. })));
        assert_eq!(import.profile_save(false, "").unwrap(), None, "nothing of the user's to note");
        assert_eq!(import.save_title(), "Save as Profile");
    }

    #[test]
    fn the_mapping_is_saved_as_a_profile_and_recognises_the_file_again() {
        let mut import = unknown_bank();
        assert_eq!(import.profile_save(true, "  ").unwrap_err(), "Enter a name for the profile.");
        let Some(ProfileSave::New(profile)) = import.profile_save(true, "My Bank").unwrap() else {
            panic!("a new profile")
        };
        assert_eq!(profile.name, "My Bank");

        let saved = [SavedImportProfile { id: 7, profile, last_account: Some(3) }];
        let rows = unknown_bank().table.rows.clone();
        let again = TableImport::new(TableRead { rows, ..table(&[]) }, ReadHints::default(), &saved, None, TODAY);
        assert_eq!(again.banner(), "Recognised as “My Bank”: its settings are applied.");
        assert_eq!(again.profile_used(), Some(ProfileUsed::Saved(7)));
        assert_eq!(again.profile_save(false, "").unwrap(), Some(ProfileSave::LastAccount(7)));
        let mut changed = again.clone();
        changed.set_sign(position_of(&SIGNS, &SignChoice::Reversed));
        assert_eq!(changed.profile_used(), None, "read otherwise than the profile says");
        assert_eq!(changed.profile_save(false, "").unwrap(), None, "not noted for a profile it didn't follow");
        assert_eq!(again.save_title(), "Update the Profile");
        assert!(matches!(again.profile_save(true, "My Bank").unwrap(), Some(ProfileSave::Update { id: 7, .. })));

        // Without a header nothing recognises the next file.
        import.set_header_row(0);
        assert!(!import.can_save_profile());
        assert!(import.profile_save(true, "My Bank").is_err());
    }

    #[test]
    fn rows_and_reading_hints() {
        let mut import = unknown_bank();
        assert_eq!((import.header_row(), import.first_row(), import.row_count()), (1, 2, 3));
        import.set_first_row(3);
        assert_eq!(import.preview(settings()).rows.len(), 1);
        import.set_first_row(1);
        assert_eq!(import.first_row(), 2, "after the header");
        import.set_header_row(0);
        import.set_first_row(1);
        assert_eq!(import.column_title(0), "Column 1");
        assert!(import.preview(settings()).rows[0].error.is_some(), "the header read as a booking");

        assert_eq!(import.hints_for_encoding(import.encoding_position()), None, "as read");
        let windows = import.hints_for_encoding(1).unwrap();
        assert_eq!(windows.encoding, Some(TextEncoding::Windows1252));
        let comma = import.hints_for_delimiter(1).unwrap();
        assert_eq!((comma.delimiter, comma.encoding), (Some(Delimiter::Comma), None));
        assert_eq!(TableImport::encoding_labels().len(), ENCODINGS.len());
        assert_eq!(TableImport::delimiter_labels().len(), DELIMITERS.len());
        assert_eq!(TableImport::role_labels().len(), ROLES.len());
    }

    #[test]
    fn amounts_without_a_currency_are_read_in_the_account_s() {
        let mut import = unknown_bank();
        assert!(!import.names_currency());
        let usd = Currency::new("USD").unwrap();
        import.set_currency(usd);
        let mapped = import.job().run().unwrap();
        assert!(mapped.statement.transactions.iter().all(|tx| tx.amount.currency() == usd));
    }

    #[test]
    fn every_role_and_format_has_a_label() {
        for role in ROLES {
            assert!(!role_label(role).is_empty());
        }
        let labels: std::collections::HashSet<String> = DATE_FORMATS.iter().map(|f| date_format_label(*f)).collect();
        assert_eq!(labels.len(), DATE_FORMATS.len(), "each format looks different");
        assert_eq!(TableImport::sign_labels().len(), SIGNS.len());
        for problem in [
            RowProblem::MissingDate,
            RowProblem::InvalidDate,
            RowProblem::MissingAmount,
            RowProblem::InvalidAmount,
            RowProblem::DebitAndCredit,
            RowProblem::UnknownDirection,
            RowProblem::UnknownStatus,
            RowProblem::InvalidCurrency,
            RowProblem::OtherCurrency,
            RowProblem::AmountTooLarge,
        ] {
            assert!(!row_problem_text(problem, "“x”", "C").contains('{'), "{problem:?}");
        }
    }
}
