/* date_style.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The date format the user chooses, in a process of its own: the format is
// one value for the whole process, so the only test that changes it is
// alone in this file. It proves both halves of the rule: what people see
// and type follows the format at once, and nothing a machine reads does
// (the database, settings, the bank helper's messages, imported files, file
// names, fingerprints).

// Each test binary uses a part of the shared support.
#[allow(dead_code)]
mod support;

use std::path::Path;

use kontofux_app::application::StartSettings;
use kontofux_app::date_row::Entered;
use kontofux_app::import_dialog::{FileAccount, ImportPlan, NewAccountDraft, Target};
use kontofux_app::{dates, save_copy};
use kontofux_banking::framing::encode_message;
use kontofux_banking::orders::{PaymentKind, PaymentRequest};
use kontofux_banking::protocol::{ClientMessage, RequestId};
use kontofux_banking::{AccountRef, ConnectionRef, OrderRequest, Request};
use kontofux_core::extras::Moment;
use kontofux_core::import_profile::{DateFormat, DateSeparator};
use kontofux_core::{
    BackupKind, ConnectionKind, Currency, Date, DateStyle, FinTsPinTan, FingerprintKey, ImportFormat, ImportRecord,
    Money, ParsedStatement, Settings, StatementInfo, Timestamp, Transaction,
};

use support::Fixture;

/// A day that reads as another one, 4 March, in the other order.
const DAY: Date = Date::new(2026, 4, 3).unwrap();

/// `DAY` as each style shows it.
const SHOWN: [(DateStyle, &str); 5] = [
    (DateStyle::DayMonthYearDots, "03.04.2026"),
    (DateStyle::DayMonthYearSlashes, "03/04/2026"),
    (DateStyle::DayMonthYearDashes, "03-04-2026"),
    (DateStyle::MonthDayYear, "04/03/2026"),
    (DateStyle::YearMonthDay, "2026-04-03"),
];

/// The message that asks the bank helper to send a transfer on `day`.
fn transfer_message(day: Date) -> Vec<u8> {
    let order = OrderRequest::Transfer(PaymentRequest {
        order_ref: 1,
        account: AccountRef::default(),
        kind: PaymentKind::Scheduled(day),
        payee_name: "Erika Mustermann".into(),
        payee_iban: "DE02120300000000202051".into(),
        payee_bic: None,
        amount: Money::from_minor(100, Currency::EUR),
        purpose: "Rent".into(),
        end_to_end_reference: "E2E".into(),
    });
    let login = FinTsPinTan {
        bank_code: "12030000".into(),
        bic: None,
        server_url: "https://bank.example/fints".into(),
        user_id: "user".into(),
        customer_id: None,
        tan_method: None,
        tan_medium: None,
    };
    let connection = ConnectionRef { kind: ConnectionKind::FinTsPinTan(login), backend_ref: Some("1".into()) };
    let message = ClientMessage::Request {
        id: RequestId(1),
        state: None,
        settled: Vec::new(),
        client: Default::default(),
        request: Request::PrepareOrder { connection, order },
    };
    encode_message(&message).expect("a valid message").to_vec()
}

/// What machines read of `DAY`, made with the date format as it is now; the
/// transfer from the day typed into its field as `typed`.
fn for_machines(typed: &str) -> Vec<(&'static str, Vec<u8>)> {
    use kontofux_banking_app::statement_names::{exported_name, file_name};
    let day = Entered::read(typed).day().expect("a date");
    let period = StatementInfo { period_end: Some(DAY), ..StatementInfo::default() };
    let parse = |text, format| kontofux_import::values::parse_date(text, format, DAY);
    let read = [
        parse("03/04/2026", DateFormat::DayMonthYear(DateSeparator::Slash)),
        parse("04/03/2026", DateFormat::MonthDayYear(DateSeparator::Slash)),
        parse("03.04.26", DateFormat::DayMonthShortYear(DateSeparator::Dot)),
        parse("2026-04-03", DateFormat::YearMonthDay(DateSeparator::Dash)),
        Date::parse_iso("2026-04-03"),
    ];
    assert_eq!(read, [Some(DAY); 5], "a file's dates are in the format of its profile");
    let profile = kontofux_import::export(&kontofux_core::test_support::sample_import_profile()).expect("exported");
    let fingerprint = FingerprintKey::compute(DAY, Money::from_minor(-100, Currency::EUR), "Shop", "Coffee");
    vec![
        ("the bank helper's message", transfer_message(day)),
        ("a copy's file name", save_copy::copy_file_name(DAY).into()),
        ("a statement's file name", file_name(&period, DAY).into()),
        ("another statement's file name", file_name(&StatementInfo::default(), DAY).into()),
        ("an exported statement's file name", exported_name(&period).expect("a known period").into()),
        ("an exported import profile", profile.into()),
        ("a booking's fingerprint", format!("{fingerprint:?}").into()),
        ("a date in logs and stored notes", DAY.to_string().into()),
    ]
}

/// The bookings' dates in the database file of `fixture`, read from a copy:
/// the application holds the file itself.
fn stored_days(fixture: &Fixture) -> Vec<(Date, Option<Date>)> {
    let copy = support::TempDir::new("date-style-copy");
    let path = copy.path().join("database.kfxdb");
    std::fs::copy(fixture.app.dirs().database_path(), &path).expect("a copy");
    let unlocked = kontofux_core::open_database(&path, support::PASSWORD).expect("the saved database");
    let mut days: Vec<_> = unlocked.database.transactions.iter().map(|tx| (tx.booking_date, tx.value_date)).collect();
    days.sort();
    days
}

fn import(fixture: &Fixture, purpose: &str) {
    let booking = Transaction {
        purpose: purpose.into(),
        amount: Money::from_minor(-500, Currency::EUR),
        booking_date: DAY,
        value_date: Some(DAY),
        ..Transaction::default()
    };
    let statement = ParsedStatement { transactions: vec![booking], ..ParsedStatement::default() };
    let details = FileAccount::of(&[&statement]);
    let draft = fixture.app.with_database(|db| NewAccountDraft::suggested(db, details, None, &[])).unwrap();
    let draft = NewAccountDraft { name: purpose.into(), ..draft };
    let record = ImportRecord { file_name: "statement.xml".into(), format: ImportFormat::Camt, profile: None };
    let plan = ImportPlan::new(vec![statement], vec![vec![0]], vec![Target::New(draft)], record);
    fixture.app.import_statements(&plan, DAY).expect("unlocked");
}

#[test]
fn people_see_the_chosen_date_format_at_once_and_machines_never_do() {
    let fixture = Fixture::unlocked("date-style");
    dates::set_system_style(Some(DateStyle::DayMonthYearDots));
    assert_eq!(dates::format_date(DAY), "03.04.2026", "the system's without a choice");
    let expected = for_machines("03.04.2026");
    assert!(expected.contains(&("a copy's file name", b"Kontofux 2026-04-03.kfxdb".to_vec())));
    assert!(expected.contains(&("a statement's file name", b"statement-2026-04-03.pdf".to_vec())));

    for (count, (style, shown)) in (1..).zip(SHOWN) {
        fixture.recorder.forget();
        fixture.app.update_settings(Settings { date_style: Some(style), ..fixture.app.settings() });

        // People: at once, everywhere, and what is shown reads as that day.
        assert!(fixture.recorder.has_heard("settings changed"), "the views show their dates anew");
        assert_eq!(dates::format_date(DAY), shown);
        assert_eq!(dates::format_moment(Moment { date: DAY, time: None }), shown);
        assert!(dates::format_timestamp(Timestamp(DAY.day_number() * 86_400 + 43_200)).starts_with(shown));
        assert_eq!(dates::parse(shown), Ok(DAY));
        assert_eq!(dates::parse("2026-04-03"), Ok(DAY));
        // Months in words, for screen readers and in headings, don't change.
        assert_eq!(dates::format_long_date(DAY), "3 April 2026");
        assert_eq!(dates::in_words(&format!("Statement {shown}")), "Statement 3 April 2026");

        // Machines: the same bytes, whatever is chosen.
        for ((what, now), (_, before)) in for_machines(shown).into_iter().zip(&expected) {
            assert_eq!(&now, before, "{what} with {style:?}");
        }
        // Settings only hold the choice itself.
        fixture.host.run_until(|| fixture.host.kept_alive() == 0);
        let settings = StartSettings::load(&fixture.app.dirs().settings_path()).settings;
        assert_eq!(settings, Settings { date_style: Some(style), ..Settings::default() });
        // The database, written with this format and read back from disk.
        import(&fixture, &format!("{style:?}"));
        assert!(fixture.host.wait(fixture.app.flush()));
        assert_eq!(stored_days(&fixture), vec![(DAY, Some(DAY)); count]);
        assert_backup_names(&fixture.app.dirs().database_path());
    }

    fixture.app.update_settings(Settings::default());
    assert_eq!(dates::format_date(DAY), "03.04.2026", "the system's again");
}

/// The backups made before the imports are named by their time in UTC,
/// `YYYY-MM-DDTHHMMSSZ`, and are recognised by it.
fn assert_backup_names(database: &Path) {
    let backups = kontofux_core::list_backups(database, None).expect("the backups");
    let made = |kind: &BackupKind| matches!(kind, BackupKind::Made(_));
    for backup in backups.iter().filter(|backup| made(&backup.kind)) {
        let name = backup.id.file_name();
        let (day, rest) = name.split_once('T').expect("the day first");
        assert!(Date::parse_iso(day).is_some() && rest.contains("Z-"), "{name}");
    }
}

/// Dates with a bank and dates in files are made by crates that can't know
/// the user's format: it is kontofux-app's, and they don't depend on it. (The
/// tests of kontofux-banking-fints check what is sent to a bank.)
#[test]
fn no_crate_that_talks_to_machines_knows_the_date_format() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    for name in [
        "kontofux-bank-helper",
        "kontofux-banking",
        "kontofux-banking-app",
        "kontofux-banking-demo",
        "kontofux-banking-fints",
        "kontofux-core",
        "kontofux-import",
        "kontofux-import-readers",
        "kontofux-model",
        "kontofux-platform",
        "kontofux-plugin-host",
    ] {
        let manifest = std::fs::read_to_string(crates.join(name).join("Cargo.toml")).expect("a manifest");
        let depends = manifest.lines().any(|line| line.trim_start().starts_with("kontofux-app "));
        assert!(!depends, "{name} depends on kontofux-app");
    }
}
