/* fs_atomic.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Shared atomic-write file I/O used by both `database` (the encrypted
// database) and `settings` (plain-text preferences): both live in the same
// app-data directory and need the same crash-safety and permission
// handling, just with different payload bytes.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::time::SystemTime;

/// Writes `bytes` to `path` without ever leaving a partially-written or
/// missing file behind, even if the process crashes or loses power midway.
///
/// This writes to a uniquely named temporary file in the same directory (so
/// the final rename stays on one filesystem and concurrent writers never
/// share a temp file), fsyncs its contents, atomically renames it over
/// `path`, and fsyncs the containing directory so the rename itself survives
/// a crash (on Unix; Windows has no directory fsync, see `sync_dir`).
/// Creates `path`'s directory first if needed (see [`ensure_parent_dir`]).
///
/// An error from that last directory fsync is returned although the file is
/// already in place: the write may not survive a crash. A crash before the
/// rename leaves the temp file behind (see [`remove_stale_temp_files`]).
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_via_temp_file(path, bytes, |tmp_path, path| fs::rename(tmp_path, path))
}

/// Like [`write_atomically`], but fails with [`io::ErrorKind::AlreadyExists`]
/// instead of replacing an existing file at `path` — atomically, with no
/// window between checking and creating.
pub(crate) fn write_new_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_via_temp_file(path, bytes, publish_without_replacing)
}

/// The directory `path` is in, created owner-only (0700) if it doesn't
/// exist yet: it holds nothing but the user's own data, and restrictive
/// permissions keep other local users from even listing it. Missing
/// ancestors get default permissions; an existing directory is left as it
/// is (it may not be ours to change). A path without a directory part is
/// refused rather than resolved against the working directory.
pub(crate) fn ensure_parent_dir(path: &Path) -> io::Result<&Path> {
    let dir = parent_of(path)?;
    create_owner_only_dir(dir)?;
    Ok(dir)
}

/// Deletes leftover temp files of interrupted writes to `path` (the
/// `.<file name>.tmp-*` files [`write_atomically`] creates next to it):
/// regular files only (a symlink or directory of that name is left alone,
/// never followed), and with `modified_before`, only those last modified
/// before it. Returns how many were removed.
///
/// Each leftover is a complete copy of an older version of the file, so it
/// must not linger. Only call this when no write to `path` can be in flight.
pub(crate) fn remove_stale_temp_files(path: &Path, modified_before: Option<SystemTime>) -> io::Result<usize> {
    let dir = parent_of(path)?;
    let prefix = format!(".{}.tmp-", file_name_of(path)?);
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        if !entry.file_name().to_str().is_some_and(|name| name.starts_with(&prefix)) {
            continue;
        }
        // Not following symlinks: the entry's own type and times.
        let metadata = entry.metadata()?;
        if !metadata.file_type().is_file() {
            continue;
        }
        if let Some(cutoff) = modified_before {
            // An unknown modification time counts as recent.
            if metadata.modified().map_or(true, |modified| modified >= cutoff) {
                continue;
            }
        }
        match fs::remove_file(entry.path()) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(removed)
}

/// Deletes `path` if it exists, and fsyncs its directory before returning
/// (also when it was already gone: an earlier deletion may not be durable
/// yet). A write published afterwards can then never reach the disk while
/// the deletion doesn't, e.g. a new database file without the deletion of a
/// backup that still opens with the old password.
pub(crate) fn remove_durably(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => sync_dir(parent_of(path)?),
    }
}

fn parent_of(path: &Path) -> io::Result<&Path> {
    path.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no directory part"))
}

fn file_name_of(path: &Path) -> io::Result<&str> {
    path.file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the path has no UTF-8 file name"))
}

fn write_via_temp_file(
    path: &Path,
    bytes: &[u8],
    publish: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let file_name = file_name_of(path)?;
    let dir = ensure_parent_dir(path)?;

    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let tmp_path = dir.join(format!(".{file_name}.tmp-{}-{suffix}", std::process::id()));

    let written = (|| -> io::Result<()> {
        let mut tmp_file = create_owner_only_file(&tmp_path)?;
        tmp_file.write_all(bytes)?;
        tmp_file.sync_all()?;
        drop(tmp_file);
        publish(&tmp_path, path)
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    sync_dir(dir)
}

/// Makes the rename durable. Filesystems that can't fsync a directory say
/// so with `EINVAL`; that is not an error.
#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    match File::open(dir).and_then(|dir_file| dir_file.sync_all()) {
        Err(e) if matches!(e.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported) => Ok(()),
        result => result,
    }
}

/// Nothing to do, and nothing that could be done with `std`: Windows has no
/// directory fsync (a directory opens only with `FILE_FLAG_BACKUP_SEMANTICS`,
/// and `File::open` without it fails with "access denied"). NTFS journals
/// its metadata, so a rename survives a crash as a whole or not at all: the
/// file is never torn, but a rename just before a power loss may be undone,
/// leaving the previous complete version. Making it durable at once needs
/// `MoveFileExW` with `MOVEFILE_WRITE_THROUGH` instead of `fs::rename`
/// (docs/architecture.md, "Portability").
#[cfg(not(unix))]
pub(crate) fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// Renames `from` (a file or a directory) to `to` unless `to` exists
/// (also as a symlink), failing with [`io::ErrorKind::AlreadyExists`]
/// then; atomically where the kernel offers it, else checked just before
/// (for directories only Kontofux writes to, under the database's lock).
/// Neither name is followed if it is a symlink. Not durable on its own:
/// the caller syncs the directories.
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    match rename_no_replace(from, to) {
        Ok(()) => return Ok(()),
        Err(e) if !is_unsupported(&e) => return Err(e),
        Err(_) => {}
    }
    match fs::symlink_metadata(to) {
        Ok(_) => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::rename(from, to),
        Err(e) => Err(e),
    }
}

/// Creates the directory `dir` owner-only (0700); its parent must exist.
/// An existing directory is used as it is; anything else of that name (a
/// file, a symlink, also one to a directory) fails with
/// [`io::ErrorKind::AlreadyExists`].
pub(crate) fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(dir) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(dir)?.file_type().is_dir() {
                Ok(())
            } else {
                Err(e)
            }
        }
        result => result,
    }
}

/// Moves `tmp_path` to `path` unless `path` exists: `renameat2` with
/// `RENAME_NOREPLACE` where the kernel and filesystem support it, else a
/// hard link (which never replaces either) and removal of the temp name.
fn publish_without_replacing(tmp_path: &Path, path: &Path) -> io::Result<()> {
    match rename_no_replace(tmp_path, path) {
        Ok(()) => return Ok(()),
        Err(e) if !is_unsupported(&e) => return Err(e),
        Err(_) => {}
    }
    fs::hard_link(tmp_path, path)?;
    // Published; a temp name that can't be removed is only a leftover.
    let _ = fs::remove_file(tmp_path);
    Ok(())
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)] // the crate's only unsafe code (lib.rs)
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = |path: &Path| {
        CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    };
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: both paths are valid NUL-terminated strings that outlive the
    // call; AT_FDCWD resolves them like `rename` does. The raw syscall (not
    // glibc's wrapper) also works with older C libraries.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn rename_no_replace(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// Whether `renameat2(RENAME_NOREPLACE)` failed only because the kernel,
/// the filesystem or a seccomp filter doesn't offer it.
fn is_unsupported(error: &io::Error) -> bool {
    #[cfg(target_os = "linux")]
    if let Some(code) = error.raw_os_error() {
        return matches!(code, libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP | libc::EPERM);
    }
    error.kind() == io::ErrorKind::Unsupported
}

/// Opens `path` for reading and writing without truncating it, creating it
/// owner-only (0600) if it doesn't exist (an existing file keeps its
/// permissions). For files that are opened, never replaced, such as the
/// database's lock file.
pub(crate) fn open_owner_only(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

#[cfg(unix)]
fn create_owner_only_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}

#[cfg(not(unix))]
fn create_owner_only_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Creates `dir` with mode 0700 (no window with wider permissions) unless
/// it exists; its missing ancestors with default permissions.
#[cfg(unix)]
fn create_owner_only_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    if dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
        result => result,
    }
}

#[cfg(not(unix))]
fn create_owner_only_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;

    fn leftover_temp_files(dir: &TempDir) -> Vec<String> {
        fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp-"))
            .collect()
    }

    #[test]
    fn write_atomically_replaces_existing_content_and_leaves_no_temp_file() {
        let dir = TempDir::new("atomic-replace");
        let path = dir.join("file");

        write_atomically(&path, b"first").unwrap();
        write_atomically(&path, b"second").unwrap();

        assert_eq!(fs::read(&path).unwrap(), b"second");
        assert!(leftover_temp_files(&dir).is_empty());
    }

    #[test]
    fn concurrent_writers_never_collide_on_the_temp_file() {
        let dir = TempDir::new("atomic-concurrent");
        let path = dir.join("file");

        std::thread::scope(|scope| {
            for i in 0..8u8 {
                let path = &path;
                scope.spawn(move || write_atomically(path, &[i; 64]).unwrap());
            }
        });

        let content = fs::read(&path).unwrap();
        assert_eq!(content.len(), 64);
        assert!(content.iter().all(|&b| b == content[0]), "one complete write wins");
        assert!(leftover_temp_files(&dir).is_empty());
    }

    #[test]
    fn write_new_atomically_never_overwrites() {
        let dir = TempDir::new("atomic-new");
        let path = dir.join("file");

        write_new_atomically(&path, b"original").unwrap();
        let error = write_new_atomically(&path, b"replacement").unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert!(leftover_temp_files(&dir).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_directory_keeps_its_permissions_and_a_new_one_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new("atomic-permissions");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        write_atomically(&dir.join("file"), b"x").unwrap();
        assert_eq!(fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777, 0o755);

        let nested = dir.join("a").join("b");
        write_new_atomically(&nested.join("file"), b"x").unwrap();
        assert_eq!(fs::metadata(&nested).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(nested.join("file")).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn a_path_without_a_directory_is_refused() {
        for path in ["file", ""] {
            let error = write_atomically(Path::new(path), b"x").unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{path:?}");
        }
        assert!(!Path::new("file").exists(), "nothing written to the working directory");
    }

    #[test]
    fn stale_temp_files_of_the_path_are_removed_and_nothing_else() {
        let dir = TempDir::new("atomic-stale");
        let path = dir.join("db.kfxdb");
        write_atomically(&path, b"current").unwrap();
        let stale = dir.join(".db.kfxdb.tmp-1-abcd");
        fs::write(&stale, b"old copy").unwrap();
        let unrelated = [".db.kfxdb.bak", ".other.kfxdb.tmp-1-abcd", "db.kfxdb.tmp-1-abcd", ".db.kfxdb.lock"];
        for name in unrelated {
            fs::write(dir.join(name), b"keep").unwrap();
        }
        fs::create_dir(dir.join(".db.kfxdb.tmp-2-dir")).unwrap();

        assert_eq!(remove_stale_temp_files(&path, None).unwrap(), 1);

        assert!(!stale.exists());
        assert_eq!(fs::read(&path).unwrap(), b"current");
        for name in unrelated {
            assert!(dir.join(name).exists(), "{name}");
        }
        assert!(dir.join(".db.kfxdb.tmp-2-dir").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn stale_temp_file_cleanup_never_follows_symlinks() {
        let dir = TempDir::new("atomic-stale-symlink");
        let target = dir.join("target");
        fs::write(&target, b"not ours to delete").unwrap();
        let link = dir.join(".db.kfxdb.tmp-1-link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert_eq!(remove_stale_temp_files(&dir.join("db.kfxdb"), None).unwrap(), 0);

        assert!(fs::symlink_metadata(&link).is_ok());
        assert_eq!(fs::read(&target).unwrap(), b"not ours to delete");
    }

    #[test]
    fn stale_temp_file_cleanup_can_spare_recent_files() {
        let dir = TempDir::new("atomic-stale-age");
        let path = dir.join("settings.xml");
        let old = dir.join(".settings.xml.tmp-1-old");
        let recent = dir.join(".settings.xml.tmp-2-new");
        fs::write(&old, b"old").unwrap();
        fs::write(&recent, b"new").unwrap();
        let now = SystemTime::now();
        let long_ago = now - std::time::Duration::from_secs(48 * 3600);
        File::options().write(true).open(&old).unwrap().set_modified(long_ago).unwrap();

        assert_eq!(remove_stale_temp_files(&path, Some(now - std::time::Duration::from_secs(3600))).unwrap(), 1);

        assert!(!old.exists());
        assert!(recent.exists());
    }
}
