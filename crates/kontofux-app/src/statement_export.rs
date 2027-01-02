/* statement_export.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Exporting electronic statements: decrypted copies of the statements the
// Statements tab shows, as PDF files in a folder the user chooses (the GNOME
// app's `statement_export` asks for it). Their names say what an import
// needs to know them again (`kontofux_banking_app::statement_names`).
//
// Nothing in the folder is ever replaced: a file that holds the same
// statement already counts as exported, any other one with its name makes
// the copy get a number (`kontofux_platform::documents::write_new_copy`).
// Each statement is decrypted and written by a worker of its own, one after
// the other, so an export can be cancelled between any two.

use std::io;
use std::path::{Path, PathBuf};

use kontofux_banking_app::statement_names::{exported_name, file_name, numbered_file_name, ACCOUNT_SEPARATOR};
use kontofux_core::extras::keys;
use kontofux_core::{displayable_file_name, Attachment, BlobError, BlobStore, Database, StatementInfo, Timestamp};
use kontofux_platform::documents::{safe_file_name, write_new_copy, Copied, NotCopied};

use crate::application::App;
use crate::i18n::{gettext, ngettext};
use crate::message::{Question, UserMessage};
use crate::payment_orders_view::count_u32;
use crate::statements_view::{received_on, statement_items, statement_title, Scope, StatementItem};
use crate::worker;

/// The most bytes of an account's name in a file name, and of a name that
/// isn't Kontofux's: together with the rest below the 255 bytes file
/// systems take.
const MAX_ACCOUNT_LEN: usize = 90;
const MAX_NAME_LEN: usize = 120;

/// The most files of one name in a folder.
const MAX_SAME_NAME: u64 = 10_000;

/// One statement to export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportItem {
    /// The attachment.
    pub id: u64,
    /// What messages call it.
    pub title: String,
    /// Its file's name, unless something else has it.
    pub file_name: String,
}

/// The statements of `scope`, as the tab lists them, newest first.
pub fn export_items(database: &Database, scope: &Scope) -> Vec<ExportItem> {
    statement_items(database, scope)
        .into_iter()
        .filter_map(|item| match item {
            StatementItem::Year(_) => None,
            StatementItem::Statement(row) => {
                let account = row.account.as_deref();
                let title = statement_title(Some(&row.info), row.received);
                Some(ExportItem {
                    id: row.id,
                    title: account.map_or(title.clone(), |account| format!("{title}, {account}")),
                    file_name: copy_name(&row.info, row.received, account),
                })
            }
        })
        .collect()
}

/// The name of a copy of the statement `attachment` for the user's own
/// folders.
pub fn name_of_copy(attachment: &Attachment) -> String {
    copy_name(&attachment.statement.clone().unwrap_or_default(), attachment.created_at, None)
}

/// A name that says all Kontofux knows of the statement; if it knows
/// nothing, the one its file came with. With the name of its `account` in
/// front, where the statements of several are exported together.
fn copy_name(info: &StatementInfo, received: Timestamp, account: Option<&str>) -> String {
    let own = exported_name(info)
        .or_else(|| info.extras.text(keys::FILE_NAME).map(pdf_file_name))
        .unwrap_or_else(|| file_name(info, received_on(received)));
    match account {
        Some(account) => [shortened(&safe_file_name(account), MAX_ACCOUNT_LEN), ACCOUNT_SEPARATOR, &own].concat(),
        None => own,
    }
}

/// `name`, of any origin, as the harmless name of a PDF file.
pub(crate) fn pdf_file_name(name: &str) -> String {
    let stem = match name.char_indices().rev().nth(3) {
        Some((at, _)) if name[at..].eq_ignore_ascii_case(".pdf") => &name[..at],
        _ => name,
    };
    format!("{}.pdf", shortened(&safe_file_name(stem), MAX_NAME_LEN))
}

/// The beginning of `text`, at most `max` bytes.
fn shortened(text: &str, max: usize) -> &str {
    let end = text.char_indices().map(|(at, c)| at + c.len_utf8()).take_while(|end| *end <= max).last();
    &text[..end.unwrap_or(0)]
}

/// What is said before the user chooses the folder for `count` statements.
pub fn export_question(count: usize) -> Question {
    Question {
        message: UserMessage::alert(
            ngettext("Export {n} Statement?", "Export {n} Statements?", count_u32(count))
                .replace("{n}", &count.to_string()),
            gettext(
                "The PDF files won’t be encrypted: anyone who can open the folder can read them. Files that are already there are never replaced.",
            ),
        ),
        cancel: gettext("_Cancel"),
        confirm: gettext("_Choose Folder…"),
        destructive: false,
    }
}

/// The title of the folder chooser.
pub fn export_folder_title() -> String {
    gettext("Export Statements")
}

/// What is said while the statements are exported.
pub fn exporting_text() -> String {
    gettext("Exporting Statements…")
}

/// Why one statement was not exported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFailure {
    /// Its encrypted file doesn't exist.
    Missing,
    /// Its encrypted file isn't what was stored.
    Damaged,
    /// Its encrypted file could not be read.
    Unreadable,
    /// It was deleted while the others were exported.
    Deleted,
    /// Its copy could not be written.
    NotWritten,
}

impl ExportFailure {
    fn text(self) -> String {
        match self {
            ExportFailure::Missing => gettext("its stored file is missing"),
            ExportFailure::Damaged => gettext("its stored file is damaged"),
            ExportFailure::Unreadable => gettext("its stored file could not be read"),
            ExportFailure::Deleted => gettext("it was deleted meanwhile"),
            ExportFailure::NotWritten => gettext("the file could not be written"),
        }
    }
}

/// Why an export ended before its last statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportStop {
    Cancelled,
    /// The folder doesn't exist (any more) or nothing can be written to it.
    Folder,
    /// The folder is the one Kontofux keeps its data in.
    DataFolder,
    /// The chosen folder is not one on this computer.
    NotLocal,
    DiskFull,
    /// The database was locked.
    Locked,
}

impl ExportStop {
    fn text(self) -> String {
        match self {
            ExportStop::Cancelled => gettext("The export was cancelled."),
            ExportStop::Folder => gettext("Kontofux can’t write to the folder."),
            ExportStop::DataFolder => gettext("Choose a folder outside the one Kontofux keeps its data in."),
            ExportStop::NotLocal => gettext("Kontofux can only export to a folder on this computer."),
            ExportStop::DiskFull => gettext("The disk is full."),
            ExportStop::Locked => gettext("Kontofux was locked."),
        }
    }
}

/// What an export brought.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Exported {
    /// The folder's name.
    pub folder: String,
    pub written: usize,
    /// The folder had these already.
    pub already_there: usize,
    /// What could not be exported, by title.
    pub failed: Vec<(String, ExportFailure)>,
    /// Why the export ended early, and how many statements it left out.
    pub stopped: Option<(ExportStop, usize)>,
    /// The names of files that may be incomplete and could not be removed.
    pub incomplete: Vec<String>,
}

impl Exported {
    /// An export that stopped before its first statement.
    pub fn nothing(stop: ExportStop, count: usize) -> Self {
        Exported { stopped: Some((stop, count)), ..Exported::default() }
    }

    /// How many statements the export was for.
    pub fn asked_for(&self) -> usize {
        self.written + self.already_there + self.failed.len() + self.stopped.map_or(0, |(_, left)| left)
    }

    /// Whether the folder has every statement now.
    pub fn is_complete(&self) -> bool {
        self.failed.is_empty() && self.stopped.is_none()
    }

    /// The heading of the message about an incomplete export.
    pub fn failure_heading(&self) -> String {
        gettext("Not All Statements Were Exported")
    }

    /// What a toast says of a complete export.
    pub fn summary(&self) -> String {
        let exported = ngettext("{n} statement exported", "{n} statements exported", count_u32(self.written))
            .replace("{n}", &self.written.to_string());
        if self.already_there == 0 {
            return exported;
        }
        // Translators: {exported} is e.g. "4 statements exported".
        ngettext(
            "{exported}, {n} was there already",
            "{exported}, {n} were there already",
            count_u32(self.already_there),
        )
        .replace("{n}", &self.already_there.to_string())
        .replace("{exported}", &exported)
    }

    /// What became of the statements, naming every one that failed.
    pub fn text(&self) -> String {
        let count = |text: String, n: usize| text.replace("{n}", &n.to_string());
        let mut lines = Vec::new();
        if self.written > 0 {
            // Translators: {folder} is a folder's name.
            let text = ngettext(
                "{n} statement was exported to “{folder}”.",
                "{n} statements were exported to “{folder}”.",
                count_u32(self.written),
            );
            lines.push(count(text, self.written).replace("{folder}", &self.folder));
        }
        if self.already_there > 0 {
            let text = ngettext(
                "“{folder}” already had {n} statement.",
                "“{folder}” already had {n} statements.",
                count_u32(self.already_there),
            );
            lines.push(count(text, self.already_there).replace("{folder}", &self.folder));
        }
        if let Some((stop, left)) = self.stopped {
            let text =
                ngettext("{n} statement was not exported.", "{n} statements were not exported.", count_u32(left));
            lines.push(format!("{} {}", stop.text(), count(text, left)));
        }
        let mut text = lines.join("\n");
        if !self.failed.is_empty() {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&gettext("These could not be exported:"));
            for (title, failure) in &self.failed {
                // Translators: one line of a list: a statement and why it
                // could not be exported.
                let line = gettext("{statement}: {reason}").replace("{reason}", &failure.text());
                text.push_str("\n• ");
                text.push_str(&line.replace("{statement}", title));
            }
        }
        if !self.incomplete.is_empty() {
            text.push_str("\n\n");
            text.push_str(&gettext("These files may be in the folder and incomplete. Delete them:"));
            for name in &self.incomplete {
                text.push_str("\n• ");
                text.push_str(name);
            }
        }
        text
    }
}

/// What became of one statement.
enum Copy {
    Written,
    AlreadyThere,
    Failed(ExportFailure),
    Stop(ExportStop),
}

/// What became of one statement, and the name of an incomplete file it left
/// in the folder.
struct CopyResult {
    copy: Copy,
    incomplete: Option<String>,
}

impl From<Copy> for CopyResult {
    fn from(copy: Copy) -> Self {
        CopyResult { copy, incomplete: None }
    }
}

/// Decrypts `attachment` and writes its copy into `folder`: does I/O and
/// decryption, for a worker.
fn export_one(store: &BlobStore, attachment: &Attachment, folder: &Path, name: &str) -> CopyResult {
    let data = match store.read(attachment) {
        Ok(data) => data,
        Err(error) => {
            log::warn!("Could not read a statement for its export: {error}");
            let failure = match error {
                BlobError::Missing => ExportFailure::Missing,
                BlobError::Corrupted => ExportFailure::Damaged,
                _ => ExportFailure::Unreadable,
            };
            return Copy::Failed(failure).into();
        }
    };
    for n in 1..=MAX_SAME_NAME {
        let name = numbered_file_name(name, n);
        match write_new_copy(folder, &name, &data) {
            Ok(Copied::Written) => return Copy::Written.into(),
            Ok(Copied::AlreadyThere) => return Copy::AlreadyThere.into(),
            Ok(Copied::NameTaken) => {}
            Err(NotCopied { error, left_behind }) => {
                log::warn!("Could not write an exported statement: {error}");
                let copy = match stop_of(&error) {
                    Some(stop) => Copy::Stop(stop),
                    None => Copy::Failed(ExportFailure::NotWritten),
                };
                return CopyResult { copy, incomplete: left_behind.then_some(name) };
            }
        }
    }
    Copy::Failed(ExportFailure::NotWritten).into()
}

/// Why nothing more can be written after `error`; `None` if it may be only
/// this file.
fn stop_of(error: &io::Error) -> Option<ExportStop> {
    use io::ErrorKind::{NotADirectory, NotFound, PermissionDenied, QuotaExceeded, ReadOnlyFilesystem, StorageFull};
    match error.kind() {
        StorageFull | QuotaExceeded => Some(ExportStop::DiskFull),
        NotFound | NotADirectory | PermissionDenied | ReadOnlyFilesystem => Some(ExportStop::Folder),
        _ => None,
    }
}

/// Whether `folder` is `data_folder` or below it, links resolved.
fn is_inside(folder: &Path, data_folder: &Path) -> bool {
    match (folder.canonicalize(), data_folder.canonicalize()) {
        (Ok(folder), Ok(data_folder)) => folder.starts_with(data_folder),
        // One that doesn't exist: writing to it says so.
        _ => false,
    }
}

impl App {
    /// Writes a decrypted copy of each of `items` to `folder` (see the
    /// module's documentation). `progress` hears how many are done, and
    /// `cancelled` is asked before each one. The statements stay marked as
    /// new: nobody read them.
    pub async fn export_statements(
        &self,
        items: Vec<ExportItem>,
        folder: PathBuf,
        progress: impl Fn(usize),
        cancelled: impl Fn() -> bool,
    ) -> Exported {
        let name = displayable_file_name(&folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy());
        let mut exported = Exported { folder: name, ..Exported::default() };
        // Quitting waits for the file being written.
        let _keep_alive = self.host().keep_alive();
        let data_folder = self.dirs().database_path().parent().map(Path::to_owned);
        let target = folder.clone();
        let inside = worker::run("statement-export", move || {
            data_folder.is_some_and(|data_folder| is_inside(&target, &data_folder))
        });
        if inside.await != Ok(false) {
            return Exported::nothing(ExportStop::DataFolder, items.len());
        }
        let count = items.len();
        for (done, item) in items.into_iter().enumerate() {
            progress(done);
            let stop = |stop| Some((stop, count - done));
            if cancelled() {
                exported.stopped = stop(ExportStop::Cancelled);
                break;
            }
            let Some(attachment) = self.with_database(|db| db.attachment(item.id).cloned()) else {
                exported.stopped = stop(ExportStop::Locked);
                break;
            };
            let Some(attachment) = attachment else {
                exported.failed.push((item.title, ExportFailure::Deleted));
                continue;
            };
            let (store, folder) = (self.dirs().attachment_store(), folder.clone());
            let copy =
                worker::run("statement-export", move || export_one(&store, &attachment, &folder, &item.file_name));
            let CopyResult { copy, incomplete } =
                copy.await.unwrap_or_else(|_| Copy::Failed(ExportFailure::NotWritten).into());
            exported.incomplete.extend(incomplete);
            match copy {
                Copy::Written => exported.written += 1,
                Copy::AlreadyThere => exported.already_there += 1,
                Copy::Failed(failure) => exported.failed.push((item.title, failure)),
                Copy::Stop(reason) => {
                    exported.stopped = stop(reason);
                    break;
                }
            }
        }
        log::info!(
            "Exported {} statements, {} were there already, {} failed{}",
            exported.written,
            exported.already_there,
            exported.failed.len(),
            if exported.stopped.is_some() { ", stopped early" } else { "" }
        );
        exported
    }
}

#[cfg(test)]
mod tests {
    use kontofux_banking_app::statement_names::recognise;
    use kontofux_core::Date;

    use super::*;

    /// Noon UTC on 2 June 2026.
    const JUNE: Timestamp = Timestamp(1_780_401_600);

    fn with_file_name(name: &str) -> StatementInfo {
        let mut extras = kontofux_core::BankExtras::builder();
        extras.text(keys::FILE_NAME, name);
        StatementInfo { extras: extras.build(), ..StatementInfo::default() }
    }

    fn may() -> StatementInfo {
        StatementInfo {
            year: Some(2026),
            number: Some(5),
            period_start: Date::new(2026, 5, 1),
            period_end: Date::new(2026, 5, 31),
            ..StatementInfo::default()
        }
    }

    /// Whether a file of that name can only be one in the folder, on every
    /// file system: a safe name that isn't too long.
    fn assert_harmless(name: &str) {
        let stem = name.strip_suffix(".pdf").expect("a PDF file");
        assert!(name.len() <= 240, "{} bytes: {name}", name.len());
        assert!(!name.starts_with('.') && !stem.is_empty(), "{name}");
        // `safe_file_name` cuts at 80 characters: compared piece by piece.
        for piece in stem.chars().collect::<Vec<_>>().chunks(40) {
            let piece: String = "x".chars().chain(piece.iter().copied()).collect();
            assert_eq!(safe_file_name(&piece), piece, "{name}");
        }
    }

    #[test]
    fn a_copy_is_named_by_what_is_known_else_as_its_file_was() {
        assert_eq!(copy_name(&may(), JUNE, None), "statement-2026-005_from-2026-05-01_to-2026-05-31.pdf");
        assert_eq!(copy_name(&StatementInfo::default(), JUNE, None), "statement-received-2026-06-02.pdf");
        assert_eq!(copy_name(&with_file_name("Auszug März 2026.PDF"), JUNE, None), "Auszug_März_2026.pdf");
        let known = StatementInfo { extras: with_file_name("x.pdf").extras, ..may() };
        assert_eq!(copy_name(&known, JUNE, None), copy_name(&may(), JUNE, None), "what is known comes first");
        assert_eq!(
            copy_name(&may(), JUNE, Some("Girokonto (Müller & Söhne)")),
            "Girokonto__Müller___Söhne___statement-2026-005_from-2026-05-01_to-2026-05-31.pdf"
        );
    }

    #[test]
    fn hostile_names_become_harmless_and_what_is_known_survives() {
        let hostile = [
            "../../etc/passwd",
            "/",
            "",
            ".",
            "..",
            ".pdf",
            "a/b\\c:d*e?f\"g<h>i|j\0k\nl\u{202E}fdp.exe",
            "CON",
            "-rf",
            "{n}{folder}",
            &"x".repeat(5_000),
            &"ü".repeat(5_000),
            &"漢".repeat(5_000),
            // Letters of four bytes.
            &"𝕏".repeat(5_000),
        ];
        for name in hostile {
            for file in ["", ".pdf", ".PDF"] {
                assert_harmless(&copy_name(&with_file_name(&format!("{name}{file}")), JUNE, Some(name)));
                assert_harmless(&pdf_file_name(&format!("{name}{file}")));
            }
            let of_account = copy_name(&may(), JUNE, Some(name));
            assert_harmless(&of_account);
            assert_eq!(recognise(&of_account), Some(may()), "{of_account}");
        }
        assert_eq!(pdf_file_name("€df"), "_df.pdf");
        assert_eq!(pdf_file_name("a.pdf.pdf"), "a.pdf.pdf");
    }

    #[test]
    fn the_question_says_that_the_files_are_not_encrypted() {
        let question = export_question(34);
        assert_eq!(question.message.heading.as_deref(), Some("Export 34 Statements?"));
        assert!(question.message.body.contains("won’t be encrypted"));
        assert!(!question.destructive);
    }

    #[test]
    fn the_result_names_every_failure() {
        let mut exported = Exported { folder: "{n}".into(), written: 34, ..Exported::default() };
        assert!(exported.is_complete());
        assert_eq!(exported.text(), "34 statements were exported to “{n}”.");
        assert_eq!(exported.summary(), "34 statements exported");
        exported.already_there = 1;
        assert_eq!(exported.summary(), "34 statements exported, 1 was there already");
        exported.failed = vec![
            ("Statement 5/2026".into(), ExportFailure::Missing),
            ("Statement {reason}".into(), ExportFailure::Damaged),
        ];
        assert!(!exported.is_complete());
        assert_eq!(
            exported.text(),
            "34 statements were exported to “{n}”.\n“{n}” already had 1 statement.\n\nThese could not be exported:\n\
             • Statement 5/2026: its stored file is missing\n• Statement {reason}: its stored file is damaged"
        );
        assert_eq!(exported.asked_for(), 37);
        let mut stopped = Exported::nothing(ExportStop::Folder, 36);
        assert!(!stopped.is_complete());
        assert_eq!(stopped.asked_for(), 36);
        assert_eq!(stopped.text(), "Kontofux can’t write to the folder. 36 statements were not exported.");
        stopped.incomplete.push("statement-2026-005.pdf".into());
        assert!(stopped.text().ends_with(
            "were not exported.\n\nThese files may be in the folder and incomplete. Delete them:\n• statement-2026-005.pdf"
        ));
    }

    #[test]
    fn each_reason_says_something_of_its_own() {
        use ExportFailure::{Damaged, Deleted, Missing, NotWritten, Unreadable};
        use ExportStop::{Cancelled, DataFolder, DiskFull, Folder, Locked, NotLocal};
        let mut texts: Vec<String> =
            [Missing, Damaged, Unreadable, Deleted, NotWritten].into_iter().map(ExportFailure::text).collect();
        texts.extend([Cancelled, Folder, DataFolder, NotLocal, DiskFull, Locked].into_iter().map(ExportStop::text));
        let count = texts.len();
        texts.sort();
        texts.dedup();
        assert_eq!(texts.len(), count);
    }

    #[test]
    fn what_makes_the_folder_unusable_stops_the_export() {
        use io::ErrorKind::{InvalidFilename, NotFound, PermissionDenied, ReadOnlyFilesystem, StorageFull};
        let stop = |kind| stop_of(&io::Error::from(kind));
        assert_eq!(stop(StorageFull), Some(ExportStop::DiskFull));
        for kind in [NotFound, PermissionDenied, ReadOnlyFilesystem] {
            assert_eq!(stop(kind), Some(ExportStop::Folder), "{kind:?}");
        }
        assert_eq!(stop(InvalidFilename), None, "only this file");
    }
}
