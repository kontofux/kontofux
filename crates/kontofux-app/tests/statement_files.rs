/* statement_files.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Exporting electronic statements into a folder and importing PDF files as
// statements, driven with the test host of `support`, on temporary
// directories only.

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
use kontofux_app::statement_import::{ChosenFile, FileFailure, ImportStop, Imported, Review};
use kontofux_app::statements_view::{statement_items, statement_title, Scope, StatementItem};
use kontofux_app::undo::UndoOutcome;
use kontofux_core::extras::keys;
use kontofux_core::{
    AccountType, Attachment, AttachmentKind, AutoLock, BackupId, BackupKind, BackupReason, BackupUnlock, BankExtras,
    Currency, Date, Money, NewStatement, Settings, StatementInfo, Timestamp,
};

use support::{Fixture, TempDir};

/// Noon UTC on 2 June 2026.
const JUNE: Timestamp = Timestamp(1_780_401_600);

fn add_account(fixture: &Fixture, name: &str) -> u64 {
    add_account_to(&fixture.app, name)
}

fn add_account_to(app: &App, name: &str) -> u64 {
    let add = |db: &mut kontofux_core::Database| {
        db.add_account("Bank", name.into(), AccountType::Checking, Money::zero(Currency::EUR))
    };
    app.mutate(Change::Ledger, add).expect("unlocked")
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
    let precious = outside.path().join("precious");
    std::fs::write(&precious, b"precious").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&precious, folder.path().join("statement_dated-2026-06-01-3.pdf")).unwrap();
        let nowhere = outside.path().join("nowhere");
        std::os::unix::fs::symlink(nowhere, folder.path().join("statement_dated-2026-06-01-4.pdf")).unwrap();
    }

    let exported = export(&fixture, items(&fixture, AccountFilter::Account(giro)), folder.path());

    assert!(exported.is_complete());
    assert_eq!(std::fs::read(&taken).unwrap(), b"something else");
    let written = folder.path().join(format!("statement_dated-2026-06-01-{free}.pdf"));
    assert_eq!(std::fs::read(written).unwrap(), b"%PDF-mine");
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

/// The files `paths` as the user chooses them.
fn chosen(paths: &[PathBuf]) -> Vec<ChosenFile> {
    paths.iter().map(|path| ChosenFile::new(Some(path.clone()), &path.file_name().unwrap().to_string_lossy())).collect()
}

/// Every file in `folder`, by name.
fn all_in(folder: &Path) -> Vec<PathBuf> {
    names(folder).into_iter().map(|name| folder.join(name)).collect()
}

fn review(fixture: &Fixture, account: u64, files: Vec<ChosenFile>) -> Option<Review> {
    let app = fixture.app.clone();
    fixture.host.wait(async move { app.review_statement_files(account, files, |_| {}, || false).await })
}

fn import_until(
    fixture: &Fixture,
    review: &Review,
    cancelled: impl Fn() -> bool + 'static,
) -> Result<Imported, ImportStop> {
    let (app, review) = (fixture.app.clone(), review.clone());
    fixture.host.wait(async move { app.import_statement_files(&review, |_| {}, cancelled).await })
}

fn import(fixture: &Fixture, review: &Review) -> Imported {
    import_until(fixture, review, || false).expect("imported")
}

/// The titles of the statements of `account`, newest first.
fn titles(fixture: &Fixture, account: u64) -> Vec<String> {
    let title = |a: &&Attachment| statement_title(a.statement.as_ref(), a.created_at);
    fixture.app.with_database(|db| db.statements_of(account).iter().map(title).collect()).unwrap()
}

/// What the tab lists for `account`: its years and the documents below them.
fn listed(fixture: &Fixture, account: u64) -> Vec<String> {
    let list = |db: &kontofux_core::Database| {
        let line = |item: StatementItem| match item {
            StatementItem::Year(year) => year.to_string(),
            StatementItem::Statement(row) => {
                let document = db.attachment(row.id).expect("listed").clone();
                let data = fixture.app.dirs().attachment_store().read(&document).expect("its document");
                String::from_utf8_lossy(&data).into_owned()
            }
        };
        let scope = Scope::of(db, AccountFilter::Account(account)).unwrap();
        statement_items(db, &scope).into_iter().map(line).collect()
    };
    fixture.app.with_database(list).unwrap()
}

/// The texts the review shows, by file.
fn review_texts(review: &Review) -> Vec<(String, String)> {
    review.rows().into_iter().map(|row| (row.title, row.text)).collect()
}

/// The encrypted documents on disk.
fn blobs(fixture: &Fixture) -> usize {
    let folder = fixture.app.dirs().database_path().with_file_name("attachments");
    match std::fs::read_dir(folder) {
        Ok(entries) => entries.filter(|e| e.as_ref().unwrap().path().extension() == Some("kfxblob".as_ref())).count(),
        Err(_) => 0,
    }
}

fn write_files(folder: &Path, files: &[(&str, &[u8])]) -> Vec<PathBuf> {
    files
        .iter()
        .map(|(name, data)| {
            let path = folder.join(name);
            std::fs::write(&path, data).unwrap();
            path
        })
        .collect()
}

/// The owner's case: the account is removed and added again, and gets its
/// statements back with their numbers, periods and dates.
#[test]
fn statements_survive_the_removal_of_their_account_by_export_and_import() {
    let fixture = Fixture::unlocked("round-trip");
    let folder = TempDir::new("round-trip-to");
    let old = add_account(&fixture, "Giro");
    let day = Date::new(2026, 5, 31).unwrap();
    let infos = [
        month(5),
        StatementInfo { number: None, year: None, ..month(4) },
        StatementInfo { period_start: None, period_end: Some(day), ..StatementInfo::default() },
        dated(day),
        // The same number twice.
        month(5),
    ];
    for (n, info) in infos.iter().enumerate() {
        store(&fixture, old, info.clone(), format!("%PDF-{n}").as_bytes());
    }
    // Nothing known but the day it arrived.
    store(&fixture, old, StatementInfo::default(), b"%PDF-unknown");
    let before = titles(&fixture, old);
    let listed_before = listed(&fixture, old);
    let exported = export(&fixture, items(&fixture, AccountFilter::Account(old)), folder.path());
    assert!(exported.is_complete());
    let files = files(folder.path());

    fixture.app.mutate(Change::Ledger, |db| assert!(db.remove_account(old)));
    let new = add_account(&fixture, "Giro");
    let review = review(&fixture, new, chosen(&all_in(folder.path()))).unwrap();
    assert_eq!(review.count(), 6);
    assert!(review.rows().iter().all(|row| !row.takes_date), "{:?}", review.rows());
    let imported = import(&fixture, &review);

    assert_eq!((imported.added, imported.failed.len()), (6, 0));
    let facts = |info: &StatementInfo| {
        (info.year, info.number, info.period_start, info.period_end, info.extras.get(keys::CREATED_ON))
    };
    let stored: Vec<Attachment> =
        fixture.app.with_database(|db| db.statements_of(new).into_iter().cloned().collect()).unwrap();
    for (n, info) in infos.iter().enumerate() {
        let data = format!("%PDF-{n}").into_bytes();
        let hash = kontofux_core::content_hash(&data);
        let found = stored.iter().find(|statement| statement.content_hash == hash).expect("imported");
        assert_eq!(facts(found.statement.as_ref().unwrap()), facts(info), "{info:?}");
        assert!(found.statement.as_ref().unwrap().viewed, "not marked as new");
        assert_eq!(*fixture.app.dirs().attachment_store().read(found).unwrap(), data);
    }
    let sorted = |mut titles: Vec<String>| {
        titles.sort();
        titles
    };
    let after = titles(&fixture, new);
    assert_eq!(after.len(), 6);
    // Known only by its arrival: that day is kept as its date.
    let arrived = |title: &String| title.starts_with("Statement of 2026-06-02");
    let count = |titles: &[String]| titles.iter().filter(|title| arrived(title)).count();
    assert_eq!((count(&before), count(&after)), (1, 1), "{before:?} {after:?}");
    let known = |titles: &[String]| sorted(titles.iter().filter(|title| !arrived(title)).cloned().collect());
    assert_eq!(known(&after), known(&before));
    assert_eq!(listed(&fixture, new), listed_before, "in the same order, under the same years");
    let mut own_names: Vec<&String> = stored.iter().map(|statement| &statement.file_name).collect();
    own_names.sort();
    own_names.dedup();
    assert_eq!(own_names.len(), 6, "each has a file name of its own");

    // Exported again, they are the same files.
    let again = TempDir::new("round-trip-again");
    assert!(export(&fixture, items(&fixture, AccountFilter::Account(new)), again.path()).is_complete());
    let contents = |files: &[(String, Vec<u8>)]| {
        let mut contents: Vec<Vec<u8>> = files.iter().map(|(_, data)| data.clone()).collect();
        contents.sort();
        contents
    };
    assert_eq!(contents(&self::files(again.path())), contents(&files));
}

#[test]
fn what_can_t_be_imported_is_said_and_left_out() {
    let fixture = Fixture::unlocked("import-review");
    let folder = TempDir::new("import-review-from");
    let giro = add_account(&fixture, "Giro");
    store(&fixture, giro, month(1), b"%PDF-stored");
    let limit = 16 << 20;
    let mut largest = b"%PDF-".to_vec();
    largest.resize(limit, b' ');
    let too_large = [largest.as_slice(), b" "].concat();
    let mut paths = write_files(
        folder.path(),
        &[
            ("statement-2026-002.pdf", b"%PDF-new"),
            ("Kontoauszug \u{202E}März.pdf", b"%PDF-other"),
            ("stored.pdf", b"%PDF-stored"),
            ("again.pdf", b"%PDF-new"),
            ("picture.pdf", b"\x89PNG"),
            ("empty.pdf", b""),
            ("largest.pdf", &largest),
            ("too large.pdf", &too_large),
        ],
    );
    paths.push(folder.path().join("missing.pdf"));
    std::fs::create_dir(folder.path().join("folder.pdf")).unwrap();
    paths.push(folder.path().join("folder.pdf"));
    let mut files = chosen(&paths);
    files.push(ChosenFile::new(None, "in the cloud.pdf"));

    let mut review = review(&fixture, giro, files).unwrap();

    let texts = review_texts(&review);
    let texts: Vec<(&str, &str)> = texts.iter().map(|(name, text)| (name.as_str(), text.as_str())).collect();
    assert_eq!(
        texts,
        [
            ("statement-2026-002.pdf", "Statement 2/2026"),
            ("Kontoauszug \u{FFFD}März.pdf", "No date known"),
            ("stored.pdf", "Already there, not imported again"),
            ("again.pdf", "The same as another file, imported once"),
            ("picture.pdf", "Not a PDF document, not imported"),
            ("empty.pdf", "Not a PDF document, not imported"),
            ("largest.pdf", "No date known"),
            ("too large.pdf", "Larger than 16 MB, not imported"),
            ("missing.pdf", "Could not be read, not imported"),
            ("folder.pdf", "Could not be read, not imported"),
            ("in the cloud.pdf", "Could not be read, not imported"),
        ]
    );
    review.set_date(1, Date::new(2026, 3, 31));
    let imported = import(&fixture, &review);
    assert_eq!((imported.added, imported.failed.len()), (3, 0));
    let mut titles = titles(&fixture, giro);
    titles.sort();
    assert_eq!(titles, ["Statement 1/2026", "Statement 2/2026", "Statement of 2026-03-31", "largest.pdf"]);
    assert_eq!(blobs(&fixture), 4);

    // The same files once more: nothing is new.
    let review = self::review(&fixture, giro, chosen(&paths)).unwrap();
    assert_eq!(review.count(), 0);
    let nothing = import(&fixture, &review);
    assert_eq!((nothing.added, nothing.undo), (0, None));
}

/// Something that only looks like a file must not keep a worker waiting, and
/// a link the user chose is followed.
#[cfg(unix)]
#[test]
fn a_link_is_followed_and_a_fifo_is_refused_at_once() {
    let fixture = Fixture::unlocked("import-links");
    let folder = TempDir::new("import-links-from");
    let giro = add_account(&fixture, "Giro");
    write_files(folder.path(), &[("a.pdf", b"%PDF-a")]);
    std::os::unix::fs::symlink(folder.path().join("a.pdf"), folder.path().join("link.pdf")).unwrap();
    let fifo = folder.path().join("fifo.pdf");
    assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());

    let review = review(&fixture, giro, chosen(&[folder.path().join("link.pdf"), fifo])).unwrap();

    let texts: Vec<String> = review_texts(&review).into_iter().map(|(_, text)| text).collect();
    assert_eq!(texts, ["No date known", "Could not be read, not imported"]);
}

#[test]
fn an_import_is_one_change_with_a_backup_before_it_and_one_undo() {
    let fixture = Fixture::unlocked("import-undo");
    let folder = TempDir::new("import-undo-from");
    let giro = add_account(&fixture, "Giro");
    store(&fixture, giro, month(1), b"%PDF-stored");
    let paths = write_files(folder.path(), &[("a.pdf", b"%PDF-a"), ("b.pdf", b"%PDF-b"), ("c.pdf", b"%PDF-c")]);
    let review = review(&fixture, giro, chosen(&paths)).unwrap();
    let before = fixture.app.database().unwrap();
    fixture.recorder.forget();

    let imported = import(&fixture, &review);

    let changes = fixture.recorder.heard().iter().filter(|line| line.starts_with("changed")).count();
    assert_eq!((imported.added, changes), (3, 1));
    wait_for_backup(&fixture, BackupReason::BeforeImport);
    let added = fixture.app.database().unwrap();
    assert_eq!(fixture.app.undo(imported.undo.unwrap()), UndoOutcome::Restored);
    assert_eq!(*fixture.app.database().unwrap(), *before);
    // The documents stay for a while: a backup or a redo may need them.
    assert_eq!(blobs(&fixture), 4);
    assert!(added.attachments.iter().all(|a| fixture.app.dirs().attachment_store().read(a).is_ok()));
}

#[test]
fn a_deleted_statement_is_in_the_backup_before_it_and_comes_back_with_undo() {
    let fixture = Fixture::unlocked("delete-statement");
    let giro = add_account(&fixture, "Giro");
    let kept = store(&fixture, giro, month(1), b"%PDF-1");
    let deleted = store(&fixture, giro, month(2), b"%PDF-2");
    let document = attachment(&fixture, deleted);
    let before = fixture.app.database().unwrap();

    let undo = fixture.app.delete_statement(deleted).unwrap();

    let left: Vec<u64> = fixture.app.database().unwrap().attachments.iter().map(|a| a.id).collect();
    assert_eq!(left, [kept]);
    wait_for_backup(&fixture, BackupReason::BeforeStatementDeletion);
    let store = fixture.app.dirs().attachment_store();
    assert_eq!(*store.read(&document).unwrap(), *b"%PDF-2", "the undo and the backup may need it");
    assert!(fixture.app.delete_statement(deleted).is_none(), "it is gone");
    assert_eq!(fixture.app.undo(undo), UndoOutcome::Restored);
    assert_eq!(*fixture.app.database().unwrap(), *before);
    assert_eq!(*store.read(&attachment(&fixture, deleted)).unwrap(), *b"%PDF-2");
}

/// Saves what changed and runs what is ready until nothing keeps the app
/// alive any more: every backup was written, or failed.
fn wait_until_idle(fixture: &Fixture) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    fixture.host.advance(kontofux_app::saver::MAX_SAVE_DELAY);
    while fixture.host.kept_alive() > 0 {
        assert!(std::time::Instant::now() < deadline, "still busy");
        std::thread::sleep(std::time::Duration::from_millis(5));
        fixture.host.run_ready();
    }
}

/// The backups made for `reason`, newest first.
fn backups_for(fixture: &Fixture, reason: BackupReason) -> Vec<BackupId> {
    wait_until_idle(fixture);
    let list = kontofux_core::list_backups(&fixture.app.dirs().database_path(), None).unwrap();
    list.into_iter().filter(|entry| entry.kind == BackupKind::Made(reason)).map(|entry| entry.id).collect()
}

/// The ids of the statements in the backup `id`.
fn statements_in(fixture: &Fixture, id: &BackupId) -> Vec<u64> {
    let path = fixture.app.dirs().database_path();
    let opened = kontofux_core::open_backup(&path, id, BackupUnlock::Password(support::PASSWORD)).unwrap();
    opened.database().attachments.iter().map(|attachment| attachment.id).collect()
}

/// Only few backups from before a change are kept: deleting one statement
/// after the other must not push out the one from before the account was
/// deleted, nor the one that holds the first of them.
#[test]
fn a_run_of_deleted_statements_has_one_backup_and_leaves_the_others() {
    let fixture = Fixture::unlocked("delete-run");
    let (giro, other) = (add_account(&fixture, "Giro"), add_account(&fixture, "Other"));
    let ids: Vec<u64> = (1..=8).map(|n| store(&fixture, giro, month(n), format!("%PDF-{n}").as_bytes())).collect();
    let deleted = fixture.app.with_backup(BackupReason::BeforeAccountDeletion, |app| {
        app.mutate(Change::Ledger, |db| db.remove_account(other))
    });
    assert_eq!(deleted, Some(true));

    for id in &ids {
        assert!(fixture.app.delete_statement(*id).is_some());
        // As if a while went by, but less than an hour in all.
        fixture.host.advance(std::time::Duration::from_secs(7 * 60));
    }

    assert!(fixture.app.database().unwrap().attachments.is_empty());
    assert_eq!(backups_for(&fixture, BackupReason::BeforeAccountDeletion).len(), 1);
    let made = backups_for(&fixture, BackupReason::BeforeStatementDeletion);
    assert_eq!(made.len(), 1);
    assert_eq!(statements_in(&fixture, &made[0]), ids);
    assert_eq!(blobs(&fixture), 8, "a backup needs their documents");
}

#[test]
fn a_statement_the_last_backup_may_lack_gets_one_of_its_own() {
    let fixture = Fixture::unlocked("delete-run-ends");
    fixture.app.update_settings(Settings { auto_lock: AutoLock::Never, ..fixture.app.settings() });
    let giro = add_account(&fixture, "Giro");
    let mut next = 0;
    let mut add = || {
        next += 1;
        store(&fixture, giro, month(1), format!("%PDF-{next}").as_bytes())
    };
    let made = || backups_for(&fixture, BackupReason::BeforeStatementDeletion);
    // Deletes a statement; the statements in the backup made for it, if any.
    let delete = |id: u64| {
        let before = made();
        assert!(fixture.app.delete_statement(id).is_some());
        let new: Vec<BackupId> = made().into_iter().filter(|backup| !before.contains(backup)).collect();
        assert!(new.len() <= 1);
        new.first().map(|backup| statements_in(&fixture, backup))
    };
    let kept: Vec<u64> = (0..6).map(|_| add()).collect();
    assert_eq!(delete(kept[0]).as_ref(), Some(&kept));
    assert_eq!(delete(kept[1]), None, "the backup holds it");

    // It came after the backup.
    let late = add();
    assert_eq!(delete(late), Some([&kept[2..], &[late]].concat()));

    // An hour later.
    fixture.host.advance(std::time::Duration::from_secs(60 * 60));
    assert_eq!(delete(kept[2]).as_deref(), Some(&kept[2..]));

    // Another change with a backup came between.
    fixture.app.with_backup(BackupReason::BeforeImport, |app| add_account_to(app, "New"));
    assert_eq!(delete(kept[3]).as_deref(), Some(&kept[3..]));

    // The user deleted a backup: maybe that one.
    fixture.host.wait(fixture.app.delete_backup(made().remove(0))).unwrap();
    assert_eq!(delete(kept[4]).as_deref(), Some(&kept[4..]));

    // Kontofux was locked meanwhile, as also for a restore.
    fixture.recorder.forget();
    fixture.app.request_lock(LockTrigger::User);
    fixture.wait_to_hear("locked: User");
    let unlocked = fixture.host.wait(fixture.app.unlock(support::PASSWORD.to_owned().into(), || true, |_| {}));
    assert!(unlocked.is_ok());
    assert_eq!(delete(kept[5]).as_deref(), Some(&kept[5..]));
}

/// A backup that couldn't be made covers nothing that is deleted later.
#[test]
fn after_a_backup_that_failed_the_next_deleted_statement_gets_one() {
    let fixture = Fixture::unlocked("delete-run-fails");
    let giro = add_account(&fixture, "Giro");
    let ids: Vec<u64> = (1..=2).map(|n| store(&fixture, giro, month(n), format!("%PDF-{n}").as_bytes())).collect();
    let folder = fixture.app.dirs().database_path().with_file_name("backups");
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::write(&folder, b"no folder").unwrap();
    assert!(fixture.app.delete_statement(ids[0]).is_some());
    wait_until_idle(&fixture);
    std::fs::remove_file(&folder).unwrap();

    assert!(fixture.app.delete_statement(ids[1]).is_some());

    let made = backups_for(&fixture, BackupReason::BeforeStatementDeletion);
    assert_eq!(made.len(), 1);
    assert_eq!(statements_in(&fixture, &made[0]), [ids[1]]);
}

/// Regression: a change saved before its backup was made (Kontofux locks or
/// closes right after it) was in the backup from before it, which linked the
/// file as it was by then.
#[test]
fn a_backup_holds_the_version_before_a_change_that_was_saved_first() {
    let fixture = Fixture::unlocked("backup-after-save");
    let giro = add_account(&fixture, "Giro");
    let id = store(&fixture, giro, month(1), b"%PDF-1");
    wait_until_idle(&fixture);

    fixture.app.with_backup(BackupReason::BeforeStatementDeletion, |app| {
        app.mutate(Change::Sidebar, |db| db.remove_attachment(id)).unwrap();
        assert!(fixture.host.wait(app.flush()), "the change is on disk");
    });

    let made = backups_for(&fixture, BackupReason::BeforeStatementDeletion);
    assert_eq!(made.len(), 1);
    assert_eq!(statements_in(&fixture, &made[0]), [id]);
}

/// Deleting a statement never takes another document, and nothing while the
/// database is locked.
#[test]
fn only_statements_are_deleted_and_nothing_while_locked() {
    let fixture = Fixture::unlocked("delete-other");
    let giro = add_account(&fixture, "Giro");
    let receipt = store(&fixture, giro, month(1), b"%PDF-1");
    let statement = store(&fixture, giro, month(2), b"%PDF-2");
    fixture
        .app
        .mutate(Change::Sidebar, |db| {
            db.attachments.iter_mut().filter(|a| a.id == receipt).for_each(|a| a.kind = AttachmentKind::Receipt);
        })
        .unwrap();
    assert!(fixture.app.delete_statement(receipt).is_none());
    assert_eq!(fixture.app.database().unwrap().attachments.len(), 2);
    fixture.app.request_lock(LockTrigger::User);
    fixture.wait_to_hear("locked: User");
    assert!(fixture.app.delete_statement(statement).is_none());
}

fn wait_for_backup(fixture: &Fixture, reason: BackupReason) {
    let path = fixture.app.dirs().database_path();
    let made = || {
        let list = kontofux_core::list_backups(&path, None).unwrap_or_default();
        list.iter().any(|entry| entry.kind == BackupKind::Made(reason))
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !made() {
        assert!(std::time::Instant::now() < deadline, "no backup ({reason:?})");
        fixture.host.run_ready();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Only what was reviewed is imported: a file that changed or went since is
/// named, the others are imported.
#[test]
fn a_file_that_changed_after_the_review_is_not_imported() {
    let fixture = Fixture::unlocked("import-changed");
    let folder = TempDir::new("import-changed-from");
    let giro = add_account(&fixture, "Giro");
    let files: [(&str, &[u8]); 4] =
        [("a.pdf", b"%PDF-a"), ("b.pdf", b"%PDF-b"), ("c.pdf", b"%PDF-c"), ("d.pdf", b"%PDF-d")];
    let paths = write_files(folder.path(), &files);
    let review = review(&fixture, giro, chosen(&paths)).unwrap();
    std::fs::write(&paths[0], b"%PDF-A").unwrap();
    std::fs::write(&paths[1], b"no document any more").unwrap();
    std::fs::remove_file(&paths[2]).unwrap();

    let imported = import(&fixture, &review);

    assert_eq!(imported.added, 1);
    assert_eq!(
        imported.failed,
        [
            ("a.pdf".to_owned(), FileFailure::Changed),
            ("b.pdf".to_owned(), FileFailure::Changed),
            ("c.pdf".to_owned(), FileFailure::Unreadable),
        ]
    );
    assert_eq!(titles(&fixture, giro), ["d.pdf"]);
    assert_eq!(blobs(&fixture), 1);
}

/// Whatever ends an import before its change leaves neither a statement nor
/// a document behind.
#[test]
fn an_import_that_doesn_t_end_well_leaves_nothing_behind() {
    let fixture = Fixture::unlocked("import-stops");
    let folder = TempDir::new("import-stops-from");
    let giro = add_account(&fixture, "Giro");
    let paths = write_files(folder.path(), &[("a.pdf", b"%PDF-a"), ("b.pdf", b"%PDF-b"), ("c.pdf", b"%PDF-c")]);
    let review = review(&fixture, giro, chosen(&paths)).unwrap();
    let after = |calls: usize, then: Box<dyn Fn() -> bool>| {
        let asked = Cell::new(0);
        move || {
            asked.set(asked.get() + 1);
            asked.get() > calls && then()
        }
    };

    for calls in 0..=3 {
        let stopped = import_until(&fixture, &review, after(calls, Box::new(|| true)));
        assert_eq!(stopped, Err(ImportStop::Cancelled), "after {calls}");
        assert_eq!((blobs(&fixture), titles(&fixture, giro).len()), (0, 0), "after {calls}");
    }
    for calls in 0..=3 {
        let app = fixture.app.clone();
        let account = add_account(&fixture, "Gone soon");
        let review = self::review(&fixture, account, chosen(&paths)).unwrap();
        let delete = move || {
            app.mutate(Change::Ledger, |db| db.remove_account(account));
            false
        };
        let stopped = import_until(&fixture, &review, after(calls, Box::new(delete)));
        assert_eq!(stopped, Err(ImportStop::NoAccount), "after {calls}");
        assert_eq!(blobs(&fixture), 0, "after {calls}");
    }
    let cancelled = {
        let app = fixture.app.clone();
        fixture.host.wait(async move { app.review_statement_files(giro, chosen(&paths), |_| {}, || true).await })
    };
    assert_eq!(cancelled, None);

    fixture.app.request_lock(LockTrigger::User);
    fixture.wait_to_hear("locked: User");
    assert_eq!(import_until(&fixture, &review, || false), Err(ImportStop::Locked));
    assert_eq!(blobs(&fixture), 0);
}

/// A document that can't be stored stops the import: here its folder can't
/// be made.
#[test]
fn a_document_that_can_t_be_stored_stops_the_import() {
    let fixture = Fixture::unlocked("import-not-stored");
    let folder = TempDir::new("import-not-stored-from");
    let giro = add_account(&fixture, "Giro");
    let review = review(&fixture, giro, chosen(&write_files(folder.path(), &[("a.pdf", b"%PDF-a")]))).unwrap();
    std::fs::write(fixture.app.dirs().database_path().with_file_name("attachments"), b"").unwrap();

    assert_eq!(import_until(&fixture, &review, || false), Err(ImportStop::NotStored));

    assert_eq!(titles(&fixture, giro), Vec::<String>::new());
}

/// What the bank sends later, or sent while the files were reviewed, is
/// there only once if it is the same document.
#[test]
fn the_same_document_from_the_bank_and_from_a_file_is_there_once() {
    use kontofux_banking::{AccountRef, Statement};
    use kontofux_banking_app::statements::{pair, receive, PlannedStatements};

    let fixture = Fixture::unlocked("import-bank");
    let folder = TempDir::new("import-bank-from");
    let giro = add_account(&fixture, "Giro");
    let paths = write_files(folder.path(), &[("a.pdf", b"%PDF-a"), ("statement-2026-002.pdf", b"%PDF-b")]);
    let review = review(&fixture, giro, chosen(&paths)).unwrap();
    store(&fixture, giro, month(1), b"%PDF-a");

    let imported = import(&fixture, &review);

    assert_eq!((imported.added, blobs(&fixture)), (1, 2), "the bank's copy came first");
    let sent = |data: &[u8], number| Statement {
        backend_ref: None,
        media_type: "application/pdf".into(),
        data: data.to_vec(),
        year: Some(2026),
        number: Some(number),
        period_start: None,
        period_end: None,
        extras: BankExtras::default(),
    };
    let account = AccountRef::default();
    let planned = [PlannedStatements { account_id: giro, account }];
    let documents = vec![(0, sent(b"%PDF-b", 2)), (0, sent(b"%PDF-b, made anew", 2))];
    let paired = pair(&planned, documents).unwrap();
    let received = fixture.app.with_database(|db| receive(db, paired, Date::new(2026, 6, 2).unwrap())).unwrap();
    assert_eq!((received.known, received.new.len()), (1, 1), "only the same content is the same");
    assert_eq!(received.new[0].statement.file_name, "statement-2026-002-2.pdf");
}
