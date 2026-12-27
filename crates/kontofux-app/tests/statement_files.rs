/* statement_files.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Exporting electronic statements into a folder, driven with the test host
// of `support`, on temporary directories only.

// Each test binary uses a part of the shared support.
#[allow(dead_code)]
mod support;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use kontofux_app::accounts::AccountFilter;
use kontofux_app::application::App;
use kontofux_app::change::Change;
use kontofux_app::lifecycle::LockTrigger;
use kontofux_app::statement_export::{export_items, ExportFailure, ExportItem, ExportStop, Exported};
use kontofux_app::statements_view::Scope;
use kontofux_core::extras::keys;
use kontofux_core::{
    AccountType, Attachment, BankExtras, Currency, Date, Money, NewStatement, StatementInfo, Timestamp,
};

use support::{Fixture, TempDir};

/// Noon UTC on 2 June 2026.
const JUNE: Timestamp = Timestamp(1_780_401_600);

fn add_account(fixture: &Fixture, name: &str) -> u64 {
    let add = |db: &mut kontofux_core::Database| {
        db.add_account("Bank", name.into(), AccountType::Checking, Money::zero(Currency::EUR))
    };
    fixture.app.mutate(Change::Ledger, add).expect("unlocked")
}

fn month(month: u32) -> StatementInfo {
    let start = Date::new(2026, month, 1).unwrap();
    let period = (Some(start), Some(start.add_days(i64::from(start.days_in_month()) - 1)));
    StatementInfo {
        year: Some(2026),
        number: Some(month),
        period_start: period.0,
        period_end: period.1,
        ..StatementInfo::default()
    }
}

fn dated(day: Date) -> StatementInfo {
    let mut extras = BankExtras::builder();
    extras.put(keys::CREATED_ON, Some(day));
    StatementInfo { extras: extras.build(), ..StatementInfo::default() }
}

/// Stores `data` as a statement the bank sent.
fn store(fixture: &Fixture, account_id: u64, info: StatementInfo, data: &[u8]) -> u64 {
    let blob = fixture.app.dirs().attachment_store().write(data).expect("a stored document");
    let (file_name, media_type) = ("a.pdf".to_owned(), "application/pdf".to_owned());
    let new = NewStatement { account_id, file_name, media_type, info };
    let stored = fixture.app.try_mutate(Change::Sidebar, |db| db.add_statement(new, blob, JUNE));
    stored.expect("unlocked").expect("a new statement")
}

fn attachment(fixture: &Fixture, id: u64) -> Attachment {
    fixture.app.with_database(|db| db.attachment(id).cloned()).flatten().expect("the statement")
}

fn blob_path(fixture: &Fixture, id: u64) -> PathBuf {
    let hex = attachment(fixture, id).blob_id.to_hex();
    fixture.app.dirs().database_path().with_file_name("attachments").join(format!("{hex}.kfxblob"))
}

fn items(fixture: &Fixture, filter: AccountFilter) -> Vec<ExportItem> {
    fixture.app.with_database(|db| export_items(db, &Scope::of(db, filter).unwrap())).unwrap()
}

fn export_until(
    app: &App,
    items: Vec<ExportItem>,
    folder: &Path,
    cancelled: impl Fn() -> bool + 'static,
) -> impl std::future::Future<Output = Exported> + 'static {
    let (app, folder) = (app.clone(), folder.to_owned());
    async move { app.export_statements(items, folder, |_| {}, cancelled).await }
}

fn export(fixture: &Fixture, items: Vec<ExportItem>, folder: &Path) -> Exported {
    fixture.host.wait(export_until(&fixture.app, items, folder, || false))
}

/// The files in `folder` with their contents, by name.
fn files(folder: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap())
        .map(|entry| (entry.file_name().into_string().unwrap(), std::fs::read(entry.path()).unwrap()))
        .collect();
    files.sort();
    files
}

fn names(folder: &Path) -> Vec<String> {
    files(folder).into_iter().map(|(name, _)| name).collect()
}

#[test]
fn the_statements_of_an_account_are_exported_decrypted_and_a_second_time_nothing_is_added() {
    let fixture = Fixture::unlocked("export");
    let folder = TempDir::new("export-to");
    let (giro, other) = (add_account(&fixture, "Giro"), add_account(&fixture, "Other"));
    let may = store(&fixture, giro, month(5), b"%PDF-may");
    store(&fixture, giro, month(6), b"%PDF-june");
    // Numbered like another one: banks do that.
    store(&fixture, giro, month(5), b"%PDF-may, corrected");
    store(&fixture, giro, StatementInfo::default(), b"%PDF-unknown");
    store(&fixture, other, month(5), b"%PDF-other");
    let listed = items(&fixture, AccountFilter::Account(giro));
    assert_eq!(listed.len(), 4);

    let exported = export(&fixture, listed.clone(), folder.path());

    assert!(exported.is_complete());
    assert_eq!((exported.written, exported.already_there), (4, 0));
    let written = files(folder.path());
    let expected: [(&str, &[u8]); 4] = [
        ("statement-2026-005_from-2026-05-01_to-2026-05-31-2.pdf", b"%PDF-may"),
        ("statement-2026-005_from-2026-05-01_to-2026-05-31.pdf", b"%PDF-may, corrected"),
        ("statement-2026-006_from-2026-06-01_to-2026-06-30.pdf", b"%PDF-june"),
        ("statement-received-2026-06-02.pdf", b"%PDF-unknown"),
    ];
    assert_eq!(written, expected.map(|(name, data)| (name.to_owned(), data.to_vec())));
    assert!(!attachment(&fixture, may).statement.unwrap().viewed, "nobody read it");

    let again = export(&fixture, listed, folder.path());

    assert!(again.is_complete());
    assert_eq!((again.written, again.already_there), (0, 4));
    assert_eq!(files(folder.path()), written);
}

/// Whatever the folder has stays as it is: another file of that name, a
/// directory, a link to a file and one that leads nowhere.
#[test]
fn nothing_in_the_folder_is_ever_replaced() {
    let fixture = Fixture::unlocked("export-taken");
    let folder = TempDir::new("export-taken-to");
    let outside = TempDir::new("export-taken-outside");
    let giro = add_account(&fixture, "Giro");
    store(&fixture, giro, dated(Date::new(2026, 6, 1).unwrap()), b"%PDF-mine");
    let taken = folder.path().join("statement_dated-2026-06-01.pdf");
    std::fs::write(&taken, b"something else").unwrap();
    std::fs::create_dir(folder.path().join("statement_dated-2026-06-01-2.pdf")).unwrap();
    let free = if cfg!(unix) { 5 } else { 3 };
    #[cfg(unix)]
    {
        let precious = outside.path().join("precious");
        std::fs::write(&precious, b"precious").unwrap();
        std::os::unix::fs::symlink(&precious, folder.path().join("statement_dated-2026-06-01-3.pdf")).unwrap();
        let nowhere = outside.path().join("nowhere");
        std::os::unix::fs::symlink(nowhere, folder.path().join("statement_dated-2026-06-01-4.pdf")).unwrap();
    }

    let exported = export(&fixture, items(&fixture, AccountFilter::Account(giro)), folder.path());

    assert!(exported.is_complete());
    assert_eq!(std::fs::read(&taken).unwrap(), b"something else");
    let written = folder.path().join(format!("statement_dated-2026-06-01-{free}.pdf"));
    assert_eq!(std::fs::read(written).unwrap(), b"%PDF-mine");
    #[cfg(unix)]
    assert_eq!(files(outside.path()), [("precious".to_owned(), b"precious".to_vec())]);
}

#[test]
fn the_statements_of_several_accounts_have_their_account_in_front() {
    let fixture = Fixture::unlocked("export-group");
    let folder = TempDir::new("export-group-to");
    let (giro, savings) = (add_account(&fixture, "Girö / 1"), add_account(&fixture, ".."));
    store(&fixture, giro, month(5), b"%PDF-giro");
    store(&fixture, savings, month(5), b"%PDF-savings");

    let exported = export(&fixture, items(&fixture, AccountFilter::All), folder.path());

    assert!(exported.is_complete());
    let rest = "__statement-2026-005_from-2026-05-01_to-2026-05-31.pdf";
    assert_eq!(names(folder.path()), [format!("Girö___1__Bank_{rest}"), format!("__Bank_{rest}")]);
}

/// A statement that can't be exported is named, and the others are exported.
#[test]
fn what_fails_is_named_and_the_others_are_exported() {
    let fixture = Fixture::unlocked("export-fails");
    let folder = TempDir::new("export-fails-to");
    let giro = add_account(&fixture, "Giro");
    let missing = store(&fixture, giro, month(1), b"%PDF-1");
    let damaged = store(&fixture, giro, month(2), b"%PDF-2");
    let deleted = store(&fixture, giro, month(3), b"%PDF-3");
    store(&fixture, giro, month(4), b"%PDF-4");
    let listed = items(&fixture, AccountFilter::Account(giro));
    std::fs::remove_file(blob_path(&fixture, missing)).unwrap();
    std::fs::write(blob_path(&fixture, damaged), b"KFXB").unwrap();
    fixture.app.mutate(Change::Sidebar, |db| db.remove_attachment(deleted));

    let exported = export(&fixture, listed, folder.path());

    assert_eq!(exported.written, 1);
    assert_eq!(
        exported.failed,
        [
            ("Statement 3/2026".to_owned(), ExportFailure::Deleted),
            ("Statement 2/2026".to_owned(), ExportFailure::Damaged),
            ("Statement 1/2026".to_owned(), ExportFailure::Missing),
        ]
    );
    assert!(!exported.is_complete() && exported.stopped.is_none());
    assert_eq!(names(folder.path()).len(), 1);
}

#[test]
fn a_folder_that_can_t_be_used_stops_the_export() {
    let fixture = Fixture::unlocked("export-stops");
    let folder = TempDir::new("export-stops-to");
    let giro = add_account(&fixture, "Giro");
    store(&fixture, giro, month(1), b"%PDF-1");
    store(&fixture, giro, month(2), b"%PDF-2");
    let listed = items(&fixture, AccountFilter::Account(giro));
    let stopped = |folder: &Path| {
        let exported = export(&fixture, listed.clone(), folder);
        assert_eq!((exported.written, exported.failed.len()), (0, 0), "{exported:?}");
        exported.stopped
    };

    assert_eq!(stopped(&folder.path().join("missing")), Some((ExportStop::Folder, 2)));
    std::fs::write(folder.path().join("file"), b"").unwrap();
    assert_eq!(stopped(&folder.path().join("file")), Some((ExportStop::Folder, 2)));
    // Kontofux's own folder, also through a link.
    let data = fixture.app.dirs().database_path().parent().unwrap().to_owned();
    assert_eq!(stopped(&data), Some((ExportStop::DataFolder, 2)));
    assert_eq!(stopped(&data.join("attachments")), Some((ExportStop::DataFolder, 2)));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&data, folder.path().join("link")).unwrap();
        assert_eq!(stopped(&folder.path().join("link")), Some((ExportStop::DataFolder, 2)));
    }
    assert!(!names_of_any(&data).iter().any(|name| name.ends_with(".pdf")));
}

/// The names in `folder`, directories too.
fn names_of_any(folder: &Path) -> Vec<String> {
    std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
}

#[test]
fn cancelling_or_locking_stops_between_two_statements() {
    let fixture = Fixture::unlocked("export-cancel");
    let folder = TempDir::new("export-cancel-to");
    let giro = add_account(&fixture, "Giro");
    for n in 1..=5 {
        store(&fixture, giro, month(n), format!("%PDF-{n}").as_bytes());
    }
    let listed = items(&fixture, AccountFilter::Account(giro));
    let asked = Rc::new(Cell::new(0));
    let asks = Rc::clone(&asked);
    let cancelled = move || {
        asks.set(asks.get() + 1);
        asks.get() > 2
    };

    let exported = fixture.host.wait(export_until(&fixture.app, listed.clone(), folder.path(), cancelled));

    assert_eq!((exported.written, exported.stopped), (2, Some((ExportStop::Cancelled, 3))));
    assert_eq!(names(folder.path()).len(), 2);

    fixture.app.request_lock(LockTrigger::User);
    fixture.wait_to_hear("locked: User");
    let exported = export(&fixture, listed, folder.path());
    assert_eq!((exported.written, exported.stopped), (0, Some((ExportStop::Locked, 5))));
    assert_eq!(names(folder.path()).len(), 2);
}
