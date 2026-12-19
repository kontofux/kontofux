/* profiles.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The built-in profiles against their made-up sample files
//! (`tests/fixtures/`, names, IBANs and amounts invented): each file is
//! read as the bank helper reads it, recognised as its own profile and no
//! other, mapped to the bookings it holds, and detected without profiles as
//! well as the heuristics can; a profile saved from it and exported holds
//! none of its values.

use kontofux_banking::types::{ImportFileRequest, RemoteTransaction};
use kontofux_banking::{BankError, FileContent, RequestProblem, TableRead, Validate};
use kontofux_import::{
    builtin_candidates, builtin_profile, detect, export, profile, Detection, MappedTable, ProfileCandidate,
    ProfileOrigin,
};
use kontofux_model::extras::keys;
use kontofux_model::import_profile::{ColumnRole, SignRule};
use kontofux_model::{BookingStatus, Currency, Date};

const TODAY: Date = Date::new(2026, 12, 19).unwrap();

/// How a fixture's bank writes its files.
#[derive(Clone, Copy)]
enum Encoding {
    Utf8,
    Utf8Bom,
    /// A single-byte encoding, with the byte of `€`: 0x80 in Windows-1252,
    /// 0xA4 in ISO 8859-15 (both are Latin-1 otherwise, as far as the
    /// fixtures go).
    SingleByte(u8),
}

const WINDOWS_1252: Encoding = Encoding::SingleByte(0x80);
const ISO_8859_15: Encoding = Encoding::SingleByte(0xA4);

struct Fixture {
    /// The profile's id; the file is `tests/fixtures/<file>.csv`.
    profile: &'static str,
    file: &'static str,
    text: &'static str,
    encoding: Encoding,
    /// Whether the profile matches it exactly (else as similar).
    exact: bool,
    expect: Expect,
}

/// A day as (year, month, day).
type Day = (i32, u32, u32);

struct Expect {
    bookings: usize,
    pending: usize,
    skipped: usize,
    /// The sum of the bookings, in cents.
    sum: i64,
    iban: Option<&'static str>,
    /// The file's balance in cents, and its day.
    balance: Option<(i64, Option<Day>)>,
    period: Option<(Day, Day)>,
    /// The first booking: day, cents, counterparty.
    first: (Day, i64, Option<&'static str>),
}

const ACCOUNT_IBAN: Option<&str> = Some("DE89370400440532013000");

macro_rules! fixture {
    ($profile:literal, $file:literal, $encoding:expr, $exact:expr, $expect:expr) => {
        Fixture {
            profile: $profile,
            file: $file,
            text: include_str!(concat!("fixtures/", $file, ".csv")),
            encoding: $encoding,
            exact: $exact,
            expect: $expect,
        }
    };
}

fn fixtures() -> Vec<Fixture> {
    vec![
        fixture!(
            "sparkasse-csv-camt-v2",
            "sparkasse-csv-camt-v2",
            ISO_8859_15,
            true,
            Expect {
                bookings: 5,
                pending: 1,
                skipped: 0,
                sum: 144_612,
                iban: None,
                balance: None,
                period: None,
                first: ((2026, 12, 20), -6_120, Some("Tankstelle Musterweg")),
            }
        ),
        fixture!(
            "sparkasse-kreditkarte",
            "sparkasse-kreditkarte",
            ISO_8859_15,
            true,
            Expect {
                bookings: 4,
                pending: 0,
                skipped: 0,
                sum: 6_846,
                iban: None,
                balance: None,
                period: None,
                first: ((2026, 12, 14), -2_304, None),
            }
        ),
        fixture!(
            "ing-giro",
            "ing-giro",
            WINDOWS_1252,
            true,
            Expect {
                bookings: 4,
                pending: 0,
                skipped: 0,
                sum: 150_732,
                iban: ACCOUNT_IBAN,
                balance: Some((123_456, Some((2026, 12, 18)))),
                period: Some(((2026, 12, 1), (2026, 12, 19))),
                first: ((2026, 12, 18), -8_400, Some("Stadtwerke Musterstadt")),
            }
        ),
        fixture!(
            "dkb-giro",
            "dkb-giro",
            Encoding::Utf8Bom,
            true,
            Expect {
                bookings: 4,
                pending: 1,
                skipped: 0,
                sum: 145_047,
                iban: ACCOUNT_IBAN,
                balance: Some((123_456, Some((2026, 12, 19)))),
                period: None,
                first: ((2026, 12, 20), -6_120, Some("Tankstelle Musterweg")),
            }
        ),
        fixture!(
            "dkb-giro-legacy",
            "dkb-giro-legacy",
            WINDOWS_1252,
            true,
            Expect {
                bookings: 3,
                pending: 0,
                skipped: 0,
                sum: 151_167,
                iban: ACCOUNT_IBAN,
                balance: Some((123_456, Some((2026, 12, 19)))),
                period: Some(((2026, 12, 1), (2026, 12, 19))),
                first: ((2026, 12, 18), -8_400, Some("Stadtwerke Musterstadt")),
            }
        ),
        fixture!(
            "n26-en",
            "n26-en",
            Encoding::Utf8,
            true,
            Expect {
                bookings: 4,
                pending: 0,
                skipped: 0,
                sum: 148_863,
                iban: None,
                balance: None,
                period: None,
                first: ((2026, 12, 18), -8_400, Some("Stadtwerke Musterstadt")),
            }
        ),
        fixture!(
            "n26-en-legacy",
            "n26-en-legacy",
            Encoding::Utf8,
            true,
            Expect {
                bookings: 3,
                pending: 0,
                skipped: 0,
                sum: 223_863,
                iban: None,
                balance: None,
                period: None,
                first: ((2026, 12, 18), -8_400, Some("Stadtwerke Musterstadt")),
            }
        ),
        fixture!(
            "n26-en-legacy",
            "n26-en-legacy-category",
            Encoding::Utf8,
            false,
            Expect {
                bookings: 3,
                pending: 0,
                skipped: 0,
                sum: 223_863,
                iban: None,
                balance: None,
                period: None,
                first: ((2026, 12, 18), -8_400, Some("Stadtwerke Musterstadt")),
            }
        ),
        fixture!(
            "n26-de",
            "n26-de",
            Encoding::Utf8,
            true,
            Expect {
                bookings: 3,
                pending: 0,
                skipped: 0,
                sum: 223_863,
                iban: None,
                balance: None,
                period: None,
                first: ((2026, 12, 18), -8_400, Some("Stadtwerke Musterstadt")),
            }
        ),
        fixture!(
            "deutsche-bank",
            "deutsche-bank",
            WINDOWS_1252,
            true,
            Expect {
                bookings: 3,
                pending: 0,
                skipped: 0,
                sum: 151_167,
                iban: ACCOUNT_IBAN,
                balance: None,
                period: Some(((2026, 12, 1), (2026, 12, 19))),
                first: ((2026, 12, 18), -8_400, Some("Stadtwerke Musterstadt")),
            }
        ),
        fixture!(
            "consorsbank",
            "consorsbank",
            Encoding::Utf8Bom,
            true,
            Expect {
                bookings: 3,
                pending: 0,
                skipped: 0,
                sum: 151_167,
                iban: ACCOUNT_IBAN,
                balance: Some((123_456, None)),
                period: None,
                first: ((2026, 12, 18), -8_400, Some("Stadtwerke Musterstadt")),
            }
        ),
        fixture!(
            "revolut",
            "revolut",
            Encoding::Utf8,
            true,
            Expect {
                bookings: 4,
                pending: 1,
                skipped: 1,
                sum: 38_215,
                iban: None,
                balance: Some((139_465, Some((2026, 12, 13)))),
                period: None,
                first: ((2026, 12, 11), -435, None),
            }
        ),
        fixture!(
            "wise",
            "wise",
            Encoding::Utf8,
            true,
            Expect {
                bookings: 3,
                pending: 0,
                skipped: 0,
                sum: 223_863,
                iban: None,
                balance: Some((123_456, Some((2026, 12, 18)))),
                period: None,
                first: ((2026, 12, 18), -8_400, Some("Stadtwerke Musterstadt")),
            }
        ),
        fixture!(
            "paypal-de",
            "paypal-de",
            Encoding::Utf8Bom,
            true,
            Expect {
                bookings: 4,
                pending: 1,
                skipped: 0,
                sum: 3_630,
                iban: None,
                balance: Some((4_830, Some((2026, 12, 19)))),
                period: None,
                first: ((2026, 12, 18), -2_999, Some("Muster Shop GmbH")),
            }
        ),
    ]
}

fn encode(text: &str, encoding: Encoding) -> Vec<u8> {
    match encoding {
        Encoding::Utf8 => text.as_bytes().to_vec(),
        Encoding::Utf8Bom => [b"\xEF\xBB\xBF".as_slice(), text.as_bytes()].concat(),
        Encoding::SingleByte(euro) => text
            .chars()
            .map(|c| match c {
                '€' => euro,
                c => u8::try_from(u32::from(c)).expect("the fixture is Latin-1 beside the euro sign"),
            })
            .collect(),
    }
}

/// The file read as the bank helper reads it.
fn read(fixture: &Fixture) -> TableRead {
    let request = ImportFileRequest::statement(None, encode(fixture.text, fixture.encoding));
    // The helper's backend recognises no statement format in a table file.
    let mut statements = |_: &ImportFileRequest| -> Result<FileContent, BankError> {
        Err(BankError::invalid_request(RequestProblem::UnknownFormat, "not a statement"))
    };
    match kontofux_import_readers::read_file(&request, &mut statements, &|| Ok(())) {
        Ok(FileContent::Table(table)) => table,
        other => panic!("{}: not read as a table: {other:?}", fixture.file),
    }
}

fn day((year, month, day): Day) -> Date {
    Date::new(year, month, day).unwrap()
}

fn map(detection: &Detection, table: &TableRead) -> MappedTable {
    detection.mapping(Currency::EUR, TODAY).map_table(table).expect("the mapping reads rows")
}

fn profile_id(detection: &Detection) -> Option<(&str, bool)> {
    let found = detection.profile.as_ref()?;
    match &found.origin {
        ProfileOrigin::BuiltIn { id, .. } => Some((id.as_str(), found.exact)),
        ProfileOrigin::Saved(_) => None,
    }
}

#[test]
fn every_fixture_is_recognised_as_its_own_profile_and_no_other() {
    let candidates = builtin_candidates();
    for fixture in fixtures() {
        let table = read(&fixture);
        let detection = detect(&table, &candidates, TODAY);
        assert_eq!(profile_id(&detection), Some((fixture.profile, fixture.exact)), "{}", fixture.file);
        // No other profile matches it exactly.
        for other in candidates
            .iter()
            .filter(|c| !matches!(c.origin, ProfileOrigin::BuiltIn { id, .. } if id == fixture.profile))
        {
            let alone = detect(&table, std::slice::from_ref(other), TODAY);
            assert!(
                alone.profile.as_ref().is_none_or(|found| !found.exact),
                "{} matches {:?}",
                fixture.file,
                other.origin
            );
        }
        // A guessed single-byte encoding the profile names otherwise is read
        // again with the profile's.
        let builtin = builtin_profile(fixture.profile).unwrap();
        if let Some(hints) = detection.reread {
            assert_eq!(hints.encoding, builtin.file.profile.encoding, "{}", fixture.file);
            assert_ne!(Some(table.encoding), builtin.file.profile.encoding, "{}", fixture.file);
        }
    }
}

#[test]
fn every_fixture_maps_to_its_bookings() {
    let candidates = builtin_candidates();
    for fixture in fixtures() {
        let name = fixture.file;
        let table = read(&fixture);
        let detection = detect(&table, &candidates, TODAY);
        let mapped = map(&detection, &table);
        assert_eq!(mapped.errors, [], "{name}");
        let expect = &fixture.expect;
        let transactions: &[RemoteTransaction] = mapped.account.data.transactions.as_deref().unwrap();
        assert_eq!(transactions.len(), expect.bookings, "{name}");
        let pending = transactions.iter().filter(|tx| tx.status == BookingStatus::Pending).count();
        assert_eq!((pending, mapped.skipped), (expect.pending, expect.skipped), "{name}");
        assert_eq!(transactions.iter().map(|tx| tx.amount.minor()).sum::<i64>(), expect.sum, "{name}");
        assert!(transactions.iter().all(|tx| tx.amount.currency() == Currency::EUR), "{name}");
        let first = &transactions[0];
        let (date, cents, counterparty) = expect.first;
        assert_eq!((first.booking_date, first.amount.minor()), (day(date), cents), "{name}");
        assert_eq!(first.counterparty_name.as_deref(), counterparty, "{name}");
        assert_eq!(mapped.account.account.iban.as_deref(), expect.iban, "{name}");
        let balance = mapped.account.data.booked_balance.map(|b| (b.amount.minor(), b.date));
        assert_eq!(balance, expect.balance.map(|(cents, date)| (cents, date.map(day))), "{name}");
        let metadata = detection.mapping(Currency::EUR, TODAY).file_metadata(&table);
        assert_eq!(metadata.period, expect.period.map(|(a, b)| (day(a), day(b))), "{name}");
        for tx in transactions {
            assert_eq!(tx.validate(), Ok(()), "{name}: {tx:?}");
            assert!(
                !tx.purpose.is_empty() || tx.counterparty_name.is_some() || tx.booking_text.is_some(),
                "{name}: {tx:?}"
            );
        }
    }
}

/// What the fixtures carry beyond date and amount comes through.
#[test]
fn details_of_the_fixtures_are_kept() {
    let candidates = builtin_candidates();
    let mapped = |file: &str| {
        let fixture = fixtures().into_iter().find(|f| f.file == file).unwrap();
        let table = read(&fixture);
        map(&detect(&table, &candidates, TODAY), &table).account.data.transactions.unwrap()
    };

    let sparkasse = mapped("sparkasse-csv-camt-v2");
    let strom = &sparkasse[1];
    assert_eq!(strom.counterparty_iban.as_deref(), Some("DE02120300000000202051"));
    assert_eq!(strom.counterparty_bic.as_deref(), Some("BYLADEM1001"));
    assert_eq!(strom.creditor_id.as_deref(), Some("DE98ZZZ09999999999"));
    assert_eq!(strom.mandate_reference.as_deref(), Some("M-2026-0042"));
    assert_eq!(strom.end_to_end_reference.as_deref(), Some("E2E-STROM-1226"));
    assert_eq!(strom.booking_text.as_deref(), Some("FOLGELASTSCHRIFT"));
    assert_eq!(sparkasse[0].purpose, "Tankstelle Musterweg Preis in €", "ISO 8859-15's euro sign");

    // The payer of money in, the payee of money out.
    let dkb = mapped("dkb-giro");
    assert_eq!(dkb[2].counterparty_name.as_deref(), Some("Musterfirma GmbH"));
    assert_eq!(dkb[3].counterparty_name.as_deref(), Some("Max Mustermann"));
    assert_eq!(dkb[0].booking_date, day((2026, 12, 20)), "a pending entry without a booking day");

    // Foreign currency and fees as extras.
    let card = mapped("sparkasse-kreditkarte");
    let original = card[0].extras.get(keys::ORIGINAL_AMOUNT).unwrap();
    assert_eq!((original.to_money().unwrap().minor(), original.currency.as_str()), (2_500, "USD"));
    assert!(card[1].extras.get(keys::ORIGINAL_AMOUNT).is_none(), "the same as booked");
    assert_eq!(card[0].bank_ref.as_deref(), Some("KK-2026-0001"));
    assert_eq!(card[0].purpose, "MUSTER SHOP ONLINE Fremdwährungsumsatz", "two purpose columns");
    let paypal = mapped("paypal-de");
    assert_eq!(paypal[2].extras.get(keys::CHARGES).and_then(|fee| fee.to_money()).map(|m| m.minor()), Some(170));
    let revolut = mapped("revolut");
    assert_eq!(revolut[2].amount.minor(), -10_100, "the fee deducted");
    // A card payment of a Wise account falls back to the merchant.
    let wise = mapped("wise");
    assert_eq!(wise[2].counterparty_name.as_deref(), Some("MUSTER SHOP ONLINE"));
    assert_eq!(wise[0].bank_ref.as_deref(), Some("TRANSFER-1001"));
}

/// Without any profile, the heuristics find each fixture's dates and
/// amounts, its formats and sign rule, and most other columns. The share
/// of columns whose role matches the profile's is printed (`--nocapture`).
#[test]
fn the_heuristics_read_every_fixture() {
    let (mut right, mut total) = (0, 0);
    for fixture in fixtures() {
        let name = fixture.file;
        let table = read(&fixture);
        let detection = detect(&table, &[], TODAY);
        let profile = &builtin_profile(fixture.profile).unwrap().file.profile;
        let found = detect(&table, &builtin_candidates(), TODAY);
        assert_eq!(detection.header_row, found.header_row, "{name}");
        let guessed: Vec<ColumnRole> = detection.columns.iter().map(|c| c.role).collect();
        // Without a profile, a reference is never preselected: duplicate
        // detection trusts it.
        let expected: Vec<ColumnRole> = found
            .columns
            .iter()
            .map(|c| if c.role == ColumnRole::Reference { ColumnRole::Ignore } else { c.role })
            .collect();
        let essential = |role: &ColumnRole| {
            matches!(role, ColumnRole::BookingDate | ColumnRole::Amount | ColumnRole::Debit | ColumnRole::Credit)
        };
        for (column, role) in expected.iter().enumerate().filter(|(_, role)| essential(role)) {
            assert_eq!(guessed.get(column), Some(role), "{name}: column {column}");
        }
        assert_eq!(detection.date_format, Some(profile.date_format), "{name}");
        assert_eq!(detection.number_format, Some(profile.number_format), "{name}");
        assert_eq!(detection.sign, profile.sign, "{name}");
        let matching = guessed.iter().zip(&expected).filter(|(a, b)| a == b).count();
        println!("{name}: {matching}/{} columns as the profile", expected.len());
        // Where the heuristics are known to differ, and why.
        let known: &[(usize, ColumnRole)] = match name {
            // "BLZ" names no role; its cells are BICs, which alone don't
            // make a column the counterparty's BIC.
            "dkb-giro-legacy" => &[(6, ColumnRole::Ignore)],
            _ => &[],
        };
        let mut corrected = guessed.clone();
        for &(column, role) in known {
            assert_eq!(guessed[column], role, "{name}: column {column} is now read as the profile; update the list");
            corrected[column] = expected[column];
        }
        assert_eq!(corrected, expected, "{name}");
        right += matching;
        total += expected.len();
        // And it maps the same bookings.
        let heuristic = map(&detection, &table);
        let profiled = map(&found, &table);
        let amounts = |m: &MappedTable| {
            m.account.data.transactions.as_ref().unwrap().iter().map(|t| (t.booking_date, t.amount)).collect::<Vec<_>>()
        };
        assert_eq!(amounts(&heuristic), amounts(&profiled), "{name}");
    }
    println!("heuristics: {right}/{total} columns as the profiles");
    assert!(right * 100 >= total * 85, "{right}/{total}");
}

/// A profile saved from a file and exported holds the file's header and
/// known labels, and none of its values: no booking cell, no preamble
/// value (IBAN, holder, balance, period).
#[test]
fn an_exported_profile_holds_no_values_of_its_file() {
    for fixture in fixtures() {
        let name = fixture.file;
        let table = read(&fixture);
        let detection = detect(&table, &[], TODAY);
        let mapping = detection.mapping(Currency::EUR, TODAY);
        let saved = mapping.to_profile(&table, "Meine Bank").unwrap();
        let written = export(&saved).unwrap_or_else(|e| panic!("{name}: {e}"));
        let structure: Vec<String> = saved.texts().map(kontofux_import::header::token).collect();
        let header_row = detection.header_row.unwrap();
        for (index, row) in table.rows.iter().enumerate().filter(|(index, _)| *index != header_row) {
            for cell in row.cells().map(str::trim).filter(|cell| cell.chars().count() >= 4) {
                // Status and direction texts are the profile's vocabulary.
                if structure.contains(&kontofux_import::header::token(cell)) {
                    continue;
                }
                assert!(!written.contains(cell), "{name}: row {index} cell {cell:?} in\n{written}");
            }
        }
        assert!(!written.contains("Mustermann"), "{name}");
        assert!(!written.contains("DE89"), "{name}");
        // It reads back, and recognises its file as the user's profile.
        let read_back = profile::parse(written.as_bytes()).unwrap().profile;
        assert_eq!(read_back, saved, "{name}");
        let origin = ProfileOrigin::Saved(7);
        let user = [ProfileCandidate { origin: &origin, profile: &read_back }];
        let candidates: Vec<ProfileCandidate<'_>> = user.iter().copied().chain(builtin_candidates()).collect();
        let again = detect(&table, &candidates, TODAY);
        assert_eq!(
            again.profile.map(|p| (p.origin, p.exact)),
            Some((origin.clone(), true)),
            "{name}: the user's first"
        );
    }
}

/// The Soll/Haben rules the fixtures don't show, on a table of their own.
#[test]
fn soll_haben_and_direction_rules_are_detected() {
    let table = |rows: &[&[&str]]| {
        let text: String = rows.iter().map(|row| row.join(";") + "\n").collect();
        read(&Fixture {
            profile: "",
            file: "inline",
            text: Box::leak(text.into_boxed_str()),
            encoding: Encoding::Utf8,
            exact: false,
            expect: Expect {
                bookings: 0,
                pending: 0,
                skipped: 0,
                sum: 0,
                iban: None,
                balance: None,
                period: None,
                first: ((2026, 1, 1), 0, None),
            },
        })
    };
    let suffix = table(&[
        &["Datum", "Text", "Umsatz"],
        &["01.12.2026", "Miete", "750,00 S"],
        &["02.12.2026", "Gehalt", "2.345,67 H"],
    ]);
    let detection = detect(&suffix, &[], TODAY);
    assert_eq!(detection.sign, SignRule::SollHabenSuffix);
    let amounts: Vec<i64> =
        map(&detection, &suffix).account.data.transactions.unwrap().iter().map(|t| t.amount.minor()).collect();
    assert_eq!(amounts, [-75_000, 234_567]);

    let direction = table(&[
        &["Datum", "Text", "Betrag", "S/H"],
        &["01.12.2026", "Miete", "750,00", "S"],
        &["02.12.2026", "Gehalt", "2.345,67", "H"],
    ]);
    let detection = detect(&direction, &[], TODAY);
    assert_eq!(detection.sign, SignRule::Direction { outgoing: vec!["S".into()], incoming: vec!["H".into()] });
    let amounts: Vec<i64> =
        map(&detection, &direction).account.data.transactions.unwrap().iter().map(|t| t.amount.minor()).collect();
    assert_eq!(amounts, [-75_000, 234_567]);

    // Day and month that could be either way round are asked.
    let ambiguous = table(&[&["Date", "Amount"], &["03/04/2026", "1,00"], &["05/06/2026", "2,00"]]);
    let detection = detect(&ambiguous, &[], TODAY);
    assert_eq!(detection.date_format, None);
    assert_eq!(detection.date_choices.len(), 2, "{:?}", detection.date_choices);
    let decided = table(&[&["Date", "Amount"], &["03/04/2026", "1,00"], &["25/06/2026", "2,00"]]);
    assert_eq!(
        detect(&decided, &[], TODAY).date_format,
        Some(kontofux_model::import_profile::DateFormat::DayMonthYear(
            kontofux_model::import_profile::DateSeparator::Slash
        ))
    );
}
