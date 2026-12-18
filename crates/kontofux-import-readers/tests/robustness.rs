/* robustness.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Mutation tests of the readers of imported files (CSV and other tables,
//! QIF, OFX, ZIP bundles), which the bank helper runs on untrusted files:
//! whatever the bytes and hints, reading returns, in bounded time and
//! memory, and what it returns is within the protocol's bounds.

use std::io::{Cursor, Write};

use kontofux_banking::types::{AccountData, AccountRef, ImportedAccount, ImportedFile};
use kontofux_banking::{
    BankError, DateOrder, FileContent, FileFormat, ImportFileRequest, ReadHints, RequestProblem, Validate,
};
use kontofux_fuzz::{Campaign, Rng, TrackingAllocator};
use kontofux_import_readers::read_file;
use kontofux_model::import_profile::{Delimiter, TextEncoding};
use zip::write::SimpleFileOptions;
use zip::CompressionMethod;

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

/// The backend's statement formats, played: a file starting with `CAMT` is
/// a statement, anything else of no format it knows.
fn fake_statements(request: &ImportFileRequest) -> Result<FileContent, BankError> {
    if !request.data.starts_with(b"CAMT") {
        return Err(BankError::invalid_request(RequestProblem::UnknownFormat, "unknown"));
    }
    let account = ImportedAccount {
        account: AccountRef::default(),
        bic: None,
        currency: None,
        owner: None,
        data: AccountData { transactions: Some(vec![]), ..AccountData::default() },
    };
    Ok(FileContent::Statements(ImportedFile { format: FileFormat::Camt, accounts: vec![account] }))
}

/// Reads `data` as `format` with `hints`; whatever comes out must be
/// what the protocol carries.
fn read_safely(data: &[u8], format: Option<FileFormat>, hints: ReadHints) {
    let request = ImportFileRequest { hints, ..ImportFileRequest::statement(format, data.to_vec()) };
    if let Ok(content) = read_file(&request, &mut fake_statements, &|| Ok(())) {
        assert_eq!(content.validate(), Ok(()));
        if let (Some(format), FileContent::Statements(file)) = (format, &content) {
            assert_eq!(file.format, format);
        }
    }
}

/// A few ways to read a file differently.
fn hint_sets() -> [ReadHints; 3] {
    [
        ReadHints::default(),
        ReadHints {
            encoding: Some(TextEncoding::Utf16Le),
            delimiter: Some(Delimiter::Tab),
            date_order: Some(DateOrder::MonthDay),
            currency: None,
        },
        ReadHints {
            encoding: Some(TextEncoding::Iso8859_15),
            delimiter: Some(Delimiter::Comma),
            date_order: Some(DateOrder::DayMonth),
            currency: Some(kontofux_model::Currency::new("JPY").unwrap()),
        },
    ]
}

const CSV: &[&[u8]] = &[
    b"Umsatzanzeige;Datei erstellt am: 18.12.2026\n\nIBAN;DE02 1203 0000 0000 2020 51\n\n\
Buchung;Valuta;Auftraggeber/Empf\xE4nger;Verwendungszweck;Betrag;W\xE4hrung\n\
17.12.2026;17.12.2026;Stadtwerke;\"Abschlag; Dezember\";-45,00;EUR\n16.12.2026;16.12.2026;M\xFCller;Miete;500,00;\x80\n",
    b"\xEF\xBB\xBF\"Buchungsdatum\";\"Wertstellung\";\"Status\";\"Betrag (\xE2\x82\xAC)\"\n\"18.12.26\";\"18.12.26\";\"Gebucht\";\"-1,00 \xE2\x82\xAC\"\n",
    b"Booking Date,Partner Name,Amount (EUR)\r\n2026-12-01,\"Doe, Jane\",-12.50\r\n2026-12-02,\"A \"\"quoted\"\" name\",99.00\r\n",
    b"a\tb\tc\n1\t2\t3\n",
    b"\xFF\xFEa\0;\0b\0\n\x001\0;\x002\0\n\0",
];

const CSV_TOKENS: &[&str] =
    &[";", ",", "\t", "|", "\"", "\"\"", "\n", "\r\n", "\r", "\u{feff}", "\u{202E}", "\0", "€", "ä"];

#[test]
fn tables_read_safely() {
    Campaign::new("table files", CSV)
        .dictionary(CSV_TOKENS)
        .iterations(3_000)
        .max_len(64 << 10)
        .max_allocation(4 << 20)
        .run(|data| {
            for hints in hint_sets() {
                read_safely(data, None, hints);
            }
        });
}

const QIF: &[&[u8]] = &[
    b"!Type:Bank\nD12/23/2026\nT-1,234.56\nPMusterstrom\nMAbschlag\nN1001\nLUtilities\nC*\n^\nD12/24'26\nU2,000.00\nT2,000.00\n^\n",
    b"!Option:AutoSwitch\n!Account\nNGiro\nTBank\n^\n!Clear:AutoSwitch\n!Account\nNGiro\n^\n!Type:CCard\nD03.12.2026\nT-54,10\n^\n\
!Type:Invst\nD12/03/2026\nNBuy\n^\n!Type:Cat\nNFood\n^\n",
];

const QIF_TOKENS: &[&str] = &[
    "!Type:Bank",
    "!Type:CCard",
    "!Type:Invst",
    "!Account",
    "\n^\n",
    "\nD",
    "\nT",
    "\nU",
    "\nP",
    "\nM",
    "/",
    "'",
    ".",
    ",",
];

#[test]
fn qif_files_read_safely() {
    Campaign::new("QIF files", QIF)
        .dictionary(QIF_TOKENS)
        .iterations(3_000)
        .max_len(64 << 10)
        .max_allocation(4 << 20)
        .run(|data| {
            for hints in hint_sets() {
                read_safely(data, None, hints);
                read_safely(data, Some(FileFormat::Qif), hints);
            }
        });
}

const OFX: &[&[u8]] = &[
    b"OFXHEADER:100\r\nDATA:OFXSGML\r\nCHARSET:1252\r\n\r\n<OFX><BANKMSGSRSV1><STMTTRNRS><STMTRS><CURDEF>EUR\
<BANKACCTFROM><BANKID>12030000<ACCTID>DE02120300000000202051</BANKACCTFROM><BANKTRANLIST>\
<STMTTRN><DTPOSTED>20261203<DTAVAIL>20261204<TRNAMT>-54.10<FITID>1<NAME>B\xE4ckerei &amp; Co<MEMO>Karte</STMTTRN>\
<STMTTRN><DTPOSTED>20261215<TRNAMT>2000.00<FITID>2<PAYEE><NAME>Erika</PAYEE><BANKACCTTO><ACCTID>DE02120300000000202051</BANKACCTTO></STMTTRN>\
</BANKTRANLIST><LEDGERBAL><BALAMT>1945.90<DTASOF>20261218</LEDGERBAL></STMTRS></STMTTRNRS></BANKMSGSRSV1></OFX>",
    b"<?xml version=\"1.0\"?><?OFX OFXHEADER=\"200\"?><!-- c --><OFX><CREDITCARDMSGSRSV1><CCSTMTTRNRS><CCSTMTRS>\
<CURDEF>USD</CURDEF><CCACCTFROM><ACCTID>4111</ACCTID></CCACCTFROM><BANKTRANLIST><STMTTRN><DTPOSTED>20261205</DTPOSTED>\
<TRNAMT>-12.34</TRNAMT><FITID>A1</FITID><NAME>Coffee &lt;&#x41;&gt;</NAME><CURRENCY><CURSYM>EUR</CURSYM></CURRENCY>\
</STMTTRN></BANKTRANLIST><AVAILBAL><BALAMT>1</BALAMT></AVAILBAL></CCSTMTRS></CCSTMTTRNRS></CREDITCARDMSGSRSV1></OFX>",
];

const OFX_TOKENS: &[&str] = &[
    "<STMTTRN>",
    "</STMTTRN>",
    "<STMTRS>",
    "</STMTRS>",
    "<CCSTMTRS>",
    "<INVSTMTRS>",
    "<TRNAMT>",
    "<DTPOSTED>",
    "<FITID>",
    "<CURDEF>",
    "<CURRENCY>",
    "<CORRECTACTION>",
    "<NAME>",
    "<MEMO>",
    "<LEDGERBAL>",
    "<BALAMT>",
    "</",
    "<",
    ">",
    "&amp;",
    "&#",
    ";",
    "<!--",
    "-->",
    "<?",
    "?>",
    "/>",
    "-0",
    "99999999999999999999",
    "20261299",
];

#[test]
fn ofx_files_read_safely() {
    Campaign::new("OFX files", OFX)
        .dictionary(OFX_TOKENS)
        .iterations(3_000)
        .max_len(64 << 10)
        .max_allocation(4 << 20)
        .run(|data| {
            for hints in hint_sets() {
                read_safely(data, None, hints);
                read_safely(data, Some(FileFormat::Ofx), hints);
            }
        });
}

/// Deeply nested elements are refused without recursion trouble.
#[test]
fn deeply_nested_ofx_returns() {
    let depth = 100_000;
    let document = format!("<OFX>{}{}", "<A>".repeat(depth), "</A>".repeat(depth));
    read_safely(document.as_bytes(), None, ReadHints::default());
}

fn zip_of(entries: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, content, method) in entries {
        writer.start_file(*name, SimpleFileOptions::default().compression_method(*method)).unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// Changes bytes inside a valid archive: sizes, offsets, counts and
/// compressed data, past the structure checks of the byte mutator.
fn mutate_archive(rng: &mut Rng, corpus: &[Vec<u8>]) -> Vec<u8> {
    let mut data = rng.pick(corpus).clone();
    for _ in 0..=rng.below(4) {
        if data.is_empty() {
            break;
        }
        let at = rng.below(data.len());
        data[at] = match rng.below(4) {
            0 => 0xFF,
            1 => 0,
            2 => data[at].wrapping_add(1),
            _ => (rng.next_u64() & 0xFF) as u8,
        };
    }
    data
}

#[test]
fn bundles_read_safely() {
    let camt = b"CAMT ".repeat(200);
    let corpus = [
        zip_of(&[("a.xml", &camt, CompressionMethod::Deflated), ("b.pdf", b"%PDF-1.7", CompressionMethod::Stored)]),
        zip_of(&[("a", b"CAMT", CompressionMethod::Stored), ("dir/", b"", CompressionMethod::Stored)]),
        zip_of(&[]),
    ];
    Campaign::new("ZIP bundles", corpus)
        .generator(mutate_archive)
        .iterations(3_000)
        .max_len(64 << 10)
        // An entry may unpack to a hundred times its size.
        .max_allocation(16 << 20)
        .run(|data| read_safely(data, None, ReadHints::default()));
}
