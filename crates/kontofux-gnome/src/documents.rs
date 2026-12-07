/* documents.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Decrypted copies of attachments for viewing in another app (the default
// PDF viewer, through `gtk::FileLauncher` / the OpenURI portal). They live
// in a private (0700) directory below `$XDG_RUNTIME_DIR` — memory-backed,
// never on disk — as 0600 files with unguessable names. They can't be
// removed right after launching: the viewer opens the file asynchronously.
// So each copy is removed `COPY_LIFETIME` after it was written (by then the
// viewer has the document), and whatever is left when Kontofux quits (and,
// should it have crashed, when it starts next).

use std::ffi::{CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::paths::{check_private, ensure_private_dir};

/// How long a decrypted copy stays after it was written: long enough for a
/// viewer to start (even a sandboxed one, through the document portal) and
/// load it, short enough that statements don't linger in plaintext while
/// Kontofux keeps running.
pub(crate) const COPY_LIFETIME: Duration = Duration::from_secs(120);

/// `name` reduced to a harmless file name: letters, digits, `-`, `_`, `.`,
/// no leading dot, at most 80 characters.
pub(crate) fn safe_file_name(name: &str) -> String {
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

/// Writes `data` to a new private file in `dir` named after `name`.
pub(crate) fn write_private_copy(dir: &Path, name: &str, data: &[u8]) -> io::Result<PathBuf> {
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

/// Opens `dir` for removing files in it: only if it (not a symlink's
/// target) is a private directory of this user, checked on the opened
/// directory. `None` (logged) otherwise; a missing directory is fine.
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
pub(crate) fn remove_copy(dir: &Path, path: &Path) {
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
pub(crate) fn remove_copies(dir: &Path) {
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

#[cfg(test)]
mod tests {
    use std::fs::DirBuilder;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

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

        let path = write_private_copy(&dir, "statement-2026-005.pdf", b"%PDF").unwrap();

        assert!(path.starts_with(&dir));
        assert!(path.to_string_lossy().ends_with("-statement-2026-005.pdf"));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::read(&path).unwrap(), b"%PDF");
        let second = write_private_copy(&dir, "statement-2026-005.pdf", b"%PDF").unwrap();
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
        assert!(write_private_copy(&shared, "a.pdf", b"x").is_err());

        let link = base.0.join("link");
        std::os::unix::fs::symlink(&shared, &link).unwrap();
        assert!(write_private_copy(&link, "a.pdf", b"x").is_err());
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
        write_private_copy(&dir, "a.pdf", b"%PDF").unwrap();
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
        let first = write_private_copy(&dir, "a.pdf", b"%PDF").unwrap();
        let second = write_private_copy(&dir, "b.pdf", b"%PDF").unwrap();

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
        let copy = write_private_copy(&dir, "a.pdf", b"%PDF").unwrap();
        let target = base.0.join("precious");
        fs::write(&target, b"keep").unwrap();
        fs::remove_file(&copy).unwrap();
        std::os::unix::fs::symlink(&target, &copy).unwrap();

        remove_copy(&dir, &copy);

        assert!(fs::symlink_metadata(&copy).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"keep");
    }

    #[test]
    fn file_names_are_made_harmless() {
        assert_eq!(safe_file_name("statement-2026-005.pdf"), "statement-2026-005.pdf");
        assert_eq!(safe_file_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(safe_file_name(".hidden"), "hidden");
        assert_eq!(safe_file_name(""), "document");
        assert_eq!(safe_file_name("a/b\\c d"), "a_b_c_d");
        assert_eq!(safe_file_name(&"x".repeat(200)).len(), 80);
    }
}
