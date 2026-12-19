/* detect.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Detecting how to read a table the bank helper read from a file: where
//! its header is, which rows are a preamble or a footer, what each column
//! holds (with how sure that is), how its dates, numbers and signs are
//! written, and whether a known profile describes it.
//!
//! A profile (the user's first, then the built-in ones) that matches the
//! header exactly decides everything; a similar one gives the roles by
//! column name, if it reads the file. Otherwise each column's role comes
//! from its header's words (strong), how many of its cells are of the
//! role's kind (strong) and its position (weak). A date or amount column
//! below [`PRESELECT_CONFIDENCE`] isn't chosen, nor a reference: the user
//! picks them. Nothing is guessed: dates whose day and month could be
//! either way round leave the format to the user (dot-separated dates are
//! day first, the German way), and so do amounts that read as different
//! numbers with either decimal mark.
//!
//! Only the first [`HEADER_SEARCH_ROWS`] rows are searched for the header
//! and only [`SAMPLE_ROWS`] rows after it are typed, so detection costs the
//! same for any file size.

use std::collections::HashSet;

use kontofux_banking::{EncodingSource, ReadHints, TableRead, TableRow};
use kontofux_model::import_profile::{
    ColumnRole, DateFormat, DateSeparator, Delimiter, NumberFormat, PreambleField, PreambleValue, SignRule, StatusValue,
};
use kontofux_model::{Currency, Date, ImportProfile};

use crate::header::{
    self, known_direction, known_preamble_label, known_status, preamble_label, roles_named, token, Strength,
};
use crate::mapping::{same_status, Mapping, RowOutcome};
use crate::matching::{Fingerprint, ProfileCandidate, ProfileOrigin};
use crate::values::{self, parse_amount, parse_date};

/// How many rows from the top may be a preamble before the header.
pub const HEADER_SEARCH_ROWS: usize = 64;
/// How many rows after the header are typed.
pub const SAMPLE_ROWS: usize = 500;
/// How sure a date or amount column must be to be chosen without the user.
pub const PRESELECT_CONFIDENCE: u8 = 50;
/// How sure any other role must be to be chosen.
const ASSIGN_SCORE: u32 = 40;
/// The share (per cent) of a column's cells that must be of a kind.
const KIND_SHARE_PERCENT: usize = 90;
/// The share (per cent) of the sampled rows a similar profile must read.
const SIMILAR_READ_PERCENT: usize = 90;
/// The most similar profiles tried, in the order they were found.
const MAX_SIMILAR_TRIED: usize = 8;
/// The most distinct texts a status or direction column has.
const MAX_STATUS_TEXTS: usize = 12;

/// The roles a file has at most one column of. [`ColumnRole::Purpose`]
/// may have several (joined), [`ColumnRole::Ignore`] any number.
fn is_single(role: ColumnRole) -> bool {
    !matches!(role, ColumnRole::Purpose | ColumnRole::Ignore)
}

/// What detection proposes for one column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnGuess {
    /// The header's text (normalised), empty without a header.
    pub header: String,
    pub role: ColumnRole,
    /// 0 to 100: how sure the role is (0 for an ignored column nothing
    /// was found for).
    pub confidence: u8,
}

/// How the table was recognised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileMatch {
    pub origin: ProfileOrigin,
    pub name: String,
    /// The header is exactly the profile's; else it is similar (the roles
    /// by column name, to be checked).
    pub exact: bool,
}

/// A row before the header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreambleRow {
    pub row: usize,
    /// Its label, if it is one Kontofux knows (only such labels go into a
    /// profile).
    pub label: Option<String>,
    pub field: Option<PreambleField>,
}

/// Everything detection found: a proposal for the dialog, and the mapping
/// it makes ([`Detection::mapping`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub header_row: Option<usize>,
    pub first_row: usize,
    /// The rows from here on are a footer (totals, "Abschluss"), left out.
    pub end_row: usize,
    pub columns: Vec<ColumnGuess>,
    /// `None` when the user must choose among [`Self::date_choices`] (or no
    /// date column was found).
    pub date_format: Option<DateFormat>,
    /// The formats the date column's cells fit, for the user to choose.
    pub date_choices: Vec<DateFormat>,
    /// `None` when the user must choose: amounts read as different numbers
    /// with either decimal mark (`1,500`) and no cell decides.
    pub number_format: Option<NumberFormat>,
    /// Whether some amounts show their decimal mark; else the format
    /// follows the delimiter (`;`: decimal comma), where both read every
    /// amount alike (whole numbers).
    pub number_format_certain: bool,
    pub sign: SignRule,
    /// Status texts and their meanings, as far as known.
    pub status_values: Vec<StatusValue>,
    /// Status texts of the file whose meaning the user must give.
    pub unknown_statuses: Vec<String>,
    pub preamble: Vec<PreambleRow>,
    /// The currency the amounts or a currency column name most.
    pub currency: Option<Currency>,
    pub profile: Option<ProfileMatch>,
    /// Reading the file again with these may read it better: the encoding
    /// of the profile it matched, or another delimiter when nothing was
    /// found.
    pub reread: Option<ReadHints>,
}

impl Detection {
    /// Whether the user must look at and confirm the columns before an
    /// import: always, unless a profile matched the header exactly and
    /// left nothing to ask (date and number format known, every status text
    /// known).
    pub fn must_confirm(&self) -> bool {
        let exact = self.profile.as_ref().is_some_and(|found| found.exact);
        !exact || self.date_format.is_none() || self.number_format.is_none() || !self.unknown_statuses.is_empty()
    }

    /// The mapping this proposes, for amounts in `currency` where the file
    /// names none.
    pub fn mapping(&self, currency: Currency, today: Date) -> Mapping {
        Mapping {
            header_row: self.header_row,
            first_row: self.first_row,
            end_row: self.end_row,
            columns: self.columns.iter().map(|column| column.role).collect(),
            date_format: self.date_format,
            number_format: self.number_format,
            sign: self.sign.clone(),
            status_values: self.status_values.clone(),
            metadata: self
                .preamble
                .iter()
                .filter_map(|row| Some(PreambleValue { label: row.label.clone()?, field: row.field? }))
                .collect(),
            currency,
            today,
        }
    }
}

/// Detects how to read `table`, recognising it by `profiles` (in the order
/// to prefer them: the user's first). `today` reads two-digit years.
///
/// A profile that matches the header exactly is taken. Of those that are
/// only similar, the first that reads the file (see `reads_the_file`) is
/// taken; else the cells decide, as without a profile.
pub fn detect(table: &TableRead, profiles: &[ProfileCandidate<'_>], today: Date) -> Detection {
    let search = table.rows.len().min(HEADER_SEARCH_ROWS);
    let labels: Vec<Option<String>> = table.rows[..search].iter().map(row_label).collect();
    match match_profile(table, &labels, profiles) {
        Matches::Exact(found) => from_profile(table, found, &labels, today),
        Matches::Similar(found) => {
            let by_content = detect_by_content(table, &labels, today);
            found
                .into_iter()
                .map(|found| from_profile(table, found, &labels, today))
                .find(|similar| reads_the_file(similar, &by_content, table, today))
                .unwrap_or(by_content)
        }
    }
}

/// Whether a similar profile's detection reads the table: at least
/// [`SIMILAR_READ_PERCENT`] of the sampled rows map with it (a row that
/// fails only for a status text the user is yet to name counts as read),
/// and a sign rule that the amounts alone carry (signed, reversed, amount
/// less fee) doesn't contradict a direction column, Soll/Haben letters or
/// debit and credit columns the cells show. A rule that reads a column or
/// letter of its own is checked by the rows mapping.
fn reads_the_file(similar: &Detection, by_content: &Detection, table: &TableRead, today: Date) -> bool {
    let mapping = similar.mapping(similar.currency.unwrap_or(Currency::EUR), today);
    let end = similar.end_row.min(similar.first_row.saturating_add(SAMPLE_ROWS)).min(table.rows.len());
    let sample = &table.rows[similar.first_row.min(end)..end];
    if sample.is_empty() || mapping.check().is_err() {
        return false;
    }
    let read = sample
        .iter()
        .filter(|row| match mapping.map_row(0, row) {
            RowOutcome::Failed(error) => error.problem == crate::RowProblem::UnknownStatus,
            _ => true,
        })
        .count();
    let signs_agree = match similar.sign {
        SignRule::Signed | SignRule::Reversed | SignRule::AmountPlusFee => {
            by_content.sign == SignRule::Signed || by_content.sign == similar.sign
        }
        _ => true,
    };
    read * 100 >= sample.len() * SIMILAR_READ_PERCENT && signs_agree
}

/// Detection without a profile: from the header's words and the cells.
fn detect_by_content(table: &TableRead, labels: &[Option<String>], today: Date) -> Detection {
    let rows = &table.rows;
    let header_row = find_header(table);
    let first_row = match header_row {
        Some(row) => row + 1,
        None => table_run_start(table).unwrap_or(0),
    };
    let width = header_row.map_or_else(|| rows.get(first_row).map_or(0, TableRow::len), |row| rows[row].len());
    let mut end_row = structural_end(rows, first_row, width);
    let headers: Vec<String> = (0..width)
        .map(|column| header_row.and_then(|row| rows[row].cell(column)).map(header::normalize_cell).unwrap_or_default())
        .collect();
    let typed = |end_row: usize| {
        let sample_end = end_row.min(first_row.saturating_add(SAMPLE_ROWS));
        let sample = &rows[first_row.min(sample_end)..sample_end];
        let stats: Vec<ColumnStats> = (0..width).map(|column| ColumnStats::of(sample, column)).collect();
        let columns = assign_roles(&headers, &stats);
        (sample, stats, columns)
    };
    let (mut sample, mut stats, mut columns) = typed(end_row);
    // A footer of the same width (a total) isn't of the date column's
    // kind: without it, the columns are typed again.
    if let Some(column) = position(&columns, ColumnRole::BookingDate) {
        let any_format = |cell: &str| values::date_formats().any(|format| parse_date(cell, format, today).is_some());
        let trimmed = trailing_non_bookings(rows, first_row, end_row, column, width, any_format);
        if trimmed != end_row {
            end_row = trimmed;
            (sample, stats, columns) = typed(end_row);
        }
    }

    let date_column = position(&columns, ColumnRole::BookingDate).or(position(&columns, ColumnRole::ValueDate));
    let date_choices = date_column.map(|column| stats[column].fitting_date_formats()).unwrap_or_default();
    let date_format = choose_date_format(&date_choices, date_column.map(|column| &stats[column]));
    let (number_format, number_format_certain) = choose_number_format(&columns, &stats, table.dialect.delimiter);
    let currency = most_named_currency(sample, &columns, number_format);

    let mut detection = Detection {
        header_row,
        first_row,
        end_row,
        columns: Vec::new(),
        date_format,
        date_choices,
        number_format,
        number_format_certain,
        sign: SignRule::Signed,
        status_values: Vec::new(),
        unknown_statuses: Vec::new(),
        preamble: preamble(labels, header_row.unwrap_or(first_row), &[]),
        currency,
        profile: None,
        reread: None,
    };
    detection.columns = std::mem::take(&mut columns);
    // The sign rule and the balance check map rows, which needs the
    // statuses; the footer found after them may leave out more rows.
    fill_statuses(&mut detection, table, &[]);
    detection.sign = choose_sign(&detection, sample, today, &stats);
    check_balance(&mut detection, table, today);
    detection.end_row = footer_end(&detection, table, today);
    fill_statuses(&mut detection, table, &[]);
    unselect_unsure(&mut detection.columns);
    detection.reread = reread_hints(table, &detection);
    detection
}

/// The label of a row's first non-empty cell.
fn row_label(row: &TableRow) -> Option<String> {
    preamble_label(row.cells().find(|cell| !cell.trim().is_empty())?)
}

fn position(columns: &[ColumnGuess], role: ColumnRole) -> Option<usize> {
    columns.iter().position(|column| column.role == role)
}

/// A profile found for a header row.
struct Found<'a> {
    candidate: ProfileCandidate<'a>,
    row: usize,
    columns: Vec<ColumnRole>,
    exact: bool,
}

/// The profiles found for a table.
enum Matches<'a> {
    /// One whose header is exactly a row's.
    Exact(Found<'a>),
    /// Those that are similar (none: no profile), in the order to try them.
    Similar(Vec<Found<'a>>),
}

/// The first profile whose header is exactly a row's (with its labels
/// before it), else the similar ones (each at the first row it is similar
/// to, at most [`MAX_SIMILAR_TRIED`]), searching the rows from the top.
fn match_profile<'a>(table: &TableRead, labels: &[Option<String>], profiles: &[ProfileCandidate<'a>]) -> Matches<'a> {
    let prints: Vec<Fingerprint> =
        profiles.iter().map(|candidate| Fingerprint::of_profile(candidate.profile)).collect();
    let mut similar: Vec<Found<'a>> = Vec::new();
    let mut found_similar = vec![false; profiles.len()];
    for (row_index, row) in table.rows.iter().take(labels.len()).enumerate() {
        let file = Fingerprint::new(row.cells(), labels[..row_index].iter().flatten().map(String::as_str));
        for (index, (candidate, print)) in profiles.iter().zip(&prints).enumerate() {
            if file.matches_exactly(print) {
                let columns = candidate.profile.columns.clone();
                return Matches::Exact(Found { candidate: *candidate, row: row_index, columns, exact: true });
            }
            if found_similar[index] || similar.len() >= MAX_SIMILAR_TRIED {
                continue;
            }
            if let Some(columns) = file.similar_roles(print, &candidate.profile.columns) {
                found_similar[index] = true;
                similar.push(Found { candidate: *candidate, row: row_index, columns, exact: false });
            }
        }
    }
    Matches::Similar(similar)
}

fn from_profile(table: &TableRead, found: Found<'_>, labels: &[Option<String>], today: Date) -> Detection {
    let profile = found.candidate.profile;
    let rows = &table.rows;
    let header = &rows[found.row];
    let first_row = found.row + 1;
    let confidence = if found.exact { 100 } else { 90 };
    let columns = (0..header.len())
        .map(|column| {
            let role = found.columns.get(column).copied().unwrap_or(ColumnRole::Ignore);
            let confidence = if role == ColumnRole::Ignore && !found.exact { 0 } else { confidence };
            ColumnGuess { header: header::normalize_cell(header.cell(column).unwrap_or_default()), role, confidence }
        })
        .collect();
    let end_row = structural_end(rows, first_row, header.len());
    let sample_end = end_row.min(first_row.saturating_add(SAMPLE_ROWS));
    let sample = &rows[first_row.min(sample_end)..sample_end];
    let mut detection = Detection {
        header_row: Some(found.row),
        first_row,
        end_row,
        columns,
        date_format: Some(profile.date_format),
        date_choices: vec![profile.date_format],
        number_format: Some(profile.number_format),
        number_format_certain: true,
        sign: profile.sign.clone(),
        status_values: Vec::new(),
        unknown_statuses: Vec::new(),
        preamble: preamble(labels, found.row, &profile.metadata),
        currency: None,
        profile: Some(ProfileMatch {
            origin: found.candidate.origin.clone(),
            name: profile.name.clone(),
            exact: found.exact,
        }),
        reread: None,
    };
    detection.currency = most_named_currency(sample, &detection.columns, Some(profile.number_format));
    detection.end_row = footer_end(&detection, table, today);
    fill_statuses(&mut detection, table, &profile.status_values);
    detection.reread = profile_reread(table, profile);
    detection
}

/// The status texts of the status column's cells in the sampled booking
/// rows (the footer left out): those Kontofux or `known` (a profile's) give
/// a meaning, and those the user must.
fn fill_statuses(detection: &mut Detection, table: &TableRead, known: &[StatusValue]) {
    let Some(column) = position(&detection.columns, ColumnRole::Status) else { return };
    let end = detection.end_row.min(detection.first_row.saturating_add(SAMPLE_ROWS)).min(table.rows.len());
    let stats = ColumnStats::of(&table.rows[detection.first_row.min(end)..end], column);
    (detection.status_values, detection.unknown_statuses) = statuses(&stats, known);
}

/// The rows before `header` as preamble rows: their known labels, and the
/// field each holds (by `metadata`, the profile's, else by Kontofux's
/// labels).
fn preamble(labels: &[Option<String>], header: usize, metadata: &[PreambleValue]) -> Vec<PreambleRow> {
    labels
        .iter()
        .take(header)
        .enumerate()
        .filter_map(|(row, label)| {
            let label = label.as_ref()?;
            let by_profile = metadata.iter().find(|value| token(&value.label) == token(label)).map(|value| value.field);
            let known = known_preamble_label(label);
            if by_profile.is_none() && known.is_none() {
                return Some(PreambleRow { row, label: None, field: None });
            }
            Some(PreambleRow { row, label: Some(label.clone()), field: by_profile.or(known.flatten()) })
        })
        .collect()
}

/// The header: of the first rows, the one whose cells name the most roles
/// (at least two, and a quarter of its cells), without a date or amount
/// among its cells. Else the start of the dialect's run, if its first row
/// is all text.
fn find_header(table: &TableRead) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (index, row) in table.rows.iter().take(HEADER_SEARCH_ROWS).enumerate() {
        let filled = row.cells().filter(|cell| !cell.trim().is_empty()).count();
        if filled < 2 || row.cells().any(looks_like_value) {
            continue;
        }
        let named = row.cells().filter(|cell| !roles_named(cell).is_empty()).count();
        if named >= 2 && named * 4 >= filled && best.is_none_or(|(_, most)| named > most) {
            best = Some((index, named));
        }
    }
    if let Some((index, _)) = best {
        return Some(index);
    }
    let start = table_run_start(table)?;
    let row = table.rows.get(start)?;
    (!row.cells().any(looks_like_value) && row.cells().any(|cell| !cell.trim().is_empty())).then_some(start)
}

/// Whether a cell holds a date, an amount or an IBAN rather than a name.
fn looks_like_value(cell: &str) -> bool {
    let today = Date::new(2000, 1, 1).unwrap_or(Date::MIN);
    let cell = cell.trim();
    !cell.is_empty()
        && (values::date_formats().any(|format| parse_date(cell, format, today).is_some())
            || cell.contains(|c: char| c.is_ascii_digit()) && {
                let (comma, point) = values::amount_formats(cell);
                comma || point
            }
            || values::parse_iban(cell).is_some())
}

/// Where the run of rows of the dialect the table was read with starts.
fn table_run_start(table: &TableRead) -> Option<usize> {
    let candidate = table.candidates.iter().find(|candidate| candidate.dialect == table.dialect)?;
    let start = usize::try_from(candidate.run_start).ok()?;
    (start < table.rows.len()).then_some(start)
}

/// The end of the rows before a footer of rows of another width than the
/// header's with less than half of its cells filled (a total, a closing
/// line).
fn structural_end(rows: &[TableRow], first_row: usize, width: usize) -> usize {
    let filled = |row: &TableRow| {
        let mut len = row.len();
        while len > 0 && row.cell(len - 1).is_some_and(|cell| cell.trim().is_empty()) {
            len -= 1;
        }
        len
    };
    let mut end = rows.len();
    while end > first_row && rows[end - 1].len() != width && filled(&rows[end - 1]) * 2 < width {
        end -= 1;
    }
    end
}

/// Where the booking rows of `table` end as `mapping` reads them: before a
/// footer of rows of another width with few cells filled (a total), and
/// before trailing rows whose booking date cell holds no date of the
/// mapping's format (a closing line). For the dialog, after the user changed
/// the date column or format, or the first row.
pub fn booking_end(mapping: &Mapping, table: &TableRead) -> usize {
    let width = mapping.columns.len();
    let end = structural_end(&table.rows, mapping.first_row, width);
    let column = mapping.columns.iter().position(|role| *role == ColumnRole::BookingDate);
    let (Some(column), Some(format)) = (column, mapping.date_format) else { return end };
    let is_date = |cell: &str| parse_date(cell, format, mapping.today).is_some();
    trailing_non_bookings(&table.rows, mapping.first_row, end, column, width, is_date)
}

/// The end after dropping trailing rows that are no bookings, by the
/// booking date format.
fn footer_end(detection: &Detection, table: &TableRead, today: Date) -> usize {
    let (Some(column), Some(format)) = (position(&detection.columns, ColumnRole::BookingDate), detection.date_format)
    else {
        return detection.end_row;
    };
    let is_date = |cell: &str| parse_date(cell, format, today).is_some();
    trailing_non_bookings(&table.rows, detection.first_row, detection.end_row, column, detection.columns.len(), is_date)
}

/// The end of `rows[first..end]` after dropping trailing rows that are no
/// bookings: their booking date cell (`column`) holds something but no
/// date, or is empty in a row with less than half of `width` cells filled
/// (a pending booking may have no booking date yet). A table of no booking
/// at all keeps its rows, to show why.
fn trailing_non_bookings(
    rows: &[TableRow],
    first: usize,
    end: usize,
    column: usize,
    width: usize,
    is_date: impl Fn(&str) -> bool,
) -> usize {
    let mut kept = end.min(rows.len());
    while kept > first {
        let row = &rows[kept - 1];
        let cell = row.cell(column).unwrap_or_default().trim();
        let sparse = row.cells().filter(|cell| !cell.trim().is_empty()).count() * 2 < width;
        if is_date(cell) || cell.is_empty() && !sparse {
            break;
        }
        kept -= 1;
    }
    if kept == first {
        end
    } else {
        kept
    }
}

/// What the sampled cells of one column are.
#[derive(Debug, Default)]
struct ColumnStats {
    filled: usize,
    /// Rows whose cell is empty or missing.
    empty: usize,
    /// Per format of [`values::date_formats`], how many cells it reads.
    dates: Vec<usize>,
    /// How many cells read as amounts with a decimal comma, a decimal point.
    comma: usize,
    point: usize,
    /// How many read in one of them only.
    comma_only: usize,
    /// How many read in both, as different amounts.
    read_differently: usize,
    point_only: usize,
    /// Cells with a digit that read as amounts in some format.
    numbers: usize,
    soll_haben: usize,
    negative: usize,
    ibans: usize,
    bics: usize,
    currencies: usize,
    /// Up to [`MAX_STATUS_TEXTS`] + 1 distinct texts.
    texts: Vec<String>,
    unique: bool,
}

impl ColumnStats {
    fn of(rows: &[TableRow], column: usize) -> Self {
        let formats: Vec<DateFormat> = values::date_formats().collect();
        let mut stats = ColumnStats { dates: vec![0; formats.len()], unique: true, ..ColumnStats::default() };
        let today = Date::new(2000, 1, 1).unwrap_or(Date::MIN);
        let mut seen = HashSet::new();
        stats.empty = rows.iter().filter(|row| row.cell(column).is_none_or(|cell| cell.trim().is_empty())).count();
        for cell in rows.iter().filter_map(|row| row.cell(column)).map(str::trim).filter(|cell| !cell.is_empty()) {
            stats.filled += 1;
            for (count, format) in stats.dates.iter_mut().zip(&formats) {
                *count += usize::from(parse_date(cell, *format, today).is_some());
            }
            let (comma, point) = values::amount_formats(cell);
            stats.comma += usize::from(comma);
            stats.point += usize::from(point);
            stats.comma_only += usize::from(comma && !point);
            stats.point_only += usize::from(point && !comma);
            if comma && point {
                let read = |format| parse_amount(cell, format, Currency::EUR).map(|a| a.money);
                stats.read_differently +=
                    usize::from(read(NumberFormat::DecimalComma) != read(NumberFormat::DecimalPoint));
            }
            if (comma || point) && cell.contains(|c: char| c.is_ascii_digit()) {
                stats.numbers += 1;
                let format = if comma { NumberFormat::DecimalComma } else { NumberFormat::DecimalPoint };
                if let Some(amount) = parse_amount(cell, format, Currency::EUR) {
                    stats.soll_haben += usize::from(amount.soll_haben.is_some());
                    stats.negative += usize::from(amount.money.is_negative());
                }
            }
            stats.ibans += usize::from(values::parse_iban(cell).is_some());
            stats.bics += usize::from(values::is_bic(cell));
            stats.currencies += usize::from(values::is_common_currency(cell));
            if stats.texts.len() <= MAX_STATUS_TEXTS && !stats.texts.iter().any(|text| token(text) == token(cell)) {
                stats.texts.push(cell.to_owned());
            }
            if stats.unique && !seen.insert(cell) {
                stats.unique = false;
            }
        }
        stats
    }

    /// `count` as a share of the filled cells, 0 to 1.
    fn share(&self, count: usize) -> f64 {
        if self.filled == 0 {
            0.0
        } else {
            count as f64 / self.filled as f64
        }
    }

    fn date_share(&self) -> f64 {
        self.share(self.dates.iter().copied().max().unwrap_or(0))
    }

    fn number_share(&self) -> f64 {
        self.share(self.numbers)
    }

    fn fitting_date_formats(&self) -> Vec<DateFormat> {
        let wanted = (self.filled * KIND_SHARE_PERCENT).div_ceil(100).max(1);
        values::date_formats()
            .zip(&self.dates)
            .filter(|(_, &count)| count >= wanted)
            .map(|(format, _)| format)
            .collect()
    }

    /// How well the column's cells fit `role`: 0 to 1.
    fn fit(&self, role: ColumnRole) -> f64 {
        use ColumnRole::*;
        let neutral = 0.5;
        match role {
            BookingDate | ValueDate => self.date_share(),
            Amount | Balance | OriginalAmount => self.number_share(),
            // Often empty in the sample: an empty column doesn't speak
            // against them.
            Debit | Credit | Fee => {
                if self.filled == 0 {
                    neutral
                } else {
                    self.number_share()
                }
            }
            Currency | OriginalCurrency => {
                if self.filled == 0 {
                    neutral
                } else {
                    self.share(self.currencies)
                }
            }
            CounterpartyIban => {
                if self.filled == 0 {
                    neutral
                } else {
                    self.share(self.ibans)
                }
            }
            CounterpartyBic => {
                if self.filled == 0 {
                    neutral
                } else {
                    self.share(self.bics)
                }
            }
            Direction => {
                let known = self.texts.iter().filter(|text| known_direction(text).is_some()).count();
                let few = !self.texts.is_empty() && self.texts.len() <= 6;
                if few && known == self.texts.len() {
                    1.0
                } else {
                    0.0
                }
            }
            Status => {
                if self.filled == 0 || self.texts.len() > MAX_STATUS_TEXTS || self.number_share() > 0.1 {
                    0.0
                } else if self.texts.iter().any(|text| known_status(text).is_some()) {
                    1.0
                } else {
                    0.7
                }
            }
            // A booking's own reference: no two rows share one.
            Reference => {
                if self.unique && self.filled > 0 {
                    1.0
                } else {
                    0.0
                }
            }
            // References may be digits only.
            Ignore | EndToEndReference | MandateReference | CreditorId => 1.0,
            // Names and texts: not mostly dates or amounts.
            _ => 1.0 - self.date_share().max(self.number_share()),
        }
    }
}

/// The score (0 to 100) of `role` for a column with these header words
/// and cells, and its index.
fn score(role: ColumnRole, strength: Option<Strength>, stats: &ColumnStats, column: usize) -> u32 {
    let fit = stats.fit(role);
    let keyword = match strength {
        Some(Strength::Exact) => 70.0,
        Some(Strength::Partial) => 45.0,
        None => 0.0,
    };
    let early_date = matches!(role, ColumnRole::BookingDate | ColumnRole::ValueDate) && column < 3;
    let position = if early_date { 5.0 } else { 0.0 };
    let value = if strength.is_some() {
        let base = keyword + 30.0 * fit + position;
        let wanted = if is_typed(role) { 0.6 } else { 0.5 };
        if fit < wanted {
            base / 3.0
        } else {
            base
        }
    } else if fit >= 0.99 && stats.filled > 0 {
        // Content alone: only for the roles whose cells say what they are.
        match role {
            ColumnRole::BookingDate => 45.0 + position + 3.0,
            ColumnRole::Amount if stats.share(stats.comma_only + stats.point_only) >= 0.8 => 50.0,
            ColumnRole::CounterpartyIban | ColumnRole::Currency => 42.0,
            _ => 0.0,
        }
    } else {
        0.0
    };
    value.clamp(0.0, 100.0) as u32
}

/// Roles whose cells have a kind of their own.
fn is_typed(role: ColumnRole) -> bool {
    use ColumnRole::*;
    matches!(
        role,
        BookingDate
            | ValueDate
            | Amount
            | Debit
            | Credit
            | Balance
            | Fee
            | OriginalAmount
            | Currency
            | OriginalCurrency
            | CounterpartyIban
            | CounterpartyBic
            | Direction
            | Status
            | Reference
    )
}

/// Every role a column may have, with the strength its header names it.
fn role_options(header: &str) -> Vec<(ColumnRole, Option<Strength>)> {
    let named = roles_named(header);
    let mut options: Vec<(ColumnRole, Option<Strength>)> = named.iter().map(|&(role, s)| (role, Some(s))).collect();
    for role in [ColumnRole::BookingDate, ColumnRole::Amount, ColumnRole::CounterpartyIban, ColumnRole::Currency] {
        if !options.iter().any(|(known, _)| *known == role) {
            options.push((role, None));
        }
    }
    options
}

/// Chooses each column's role: every (column, role) pair by score, best
/// first, each column once and each single role once. Currency columns
/// last, preferring the one right after the amount (ING lists "Währung"
/// after the balance and after the amount).
fn assign_roles(headers: &[String], stats: &[ColumnStats]) -> Vec<ColumnGuess> {
    let mut candidates: Vec<(u32, usize, ColumnRole)> = Vec::new();
    for (column, header) in headers.iter().enumerate() {
        for (role, strength) in role_options(header) {
            candidates.push((score(role, strength, &stats[column], column), column, role));
        }
    }
    let mut chosen: Vec<Option<(ColumnRole, u32)>> = vec![None; headers.len()];
    let mut taken: Vec<ColumnRole> = Vec::new();
    let mut pick = |candidates: &mut Vec<(u32, usize, ColumnRole)>, chosen: &mut Vec<Option<(ColumnRole, u32)>>| {
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        for &(score, column, role) in candidates.iter() {
            if score < ASSIGN_SCORE || chosen[column].is_some() || is_single(role) && taken.contains(&role) {
                continue;
            }
            chosen[column] = Some((role, score));
            if is_single(role) {
                taken.push(role);
            }
        }
    };
    let is_currency = |role: ColumnRole| matches!(role, ColumnRole::Currency | ColumnRole::OriginalCurrency);
    let (mut currencies, mut others): (Vec<_>, Vec<_>) = candidates.into_iter().partition(|c| is_currency(c.2));
    pick(&mut others, &mut chosen);
    let amount = chosen.iter().position(|c| c.is_some_and(|(role, _)| role == ColumnRole::Amount));
    for candidate in &mut currencies {
        if amount.is_some_and(|amount| candidate.1 == amount + 1) && candidate.0 >= ASSIGN_SCORE {
            candidate.0 += 10;
        }
    }
    pick(&mut currencies, &mut chosen);
    headers
        .iter()
        .zip(chosen)
        .map(|(header, chosen)| {
            let (role, score) = chosen.unwrap_or((ColumnRole::Ignore, 0));
            ColumnGuess { header: header.clone(), role, confidence: u8::try_from(score.min(100)).unwrap_or(100) }
        })
        .collect()
}

/// The date format of the date column: of the formats its cells fit, the
/// one that reads the most of them. Of several that read as many (they
/// differ in the order of day and month, and every cell has both at most
/// 12), the day-first one if a dot separates them (nobody writes
/// 12.31.2026), else none: the user is asked.
fn choose_date_format(choices: &[DateFormat], stats: Option<&ColumnStats>) -> Option<DateFormat> {
    let stats = stats?;
    let count = |format: &DateFormat| {
        values::date_formats().zip(&stats.dates).find(|(known, _)| known == format).map_or(0, |(_, &count)| count)
    };
    let most = choices.iter().map(count).max()?;
    let best: Vec<DateFormat> = choices.iter().copied().filter(|format| count(format) == most).collect();
    match best.as_slice() {
        [only] => Some(*only),
        several => several.iter().copied().find(|format| {
            matches!(
                format,
                DateFormat::DayMonthYear(DateSeparator::Dot) | DateFormat::DayMonthShortYear(DateSeparator::Dot)
            )
        }),
    }
}

/// The number format of the amount columns: the one more cells can only
/// be read in. If no cell decides and some read as different amounts with
/// either mark (`1,500`: 1.50 or 1500), none: the user is asked. Else
/// (whole numbers, which read alike) the delimiter's: a decimal comma with
/// `;` and tab, a decimal point with `,` and `|`.
fn choose_number_format(
    columns: &[ColumnGuess],
    stats: &[ColumnStats],
    delimiter: Delimiter,
) -> (Option<NumberFormat>, bool) {
    use ColumnRole::*;
    let money = |role: ColumnRole| matches!(role, Amount | Debit | Credit | Balance | Fee | OriginalAmount);
    let (mut comma, mut point, mut differ) = (0, 0, 0);
    for (column, _) in columns.iter().enumerate().filter(|(_, guess)| money(guess.role)) {
        comma += stats[column].comma_only;
        point += stats[column].point_only;
        differ += stats[column].read_differently;
    }
    if comma > point {
        (Some(NumberFormat::DecimalComma), true)
    } else if point > comma {
        (Some(NumberFormat::DecimalPoint), true)
    } else if differ > 0 {
        (None, false)
    } else {
        let by_delimiter = match delimiter {
            Delimiter::Semicolon | Delimiter::Tab => NumberFormat::DecimalComma,
            Delimiter::Comma | Delimiter::Pipe => NumberFormat::DecimalPoint,
        };
        (Some(by_delimiter), false)
    }
}

/// The currency the amount cells or the currency column name most, if any.
fn most_named_currency(sample: &[TableRow], columns: &[ColumnGuess], format: Option<NumberFormat>) -> Option<Currency> {
    let formats = match format {
        Some(format) => vec![format],
        None => vec![NumberFormat::DecimalComma, NumberFormat::DecimalPoint],
    };
    let column_of = |role| position(columns, role);
    let mut counts: Vec<(Currency, usize)> = Vec::new();
    let mut count = |currency: Currency| match counts.iter_mut().find(|(known, _)| *known == currency) {
        Some((_, n)) => *n += 1,
        None => counts.push((currency, 1)),
    };
    for row in sample {
        if let Some(currency) =
            column_of(ColumnRole::Currency).and_then(|c| row.cell(c)).and_then(values::parse_currency)
        {
            count(currency);
        } else if let Some(currency) = [ColumnRole::Amount, ColumnRole::Debit, ColumnRole::Credit]
            .into_iter()
            .filter_map(column_of)
            .filter_map(|c| row.cell(c))
            .find_map(|cell| {
                formats.iter().find_map(|f| parse_amount(cell, *f, Currency::EUR)).and_then(|a| a.currency)
            })
        {
            count(currency);
        }
    }
    counts.iter().max_by_key(|(_, n)| *n).map(|(currency, _)| *currency)
}

/// The status texts of the status column: those Kontofux or `known` (a
/// profile's) give a meaning, and those the user must; an empty cell is
/// one of them as the text `""`.
fn statuses(stats: &ColumnStats, known: &[StatusValue]) -> (Vec<StatusValue>, Vec<String>) {
    let mut values: Vec<StatusValue> = known.to_vec();
    let mut unknown = Vec::new();
    if stats.empty > 0 && !values.iter().any(|value| same_status(&value.text, "")) {
        unknown.push(String::new());
    }
    for text in stats.texts.iter().take(MAX_STATUS_TEXTS) {
        if values.iter().any(|value| same_status(&value.text, text)) {
            continue;
        }
        match known_status(text) {
            Some(meaning) => values.push(StatusValue { text: text.clone(), meaning }),
            None => unknown.push(text.clone()),
        }
    }
    (values, unknown)
}

/// The sign rule: debit and credit columns; a Soll/Haben letter after most
/// amounts; a direction column, unless the amounts have signs; else signed
/// (also with a fee column, unless the running balance shows the fee was
/// deducted from the amounts).
fn choose_sign(detection: &Detection, sample: &[TableRow], today: Date, stats: &[ColumnStats]) -> SignRule {
    let columns = &detection.columns;
    let has = |role| position(columns, role).is_some();
    if (has(ColumnRole::Debit) || has(ColumnRole::Credit)) && !has(ColumnRole::Amount) {
        return SignRule::DebitCredit;
    }
    let Some(amount) = position(columns, ColumnRole::Amount) else { return SignRule::Signed };
    let amount_stats = &stats[amount];
    if amount_stats.numbers > 0 && amount_stats.soll_haben * 100 >= amount_stats.numbers * 80 {
        return SignRule::SollHabenSuffix;
    }
    if let Some(direction) = position(columns, ColumnRole::Direction) {
        if amount_stats.negative == 0 {
            let texts = &stats[direction].texts;
            let pick = |out: bool| texts.iter().filter(|text| known_direction(text) == Some(out)).cloned().collect();
            return SignRule::Direction { outgoing: pick(true), incoming: pick(false) };
        }
    }
    if has(ColumnRole::Fee) && has(ColumnRole::Balance) {
        let rate = |sign: SignRule| {
            let mut mapping = detection.mapping(detection.currency.unwrap_or(Currency::EUR), today);
            mapping.sign = sign;
            balance_relation(&mapping, sample).unwrap_or(0.0)
        };
        if rate(SignRule::AmountPlusFee) > rate(SignRule::Signed) {
            return SignRule::AmountPlusFee;
        }
    }
    SignRule::Signed
}

/// The share (0 to 1) of pairs of consecutive booked rows whose balances
/// follow from each other by the amount, in either order of time.
fn balance_relation(mapping: &Mapping, sample: &[TableRow]) -> Option<f64> {
    let balance = mapping.columns.iter().position(|role| *role == ColumnRole::Balance)?;
    let rows: Vec<Option<(i128, i128)>> = sample
        .iter()
        .map(|row| {
            let RowOutcome::Booking(tx) = mapping.map_row(0, row) else { return None };
            let cell = row.cell(balance)?;
            let balance = parse_amount(cell, mapping.number_format?, tx.amount.currency())?;
            Some((i128::from(tx.amount.minor()), i128::from(balance.money.minor())))
        })
        .collect();
    let (mut pairs, mut ascending, mut descending) = (0, 0, 0);
    for pair in rows.windows(2) {
        let [Some((a0, b0)), Some((a1, b1))] = pair else { continue };
        pairs += 1;
        ascending += usize::from(*b1 == b0 + a1);
        descending += usize::from(*b0 == b1 + a0);
    }
    (pairs > 0).then(|| ascending.max(descending) as f64 / pairs as f64)
}

/// A balance column whose balances don't follow from the amounts is less
/// sure; one whose do, more.
fn check_balance(detection: &mut Detection, table: &TableRead, today: Date) {
    let Some(column) = position(&detection.columns, ColumnRole::Balance) else { return };
    let mapping = detection.mapping(detection.currency.unwrap_or(Currency::EUR), today);
    if mapping.check().is_err() {
        return;
    }
    let end = detection.end_row.min(detection.first_row.saturating_add(SAMPLE_ROWS)).min(table.rows.len());
    let Some(rate) = balance_relation(&mapping, &table.rows[detection.first_row.min(end)..end]) else { return };
    let guess = &mut detection.columns[column];
    guess.confidence =
        if rate >= 0.8 { guess.confidence.saturating_add(10).min(100) } else { guess.confidence.saturating_sub(20) };
}

/// Date and amount columns below [`PRESELECT_CONFIDENCE`] are left for the
/// user to pick, and so is a reference: a column taken for one by mistake
/// (a number every row happens to have its own of) would make duplicate
/// detection trust it, so only a profile or the user chooses it.
fn unselect_unsure(columns: &mut [ColumnGuess]) {
    use ColumnRole::*;
    for column in columns {
        let unsure =
            matches!(column.role, BookingDate | Amount | Debit | Credit) && column.confidence < PRESELECT_CONFIDENCE;
        if unsure || column.role == Reference {
            (column.role, column.confidence) = (Ignore, 0);
        }
    }
}

/// Reading again may help: with another delimiter, when neither a date nor
/// an amount column was found and another split fits the file too.
fn reread_hints(table: &TableRead, detection: &Detection) -> Option<ReadHints> {
    let found = |role| position(&detection.columns, role).is_some();
    if table.delimiter_requested || found(ColumnRole::BookingDate) || found(ColumnRole::Amount) {
        return None;
    }
    let other = table
        .candidates
        .iter()
        .find(|candidate| candidate.score > 0 && candidate.dialect.delimiter != table.dialect.delimiter)?;
    Some(ReadHints { delimiter: Some(other.dialect.delimiter), ..ReadHints::default() })
}

/// The profile's encoding, if the file's was a guess that differs from it.
fn profile_reread(table: &TableRead, profile: &ImportProfile) -> Option<ReadHints> {
    let encoding = profile.encoding?;
    (table.encoding_source == EncodingSource::Guessed && encoding != table.encoding)
        .then(|| ReadHints { encoding: Some(encoding), ..ReadHints::default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kontofux_banking::{Dialect, DialectCandidate};
    use kontofux_model::import_profile::{DateSeparator, StatusMeaning, TextEncoding};
    use kontofux_model::ImportProfile;

    const TODAY: Date = Date::new(2026, 12, 19).unwrap();

    fn table(rows: &[&[&str]]) -> TableRead {
        let dialect = Dialect { delimiter: Delimiter::Semicolon, quoted: true };
        TableRead {
            encoding: TextEncoding::Utf8,
            encoding_source: EncodingSource::ValidUtf8,
            dialect,
            delimiter_requested: false,
            candidates: vec![DialectCandidate {
                dialect,
                score: 1000,
                columns: 3,
                run_start: 0,
                run_len: rows.len() as u32,
            }],
            rows: rows.iter().map(|cells| TableRow::from_cells(cells.iter())).collect(),
        }
    }

    fn roles(detection: &Detection) -> Vec<ColumnRole> {
        detection.columns.iter().map(|c| c.role).collect()
    }

    use ColumnRole::{Amount, BookingDate, Ignore, Status};

    #[test]
    fn a_headerless_table_is_read_by_its_cells() {
        let t = table(&[
            &["01.12.2026", "Miete Dezember", "-750,00"],
            &["02.12.2026", "Gehalt", "2.345,67"],
            &["03.12.2026", "Brot", "-3,10"],
        ]);
        let detection = detect(&t, &[], TODAY);
        assert_eq!((detection.header_row, detection.first_row), (None, 0));
        assert_eq!(roles(&detection), [BookingDate, Ignore, Amount]);
        assert!(detection.columns.iter().all(|c| c.header.is_empty()));
        let mapped = detection.mapping(Currency::EUR, TODAY).map_table(&t).unwrap();
        assert_eq!(mapped.account.data.transactions.unwrap().len(), 3);
    }

    #[test]
    fn a_preamble_and_a_footer_are_left_out() {
        let t = table(&[
            &["Kontoauszug", ""],
            &["Kunde", "Erika Mustermann"],
            &["IBAN", "DE89 3704 0044 0532 0130 00"],
            &["Buchungstag", "Verwendungszweck", "Betrag"],
            &["01.12.2026", "Miete", "-750,00"],
            &["02.12.2026", "Gehalt", "2.345,67"],
            &["Summe", "", "1.595,67"],
            &["Ende"],
        ]);
        let detection = detect(&t, &[], TODAY);
        assert_eq!((detection.header_row, detection.first_row, detection.end_row), (Some(3), 4, 6));
        // The columns are typed without the footer.
        assert_eq!(detection.date_format, Some(DateFormat::DayMonthYear(DateSeparator::Dot)));
        let labels: Vec<Option<&str>> = detection.preamble.iter().map(|row| row.label.as_deref()).collect();
        assert_eq!(labels, [Some("Kontoauszug"), Some("Kunde"), Some("IBAN")]);
        assert_eq!(detection.preamble[2].field, Some(PreambleField::Iban));
        let mapping = detection.mapping(Currency::EUR, TODAY);
        assert_eq!(mapping.file_metadata(&t).iban.as_deref(), Some("DE89370400440532013000"));
        // A pending booking without a booking day at the end is no footer.
        let pending = table(&[
            &["Buchungstag", "Wertstellung", "Text", "Betrag"],
            &["01.12.2026", "01.12.2026", "Miete", "-750,00"],
            &["", "02.12.2026", "Karte", "-3,10"],
        ]);
        assert_eq!(detect(&pending, &[], TODAY).end_row, 3);
    }

    #[test]
    fn unsure_dates_and_amounts_are_left_to_the_user() {
        // Numbers without a word for them and without decimals: not
        // preselected.
        let t = table(&[&["A", "B", "C"], &["x", "17", "y"], &["z", "4", "w"]]);
        let detection = detect(&t, &[], TODAY);
        assert_eq!(roles(&detection), [Ignore, Ignore, Ignore]);
        assert_eq!(detection.mapping(Currency::EUR, TODAY).check(), Err(crate::MappingProblem::NoDateColumn));
        // Another split might fit better.
        let mut other = table(&[&["A,B", "C"], &["x,y", "z"]]);
        other.candidates.push(DialectCandidate {
            dialect: Dialect { delimiter: Delimiter::Comma, quoted: true },
            score: 500,
            columns: 2,
            run_start: 0,
            run_len: 2,
        });
        assert_eq!(detect(&other, &[], TODAY).reread.and_then(|hints| hints.delimiter), Some(Delimiter::Comma));
        other.delimiter_requested = true;
        assert_eq!(detect(&other, &[], TODAY).reread, None, "the user chose it");
    }

    fn similar_profile() -> ImportProfile {
        ImportProfile {
            name: "Musterbank".into(),
            header: ["Datum", "Text", "Betrag", "Währung"].map(String::from).to_vec(),
            preamble_labels: vec![],
            encoding: None,
            delimiter: None,
            date_format: DateFormat::DayMonthYear(DateSeparator::Dot),
            number_format: NumberFormat::DecimalComma,
            sign: SignRule::Signed,
            columns: vec![BookingDate, ColumnRole::Purpose, Amount, ColumnRole::Currency],
            status_values: vec![],
            metadata: vec![],
        }
    }

    /// A similar profile is taken only if it reads the file, and the user
    /// confirms it.
    #[test]
    fn a_similar_profile_must_read_the_file() {
        let profile = similar_profile();
        let origin = ProfileOrigin::Saved(1);
        let candidates = [ProfileCandidate { origin: &origin, profile: &profile }];
        let file = |date: &str, amount: &str, extra: &str, extra_value: &str| {
            table(&[
                &["Datum", "Text", "Betrag", "Währung", extra],
                &[date, "Miete", amount, "EUR", extra_value],
                &[date, "Brot", amount, "EUR", extra_value],
            ])
        };
        let reads = detect(&file("01.12.2026", "-3,10", "Notiz", "x"), &candidates, TODAY);
        assert_eq!(
            reads.profile.as_ref().map(|found| (found.origin.clone(), found.exact)),
            Some((origin.clone(), false))
        );
        assert!(reads.must_confirm());
        // Its date format reads none of the dates: the cells decide.
        let other_dates = detect(&file("2026-12-01", "-3,10", "Notiz", "x"), &candidates, TODAY);
        assert_eq!(other_dates.profile, None);
        assert_eq!(other_dates.date_format, Some(DateFormat::YearMonthDay(DateSeparator::Dash)));
        // A direction column says the amounts aren't signed.
        let direction = detect(&file("01.12.2026", "3,10", "S/H", "S"), &candidates, TODAY);
        assert_eq!(direction.profile, None);
        assert!(matches!(direction.sign, SignRule::Direction { .. }));
        // An exact match with nothing open needs no confirmation.
        let exact = table(&[&["Datum", "Text", "Betrag", "Währung"], &["01.12.2026", "Miete", "-3,10", "EUR"]]);
        let detection = detect(&exact, &candidates, TODAY);
        assert!(detection.profile.as_ref().is_some_and(|found| found.exact) && !detection.must_confirm());
        assert!(detect(&exact, &[], TODAY).must_confirm(), "without a profile");
    }

    /// A similar profile whose rule reads a column of its own (a direction
    /// column the heuristics don't see) is taken when its rows map; rows
    /// failing only for a status text to be named count as read; and of
    /// several similar profiles the first that reads the file is taken.
    #[test]
    fn similar_profiles_are_checked_by_their_rows() {
        let five = |extra: [&str; 5], rows: &[[&str; 5]]| {
            let mut all: Vec<&[&str]> = vec![];
            let rows: Vec<Vec<&str>> = std::iter::once(extra.to_vec()).chain(rows.iter().map(|r| r.to_vec())).collect();
            all.extend(rows.iter().map(Vec::as_slice));
            table(&all)
        };
        let origin = ProfileOrigin::Saved(1);
        let direction = ImportProfile {
            header: ["Datum", "Text", "Betrag", "Kz"].map(String::from).to_vec(),
            columns: vec![BookingDate, ColumnRole::Purpose, Amount, ColumnRole::Direction],
            sign: SignRule::Direction { outgoing: vec!["S".into()], incoming: vec!["H".into()] },
            ..similar_profile()
        };
        let candidates = [ProfileCandidate { origin: &origin, profile: &direction }];
        let file = five(
            ["Datum", "Text", "Betrag", "Kz", "Notiz"],
            &[["01.12.2026", "Miete", "750,00", "S", "x"], ["02.12.2026", "Gehalt", "2.345,67", "H", "y"]],
        );
        assert_eq!(detect(&file, &[], TODAY).sign, SignRule::Signed, "the heuristics see no direction");
        let detection = detect(&file, &candidates, TODAY);
        assert!(detection.profile.is_some(), "the profile reads the rows");
        let amounts: Vec<i64> = detection
            .mapping(Currency::EUR, TODAY)
            .map_table(&file)
            .unwrap()
            .account
            .data
            .transactions
            .unwrap()
            .iter()
            .map(|tx| tx.amount.minor())
            .collect();
        assert_eq!(amounts, [-75_000, 234_567]);

        let status = ImportProfile {
            header: ["Datum", "Text", "Betrag", "Status"].map(String::from).to_vec(),
            columns: vec![BookingDate, ColumnRole::Purpose, Amount, Status],
            status_values: vec![StatusValue { text: "Gebucht".into(), meaning: StatusMeaning::Booked }],
            ..similar_profile()
        };
        let candidates = [ProfileCandidate { origin: &origin, profile: &status }];
        let file = five(
            ["Datum", "Text", "Betrag", "Status", "Notiz"],
            &[["01.12.2026", "Miete", "-3,10", "In Prüfung", "x"], ["02.12.2026", "Brot", "-1,10", "In Prüfung", "y"]],
        );
        let detection = detect(&file, &candidates, TODAY);
        assert!(detection.profile.is_some(), "only the status is to be named");
        assert_eq!(detection.unknown_statuses, ["In Prüfung"]);

        let iso = ImportProfile { date_format: DateFormat::YearMonthDay(DateSeparator::Dash), ..similar_profile() };
        let dotted = similar_profile();
        let (first, second) = (ProfileOrigin::Saved(1), ProfileOrigin::Saved(2));
        let candidates = [
            ProfileCandidate { origin: &first, profile: &iso },
            ProfileCandidate { origin: &second, profile: &dotted },
        ];
        let file = five(
            ["Datum", "Text", "Betrag", "Währung", "Notiz"],
            &[["01.12.2026", "Miete", "-3,10", "EUR", "x"], ["02.12.2026", "Brot", "-1,10", "EUR", "y"]],
        );
        assert_eq!(detect(&file, &candidates, TODAY).profile.map(|found| found.origin), Some(second));
    }

    /// A footer's status cell is no status text to ask about.
    #[test]
    fn statuses_are_read_from_the_bookings_only() {
        let profile = ImportProfile {
            header: ["Datum", "Text", "Betrag", "Status"].map(String::from).to_vec(),
            columns: vec![BookingDate, ColumnRole::Purpose, Amount, Status],
            status_values: vec![StatusValue { text: "Gebucht".into(), meaning: StatusMeaning::Booked }],
            ..similar_profile()
        };
        let origin = ProfileOrigin::Saved(1);
        let t = table(&[
            &["Datum", "Text", "Betrag", "Status"],
            &["01.12.2026", "Miete", "-3,10", "Gebucht"],
            &["Summe", "", "-3,10", "Gesamt"],
        ]);
        let detection = detect(&t, &[ProfileCandidate { origin: &origin, profile: &profile }], TODAY);
        assert_eq!(detection.end_row, 2);
        assert_eq!(detection.unknown_statuses, Vec::<String>::new());
        let longer = table(&[
            &["Datum", "Text", "Betrag", "Status"],
            &["01.12.2026", "Miete", "-3,10", "Gebucht"],
            &["02.12.2026", "Brot", "-1,10", "Gebucht"],
            &["03.12.2026", "Kino", "-9,00", "Gebucht"],
            &["Summe", "", "-13,20", "Gesamt"],
        ]);
        let heuristic = detect(&longer, &[], TODAY);
        assert_eq!((heuristic.end_row, heuristic.unknown_statuses), (4, Vec::<String>::new()));
    }

    /// Bookings whose texts are header words are no header.
    #[test]
    fn a_row_with_values_is_no_header() {
        let t = table(&[&["01.12.2026", "Gebühr", "Saldo", "-2,00"], &["02.12.2026", "Betrag", "Valuta", "-3,00"]]);
        let detection = detect(&t, &[], TODAY);
        assert_eq!(detection.header_row, None);
        assert_eq!(roles(&detection), [BookingDate, Ignore, Ignore, Amount]);
    }

    /// A date column found by its cells alone, far from the start, is left
    /// for the user to choose.
    #[test]
    fn a_weak_date_column_isn_t_preselected() {
        let t = table(&[&["a", "b", "c", "01.12.2026", "1,50"], &["d", "e", "f", "02.12.2026", "2,50"]]);
        let detection = detect(&t, &[], TODAY);
        assert_eq!(roles(&detection), [Ignore, Ignore, Ignore, Ignore, Amount]);
        let early = table(&[&["01.12.2026", "a", "1,50"], &["02.12.2026", "b", "2,50"]]);
        assert_eq!(roles(&detect(&early, &[], TODAY))[0], BookingDate);
    }

    #[test]
    fn a_header_word_without_fitting_cells_isn_t_trusted() {
        let t = table(&[&["Datum", "Betrag", "Text"], &["gestern", "viel", "Miete"], &["heute", "wenig", "Brot"]]);
        let detection = detect(&t, &[], TODAY);
        assert_eq!(roles(&detection)[..2], [Ignore, Ignore]);
    }

    #[test]
    fn status_texts_known_and_unknown() {
        let t = table(&[
            &["Datum", "Betrag", "Status"],
            &["01.12.2026", "1,00", "Gebucht"],
            &["02.12.2026", "2,00", "Vorgemerkt"],
            &["03.12.2026", "3,00", "In Prüfung"],
            &["04.12.2026", "4,00", ""],
        ]);
        let detection = detect(&t, &[], TODAY);
        assert_eq!(roles(&detection), [BookingDate, Amount, Status]);
        let meanings: Vec<(&str, StatusMeaning)> =
            detection.status_values.iter().map(|value| (value.text.as_str(), value.meaning)).collect();
        assert_eq!(meanings, [("Gebucht", StatusMeaning::Booked), ("Vorgemerkt", StatusMeaning::Pending)]);
        assert_eq!(detection.unknown_statuses, ["", "In Prüfung"], "an empty cell is asked about too");
    }

    #[test]
    fn numbers_follow_the_cells_then_the_delimiter() {
        let english = table(&[&["Date", "Amount"], &["2026-12-01", "1,234.50"], &["2026-12-02", "-3.10"]]);
        let detection = detect(&english, &[], TODAY);
        assert_eq!(
            (detection.number_format, detection.number_format_certain),
            (Some(NumberFormat::DecimalPoint), true)
        );
        let whole = table(&[&["Date", "Amount"], &["2026-12-01", "12"], &["2026-12-02", "-3"]]);
        let detection = detect(&whole, &[], TODAY);
        assert_eq!(
            (detection.number_format, detection.number_format_certain),
            (Some(NumberFormat::DecimalComma), false)
        );
        // 1,500 is 1.50 or 1500: asked, unless a cell decides.
        let open = table(&[&["Datum", "Betrag"], &["01.12.2026", "1,500"], &["02.12.2026", "-2,000"]]);
        let detection = detect(&open, &[], TODAY);
        assert_eq!((detection.number_format, detection.number_format_certain), (None, false));
        assert_eq!(detection.mapping(Currency::EUR, TODAY).check(), Err(crate::MappingProblem::NoNumberFormat));
        let decided = table(&[&["Datum", "Betrag"], &["01.12.2026", "1,500"], &["02.12.2026", "-2,25"]]);
        assert_eq!(detect(&decided, &[], TODAY).number_format, Some(NumberFormat::DecimalComma));
    }

    /// Only the first rows are searched for a header, however long the
    /// file.
    #[test]
    fn the_header_is_searched_in_the_first_rows_only() {
        let mut rows: Vec<&[&str]> = vec![&["x", "y"]; HEADER_SEARCH_ROWS];
        rows.push(&["Datum", "Betrag"]);
        rows.push(&["01.12.2026", "1,00"]);
        let detection = detect(&table(&rows), &[], TODAY);
        assert_ne!(detection.header_row, Some(HEADER_SEARCH_ROWS));
    }
}
