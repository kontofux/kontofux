/* documents.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Decrypted copies of attachments for viewing in another app (the default
//! PDF viewer). They live in a private (0700) directory the app names
//! (`kontofux_app::paths::AppDirs::opened_documents_dir`, below the user's
//! memory-backed runtime directory), as 0600 files with unguessable names.
//! They can't be removed right after the viewer is launched: it opens the
//! file asynchronously. So each copy is removed [`COPY_LIFETIME`] after it
//! was written (by then the viewer has the document), and whatever is left
//! when Kontofux quits (and, should it have crashed, when it starts next).
//!
//! Linux only: the directory is created, checked (a real directory of this
//! user that nobody else can enter) and emptied without following symbolic
//! links. On any other system writing a copy fails ("unsupported"): no
//! document viewing rather than a readable copy, until a port chooses the
//! directory (macOS and Windows have no memory-backed one per user) and
//! says what it protects in its section of the threat model. Removing works
//! the same on every Unix system (macOS runs these tests too) and does
//! nothing elsewhere.
//!
//! Copies the user asks for go into a folder the user chooses
//! ([`write_new_copy`]), on every system: a file there is never replaced.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(unix)]
use std::ffi::CString;
use std::ffi::OsStr;
#[cfg(all(unix, any(target_os = "linux", test)))]
use std::fs::DirBuilder;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(all(unix, any(target_os = "linux", test)))]
use std::os::unix::fs::DirBuilderExt;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;

/// How long a decrypted copy stays after it was written: long enough for a
/// viewer to start (even a sandboxed one, through the document portal) and
/// load it, short enough that statements don't linger in plaintext while
/// Kontofux keeps running.
pub const COPY_LIFETIME: Duration = Duration::from_secs(120);

/// `name` reduced to a harmless file name: letters, digits, `-`, `_`, `.`,
/// no leading dot, at most 80 characters.
pub fn safe_file_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .take(80)
        .collect();
    let cleaned = cleaned.trim_start_matches('.');
    if cleaned.is_empty() {
        "document".to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// What became of a copy for a folder of the user ([`write_new_copy`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Copied {
    /// The new file holds it.
    Written,
    /// A file of that name holds exactly the same already.
    AlreadyThere,
    /// Something else has that name: nothing was written.
    NameTaken,
}

/// Why a copy could not be written.
#[derive(Debug)]
pub struct NotCopied {
    pub error: io::Error,
    /// Something of it may still be in the folder under its name: it could
    /// not be removed.
    pub left_behind: bool,
}

impl From<io::Error> for NotCopied {
    fn from(error: io::Error) -> Self {
        NotCopied { error, left_behind: false }
    }
}

/// Writes `data` to the new file `name` in `folder`, which the user chose,
/// readable by the user only (on Unix). Whatever has that name already, a
/// symbolic link too, is neither replaced nor followed: the system creates
/// the file only if nothing is there. A file that can't be written
/// completely is removed again.
///
/// The user may delete the original right afterwards: the copy counts (also
/// one that is there already) only once the file and its name are on the
/// disk, as far as the system can say, and the closed file reads as `data`.
pub fn write_new_copy(folder: &Path, name: &str, data: &[u8]) -> Result<Copied, NotCopied> {
    write_new_copy_with(folder, name, data, |file| {
        file.write_all(data)?;
        file.sync_all()
    })
}

/// [`write_new_copy`], with `write` filling the new file, for tests that
/// have it fail.
fn write_new_copy_with(
    folder: &Path,
    name: &str,
    data: &[u8],
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<Copied, NotCopied> {
    // Anything but a plain name could lead out of the folder.
    if Path::new(name).file_name() != Some(OsStr::new(name)) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a plain file name").into());
    }
    let path = folder.join(name);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = match options.open(&path) {
        Ok(file) => file,
        // Where a directory has the name, Windows only says that access is
        // denied.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists || fs::symlink_metadata(&path).is_ok() => {
            if !holds(&path, data) {
                return Ok(Copied::NameTaken);
            }
            // An earlier attempt may have failed to get it onto the disk.
            sync_copy(&path)?;
            sync_folder(folder)?;
            return Ok(Copied::AlreadyThere);
        }
        Err(e) => return Err(e.into()),
    };
    let written = write(&mut file);
    // Closed before anything else: some file systems (on a network) report
    // a failed write only now, which `File` can't tell, and some systems
    // don't remove an open file.
    drop(file);
    let written = written.and_then(|()| match holds(&path, data) {
        true => sync_folder(folder),
        false => Err(io::Error::other("the copy doesn't hold what was written")),
    });
    match written {
        Ok(()) => Ok(Copied::Written),
        Err(error) => {
            let removed = fs::remove_file(&path);
            if let Err(e) = &removed {
                log::warn!("Could not remove an incomplete copy of a document: {e}");
            }
            Err(NotCopied { error, left_behind: removed.is_err() })
        }
    }
}

/// Puts what was written to the file `path` earlier onto the disk.
#[cfg(unix)]
fn sync_copy(path: &Path) -> io::Result<()> {
    crate::files::open_regular_file(path)?.sync_all()
}

/// Windows syncs only a file opened for writing, which one that is only
/// compared never is.
#[cfg(not(unix))]
fn sync_copy(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Puts the names in `folder` onto the disk. A folder that can't be synced (a
/// file system without that, or one the user may write to but not read) is
/// no error.
#[cfg(unix)]
fn sync_folder(folder: &Path) -> io::Result<()> {
    use io::ErrorKind::{InvalidInput, PermissionDenied, Unsupported};
    match File::open(folder).and_then(|folder| folder.sync_all()) {
        Err(e) if matches!(e.kind(), InvalidInput | Unsupported | PermissionDenied) => Ok(()),
        synced => synced,
    }
}

/// `std` can't sync a folder on Windows; NTFS keeps a journal of names.
#[cfg(not(unix))]
fn sync_folder(_folder: &Path) -> io::Result<()> {
    Ok(())
}

/// Whether the regular file `path` (no symbolic link) holds exactly `data`.
fn holds(path: &Path, data: &[u8]) -> bool {
    let Ok(file) = crate::files::open_regular_file(path) else { return false };
    if !file.metadata().is_ok_and(|metadata| metadata.len() == data.len() as u64) {
        return false;
    }
    let mut there = Vec::with_capacity(data.len());
    file.take(data.len() as u64 + 1).read_to_end(&mut there).is_ok() && there == data
}

/// Writes `data` to a new private file in `dir` named after `name`,
/// creating `dir` (0700) if needed.
#[cfg(target_os = "linux")]
pub fn write_private_copy(dir: &Path, name: &str, data: &[u8]) -> io::Result<PathBuf> {
    write_copy(dir, name, data)
}

/// No private directory chosen for this system yet: viewing documents is
/// unavailable.
#[cfg(not(target_os = "linux"))]
pub fn write_private_copy(_dir: &Path, _name: &str, _data: &[u8]) -> io::Result<PathBuf> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "no private directory for opened documents on this system"))
}

/// [`write_private_copy`]'s Unix implementation.
#[cfg(all(unix, any(target_os = "linux", test)))]
fn write_copy(dir: &Path, name: &str, data: &[u8]) -> io::Result<PathBuf> {
    ensure_private_dir(dir)?;
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    let prefix: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let path = dir.join(format!("{prefix}-{}", safe_file_name(name)));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)?;
    let written = file.write_all(data).and_then(|()| file.sync_all());
    if let Err(e) = written {
        let _ = fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

/// Creates `dir` (0700) if needed, with any missing parents (0700 as
/// well), and checks that it is a real directory of this user that nobody
/// else can enter.
#[cfg(all(unix, any(target_os = "linux", test)))]
fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    if let Some(parent) = dir.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
    }
    match DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    check_private(&fs::symlink_metadata(dir)?)
}

/// Checks that `metadata` (taken without following a symlink) is of a
/// directory of this user that nobody else can enter.
#[cfg(unix)]
#[allow(unsafe_code)]
fn check_private(metadata: &fs::Metadata) -> io::Result<()> {
    // SAFETY: getuid has no preconditions and can't fail.
    let uid = unsafe { libc::getuid() };
    if !metadata.is_dir() || metadata.uid() != uid || metadata.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "not a private directory of this user"));
    }
    Ok(())
}

/// Opens `dir` for removing files in it: only if it (not a symlink's
/// target) is a private directory of this user, checked on the opened
/// directory. `None` (logged) otherwise; a missing directory is fine.
#[cfg(unix)]
fn open_private_dir(dir: &Path) -> Option<File> {
    let directory = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir)
    {
        Ok(directory) => directory,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
        Err(e) => {
            log::warn!("Not removing opened documents: {e}");
            return None;
        }
    };
    if let Err(e) = directory.metadata().and_then(|metadata| check_private(&metadata)) {
        log::warn!("Not removing opened documents: {e}");
        return None;
    }
    Some(directory)
}

/// Removes the copy at `path` (written by [`write_private_copy`] into
/// `dir`), the same way as [`remove_copies`]; best effort, a copy already
/// gone is fine.
#[cfg(unix)]
pub fn remove_copy(dir: &Path, path: &Path) {
    let (Some(name), Some(parent)) = (path.file_name(), path.parent()) else {
        return;
    };
    if parent != dir {
        log::warn!("Not removing a document outside the opened documents");
        return;
    }
    let Some(directory) = open_private_dir(dir) else {
        return;
    };
    match unlink_in(&directory, name) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("Could not remove an opened document: {e}"),
    }
}

/// Removes every file in `dir` (best effort; a missing directory is fine).
///
/// Nothing is removed unless `dir` itself (not a symlink's target) is a
/// private directory of this user, checked on the opened directory. The
/// files are unlinked relative to that open directory, so replacing `dir`
/// after the check can't redirect the removals to another directory.
#[cfg(unix)]
pub fn remove_copies(dir: &Path) {
    let Some(directory) = open_private_dir(dir) else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_file() || t.is_symlink()) {
            if let Err(e) = unlink_in(&directory, &entry.file_name()) {
                log::warn!("Could not remove an opened document: {e}");
            }
        }
    }
}

/// Removes the non-directory entry `name` of the open `directory` (a
/// symlink itself, never its target).
#[cfg(unix)]
#[allow(unsafe_code)]
fn unlink_in(directory: &File, name: &OsStr) -> io::Result<()> {
    let name = CString::new(name.as_bytes())?;
    // SAFETY: the descriptor belongs to `directory`, which is borrowed and
    // therefore open for the whole call; `name` is a NUL-terminated string
    // that outlives the call. Flags 0 never remove a directory.
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Nothing to remove: no copy is ever written on this system.
#[cfg(not(unix))]
pub fn remove_copy(_dir: &Path, _path: &Path) {}

/// Nothing to remove: no copy is ever written on this system.
#[cfg(not(unix))]
pub fn remove_copies(_dir: &Path) {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let mut random = [0u8; 8];
            getrandom::fill(&mut random).unwrap();
            let name: String = random.iter().map(|b| format!("{b:02x}")).collect();
            let path = std::env::temp_dir().join(format!("kontofux-documents-test-{name}"));
            DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn copies_are_private_and_removed_again() {
        let base = TempDir::new();
        let dir = base.0.join("documents");

        let path = write_copy(&dir, "statement-2026-005.pdf", b"%PDF").unwrap();

        assert!(path.starts_with(&dir));
        assert!(path.to_string_lossy().ends_with("-statement-2026-005.pdf"));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::read(&path).unwrap(), b"%PDF");
        let second = write_copy(&dir, "statement-2026-005.pdf", b"%PDF").unwrap();
        assert_ne!(path, second);

        remove_copies(&dir);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        remove_copies(&base.0.join("missing"));
    }

    #[test]
    fn shared_or_linked_directories_are_refused() {
        let base = TempDir::new();
        let shared = base.0.join("shared");
        DirBuilder::new().mode(0o755).create(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(write_copy(&shared, "a.pdf", b"x").is_err());

        let link = base.0.join("link");
        std::os::unix::fs::symlink(&shared, &link).unwrap();
        assert!(write_copy(&link, "a.pdf", b"x").is_err());
    }

    /// Regression: a `documents` directory replaced by a symlink (e.g. by a
    /// compromised bank helper) must not make the app delete the files the
    /// link points to.
    #[test]
    fn removing_copies_through_a_symlinked_directory_removes_nothing() {
        let base = TempDir::new();
        let target = base.0.join("user-data");
        DirBuilder::new().mode(0o700).create(&target).unwrap();
        fs::write(target.join("database.kfxdb"), b"precious").unwrap();
        let link = base.0.join("documents");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        remove_copies(&link);

        assert_eq!(fs::read(target.join("database.kfxdb")).unwrap(), b"precious");
    }

    #[test]
    fn removing_copies_from_a_shared_directory_removes_nothing() {
        let base = TempDir::new();
        let shared = base.0.join("documents");
        DirBuilder::new().mode(0o755).create(&shared).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(shared.join("other.pdf"), b"%PDF").unwrap();

        remove_copies(&shared);

        assert!(shared.join("other.pdf").exists());
    }

    #[test]
    fn removing_copies_unlinks_symlinks_but_not_their_targets() {
        let base = TempDir::new();
        let dir = base.0.join("documents");
        write_copy(&dir, "a.pdf", b"%PDF").unwrap();
        let outside = base.0.join("outside.txt");
        fs::write(&outside, b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
        DirBuilder::new().mode(0o700).create(dir.join("subdir")).unwrap();

        remove_copies(&dir);

        let left: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["subdir"]);
        assert_eq!(fs::read(&outside).unwrap(), b"keep");
    }

    #[test]
    fn a_single_copy_is_removed_and_nothing_else() {
        let base = TempDir::new();
        let dir = base.0.join("documents");
        let first = write_copy(&dir, "a.pdf", b"%PDF").unwrap();
        let second = write_copy(&dir, "b.pdf", b"%PDF").unwrap();

        remove_copy(&dir, &first);
        remove_copy(&dir, &first);

        assert!(!first.exists());
        assert!(second.exists());
        // Only files directly in the directory.
        let outside = base.0.join("outside.pdf");
        fs::write(&outside, b"keep").unwrap();
        remove_copy(&dir, &outside);
        assert!(outside.exists());
    }

    /// A copy whose name was replaced by a symlink: the link goes, its
    /// target stays.
    #[test]
    fn removing_a_copy_never_follows_a_symlink() {
        let base = TempDir::new();
        let dir = base.0.join("documents");
        let copy = write_copy(&dir, "a.pdf", b"%PDF").unwrap();
        let target = base.0.join("precious");
        fs::write(&target, b"keep").unwrap();
        fs::remove_file(&copy).unwrap();
        std::os::unix::fs::symlink(&target, &copy).unwrap();

        remove_copy(&dir, &copy);

        assert!(fs::symlink_metadata(&copy).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"keep");
    }
}

#[cfg(test)]
mod portable_tests {
    use super::*;

    #[test]
    fn file_names_are_made_harmless() {
        assert_eq!(safe_file_name("statement-2026-005.pdf"), "statement-2026-005.pdf");
        assert_eq!(safe_file_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(safe_file_name(".hidden"), "hidden");
        assert_eq!(safe_file_name(""), "document");
        assert_eq!(safe_file_name("a/b\\c d"), "a_b_c_d");
        assert_eq!(safe_file_name(&"x".repeat(200)).len(), 80);
    }

    /// An empty folder of the user's, removed again.
    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            let mut random = [0u8; 8];
            getrandom::fill(&mut random).unwrap();
            let folder = std::env::temp_dir().join(format!("kontofux-copies-test-{:016x}", u64::from_le_bytes(random)));
            fs::create_dir(&folder).unwrap();
            Self(folder)
        }

        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> =
                fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_copy_never_replaces_a_file() {
        let folder = Folder::new();
        assert_eq!(write_new_copy(&folder.0, "Überweisung.pdf", b"%PDF-1").unwrap(), Copied::Written);
        assert_eq!(fs::read(folder.0.join("Überweisung.pdf")).unwrap(), b"%PDF-1");

        assert_eq!(write_new_copy(&folder.0, "Überweisung.pdf", b"%PDF-1").unwrap(), Copied::AlreadyThere);
        for other in [&b"%PDF-2"[..], b"%PDF-", b"%PDF-1\n", b""] {
            assert_eq!(write_new_copy(&folder.0, "Überweisung.pdf", other).unwrap(), Copied::NameTaken);
        }
        fs::create_dir(folder.0.join("a.pdf")).unwrap();
        assert_eq!(write_new_copy(&folder.0, "a.pdf", b"").unwrap(), Copied::NameTaken);

        assert_eq!(fs::read(folder.0.join("Überweisung.pdf")).unwrap(), b"%PDF-1", "as it was");
        assert_eq!(folder.names(), ["a.pdf", "Überweisung.pdf"]);
    }

    #[test]
    fn a_name_that_leads_elsewhere_is_refused() {
        let folder = Folder::new();
        let inner = folder.0.join("inner");
        fs::create_dir(&inner).unwrap();
        let outside = folder.0.join("outside.pdf").to_string_lossy().into_owned();
        for name in ["../outside.pdf", outside.as_str(), "a/b.pdf", "..", ".", "", "a.pdf/"] {
            assert!(write_new_copy(&inner, name, b"%PDF-").is_err(), "{name:?}");
        }
        assert_eq!(folder.names(), ["inner"]);
        assert_eq!(fs::read_dir(&inner).unwrap().count(), 0);
    }

    #[test]
    fn a_copy_that_fails_halfway_leaves_nothing_and_a_missing_folder_is_not_made() {
        let folder = Folder::new();
        let failed = write_new_copy_with(&folder.0, "a.pdf", b"%PDF-1", |file| {
            file.write_all(b"%PDF")?;
            Err(io::Error::new(io::ErrorKind::StorageFull, "full"))
        });
        let failed = failed.unwrap_err();
        assert_eq!((failed.error.kind(), failed.left_behind), (io::ErrorKind::StorageFull, false));
        assert_eq!(folder.names(), Vec::<String>::new());

        let missing = folder.0.join("missing");
        assert_eq!(write_new_copy(&missing, "a.pdf", b"").unwrap_err().error.kind(), io::ErrorKind::NotFound);
        assert!(!missing.exists());
    }

    /// The account may be deleted right after the export: a copy counts only
    /// if it reads as what was to be written, whatever the writing said.
    #[test]
    fn a_copy_that_was_cut_off_without_an_error_is_no_copy() {
        let folder = Folder::new();
        let failed = write_new_copy_with(&folder.0, "a.pdf", b"%PDF-1", |file| file.write_all(b"%PDF"));
        assert!(!failed.unwrap_err().left_behind);
        assert_eq!(folder.names(), Vec::<String>::new());
    }

    /// One that can't be removed again is reported, for the user to delete.
    #[cfg(unix)]
    #[test]
    fn an_incomplete_copy_that_stays_is_reported() {
        let folder = Folder::new();
        let allow = |mode| fs::set_permissions(&folder.0, fs::Permissions::from_mode(mode)).unwrap();
        let failed = write_new_copy_with(&folder.0, "a.pdf", b"%PDF-1", |file| {
            file.write_all(b"%PDF")?;
            allow(0o500);
            Err(io::Error::other("pulled"))
        });
        // Root may write anywhere.
        let stayed = !folder.names().is_empty();
        allow(0o700);
        assert_eq!(failed.unwrap_err().left_behind, stayed);
    }

    /// What can't be synced for a reason of its own is no failed copy; a
    /// folder that is gone is one.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_can_t_be_read_still_takes_copies() {
        let folder = Folder::new();
        fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o300)).unwrap();
        let copied = [(); 2].map(|()| write_new_copy(&folder.0, "a.pdf", b"%PDF-1").map_err(|e| e.error.kind()));
        fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(copied, [Ok(Copied::Written), Ok(Copied::AlreadyThere)]);
        assert_eq!(sync_folder(&folder.0.join("gone")).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    /// A link with the copy's name is neither written through nor read, also
    /// one that leads nowhere.
    #[cfg(unix)]
    #[test]
    fn a_copy_never_follows_a_link_and_is_only_for_the_user() {
        let folder = Folder::new();
        let target = folder.0.join("target");
        fs::write(&target, b"%PDF-1").unwrap();
        std::os::unix::fs::symlink(&target, folder.0.join("link.pdf")).unwrap();
        std::os::unix::fs::symlink(folder.0.join("nowhere"), folder.0.join("dangling.pdf")).unwrap();

        assert_eq!(write_new_copy(&folder.0, "link.pdf", b"%PDF-1").unwrap(), Copied::NameTaken);
        assert_eq!(write_new_copy(&folder.0, "link.pdf", b"other").unwrap(), Copied::NameTaken);
        assert_eq!(write_new_copy(&folder.0, "dangling.pdf", b"other").unwrap(), Copied::NameTaken);

        assert_eq!(fs::read(&target).unwrap(), b"%PDF-1");
        assert_eq!(folder.names(), ["dangling.pdf", "link.pdf", "target"]);
        write_new_copy(&folder.0, "mine.pdf", b"%PDF-1").unwrap();
        assert_eq!(fs::metadata(folder.0.join("mine.pdf")).unwrap().permissions().mode() & 0o777, 0o600);
    }

    /// Fail closed where no private directory was chosen.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn without_a_private_directory_no_copy_is_written() {
        let dir = std::env::temp_dir().join("kontofux-documents-unavailable");

        let error = write_private_copy(&dir, "a.pdf", b"%PDF").unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(!dir.exists());
    }
}
