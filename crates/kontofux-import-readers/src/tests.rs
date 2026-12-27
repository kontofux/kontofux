/* tests.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a file is read as, and the ZIP bundles' bounds. The backend's
//! statement formats are played by a fake reader: a file starting with
//! `CAMT` is a camt statement of one account, `MT940` one of MT940, `BAD`
//! a broken camt file; anything else is of no format it knows.

use std::io::{Cursor, Write};

use kontofux_banking::testing::ScriptedInteraction;
use kontofux_banking::types::{AccountData, ImportedAccount, SupportedOperations, SupportedTanKinds};
use kontofux_banking::{DateOrder, Dialect, EncodingSource, ReadHints};
use kontofux_model::import_profile::{Delimiter, TextEncoding};
use zip::write::SimpleFileOptions;
use zip::CompressionMethod;

use super::*;

fn fake_statements(request: &ImportFileRequest) -> Result<FileContent, BankError> {
    let data = request.data.as_slice();
    let format = if data.starts_with(b"CAMT") {
        FileFormat::Camt
    } else if data.starts_with(b"MT940") {
        FileFormat::Mt940
    } else if data.starts_with(b"BAD") {
        return Err(BankError::new(BankErrorKind::InvalidRequest, "a broken camt file"));
    } else if data.starts_with(b"<?xml") {
        return Err(BankError::unsupported("this kind of ISO 20022 document"));
    } else {
        return Err(BankError::invalid_request(RequestProblem::UnknownFormat, "unknown"));
    };
    let account = ImportedAccount {
        account: AccountRef { iban: Some("DE02120300000000202051".into()), ..AccountRef::default() },
        bic: None,
        currency: None,
        owner: None,
        data: AccountData { transactions: Some(vec![]), ..AccountData::default() },
    };
    Ok(FileContent::Statements(ImportedFile { format, accounts: vec![account] }))
}

fn never_cancelled() -> Result<(), BankError> {
    Ok(())
}

fn read(file: &ImportFileRequest) -> Result<FileContent, BankError> {
    read_file(file, &mut fake_statements, &never_cancelled)
}

fn read_bytes(data: &[u8]) -> Result<FileContent, BankError> {
    read(&ImportFileRequest::statement(None, data.to_vec()))
}

fn statements(content: Result<FileContent, BankError>) -> ImportedFile {
    match content {
        Ok(FileContent::Statements(file)) => file,
        other => panic!("not statements: {other:?}"),
    }
}

fn table(content: Result<FileContent, BankError>) -> TableRead {
    match content {
        Ok(FileContent::Table(table)) => table,
        other => panic!("not a table: {other:?}"),
    }
}

const QIF: &[u8] = b"!Type:Bank\nD12/23/2026\nT-12.50\nPMusterstrom\n^\n";

#[test]
fn each_format_is_recognised_by_its_content() {
    assert_eq!(statements(read_bytes(b"CAMT...")).format, FileFormat::Camt);
    assert_eq!(statements(read_bytes(b"MT940...")).format, FileFormat::Mt940);
    assert_eq!(statements(read_bytes(QIF)).format, FileFormat::Qif);
    assert_eq!(statements(read_bytes(b"<OFX><BANKMSGSRSV1></BANKMSGSRSV1></OFX>")).format, FileFormat::Ofx);
    let csv = table(read_bytes(b"Datum;Betrag\n01.12.2026;-1,00\n"));
    assert_eq!(csv.dialect.delimiter, Delimiter::Semicolon);
    assert_eq!((csv.encoding, csv.encoding_source), (TextEncoding::Utf8, EncodingSource::ValidUtf8));
    assert!(!csv.delimiter_requested);
    assert_eq!(csv.rows.len(), 2);
}

#[test]
fn the_named_format_is_the_one_read() {
    let ofx = ImportFileRequest::statement(Some(FileFormat::Ofx), QIF.to_vec());
    assert!(statements(read(&ofx)).accounts.is_empty(), "QIF holds no OFX statement");
    let qif = ImportFileRequest::statement(Some(FileFormat::Qif), b"D12/03/2026\nT1.00\n^\n".to_vec());
    assert!(statements(read(&qif)).accounts.is_empty(), "no list header");
    let camt = ImportFileRequest::statement(Some(FileFormat::Camt), b"Datum;Betrag\n1;2\n".to_vec());
    assert_eq!(read(&camt).unwrap_err().problem, Some(RequestProblem::UnknownFormat), "never a table");
}

#[test]
fn binary_and_unknown_files_are_left_to_the_user() {
    for data in
        [&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..], b"", b"\n\n", b"one line of prose\n", b"<?xml version=\"1.0\"?><x/>"]
    {
        let error = read_bytes(data).unwrap_err();
        let expected =
            if data.starts_with(b"<?xml") { BankErrorKind::Unsupported } else { BankErrorKind::InvalidRequest };
        assert_eq!(error.kind, expected, "{data:?}");
        if expected == BankErrorKind::InvalidRequest {
            assert_eq!(error.problem, Some(RequestProblem::UnknownFormat), "{data:?}");
        }
    }
}

#[test]
fn spreadsheets_and_pdf_files_are_refused_as_unsupported() {
    let xls = [OLE2_MAGIC, b"rest"].concat();
    let xlsx =
        zip_of(&[("[Content_Types].xml", b"<Types/>"), ("xl/workbook.xml", b"<workbook/>")], CompressionMethod::Stored);
    let ods = zip_of(&[("mimetype", b"application/vnd.oasis.opendocument.spreadsheet")], CompressionMethod::Stored);
    for data in [xls, xlsx, ods, b"%PDF-1.7 statement".to_vec()] {
        assert_eq!(read_bytes(&data).unwrap_err().kind, BankErrorKind::Unsupported);
    }
}

#[test]
fn hints_change_how_a_table_is_read() {
    let data = b"Empf\xE4nger,Betrag;W\xE4hrung\nM\xFCller,1;EUR\n".to_vec();
    let guessed = table(read_bytes(&data));
    assert_eq!((guessed.encoding, guessed.encoding_source), (TextEncoding::Windows1252, EncodingSource::Guessed));
    assert_eq!(guessed.rows[1].cell(0), Some("Müller,1"));
    let hints = ReadHints {
        encoding: Some(TextEncoding::Iso8859_15),
        delimiter: Some(Delimiter::Comma),
        ..ReadHints::default()
    };
    let asked = table(read(&ImportFileRequest { hints, ..ImportFileRequest::statement(None, data) }));
    assert_eq!((asked.encoding, asked.encoding_source), (TextEncoding::Iso8859_15, EncodingSource::Requested));
    assert!(asked.delimiter_requested);
    assert_eq!(asked.rows[1].cells().collect::<Vec<_>>(), ["Müller", "1;EUR"]);
}

/// Quoted empty lines (DKB writes them around its preamble) are blank in
/// the quoted split but rows of the unquoted one: the candidates' runs
/// count different rows, and the table is still read.
#[test]
fn quoted_empty_lines_dont_make_a_table_unreadable() {
    let text =
        "\"\"\n\"Girokonto\";\"DE89370400440532013000\"\n\"\"\n\"Kontostand vom 19.12.2026:\";\"1,00 €\"\n\"\"\n\
\"Datum\";\"Text\";\"Betrag\"\n\"18.12.26\";\"Strom\";\"-84,00\"\n\"15.12.26\";\"Gehalt\";\"2.345,67\"\n";
    let table = table(read_bytes(text.as_bytes()));
    assert_eq!(table.dialect, Dialect { delimiter: Delimiter::Semicolon, quoted: true });
    assert_eq!(table.rows.len(), 5);
    let unquoted =
        table.candidates.iter().find(|c| !c.dialect.quoted && c.dialect.delimiter == Delimiter::Semicolon).unwrap();
    assert!(unquoted.run_start + unquoted.run_len > 5, "{unquoted:?}");
}

#[test]
fn a_qif_file_s_hints_are_used() {
    let ambiguous = b"!Type:Bank\nD03/04/2026\nT1.00\n^\n".to_vec();
    let error = read_bytes(&ambiguous).unwrap_err();
    assert_eq!(error.problem, Some(RequestProblem::AmbiguousDateOrder));
    let hints = ReadHints { date_order: Some(DateOrder::MonthDay), ..ReadHints::default() };
    let file = statements(read(&ImportFileRequest { hints, ..ImportFileRequest::statement(None, ambiguous) }));
    let entry = &file.accounts[0].data.transactions.as_ref().unwrap()[0];
    assert_eq!((entry.booking_date.month(), entry.booking_date.day()), (3, 4));
}

const PROFILE: &str = r#"format = "kontofux-import-profile"
format_version = 1
name = "Musterbank"
date_format = "dd.mm.yyyy"
number_format = "decimal-comma"
sign = "signed"
columns = ["booking-date", "amount"]
[match]
header = ["Datum", "Betrag"]
"#;

#[test]
fn a_profile_file_is_read_as_a_profile_only() {
    let Ok(FileContent::Profile(profile)) = read(&ImportFileRequest::profile(PROFILE.as_bytes().to_vec())) else {
        panic!("no profile")
    };
    assert_eq!(profile.name, "Musterbank");
    // A statement file is never read as a profile, nor the other way round.
    assert!(read(&ImportFileRequest::profile(QIF.to_vec())).is_err());
    assert!(!matches!(read_bytes(PROFILE.as_bytes()), Ok(FileContent::Profile(_))));
}

/// What would break the protocol's rules is refused here, with a reason,
/// instead of the response failing to send.
#[test]
fn content_beyond_the_protocol_s_rules_is_refused() {
    let hidden = PROFILE.replace("name = \"Musterbank\"", "name = \"Muster\u{202E}bank\"");
    let error = read(&ImportFileRequest::profile(hidden.into_bytes())).unwrap_err();
    assert_eq!(error.kind, BankErrorKind::InvalidRequest);
    assert!(error.detail.contains("import.profile"), "{}", error.detail);
}

fn zip_of(entries: &[(&str, &[u8])], method: CompressionMethod) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(method);
    for (name, content) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn a_bundle_s_statements_are_read_and_the_rest_left_out() {
    let data = zip_of(
        &[
            ("2026-12-01.xml", b"CAMT 1"),
            ("statement.pdf", b"%PDF-1.7"),
            ("../../etc/passwd", b"CAMT 2"),
            ("readme.txt", b"hi"),
        ],
        CompressionMethod::Deflated,
    );
    let file = statements(read_bytes(&data));
    assert_eq!((file.format, file.accounts.len()), (FileFormat::Camt, 2));
    assert_eq!(file.validate(), Ok(()));
}

#[test]
fn a_bundle_fails_as_a_whole() {
    let mixed = zip_of(&[("a", b"CAMT"), ("b", b"MT940")], CompressionMethod::Stored);
    let broken = zip_of(&[("a", b"CAMT"), ("b", b"BAD")], CompressionMethod::Stored);
    let nested = zip_of(
        &[("a", b"CAMT"), ("inner.zip", &zip_of(&[("c", b"CAMT")], CompressionMethod::Stored))],
        CompressionMethod::Stored,
    );
    let nothing = zip_of(&[("readme.txt", b"hi")], CompressionMethod::Stored);
    for (data, why) in [
        (mixed, "mixed formats"),
        (broken, "a broken entry"),
        (nested, "an archive inside"),
        (nothing, "no statements"),
    ] {
        assert_eq!(read_bytes(&data).unwrap_err().kind, BankErrorKind::InvalidRequest, "{why}");
    }
    let mut damaged = zip_of(&[("a", &b"CAMT ".repeat(100))], CompressionMethod::Deflated);
    // Past the entry's local header (30 bytes and its name): in the
    // deflated data.
    damaged[33] ^= 0xFF;
    assert!(read_bytes(&damaged).is_err(), "a checksum or inflate error");
}

#[test]
fn a_zip_bomb_is_stopped_while_unpacking() {
    // A megabyte of the same byte packs to about a kilobyte: far beyond
    // the ratio.
    let mut bomb = b"CAMT".to_vec();
    bomb.resize(1 << 20, b' ');
    let data = zip_of(&[("bomb.xml", &bomb)], CompressionMethod::Deflated);
    assert!(data.len() < (1 << 20) / bundle::MAX_RATIO as usize);
    let error = read_bytes(&data).unwrap_err();
    assert!(error.detail.contains("unpacks to too much"), "{}", error.detail);
    // Stored, the same content is fine.
    assert!(read_bytes(&zip_of(&[("big.xml", &bomb)], CompressionMethod::Stored)).is_ok());
}

#[test]
fn a_bundle_is_bounded_in_entries_and_in_all() {
    let names: Vec<String> = (0..=bundle::MAX_ENTRIES).map(|n| format!("{n}.xml")).collect();
    let many: Vec<(&str, &[u8])> = names.iter().map(|name| (name.as_str(), &b"CAMT"[..])).collect();
    let error = read_bytes(&zip_of(&many, CompressionMethod::Stored)).unwrap_err();
    assert!(error.detail.contains("too many entries"), "{}", error.detail);
    assert_eq!(
        statements(read_bytes(&zip_of(&many[1..], CompressionMethod::Stored))).accounts.len(),
        bundle::MAX_ENTRIES
    );

    // Five stored entries of 13 MiB unpack to more than 64 MiB: the fifth
    // is refused. (Stored, so they are within the ratio; the
    // archive itself is larger than any file sent to the helper, which
    // doesn't matter for the bound.)
    let mut big = b"CAMT".to_vec();
    big.resize(13 << 20, b' ');
    let five: Vec<(&str, &[u8])> = ["a", "b", "c", "d", "e"].iter().map(|name| (*name, big.as_slice())).collect();
    let mut entries = |_: Vec<u8>| Ok(None);
    let error = bundle::read(&zip_of(&five, CompressionMethod::Stored), &mut entries, &never_cancelled).unwrap_err();
    assert!(error.detail.contains("unpacks to too much"), "{}", error.detail);
}

/// The ZIP reader may fall back to an earlier end record than the one
/// checked: the entries of the directory are counted wherever they are.
#[test]
fn hidden_directory_entries_are_counted() {
    let names: Vec<String> = (0..=bundle::MAX_ENTRIES).map(|n| format!("{n}")).collect();
    let many: Vec<(&str, &[u8])> = names.iter().map(|name| (name.as_str(), &b"CAMT"[..])).collect();
    let mut data = zip_of(&many, CompressionMethod::Stored);
    let end = data.len() - 22;
    data[end + 8..end + 12].copy_from_slice(&[1, 0, 1, 0]);
    let error = read_bytes(&data).unwrap_err();
    assert!(error.detail.contains("too many entries"), "{}", error.detail);
}

/// An entry that claims to take more of the archive than it does gets no
/// larger share of the ratio.
#[test]
fn the_ratio_counts_the_bytes_an_entry_really_takes() {
    let mut bomb = b"CAMT".to_vec();
    bomb.resize(1 << 20, b' ');
    let mut data = zip_of(&[("bomb.xml", &bomb)], CompressionMethod::Deflated);
    // The central directory's compressed size (offset 20 of its entry),
    // claimed a hundred times larger.
    let directory = data.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    let size = u32::from_le_bytes(data[directory + 20..directory + 24].try_into().unwrap());
    data[directory + 20..directory + 24].copy_from_slice(&(size * 100).to_le_bytes());
    let error = read_bytes(&data).unwrap_err();
    assert!(error.detail.contains("unpacks to too much"), "{}", error.detail);
}

#[test]
fn a_bundle_stops_when_cancelled() {
    let data = zip_of(&[("a", b"CAMT")], CompressionMethod::Stored);
    let mut entries = |_: Vec<u8>| Ok(None);
    let error = bundle::read(&data, &mut entries, &|| Err(BankError::cancelled())).unwrap_err();
    assert_eq!(error.kind, BankErrorKind::Cancelled);
}

#[test]
fn zip64_and_forged_entry_counts_are_refused_before_unpacking() {
    let mut data = zip_of(&[("a", b"CAMT")], CompressionMethod::Stored);
    let end = data.len() - 22;
    assert_eq!(&data[end..end + 4], b"PK\x05\x06");
    // The end record claims more entries than allowed.
    let mut forged = data.clone();
    forged[end + 10..end + 12].copy_from_slice(&5000u16.to_le_bytes());
    assert!(read_bytes(&forged).unwrap_err().detail.contains("too many entries"));
    data[end + 10..end + 12].copy_from_slice(&u16::MAX.to_le_bytes());
    assert!(read_bytes(&data).unwrap_err().detail.contains("ZIP64"));
    assert!(read_bytes(b"PK\x03\x04 cut off").is_err());
}

/// A backend that reads camt files and answers setups; every call is
/// counted, so the wrapper is seen to pass it on.
struct Inner {
    calls: usize,
}

impl BankBackend for Inner {
    fn id(&self) -> BackendId {
        BackendId::new("inner").unwrap()
    }

    fn capabilities(&mut self) -> Result<Capabilities, BankError> {
        Ok(Capabilities {
            backend: self.id(),
            backend_name: "Inner".into(),
            components: vec![],
            protocols: vec![],
            verification_of_payee: false,
            operations: SupportedOperations::default(),
            tan_kinds: SupportedTanKinds::default(),
        })
    }

    fn setup(&mut self, _op: &Operation, _request: &SetupRequest) -> Result<SetupResponse, BankError> {
        self.calls += 1;
        Ok(SetupResponse::Bank(None))
    }

    fn import_file(&mut self, _op: &Operation, file: &ImportFileRequest) -> Result<FileContent, BankError> {
        self.calls += 1;
        fake_statements(file)
    }
}

#[test]
fn the_wrapper_reads_files_and_passes_the_rest_on() {
    let mut backend = WithFileReaders::new(Inner { calls: 0 });
    assert_eq!(backend.id(), BackendId::new("inner").unwrap());
    assert!(backend.capabilities().unwrap().operations.import_files);
    let op = Operation::new(backend.id(), Box::new(ScriptedInteraction::new()), None);

    let camt = backend.import_file(&op, &ImportFileRequest::statement(None, b"CAMT".to_vec())).unwrap();
    assert!(matches!(camt, FileContent::Statements(file) if file.format == FileFormat::Camt));
    let csv = backend.import_file(&op, &ImportFileRequest::statement(None, b"a;b\n1;2\n".to_vec())).unwrap();
    assert!(matches!(csv, FileContent::Table(_)));
    // The backend saw both, the second to see whether it is one of its own.
    assert_eq!(backend.inner.calls, 2);
    // QIF and OFX need no backend.
    backend.import_file(&op, &ImportFileRequest::statement(None, QIF.to_vec())).unwrap();
    assert_eq!(backend.inner.calls, 2);

    let lookup = SetupRequest::LookupBank { country: "DE".into(), bank_code: "12030000".into() };
    assert_eq!(backend.setup(&op, &lookup), Ok(SetupResponse::Bank(None)));
    assert_eq!(backend.inner.calls, 3);
}
