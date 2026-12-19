/* robustness.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Mutation tests of the profile file parser, which the bank helper runs
//! on profile files from elsewhere: whatever the bytes, it returns, in
//! bounded time and memory, and a profile it returns keeps its limits.
//! And of detection and mapping, which the app runs on the cells of any
//! table file the helper read: whatever the cells, they return in bounded
//! time, every booking they propose passes the protocol's checks, and an
//! exported profile reads back. Properties of the value readers: amounts
//! and dates written in each format read back exactly.

use kontofux_banking::types::ImportFileRequest;
use kontofux_banking::{BankError, FileContent, RequestProblem, Validate};
use kontofux_fuzz::{Campaign, Rng, TrackingAllocator};
use kontofux_import::profile::{parse, MAX_PROFILE_FILE_LEN};
use kontofux_import::values::{find_iban, parse_amount, parse_currency, parse_date};
use kontofux_import::{builtin_candidates, detect, export, RowOutcome, PREVIEW_ROWS};
use kontofux_model::import_profile::{DateFormat, DateSeparator, NumberFormat};
use kontofux_model::{Currency, Date};

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

const FULL: &str = r#"format = "kontofux-import-profile"
format_version = 1
id = "musterbank-giro"
name = "Musterbank Girokonto"
version = 2
verified = "2026-12"
sources = ["Musterbank's help pages"]
encoding = "windows-1252"
delimiter = ";"
date_format = "dd.mm.yy"
number_format = "decimal-comma"
sign = "direction"
columns = ["booking-date", "value-date", "counterparty", "purpose", "amount", "direction", "status"]

[match]
header = ["Buchungstag", "Valuta", "Empfänger", "Verwendungszweck", "Betrag", "S/H", "Status"]
preamble_labels = ["Kontonummer:", "Zeitraum:"]

[direction]
outgoing = ["S"]
incoming = ["H"]

[[status]]
text = "Gebucht"
meaning = "booked"

[[status]]
text = "Vorgemerkt"
meaning = "pending"

[[metadata]]
label = "Kontonummer:"
field = "iban"
"#;

const MINIMAL: &str = r#"format = "kontofux-import-profile"
format_version = 1
name = "x"
date_format = "iso-timestamp"
number_format = "decimal-point"
sign = "reversed"
columns = ["amount"]
[match]
header = ["Amount"]
"#;

const TOKENS: &[&str] = &[
    "[",
    "]",
    "[[",
    "]]",
    "{",
    "}",
    "=",
    ",",
    "\"",
    "'",
    "'''",
    "\"\"\"",
    "\\u0000",
    "\\n",
    "#",
    "\n",
    "1e400",
    "-1",
    "4294967296",
    "true",
    "1979-05-27T07:32:00Z",
    "inf",
    "nan",
    "format_version",
    "columns",
    "header",
    "sign",
    "direction",
    "outgoing",
    "incoming",
    "status",
    "meaning",
    "metadata",
    "field",
    "[match]",
    "[direction]",
    "[[status]]",
    "[[metadata]]",
    "\u{202E}",
    "\u{feff}",
];

#[test]
fn profile_files_parse_safely() {
    Campaign::new("profile files", [FULL, MINIMAL])
        .dictionary(TOKENS)
        .iterations(4_000)
        .max_len(MAX_PROFILE_FILE_LEN + 64)
        // The TOML parser lists the tokens first, about 24 bytes for each
        // byte of the file: about 1.5 MiB for the largest one.
        .max_allocation(4 << 20)
        .run(|data| {
            if let Ok(file) = parse(data) {
                assert_eq!(file.profile.check(), Ok(()));
            }
        });
}

/// Nesting as deep as the largest file allows is refused, not recursed
/// into until the stack overflows.
#[test]
fn deeply_nested_values_return() {
    for (open, close) in [("[", "]"), ("{a=", "}")] {
        let depth = (MAX_PROFILE_FILE_LEN - 16) / (open.len() + close.len());
        let document = format!("x = {}{}", open.repeat(depth), close.repeat(depth));
        assert!(document.len() <= MAX_PROFILE_FILE_LEN);
        assert!(parse(document.as_bytes()).is_err());
    }
}

const TODAY: Date = Date::new(2026, 12, 19).unwrap();

const TABLES: [&str; 5] = [
    include_str!("fixtures/ing-giro.csv"),
    include_str!("fixtures/dkb-giro.csv"),
    include_str!("fixtures/deutsche-bank.csv"),
    include_str!("fixtures/revolut.csv"),
    include_str!("fixtures/paypal-de.csv"),
];

const TABLE_TOKENS: &[&str] = &[
    ";",
    ",",
    "\t",
    "\"",
    "\n",
    "\r\n",
    "€",
    "EUR",
    "USD",
    "S",
    "H",
    "-",
    "+",
    "(",
    ")",
    ".",
    ",",
    "'",
    "\u{a0}",
    "31.12.2026",
    "12/31/2026",
    "2026-12-31",
    "2026-12-31T10:15:00+01:00",
    "31.12.26",
    "-1.234,56",
    "1,234.56",
    "9223372036854775807",
    "-92.233.720.368.547.758,08",
    "DE89 3704 0044 0532 0130 00",
    "Buchungstag",
    "Betrag",
    "Soll",
    "Haben",
    "Saldo",
    "Währung",
    "Status",
    "Vorgemerkt",
    "Gebühr",
    "Kontostand vom",
    "IBAN",
];

#[test]
fn any_table_is_detected_and_mapped_safely() {
    let candidates = builtin_candidates();
    Campaign::new("table detection", TABLES).dictionary(TABLE_TOKENS).iterations(1_500).max_len(16 << 10).run(|data| {
        let request = ImportFileRequest::statement(None, data.to_vec());
        let mut statements = |_: &ImportFileRequest| -> Result<FileContent, BankError> {
            Err(BankError::invalid_request(RequestProblem::UnknownFormat, "none"))
        };
        let Ok(FileContent::Table(table)) = kontofux_import_readers::read_file(&request, &mut statements, &|| Ok(()))
        else {
            return;
        };
        for profiles in [&candidates[..], &[]] {
            let detection = detect(&table, profiles, TODAY);
            assert!(detection.first_row <= table.rows.len() && detection.end_row <= table.rows.len());
            let mapping = detection.mapping(Currency::EUR, TODAY);
            let _ = mapping.file_metadata(&table);
            if let Ok(preview) = mapping.preview(&table, PREVIEW_ROWS) {
                assert!(preview.len() <= PREVIEW_ROWS);
            }
            if let Ok(mapped) = mapping.map_table(&table) {
                for tx in mapped.account.data.transactions.iter().flatten() {
                    assert_eq!(tx.validate(), Ok(()), "{tx:?}");
                }
            }
            if let Ok(profile) = mapping.to_profile(&table, "Fuzz") {
                if let Ok(written) = export(&profile) {
                    assert_eq!(parse(written.as_bytes()).map(|file| file.profile), Ok(profile));
                }
            }
        }
    });
}

#[test]
fn value_readers_take_any_text() {
    let formats: Vec<DateFormat> = all_date_formats();
    Campaign::new("cell values", TABLE_TOKENS.iter().copied())
        .dictionary(TABLE_TOKENS)
        .iterations(4_000)
        .max_len(4 << 10)
        .run(|data| {
            let text = kontofux_fuzz::text(data);
            for format in [NumberFormat::DecimalComma, NumberFormat::DecimalPoint] {
                if let Some(amount) = parse_amount(&text, format, Currency::EUR) {
                    assert!(amount.currency.is_none_or(|c| c == amount.money.currency()));
                }
            }
            for format in &formats {
                let _ = parse_date(&text, *format, TODAY);
            }
            let _ = parse_currency(&text);
            if let Some(iban) = find_iban(&text) {
                assert!(kontofux_model::sepa::validate_any_iban(&iban).is_ok());
            }
            let _ = kontofux_import::header::token(&text);
            let _ = kontofux_import::header::preamble_label(&text);
            let _ = kontofux_import::export::looks_like_data(&text);
        });
}

fn all_date_formats() -> Vec<DateFormat> {
    [DateSeparator::Dot, DateSeparator::Dash, DateSeparator::Slash]
        .into_iter()
        .flat_map(|s| {
            [
                DateFormat::DayMonthYear(s),
                DateFormat::DayMonthShortYear(s),
                DateFormat::MonthDayYear(s),
                DateFormat::MonthDayShortYear(s),
                DateFormat::YearMonthDay(s),
            ]
        })
        .chain([DateFormat::IsoTimestamp])
        .collect()
}

/// `minor` cents written as a bank might: grouped or not, with the sign in
/// front, behind or as parentheses, a currency before or after.
fn written(rng: &mut Rng, minor: i64, format: NumberFormat) -> String {
    let (decimal, group) = match format {
        NumberFormat::DecimalComma => (',', *rng.pick(&[".", " ", "'", ""])),
        NumberFormat::DecimalPoint => ('.', *rng.pick(&[",", " ", "'", ""])),
    };
    let magnitude = minor.unsigned_abs();
    let integer = (magnitude / 100).to_string();
    let mut grouped = String::new();
    for (i, c) in integer.chars().enumerate() {
        if i > 0 && (integer.len() - i).is_multiple_of(3) {
            grouped.push_str(group);
        }
        grouped.push(c);
    }
    let number = format!("{grouped}{decimal}{:02}", magnitude % 100);
    let signed = match (minor < 0, rng.below(3)) {
        (false, 0) => format!("+{number}"),
        (false, _) => number,
        (true, 0) => format!("-{number}"),
        (true, 1) => format!("{number}-"),
        (true, _) => format!("({number})"),
    };
    match rng.below(3) {
        0 => format!("{signed} €"),
        1 => format!("EUR {signed}"),
        _ => signed,
    }
}

#[test]
fn amounts_written_in_either_format_read_back_exactly() {
    let mut rng = Rng::new(0x4b46_5831);
    for _ in 0..20_000 {
        let minor = match rng.below(3) {
            0 => rng.next_u64() as i64 / 4,
            1 => (rng.next_u64() % 1_000_000) as i64 - 500_000,
            _ => (rng.next_u64() % 200) as i64 - 100,
        };
        for format in [NumberFormat::DecimalComma, NumberFormat::DecimalPoint] {
            let text = written(&mut rng, minor, format);
            let read = parse_amount(&text, format, Currency::EUR).map(|a| a.money.minor());
            assert_eq!(read, Some(minor), "{text:?} in {format:?}");
        }
    }
}

#[test]
fn dates_written_in_each_format_read_back() {
    let mut rng = Rng::new(0x4b46_5832);
    let formats = all_date_formats();
    for _ in 0..20_000 {
        let day = Date::from_day_number(Date::new(1950, 1, 1).unwrap().day_number() + (rng.next_u64() % 40_000) as i64);
        let format = *rng.pick(&formats);
        let (y, m, d) = (day.year(), day.month(), day.day());
        let sep = |s: DateSeparator| match s {
            DateSeparator::Dot => '.',
            DateSeparator::Dash => '-',
            DateSeparator::Slash => '/',
        };
        let text = match format {
            DateFormat::DayMonthYear(s) => format!("{d:02}{0}{m:02}{0}{y}", sep(s)),
            DateFormat::DayMonthShortYear(s) => format!("{d}{0}{m}{0}{1:02}", sep(s), y % 100),
            DateFormat::MonthDayYear(s) => format!("{m}{0}{d}{0}{y}", sep(s)),
            DateFormat::MonthDayShortYear(s) => format!("{m:02}{0}{d:02}{0}{1:02}", sep(s), y % 100),
            DateFormat::YearMonthDay(s) => format!("{y}{0}{m:02}{0}{d:02}", sep(s)),
            DateFormat::IsoTimestamp => format!("{y}-{m:02}-{d:02}T{:02}:{:02}:00Z", rng.below(24), rng.below(60)),
        };
        let short = matches!(format, DateFormat::DayMonthShortYear(_) | DateFormat::MonthDayShortYear(_));
        let expected = if short && (y < TODAY.year() - 79 || y > TODAY.year() + 20) { None } else { Some(day) };
        if short && expected.is_none() {
            // Out of the window: read as the year of the window instead.
            assert_ne!(parse_date(&text, format, TODAY), Some(day), "{text}");
            continue;
        }
        assert_eq!(parse_date(&text, format, TODAY), expected, "{text} {format:?}");
    }
}

/// A table of the largest size is detected in the time of its sample, and
/// mapped in time linear in its rows.
#[test]
fn a_large_table_is_detected_quickly() {
    let mut text = String::from("Buchungstag;Verwendungszweck;Betrag;Saldo\n");
    for i in 0..100_000 {
        text.push_str(&format!("{:02}.12.2026;Buchung {i};-1,00;{},00\n", 1 + i % 28, 100_000 - i));
    }
    let request = ImportFileRequest::statement(None, text.into_bytes());
    let mut statements = |_: &ImportFileRequest| -> Result<FileContent, BankError> {
        Err(BankError::invalid_request(RequestProblem::UnknownFormat, "none"))
    };
    let Ok(FileContent::Table(table)) = kontofux_import_readers::read_file(&request, &mut statements, &|| Ok(()))
    else {
        panic!("not a table");
    };
    let started = std::time::Instant::now();
    let detection = detect(&table, &builtin_candidates(), TODAY);
    let detected = started.elapsed();
    let mapped = detection.mapping(Currency::EUR, TODAY).map_table(&table).unwrap();
    let all = started.elapsed();
    assert_eq!(mapped.account.data.transactions.as_ref().map(Vec::len), Some(100_000));
    assert!(mapped.errors.is_empty());
    // Generous bounds for debug builds on slow machines.
    assert!(detected < std::time::Duration::from_secs(2), "{detected:?}");
    assert!(all < std::time::Duration::from_secs(20), "{all:?}");
    let _ = RowOutcome::Skipped;
}
