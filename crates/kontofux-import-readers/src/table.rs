/* table.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Table files (CSV and its relatives): how their cells are separated, and
//! their rows as plain text cells.
//!
//! The dialect is our own guess: every delimiter (`;`, `,`, tab, `|`),
//! with and without `"` quoting, splits the first [`SAMPLE_ROWS`] rows, and
//! the one under which most of them are in a run of rows with the same
//! number (at least two) of cells wins; of several runs the one with the
//! most cells counts, and a table needs a run of two rows at least (a
//! header and a booking). A preamble before the header or a
//! footer after the bookings only shortens that run. Ties go to quoting,
//! then to the delimiter that occurs least in numbers and texts: `;`, tab,
//! `,`, `|`. Which rows are the header and the bookings the app detects on
//! the cells.
//!
//! Every bound of [`kontofux_banking::validate`] for tables is kept while
//! reading, so a file can't make the helper build more than one table may
//! hold.

use csv_core::{ReadRecordResult, Reader, ReaderBuilder};
use kontofux_banking::import::TableSize;
use kontofux_banking::validate::{MAX_TABLE_CELL_LEN, MAX_TABLE_COLUMNS};
use kontofux_banking::{Dialect, DialectCandidate, TableRow};
use kontofux_model::import_profile::Delimiter;

use crate::text;

/// Rows the dialect is guessed from.
pub const SAMPLE_ROWS: usize = 200;
/// Longest row, in bytes as it stands in the file (quotes undone): more
/// than the most cells of the longest length, so only a quote that is never
/// closed (which makes the rest of the file one cell) reaches it.
pub const MAX_RAW_ROW_LEN: usize = 1 << 20;
/// Most cells of a row while it is read: empty cells at its end beyond
/// [`MAX_TABLE_COLUMNS`] are dropped (spreadsheets pad rows with them).
const MAX_RAW_CELLS: usize = 4096;

/// The delimiters, in the order ties go.
const DELIMITERS: [Delimiter; 4] = [Delimiter::Semicolon, Delimiter::Tab, Delimiter::Comma, Delimiter::Pipe];

fn byte(delimiter: Delimiter) -> u8 {
    match delimiter {
        Delimiter::Semicolon => b';',
        Delimiter::Comma => b',',
        Delimiter::Tab => b'\t',
        Delimiter::Pipe => b'|',
    }
}

/// Why a table can't be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableError {
    /// No dialect splits the rows into a table.
    NotATable,
    /// The table breaks a bound (what it is).
    TooLarge(&'static str),
}

/// A table file's dialect, the candidates tried and its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub dialect: Dialect,
    pub candidates: Vec<DialectCandidate>,
    pub rows: Vec<TableRow>,
}

/// Reads `text` as a table, split by the `requested` delimiter or the one
/// guessed.
pub fn read(text: &str, requested: Option<Delimiter>) -> Result<Table, TableError> {
    let delimiters = match requested {
        Some(delimiter) => vec![delimiter],
        None => DELIMITERS.to_vec(),
    };
    let mut candidates = Vec::new();
    for delimiter in delimiters {
        for quoted in [true, false] {
            let dialect = Dialect { delimiter, quoted };
            candidates.push(score(text, dialect));
        }
    }
    // Stable: ties keep the order above.
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.score));
    let best = candidates[0];
    if best.score == 0 && requested.is_none() {
        return Err(TableError::NotATable);
    }
    let rows = rows(text, best.dialect)?;
    if rows.is_empty() {
        return Err(TableError::NotATable);
    }
    Ok(Table { dialect: best.dialect, candidates, rows })
}

/// How well the first [`SAMPLE_ROWS`] rows of `text` fit `dialect`.
fn score(text: &str, dialect: Dialect) -> DialectCandidate {
    let mut counts = Vec::with_capacity(SAMPLE_ROWS);
    // A row too long to sample ends the sample. Blank rows are left out,
    // as from the table, so the run's start is a row of it.
    let _ = for_each_record(text, dialect, |cells| {
        if !is_blank(cells) {
            counts.push(cells.len());
        }
        counts.len() < SAMPLE_ROWS
    });
    // The run that covers the most cells: a preamble of label and value
    // rows may be as long as the bookings, but is narrower.
    let (mut run_start, mut run_len, mut columns) = (0, 0, 0);
    let mut start = 0;
    for index in 1..=counts.len() {
        if index == counts.len() || counts[index] != counts[start] {
            let len = index - start;
            if counts[start] >= 2 && len >= 2 && len * counts[start] > run_len * columns {
                (run_start, run_len, columns) = (start, len, counts[start]);
            }
            start = index;
        }
    }
    let score = if counts.is_empty() { 0 } else { run_len * 1000 / counts.len() };
    DialectCandidate {
        dialect,
        // At most 1000, SAMPLE_ROWS and MAX_RAW_CELLS.
        score: u16::try_from(score).unwrap_or(u16::MAX),
        columns: u16::try_from(columns.min(MAX_TABLE_COLUMNS)).unwrap_or(u16::MAX),
        run_start: u32::try_from(run_start).unwrap_or(u32::MAX),
        run_len: u32::try_from(run_len).unwrap_or(u32::MAX),
    }
}

/// Every row of `text` in `dialect`, as plain text cells, rows without
/// any text left out.
fn rows(text: &str, dialect: Dialect) -> Result<Vec<TableRow>, TableError> {
    let mut rows = Vec::new();
    let mut size = TableSize::default();
    let mut failure = None;
    for_each_record(text, dialect, |cells| {
        if is_blank(cells) {
            return true;
        }
        let mut cells = cells;
        // Padding beyond the widest table a profile can describe.
        while cells.len() > MAX_TABLE_COLUMNS && cells.last().is_some_and(|cell| cell.trim().is_empty()) {
            cells = &cells[..cells.len() - 1];
        }
        if cells.len() > MAX_TABLE_COLUMNS {
            failure = Some(TableError::TooLarge("a row has too many cells"));
            return false;
        }
        let mut row = TableRow::default();
        let mut cell = String::new();
        for raw in cells {
            cell.clear();
            text::push_line(&mut cell, raw, MAX_TABLE_CELL_LEN);
            row.push(&cell);
        }
        if let Err(problem) = size.add(&row) {
            failure = Some(TableError::TooLarge(problem));
            return false;
        }
        rows.push(row);
        true
    })?;
    match failure {
        Some(error) => Err(error),
        None => Ok(rows),
    }
}

/// Whether a row has no text: every cell is empty once made plain
/// ([`text::push_line`] trims whitespace and drops invisible formatting).
fn is_blank(cells: &[&str]) -> bool {
    let blank = |c: char| c.is_whitespace() || (!c.is_control() && !kontofux_banking::display::is_allowed(c));
    cells.iter().all(|cell| cell.chars().all(blank))
}

/// Splits `text` into records in `dialect` and calls `each` with every
/// record's cells, until it returns `false` or the text ends.
fn for_each_record(text: &str, dialect: Dialect, mut each: impl FnMut(&[&str]) -> bool) -> Result<(), TableError> {
    let mut reader: Reader =
        ReaderBuilder::new().delimiter(byte(dialect.delimiter)).quoting(dialect.quoted).double_quote(true).build();
    let mut input = text.as_bytes();
    let mut output = vec![0u8; 4096];
    let mut ends = vec![0usize; 64];
    let (mut output_len, mut ends_len) = (0, 0);
    loop {
        let (result, read, written, ended) =
            reader.read_record(input, &mut output[output_len..], &mut ends[ends_len..]);
        input = &input[read..];
        output_len += written;
        ends_len += ended;
        match result {
            ReadRecordResult::InputEmpty => {}
            ReadRecordResult::OutputFull => {
                if output.len() >= MAX_RAW_ROW_LEN {
                    return Err(TableError::TooLarge("a row is too long (is a quote never closed?)"));
                }
                output.resize((output.len() * 2).min(MAX_RAW_ROW_LEN), 0);
            }
            ReadRecordResult::OutputEndsFull => {
                if ends.len() >= MAX_RAW_CELLS {
                    return Err(TableError::TooLarge("a row has too many cells"));
                }
                ends.resize((ends.len() * 2).min(MAX_RAW_CELLS), 0);
            }
            ReadRecordResult::Record => {
                let record = &output[..output_len];
                let mut cells = Vec::with_capacity(ends_len);
                let mut start = 0;
                for &end in &ends[..ends_len] {
                    // Cells are split at ASCII bytes of valid UTF-8, so each
                    // is valid UTF-8 itself.
                    cells.push(record.get(start..end).and_then(|cell| std::str::from_utf8(cell).ok()).unwrap_or(""));
                    start = end;
                }
                let go_on = each(&cells);
                (output_len, ends_len) = (0, 0);
                if !go_on {
                    return Ok(());
                }
            }
            ReadRecordResult::End => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cells(table: &Table) -> Vec<Vec<String>> {
        table.rows.iter().map(|row| row.cells().map(str::to_owned).collect()).collect()
    }

    const ING_LIKE: &str = "Umsatzanzeige;Datei erstellt am: 18.12.2026 10:00\n\
\n\
IBAN;DE02 1203 0000 0000 2020 51\n\
Kontoname;Girokonto\n\
Zeitraum;01.12.2026 - 18.12.2026\n\
Saldo;1.234,56;EUR\n\
\n\
Buchung;Valuta;Auftraggeber/Empfänger;Buchungstext;Verwendungszweck;Saldo;Währung;Betrag;Währung\n\
17.12.2026;17.12.2026;Stadtwerke Musterstadt;Lastschrift;Abschlag Dezember;1.234,56;EUR;-45,00;EUR\n\
16.12.2026;16.12.2026;Erika Mustermann;Gutschrift;\"Miete; Dezember\";1.279,56;EUR;500,00;EUR\n\
15.12.2026;15.12.2026;Bäckerei;Kartenzahlung;\"Brötchen \"\"frisch\"\"\";779,56;EUR;-3,20;EUR\n";

    #[test]
    fn a_preamble_doesnt_hide_the_semicolons() {
        let table = read(ING_LIKE, None).unwrap();
        assert_eq!(table.dialect, Dialect { delimiter: Delimiter::Semicolon, quoted: true });
        let best = table.candidates[0];
        assert_eq!((best.columns, best.run_start, best.run_len), (9, 5, 4), "the header and three bookings");
        // Empty lines are left out, quotes undone.
        let rows = cells(&table);
        assert_eq!(rows.len(), 9);
        assert_eq!(rows[0], ["Umsatzanzeige", "Datei erstellt am: 18.12.2026 10:00"]);
        assert_eq!(rows[6][4], "Abschlag Dezember");
        assert_eq!(rows[7][4], "Miete; Dezember");
        assert_eq!(rows[8][4], "Brötchen \"frisch\"");
        assert_eq!(table.candidates.len(), 8);
    }

    /// A comma in each amount may split rows into the same number of cells
    /// too: the semicolon wins the tie.
    #[test]
    fn decimal_commas_lose_to_semicolons() {
        let text = "01.12.2026;-500,00\n02.12.2026;2000,00\n";
        let table = read(text, None).unwrap();
        assert_eq!(table.dialect.delimiter, Delimiter::Semicolon);
        let comma = table.candidates.iter().find(|c| c.dialect.delimiter == Delimiter::Comma).unwrap();
        assert_eq!(comma.score, table.candidates[0].score, "a tie");
        let with_header = read("Datum;Betrag\n01.12.2026;-500,00\n02.12.2026;2000,00\n", None).unwrap();
        assert_eq!(with_header.dialect.delimiter, Delimiter::Semicolon);
    }

    #[test]
    fn commas_tabs_and_pipes_are_found() {
        let text = "Booking Date,Partner Name,Amount (EUR)\n2026-12-01,\"Doe, Jane\",-12.50\n2026-12-02,ACME,99.00\n";
        let table = read(text, None).unwrap();
        assert_eq!(table.dialect, Dialect { delimiter: Delimiter::Comma, quoted: true });
        assert_eq!(cells(&table)[1], ["2026-12-01", "Doe, Jane", "-12.50"]);
        for (text, delimiter) in [("a\tb\tc\n1\t2\t3\n", Delimiter::Tab), ("a|b\n1|2\n3|4\n", Delimiter::Pipe)] {
            assert_eq!(read(text, None).unwrap().dialect.delimiter, delimiter, "{text:?}");
        }
    }

    /// A stray quote at a cell's start would swallow the rest of the file
    /// when quoting: the file splits better without it.
    #[test]
    fn quoting_is_given_up_where_it_breaks_the_rows() {
        let text = "Datum;Text;Betrag\n01.12.2026;\"Zoll 24\";1,00\n02.12.2026;\"5 Zoll Monitor;2,00\n03.12.2026;Kabel;3,00\n04.12.2026;Maus;4,00\n";
        let table = read(text, None).unwrap();
        assert_eq!(table.dialect, Dialect { delimiter: Delimiter::Semicolon, quoted: false });
        assert_eq!(cells(&table).len(), 5);
    }

    #[test]
    fn the_requested_delimiter_is_used() {
        let table = read("a;b,c\n1;2,3\n", Some(Delimiter::Comma)).unwrap();
        assert_eq!(cells(&table)[0], ["a;b", "c"]);
        assert!(table.candidates.iter().all(|c| c.dialect.delimiter == Delimiter::Comma));
        // Even if it splits nothing.
        assert_eq!(cells(&read("single\ncolumn\n", Some(Delimiter::Tab)).unwrap()).len(), 2);
    }

    #[test]
    fn text_that_is_no_table_is_refused() {
        assert_eq!(read("Just a letter\nwith lines\nof prose\n", None), Err(TableError::NotATable));
        assert_eq!(read("", None), Err(TableError::NotATable));
        assert_eq!(read("\n\n;;;\n", Some(Delimiter::Semicolon)), Err(TableError::NotATable));
    }

    #[test]
    fn cells_are_plain_trimmed_lines() {
        let text = "a;b\n\"zwei\nZeilen\";  Leerzeichen  \n\"x\u{202E}y\";\u{7}\n";
        let rows = cells(&read(text, None).unwrap());
        assert_eq!(rows[1], ["zwei Zeilen", "Leerzeichen"]);
        assert_eq!(rows[2], ["xy", "\u{fffd}"]);
        let long = format!("a;b\n{};x\n", "€".repeat(MAX_TABLE_CELL_LEN));
        let rows = read(&long, None).unwrap().rows;
        assert!(rows[1].cell(0).unwrap().len() <= MAX_TABLE_CELL_LEN);
        assert!(rows[1].cell(0).unwrap().ends_with('…'));
    }

    #[test]
    fn padding_beyond_the_widest_table_is_dropped() {
        let padded = format!("a;b{}\n1;2{}\n", ";".repeat(100), ";".repeat(100));
        let table = read(&padded, None).unwrap();
        assert!(table.rows.iter().all(|row| row.len() == MAX_TABLE_COLUMNS));
        let wide = format!("{}\n", vec!["x"; MAX_TABLE_COLUMNS + 1].join(";"));
        assert_eq!(read(&wide.repeat(2), None), Err(TableError::TooLarge("a row has too many cells")));
        let wider = format!("{}\n", vec!["x"; MAX_RAW_CELLS + 1].join(";"));
        assert!(matches!(read(&wider, Some(Delimiter::Semicolon)), Err(TableError::TooLarge(_))));
    }

    #[test]
    fn a_quote_never_closed_is_refused_not_buffered() {
        let text = format!("a;b\n\"{}", "x".repeat(MAX_RAW_ROW_LEN + 10));
        assert!(matches!(read(&text, Some(Delimiter::Semicolon)), Err(TableError::TooLarge(_))));
    }

    #[test]
    fn a_table_is_bounded_in_rows() {
        let text = "a;b\n".repeat(kontofux_banking::validate::MAX_TABLE_ROWS + 1);
        assert_eq!(read(&text, None), Err(TableError::TooLarge("the table has too many rows")));
        let text = "a;b\n".repeat(kontofux_banking::validate::MAX_TABLE_ROWS);
        assert_eq!(read(&text, None).unwrap().rows.len(), kontofux_banking::validate::MAX_TABLE_ROWS);
    }

    #[test]
    fn line_ends_of_every_system_split_rows() {
        let rows = cells(&read("a;b\r\n1;2\r3;4\n5;6", None).unwrap());
        assert_eq!(rows, [["a", "b"], ["1", "2"], ["3", "4"], ["5", "6"]]);
    }
}
