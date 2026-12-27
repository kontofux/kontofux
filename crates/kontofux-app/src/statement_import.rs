/* statement_import.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Importing PDF statements from files the user chooses into an account (the
// GNOME app's `statement_import` shows it): what an earlier export wrote, or
// statements the bank's website gave.
//
// The files are untrusted. Kontofux looks at their size and at the header
// that makes them a PDF document, never at their content: number, year and
// period come only from file names Kontofux made itself
// (`kontofux_banking_app::statement_names`), else the user may enter a date.
//
// 1. `App::review_statement_files` reads each file once (a worker, one after
//    the other) and says what it is: a new statement, one the account has
//    already (exactly the same file), or none.
// 2. The user looks through the list (`Review`) and enters dates.
// 3. `App::import_statement_files` reads each new one again, refuses it if
//    it changed since, and stores it encrypted; then all become part of the
//    database in one change, with a backup before it and one undo. If they
//    can't all be stored, none is imported, and what was written goes again.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use kontofux_banking::validate::{
    is_pdf, MAX_DOCUMENT_LEN, MAX_STATEMENTS_PER_CHECKPOINT, MAX_STATEMENT_BYTES_PER_REQUEST,
};
use kontofux_banking_app::statement_names::{exported_name, recognise, unique_file_name};
use kontofux_core::extras::keys;
use kontofux_core::{
    content_hash, displayable_file_name, AttachmentError, BackupReason, BankExtras, BlobError, BlobId, Date,
    NewStatement, StatementInfo, StoredBlob, Timestamp,
};

use crate::application::App;
use crate::change::Change;
use crate::date_row::DateRules;
use crate::dates::{format_date, in_words};
use crate::i18n::{gettext, ngettext};
use crate::payment_orders_view::count_u32;
use crate::statement_export::pdf_file_name;
use crate::statements_view::statement_title;
use crate::undo::UndoToken;
use crate::worker;

/// The most files of one import, and their most bytes together: as many as
/// one fetch from a bank may bring.
pub const MAX_FILES: usize = MAX_STATEMENTS_PER_CHECKPOINT;
const MAX_TOTAL_LEN: u64 = MAX_STATEMENT_BYTES_PER_REQUEST as u64;

/// A file the user chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenFile {
    /// `None` for one that isn't on this computer.
    path: Option<PathBuf>,
    /// Its name as it is, read only by [`recognise`].
    name: String,
}

impl ChosenFile {
    pub fn new(path: Option<PathBuf>, name: &str) -> Self {
        ChosenFile { path, name: name.to_owned() }
    }
}

/// What a chosen file is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Found {
    New(NewFile),
    /// The account has exactly this statement.
    Stored,
    /// Another file chosen is exactly the same.
    Twice,
    Unusable(Unusable),
}

/// Why a file can't be imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unusable {
    NoPdf,
    /// Larger than [`MAX_DOCUMENT_LEN`].
    TooLarge,
    /// Beyond [`MAX_TOTAL_LEN`] together with those before it.
    TooMuch,
    Unreadable,
}

/// A statement to import.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NewFile {
    path: PathBuf,
    /// What was reviewed: only exactly that is imported.
    content_hash: [u8; 32],
    /// What Kontofux's own file name says.
    known: Option<StatementInfo>,
    /// The date the user entered.
    date: Option<Date>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReviewedFile {
    /// Its name, fit to be shown.
    name: String,
    found: Found,
}

/// The files chosen for an import, to look through before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    pub account_id: u64,
    pub account_name: String,
    files: Vec<ReviewedFile>,
}

/// One line of the list to look through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRow {
    /// For [`Review::set_date`].
    pub index: usize,
    /// The file's name.
    pub title: String,
    /// What it was recognised as, or why it isn't imported.
    pub text: String,
    pub is_imported: bool,
    /// Whether the user may enter a date: nothing else is known of it.
    pub takes_date: bool,
}

impl ReviewRow {
    /// What a screen reader says for the line.
    pub fn accessible(&self) -> String {
        format!("{}, {}", self.title, in_words(&self.text))
    }
}

impl Review {
    /// How many files the import would bring.
    pub fn count(&self) -> usize {
        self.files.iter().filter(|file| matches!(file.found, Found::New(_))).count()
    }

    /// The date entered for the file `index`.
    pub fn date(&self, index: usize) -> Option<Date> {
        match &self.files.get(index)?.found {
            Found::New(file) => file.date,
            _ => None,
        }
    }

    /// Enters or removes the date of the file `index`; one that is
    /// recognised keeps what is known of it.
    pub fn set_date(&mut self, index: usize, date: Option<Date>) {
        if let Some(Found::New(file)) = self.files.get_mut(index).map(|file| &mut file.found) {
            if file.known.is_none() {
                file.date = date;
            }
        }
    }

    pub fn rows(&self) -> Vec<ReviewRow> {
        let row = |(index, file): (usize, &ReviewedFile)| ReviewRow {
            index,
            title: file.name.clone(),
            text: found_text(&file.found),
            is_imported: matches!(file.found, Found::New(_)),
            takes_date: matches!(&file.found, Found::New(file) if file.known.is_none()),
        };
        self.files.iter().enumerate().map(row).collect()
    }

    /// What the import would do, above the list.
    pub fn summary(&self) -> String {
        let count = self.count();
        let stored = self.files.iter().filter(|file| matches!(file.found, Found::Stored | Found::Twice)).count();
        let others = self.files.len() - count - stored;
        let numbered = |text: String, n: usize| text.replace("{n}", &n.to_string());
        let mut parts = Vec::new();
        if count > 0 || stored + others == 0 {
            let text = ngettext("{n} new statement", "{n} new statements", count_u32(count));
            parts.push(numbered(text, count));
        }
        if stored > 0 {
            // Translators: statements that aren't imported, because Kontofux
            // has exactly the same file.
            let text = ngettext("{n} already there", "{n} already there", count_u32(stored));
            parts.push(numbered(text, stored));
        }
        if others > 0 {
            // Translators: files that can't be imported.
            let text = ngettext("{n} not usable", "{n} not usable", count_u32(others));
            parts.push(numbered(text, others));
        }
        // Translators: {account} is an account's name, {files} what an
        // import into it would do, e.g. "34 new statements · 2 already there".
        gettext("Into “{account}”: {files}")
            .replace("{files}", &parts.join(" · "))
            .replace("{account}", &self.account_name)
    }
}

/// What a file's line says.
fn found_text(found: &Found) -> String {
    match found {
        Found::New(NewFile { known: Some(info), .. }) => known_text(info),
        Found::New(NewFile { date: Some(date), .. }) => {
            gettext("Statement of {date}").replace("{date}", &format_date(*date))
        }
        Found::New(_) => gettext("No date known"),
        Found::Stored => gettext("Already there, not imported again"),
        Found::Twice => gettext("The same as another file, imported once"),
        Found::Unusable(Unusable::NoPdf) => gettext("Not a PDF document, not imported"),
        Found::Unusable(Unusable::TooLarge) => gettext("Larger than 16 MB, not imported"),
        Found::Unusable(Unusable::TooMuch) => gettext("Too much at once, import it afterwards"),
        Found::Unusable(Unusable::Unreadable) => gettext("Could not be read, not imported"),
    }
}

/// What is known of a statement: its title in the Statements tab, and its
/// period if that isn't in it.
fn known_text(info: &StatementInfo) -> String {
    let title = statement_title(Some(info), Timestamp::now());
    match (info.year.zip(info.number), info.period_start, info.period_end) {
        (Some(_), Some(first), Some(last)) => {
            let period = gettext("{first} – {last}")
                .replace("{first}", &format_date(first))
                .replace("{last}", &format_date(last));
            format!("{title} · {period}")
        }
        _ => title,
    }
}

/// The title of the file chooser.
pub fn choose_files_title() -> String {
    gettext("Import Statements")
}

/// What the dialog explains above the list.
pub fn review_explanation() -> String {
    gettext(
        "Kontofux doesn’t look into the PDF files. Number and period are known only from the names of files it exported itself; for others you can enter a date. The files stay where they are, unencrypted: delete them if you don’t need them any more.",
    )
}

/// Why nothing of the files chosen can be imported at once, if there are too
/// many.
pub fn too_many_text(count: usize) -> Option<String> {
    (count > MAX_FILES).then(|| {
        gettext("At most {max} files can be imported at once. You chose {n}.")
            .replace("{max}", &MAX_FILES.to_string())
            .replace("{n}", &count.to_string())
    })
}

/// The rules of the field for a statement's date.
pub fn date_rules() -> DateRules {
    DateRules::new(&date_label()).until(|today| today, &gettext("A statement can’t be from the future."))
}

/// The title of that field.
pub fn date_label() -> String {
    gettext("Date of the Statement")
}

/// Why one file was not imported although it was reviewed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFailure {
    /// It can't be read any more.
    Unreadable,
    /// It isn't what was reviewed.
    Changed,
}

/// What an import brought.
#[derive(Debug, PartialEq, Eq)]
pub struct Imported {
    pub added: usize,
    /// The undo of the import, unless it changed nothing.
    pub undo: Option<UndoToken>,
    /// What was not imported, by file name.
    pub failed: Vec<(String, FileFailure)>,
}

impl Imported {
    /// What a toast says.
    pub fn summary(&self) -> String {
        if self.added == 0 {
            return gettext("No statement imported");
        }
        ngettext("{n} statement imported", "{n} statements imported", count_u32(self.added))
            .replace("{n}", &self.added.to_string())
    }

    /// The heading and the text of a message naming the files that failed,
    /// if any did.
    pub fn failures(&self) -> Option<(String, String)> {
        if self.failed.is_empty() {
            return None;
        }
        let mut text = self.summary() + ". " + &gettext("These could not be imported:");
        for (name, failure) in &self.failed {
            let reason = match failure {
                FileFailure::Unreadable => gettext("the file could not be read"),
                FileFailure::Changed => gettext("the file changed meanwhile"),
            };
            // Translators: one line of a list: a file and why it could not be
            // imported.
            let line = gettext("{file}: {reason}").replace("{reason}", &reason).replace("{file}", name);
            text.push_str("\n• ");
            text.push_str(&line);
        }
        Some((gettext("Not All Statements Were Imported"), text))
    }
}

/// Why nothing was imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportStop {
    Cancelled,
    /// The database was locked.
    Locked,
    /// The account was deleted meanwhile.
    NoAccount,
    DiskFull,
    /// A statement could not be stored.
    NotStored,
}

impl ImportStop {
    /// What to tell the user, unless they know.
    pub fn message(self) -> Option<String> {
        match self {
            ImportStop::Cancelled | ImportStop::Locked => None,
            ImportStop::NoAccount => Some(gettext("No statement was imported: the account was deleted meanwhile.")),
            ImportStop::DiskFull => Some(gettext("No statement was imported: the disk is full.")),
            ImportStop::NotStored => Some(gettext("No statement was imported: they could not be stored.")),
        }
    }
}

/// Reads the PDF file at `path` (a link the user chose is followed); never
/// more than a statement may have into memory, and never waiting on
/// something that is no file.
fn read_pdf(path: &Path) -> Result<Vec<u8>, Unusable> {
    let unreadable = |error: std::io::Error| {
        log::warn!("Could not read a file chosen as a statement: {error}");
        Unusable::Unreadable
    };
    let file = path.canonicalize().and_then(|path| kontofux_platform::files::open_regular_file(&path));
    let limit = MAX_DOCUMENT_LEN as u64;
    let mut data = Vec::new();
    file.map_err(unreadable)?.take(limit + 1).read_to_end(&mut data).map_err(unreadable)?;
    if data.len() as u64 > limit {
        Err(Unusable::TooLarge)
    } else if !is_pdf(&data) {
        Err(Unusable::NoPdf)
    } else {
        Ok(data)
    }
}

/// How storing one file went.
enum Stored {
    Blob(StoredBlob),
    Failed(FileFailure),
    Stop(ImportStop),
}

/// What is stored of a new statement besides its document.
fn new_statement(account_id: u64, name: &str, file: &NewFile) -> NewStatement {
    let mut info = file.known.clone().unwrap_or_default();
    if file.known.is_none() {
        let mut extras = BankExtras::builder();
        extras.text(keys::FILE_NAME, name).put(keys::CREATED_ON, file.date);
        info.extras = extras.build();
    }
    // Not marked as new: the user chose it.
    info.viewed = true;
    let file_name = file.known.as_ref().and_then(exported_name).unwrap_or_else(|| pdf_file_name(name));
    NewStatement { account_id, file_name, media_type: "application/pdf".into(), info }
}

impl App {
    /// Looks at the files `chosen` for `account_id`, one after the other.
    /// `progress` hears how many are done, and `cancelled` is asked before
    /// each one. `None` if it was cancelled, the database is locked or the
    /// account doesn't exist.
    pub async fn review_statement_files(
        &self,
        account_id: u64,
        chosen: Vec<ChosenFile>,
        progress: impl Fn(usize),
        cancelled: impl Fn() -> bool,
    ) -> Option<Review> {
        let account_name = self.with_database(|db| db.account(account_id).map(|account| account.name.clone()))??;
        let mut files = Vec::with_capacity(chosen.len());
        let (mut seen, mut total) = (HashSet::new(), 0u64);
        for (done, ChosenFile { path, name }) in chosen.into_iter().take(MAX_FILES).enumerate() {
            progress(done);
            if cancelled() {
                return None;
            }
            let read = match path.clone() {
                Some(path) => {
                    let read = move || read_pdf(&path).map(|data| (content_hash(&data), data.len() as u64));
                    worker::run("statement-review", read).await.unwrap_or(Err(Unusable::Unreadable))
                }
                None => Err(Unusable::Unreadable),
            };
            let found = match (read, path) {
                (Ok((content_hash, len)), Some(path)) => {
                    if self.with_database(|db| db.find_statement(account_id, &content_hash).is_some())? {
                        Found::Stored
                    } else if seen.contains(&content_hash) {
                        Found::Twice
                    } else if total + len > MAX_TOTAL_LEN {
                        Found::Unusable(Unusable::TooMuch)
                    } else {
                        total += len;
                        seen.insert(content_hash);
                        Found::New(NewFile { path, content_hash, known: recognise(&name), date: None })
                    }
                }
                (Ok(_), None) => Found::Unusable(Unusable::Unreadable),
                (Err(unusable), _) => Found::Unusable(unusable),
            };
            files.push(ReviewedFile { name: displayable_file_name(&name), found });
        }
        Some(Review { account_id, account_name, files })
    }

    /// Imports the new files of `review` (see the module's documentation).
    /// `progress` hears how many are done, and `cancelled` is asked before
    /// each one: cancelled, nothing is imported.
    pub async fn import_statement_files(
        &self,
        review: &Review,
        progress: impl Fn(usize),
        cancelled: impl Fn() -> bool,
    ) -> Result<Imported, ImportStop> {
        // Quitting waits: what is written must be imported or removed.
        let _keep_alive = self.host().keep_alive();
        let mut written = Vec::new();
        let result = self.store_and_import(review, progress, cancelled, &mut written).await;
        let unused = match &result {
            // Those a fetch from the bank brought meanwhile.
            Ok((_, unused)) => unused.clone(),
            Err(_) => written,
        };
        self.remove_unused(unused).await;
        result.map(|(imported, _)| imported)
    }

    /// [`Self::import_statement_files`]; every document written is noted in
    /// `written`, and those that weren't needed are returned.
    async fn store_and_import(
        &self,
        review: &Review,
        progress: impl Fn(usize),
        cancelled: impl Fn() -> bool,
        written: &mut Vec<BlobId>,
    ) -> Result<(Imported, Vec<BlobId>), ImportStop> {
        let mut imported = Imported { added: 0, undo: None, failed: Vec::new() };
        let mut statements = Vec::new();
        let new = review.files.iter().filter_map(|file| match &file.found {
            Found::New(new) => Some((&file.name, new)),
            _ => None,
        });
        for (done, (name, file)) in new.enumerate() {
            progress(done);
            if cancelled() {
                return Err(ImportStop::Cancelled);
            }
            match self.with_database(|db| db.account(review.account_id).is_some()) {
                None => return Err(ImportStop::Locked),
                Some(false) => return Err(ImportStop::NoAccount),
                Some(true) => {}
            }
            let (store, path, reviewed) = (self.dirs().attachment_store(), file.path.clone(), file.content_hash);
            let stored = worker::run("statement-import", move || {
                let data = match read_pdf(&path) {
                    Ok(data) => data,
                    Err(Unusable::Unreadable) => return Stored::Failed(FileFailure::Unreadable),
                    Err(_) => return Stored::Failed(FileFailure::Changed),
                };
                if content_hash(&data) != reviewed {
                    return Stored::Failed(FileFailure::Changed);
                }
                match store.write(&data) {
                    Ok(blob) => Stored::Blob(blob),
                    Err(error) => {
                        log::error!("Could not store an imported statement: {error}");
                        let full = matches!(&error, BlobError::Io(e) if crate::application::is_disk_full(e));
                        Stored::Stop(if full { ImportStop::DiskFull } else { ImportStop::NotStored })
                    }
                }
            });
            match stored.await {
                Ok(Stored::Blob(blob)) => {
                    written.push(blob.id);
                    statements.push((new_statement(review.account_id, name, file), blob));
                }
                Ok(Stored::Failed(failure)) => imported.failed.push((name.clone(), failure)),
                Ok(Stored::Stop(stop)) => return Err(stop),
                Err(_) => return Err(ImportStop::NotStored),
            }
        }
        // The user may have cancelled while the last one was stored.
        if cancelled() {
            return Err(ImportStop::Cancelled);
        }
        if statements.is_empty() {
            return Ok((imported, Vec::new()));
        }
        let added = self.with_backup(BackupReason::BeforeImport, |app| {
            app.mutate_with_undo(Change::Sidebar, |db| add_statements(db, review.account_id, statements))
        });
        let ((added, unused), undo) = match added {
            None => return Err(ImportStop::Locked),
            Some(Err(stop)) => return Err(stop),
            Some(Ok(added)) => added,
        };
        if added == 0 {
            self.forget_undo(undo);
        } else {
            imported.undo = Some(undo);
        }
        imported.added = added;
        log::info!("Imported {added} statements, {} files failed", imported.failed.len());
        Ok((imported, unused))
    }

    /// Removes documents that no statement refers to.
    async fn remove_unused(&self, blobs: Vec<BlobId>) {
        if blobs.is_empty() {
            return;
        }
        let store = self.dirs().attachment_store();
        let removed = worker::run("statement-import", move || {
            for blob in blobs {
                if let Err(error) = store.remove(blob) {
                    // Collected later (see `BlobStore::collect_garbage`).
                    log::warn!("Could not remove an unused statement file: {error}");
                }
            }
        });
        if removed.await.is_err() {
            log::warn!("Could not remove unused statement files");
        }
    }
}

/// Adds `statements` to the account, each with a file name of its own;
/// returns how many, and the documents of those it has meanwhile.
fn add_statements(
    db: &mut kontofux_core::Database,
    account_id: u64,
    statements: Vec<(NewStatement, StoredBlob)>,
) -> Result<(usize, Vec<BlobId>), ImportStop> {
    let mut taken: HashSet<String> =
        db.statements_of(account_id).into_iter().map(|stored| stored.file_name.clone()).collect();
    let now = Timestamp::now();
    let (mut added, mut unused) = (0, Vec::new());
    for (mut statement, blob) in statements {
        statement.file_name = unique_file_name(&statement.file_name, |name| taken.contains(name));
        let (file_name, blob_id) = (statement.file_name.clone(), blob.id);
        match db.add_statement(statement, blob, now) {
            Ok(_) => {
                taken.insert(file_name);
                added += 1;
            }
            Err(AttachmentError::Duplicate(_)) => unused.push(blob_id),
            Err(AttachmentError::UnknownAccount(_)) => return Err(ImportStop::NoAccount),
        }
    }
    Ok((added, unused))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_file(name: &str) -> ReviewedFile {
        let new = NewFile { path: PathBuf::new(), content_hash: [0; 32], known: recognise(name), date: None };
        ReviewedFile { name: name.into(), found: Found::New(new) }
    }

    fn review(files: Vec<ReviewedFile>) -> Review {
        Review { account_id: 1, account_name: "{files}".into(), files }
    }

    fn texts(review: &Review) -> Vec<String> {
        review.rows().into_iter().map(|row| row.text).collect()
    }

    #[test]
    fn the_list_says_what_each_file_was_recognised_as() {
        let review = review(vec![
            new_file("statement-2026-005_from-2026-05-01_to-2026-05-31.pdf"),
            new_file("statement-2026-005.pdf"),
            new_file("statement-2026-05-31_from-2026-05-01.pdf"),
            new_file("statement-received-2026-06-02.pdf"),
            new_file("2026_005.pdf"),
        ]);
        assert_eq!(
            texts(&review),
            [
                "Statement 5/2026 · 2026-05-01 – 2026-05-31",
                "Statement 5/2026",
                "Statement 2026-05-01 – 2026-05-31",
                "Statement of 2026-06-02",
                "No date known",
            ]
        );
        let takes_date: Vec<bool> = review.rows().iter().map(|row| row.takes_date).collect();
        assert_eq!(takes_date, [false, false, false, false, true]);
    }

    #[test]
    fn a_date_is_entered_only_for_a_new_file_of_an_unknown_name() {
        let day = Date::new(2026, 5, 31);
        let stored = ReviewedFile { name: "b.pdf".into(), found: Found::Stored };
        let mut review = review(vec![new_file("a.pdf"), new_file("statement-2026-005.pdf"), stored]);
        for index in 0..5 {
            review.set_date(index, day);
        }
        assert_eq!([0, 1, 2, 3].map(|index| review.date(index)), [day, None, None, None]);
        assert_eq!(texts(&review)[..2], ["Statement of 2026-05-31", "Statement 5/2026"]);
        review.set_date(0, None);
        assert_eq!(texts(&review)[0], "No date known");
    }

    #[test]
    fn the_summary_counts_new_stored_and_unusable_files() {
        let other = |found| ReviewedFile { name: "x.pdf".into(), found };
        let mut files = vec![new_file("a.pdf")];
        assert_eq!(review(files.clone()).summary(), "Into “{files}”: 1 new statement");
        files.extend(
            [
                Found::Stored,
                Found::Twice,
                Found::Unusable(Unusable::NoPdf),
                Found::Unusable(Unusable::TooLarge),
                Found::Unusable(Unusable::Unreadable),
            ]
            .map(other),
        );
        let several = review(files);
        assert_eq!(several.summary(), "Into “{files}”: 1 new statement · 2 already there · 3 not usable");
        assert_eq!(several.count(), 1);
        assert_eq!(review(vec![other(Found::Stored)]).summary(), "Into “{files}”: 1 already there");
    }

    #[test]
    fn a_screen_reader_says_dates_in_words() {
        let day = Date::new(2026, 4, 3).unwrap();
        let text = format!("Statement of {}", format_date(day));
        let row = ReviewRow { index: 0, title: "a.pdf".into(), text, is_imported: true, takes_date: true };
        assert_eq!(row.accessible(), "a.pdf, Statement of 3 April 2026");
    }

    #[test]
    fn each_reason_not_to_import_says_something_of_its_own() {
        let found = [
            Found::Stored,
            Found::Twice,
            Found::Unusable(Unusable::NoPdf),
            Found::Unusable(Unusable::TooLarge),
            Found::Unusable(Unusable::TooMuch),
            Found::Unusable(Unusable::Unreadable),
        ];
        let texts: HashSet<String> = found.iter().map(found_text).collect();
        assert_eq!(texts.len(), found.len());
        assert_eq!(MAX_DOCUMENT_LEN, 16 << 20, "as the text says");
    }

    #[test]
    fn a_statement_s_date_is_not_in_the_future() {
        let (rules, today) = (date_rules(), Date::new(2026, 6, 2).unwrap());
        let check = |text| rules.check(crate::date_row::Entered::read(text), today);
        assert_eq!(check(""), Ok(None));
        assert_eq!(check("2026-06-02"), Ok(Some(today)));
        assert!(check("2026-06-03").is_err() && check("06/02").is_err());
    }

    #[test]
    fn what_failed_is_named() {
        let mut imported = Imported { added: 2, undo: None, failed: Vec::new() };
        assert_eq!((imported.summary().as_str(), imported.failures()), ("2 statements imported", None));
        imported.failed =
            vec![("{reason}.pdf".into(), FileFailure::Changed), ("b.pdf".into(), FileFailure::Unreadable)];
        let (_, text) = imported.failures().unwrap();
        assert_eq!(
            text,
            "2 statements imported. These could not be imported:\n• {reason}.pdf: the file changed meanwhile\n\
             • b.pdf: the file could not be read"
        );
    }

    #[test]
    fn too_many_files_are_refused_at_once() {
        assert_eq!(too_many_text(MAX_FILES), None);
        assert!(too_many_text(MAX_FILES + 1).unwrap().contains("4096"));
    }
}
