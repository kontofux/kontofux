/* import.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What the helper reads from a file the user imports
//! ([`crate::Request::ImportFile`]): the statements of a structured file
//! (camt, MT940, OFX, QIF), the text cells of a table file (CSV) for the
//! app to map, or an import profile from a profile file.
//!
//! The file's bytes are untrusted and only ever parsed in the helper. What
//! comes back are checked, bounded values: a table is plain text in cells
//! of at most [`validate::MAX_TABLE_CELL_LEN`] bytes, each row one string
//! with the cells' end offsets (no string per cell), so even the largest
//! table costs the app about twice the file's size.

use kontofux_model::import_profile::{Delimiter, TextEncoding};
use kontofux_model::{Currency, ImportProfile};
use serde::{Deserialize, Serialize};

use crate::display;
use crate::types::ImportedFile;
use crate::validate::{self, ensure, Validate};

/// What kind of file the user imports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImportFileKind {
    /// Bookings: a statement or a table file.
    #[default]
    Statement,
    /// An import profile someone exported (at most
    /// [`validate::MAX_PROFILE_FILE_LEN`] bytes).
    Profile,
}

/// How to read a file where its content leaves a choice. The user sets
/// them when a first reading guessed wrong; the helper then reads the file
/// again with them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadHints {
    /// The text's encoding, instead of the one recognised.
    pub encoding: Option<TextEncoding>,
    /// What separates a table's cells, instead of the one recognised.
    pub delimiter: Option<Delimiter>,
    /// The order of day and month in a QIF file's dates, which the file
    /// doesn't name: needed only when no date in it tells
    /// ([`crate::RequestProblem::AmbiguousDateOrder`]).
    pub date_order: Option<DateOrder>,
    /// The currency of a QIF file's amounts, which the file doesn't name
    /// (`None`: euros).
    pub currency: Option<Currency>,
}

/// The order of day and month in a date like `03/04/2026`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DateOrder {
    /// 03/04/2026 is the 3rd of April.
    DayMonth,
    /// 03/04/2026 is the 4th of March.
    MonthDay,
}

/// What the helper read from an imported file.
// Built once and moved, never stored in bulk.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileContent {
    /// A structured file's statements, ready to import.
    Statements(ImportedFile),
    /// A table file's text cells, for the app to map to bookings. Its rows
    /// travel ahead of the response
    /// ([`crate::protocol::ServiceMessage::TableRows`]).
    Table(TableRead),
    /// An import profile from a profile file.
    Profile(ImportProfile),
}

/// How a table file's text was decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EncodingSource {
    /// The user asked for it ([`ReadHints::encoding`]).
    Requested,
    /// The file starts with its byte order mark.
    ByteOrderMark,
    /// The file is valid UTF-8.
    ValidUtf8,
    /// A guess between Windows-1252 and ISO 8859-15 from the bytes they
    /// read differently (e.g. the euro sign).
    Guessed,
}

/// How a table's cells are separated and quoted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dialect {
    pub delimiter: Delimiter,
    /// Whether `"` quotes cells (doubled inside them).
    pub quoted: bool,
}

/// One way of splitting a table file that the helper tried, with how well
/// the file fits it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialectCandidate {
    pub dialect: Dialect,
    /// 0 to 1000: the share (per mille) of the sampled rows in the longest
    /// run of rows that split into the same number (at least two) of
    /// cells.
    pub score: u16,
    /// How many cells the rows of that run have.
    pub columns: u16,
    /// Where that run starts (a row index): where a header may be. The
    /// index is of the rows as this dialect splits them, so only the run
    /// of the dialect a table was read with ([`TableRead::dialect`]) is
    /// one of [`TableRead::rows`]: another dialect may count rows the
    /// chosen one leaves out as blank (a quoted empty line).
    pub run_start: u32,
    /// How many rows it has.
    pub run_len: u32,
}

/// The most candidates a [`TableRead`] lists: every delimiter, quoted or
/// not.
pub const MAX_DIALECT_CANDIDATES: usize = 8;

/// A table file as the helper read it: every row, as plain text cells.
/// Which rows are the header, the bookings and a preamble or footer is the
/// app's to detect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableRead {
    pub encoding: TextEncoding,
    pub encoding_source: EncodingSource,
    pub dialect: Dialect,
    /// Whether the user asked for the delimiter ([`ReadHints::delimiter`]).
    pub delimiter_requested: bool,
    /// The dialects tried, best first (only the chosen one when the
    /// delimiter was asked for).
    pub candidates: Vec<DialectCandidate>,
    /// The rows in the file's order, empty lines left out. Empty in the
    /// response itself: they arrive ahead of it.
    pub rows: Vec<TableRow>,
}

/// One row of a table: its cells' text in one string, and where each cell
/// ends. Cell `i` runs from the end of cell `i - 1` (0 for the first) to
/// its own end. Cells are single lines of plain text ([`display::is_line`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableRow {
    text: String,
    /// The byte offset in `text` where each cell ends.
    ends: Vec<u32>,
}

impl TableRow {
    /// A row of these cells, taken as they are: the reader cleans them
    /// first, the protocol's validation refuses a row that isn't clean.
    pub fn from_cells<I, S>(cells: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut row = Self::default();
        for cell in cells {
            row.push(cell.as_ref());
        }
        row
    }

    /// Appends a cell.
    ///
    /// # Panics
    ///
    /// If the row's text would exceed 4 GiB (a reader never builds one
    /// beyond [`validate::MAX_TABLE_COLUMNS`] cells of
    /// [`validate::MAX_TABLE_CELL_LEN`] bytes).
    pub fn push(&mut self, cell: &str) {
        self.text.push_str(cell);
        self.ends.push(u32::try_from(self.text.len()).expect("a row's text fits in u32 offsets"));
    }

    /// How many cells the row has.
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// The cell at `index`, if the row has one. Never panics, also on a
    /// row that failed validation.
    pub fn cell(&self, index: usize) -> Option<&str> {
        let end = *self.ends.get(index)? as usize;
        let start = match index {
            0 => 0,
            _ => *self.ends.get(index - 1)? as usize,
        };
        self.text.get(start..end)
    }

    /// The cells in order.
    pub fn cells(&self) -> impl Iterator<Item = &str> + '_ {
        (0..self.len()).map(|index| self.cell(index).unwrap_or_default())
    }

    /// The size of the row's text, in bytes.
    pub fn text_len(&self) -> usize {
        self.text.len()
    }
}

impl Validate for TableRow {
    fn validate(&self) -> validate::Result {
        let field = "table.row";
        ensure(!self.ends.is_empty(), field, "no cells")?;
        ensure(self.ends.len() <= validate::MAX_TABLE_COLUMNS, field, "too many cells")?;
        ensure(
            self.ends.last().map(|&end| end as usize) == Some(self.text.len()),
            field,
            "cells don't cover the text",
        )?;
        let mut start = 0;
        for &end in &self.ends {
            let end = end as usize;
            ensure(start <= end, field, "cells out of order")?;
            let cell = self.text.get(start..end);
            ensure(cell.is_some(), field, "a cell ends inside a character")?;
            let cell = cell.unwrap_or_default();
            ensure(display::is_line(cell, validate::MAX_TABLE_CELL_LEN), field, "a cell is too long or not plain")?;
            start = end;
        }
        Ok(())
    }
}

/// Counts what rows add to a table, against the bounds of one table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TableSize {
    pub rows: usize,
    pub cells: usize,
    pub text: usize,
}

impl TableSize {
    /// Adds `row`; `Err` with what is too large once the table exceeds
    /// [`validate::MAX_TABLE_ROWS`], [`validate::MAX_TABLE_CELLS`] or
    /// [`validate::MAX_TABLE_TEXT`].
    pub fn add(&mut self, row: &TableRow) -> Result<(), &'static str> {
        self.rows += 1;
        self.cells = self.cells.saturating_add(row.len());
        self.text = self.text.saturating_add(row.text_len());
        if self.rows > validate::MAX_TABLE_ROWS {
            Err("the table has too many rows")
        } else if self.cells > validate::MAX_TABLE_CELLS {
            Err("the table has too many cells")
        } else if self.text > validate::MAX_TABLE_TEXT {
            Err("the table holds too much text")
        } else {
            Ok(())
        }
    }
}

impl TableRead {
    /// What only the whole table can show: the run of the dialect it was
    /// read with lies within its rows (the other candidates' runs are of
    /// their own splits, see [`DialectCandidate::run_start`]). Checked once
    /// the rows that travel ahead of the response are back in it.
    pub fn check_runs(&self) -> validate::Result {
        let rows = self.rows.len() as u64;
        let within = self
            .candidates
            .iter()
            .filter(|c| c.dialect == self.dialect)
            .all(|c| u64::from(c.run_start) + u64::from(c.run_len) <= rows);
        ensure(within, "table.candidates", "a run beyond the rows")
    }
}

impl Validate for DialectCandidate {
    fn validate(&self) -> validate::Result {
        ensure(self.score <= 1000, "table.candidates", "score out of range")?;
        let bound = validate::MAX_TABLE_ROWS as u64;
        ensure(u64::from(self.run_start) + u64::from(self.run_len) <= bound, "table.candidates", "run out of range")?;
        ensure(usize::from(self.columns) <= validate::MAX_TABLE_COLUMNS, "table.candidates", "too many columns")
    }
}

impl Validate for TableRead {
    fn validate(&self) -> validate::Result {
        validate::items("table.candidates", &self.candidates, MAX_DIALECT_CANDIDATES)?;
        ensure(self.rows.len() <= validate::MAX_TABLE_ROWS, "table.rows", "too many entries")?;
        let mut size = TableSize::default();
        for row in &self.rows {
            row.validate()?;
            size.add(row).or_else(|problem| validate::fail("table.rows", problem))?;
        }
        Ok(())
    }
}

impl Validate for ReadHints {
    fn validate(&self) -> validate::Result {
        self.currency.as_ref().map_or(Ok(()), |currency| validate::currency("import.hints.currency", currency))
    }
}

impl Validate for FileContent {
    fn validate(&self) -> validate::Result {
        match self {
            FileContent::Statements(file) => file.validate(),
            FileContent::Table(table) => table.validate(),
            FileContent::Profile(profile) => {
                profile.check().or_else(|error| validate::fail("import.profile", error.0))?;
                // Its texts are shown, as plain lines.
                let plain = profile.texts().all(|text| display::is_line(text, display::MAX_LINE));
                ensure(plain, "import.profile", "a text isn't plain")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_is_one_string_with_its_cells_ends() {
        let row = TableRow::from_cells(["Buchungstag", "", "Betrag €"]);
        assert_eq!(row.len(), 3);
        assert_eq!(row.cells().collect::<Vec<_>>(), ["Buchungstag", "", "Betrag €"]);
        assert_eq!(row.cell(2), Some("Betrag €"));
        assert_eq!(row.cell(3), None);
        assert_eq!(row.text_len(), "BuchungstagBetrag €".len());
        assert_eq!(row.validate(), Ok(()));
    }

    #[test]
    fn rows_that_break_the_rules_are_refused_and_never_panic() {
        let forged = |text: &str, ends: Vec<u32>| TableRow { text: text.into(), ends };
        for (row, why) in [
            (forged("", vec![]), "no cells"),
            (forged("ab", vec![1]), "text beyond the last cell"),
            (forged("ab", vec![2, 1, 2]), "out of order"),
            (forged("äb", vec![1, 3]), "inside a character"),
            (forged("ab", vec![1, 5]), "beyond the text"),
            (TableRow::from_cells(["two\nlines"]), "a line break"),
            (TableRow::from_cells(["bidi\u{202E}"]), "invisible formatting"),
            (TableRow::from_cells(["x".repeat(validate::MAX_TABLE_CELL_LEN + 1)]), "a long cell"),
            (TableRow::from_cells(vec![""; validate::MAX_TABLE_COLUMNS + 1]), "too many cells"),
        ] {
            assert!(row.validate().is_err(), "{why}");
            // Reading a broken row is safe.
            let _ = row.cells().count();
            let _ = row.cell(1);
        }
        assert_eq!(TableRow::from_cells(vec![""; validate::MAX_TABLE_COLUMNS]).validate(), Ok(()));
        assert_eq!(TableRow::from_cells(["x".repeat(validate::MAX_TABLE_CELL_LEN)]).validate(), Ok(()));
    }

    #[test]
    fn a_table_is_bounded_in_rows_cells_and_text() {
        let mut size = TableSize { rows: validate::MAX_TABLE_ROWS - 1, ..TableSize::default() };
        assert_eq!(size.add(&TableRow::from_cells(["a"])), Ok(()));
        assert!(size.add(&TableRow::from_cells(["a"])).is_err());

        let mut size = TableSize { cells: validate::MAX_TABLE_CELLS - 2, ..TableSize::default() };
        assert_eq!(size.add(&TableRow::from_cells(["a", "b"])), Ok(()));
        assert!(size.add(&TableRow::from_cells(["a"])).is_err());

        let mut size = TableSize { text: validate::MAX_TABLE_TEXT - 2, ..TableSize::default() };
        assert_eq!(size.add(&TableRow::from_cells(["ab"])), Ok(()));
        assert!(size.add(&TableRow::from_cells(["c"])).is_err());
    }

    #[test]
    fn a_profile_file_is_small_and_read_without_a_format_or_hints() {
        use crate::types::{FileFormat, ImportFileRequest};
        assert_eq!(ImportFileRequest::profile(vec![b' '; validate::MAX_PROFILE_FILE_LEN]).validate(), Ok(()));
        assert!(ImportFileRequest::profile(vec![b' '; validate::MAX_PROFILE_FILE_LEN + 1]).validate().is_err());
        let with_format = ImportFileRequest { format: Some(FileFormat::Camt), ..ImportFileRequest::profile(vec![]) };
        assert!(with_format.validate().is_err());
        let hints = ReadHints { delimiter: Some(Delimiter::Tab), ..ReadHints::default() };
        assert!(ImportFileRequest { hints, ..ImportFileRequest::profile(vec![]) }.validate().is_err());
        // A statement file may be as large as any import, with hints.
        let large = ImportFileRequest {
            hints,
            ..ImportFileRequest::statement(None, vec![b' '; validate::MAX_IMPORT_FILE_LEN])
        };
        assert_eq!(large.validate(), Ok(()));
        assert!(ImportFileRequest::statement(None, vec![b' '; validate::MAX_IMPORT_FILE_LEN + 1]).validate().is_err());
    }

    fn table(rows: Vec<TableRow>) -> TableRead {
        let dialect = Dialect { delimiter: Delimiter::Semicolon, quoted: true };
        TableRead {
            encoding: TextEncoding::Utf8,
            encoding_source: EncodingSource::ValidUtf8,
            dialect,
            delimiter_requested: false,
            candidates: vec![DialectCandidate { dialect, score: 1000, columns: 2, run_start: 0, run_len: 2 }],
            rows,
        }
    }

    #[test]
    fn a_candidate_s_run_lies_within_the_rows() {
        let rows = vec![TableRow::from_cells(["a", "b"]), TableRow::from_cells(["1", "2"])];
        let mut read = table(rows);
        read.candidates[0].run_len = 2;
        assert_eq!(read.check_runs(), Ok(()));
        read.candidates[0].run_start = 1;
        assert!(read.check_runs().is_err());
        // Another dialect's run counts the rows of its own split, which
        // may be more.
        let mut other = read.candidates[0];
        other.dialect = Dialect { delimiter: Delimiter::Semicolon, quoted: false };
        read.candidates = vec![DialectCandidate { run_start: 0, ..read.candidates[0] }, other];
        assert_eq!(read.check_runs(), Ok(()));
        read.candidates[0].run_start = u32::MAX;
        assert!(read.validate().is_err(), "beyond any table");
    }

    #[test]
    fn a_table_read_is_checked_row_by_row() {
        let good = table(vec![TableRow::from_cells(["Datum", "Betrag"]), TableRow::from_cells(["1.1.26", "1,00"])]);
        assert_eq!(good.validate(), Ok(()));
        let bad_row = table(vec![TableRow::from_cells(["a\u{0}b"])]);
        assert!(bad_row.validate().is_err());
        let mut bad_score = table(vec![]);
        bad_score.candidates[0].score = 1001;
        assert!(bad_score.validate().is_err());
        let mut many = table(vec![]);
        many.candidates = vec![many.candidates[0]; MAX_DIALECT_CANDIDATES + 1];
        assert!(many.validate().is_err());
    }
}
