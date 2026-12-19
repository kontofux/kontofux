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
use std::path::{Path, PathBuf};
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

/// [`write_new_atomically`], with `modified` as the file's modification
/// time from the moment it appears (set on the temp file before it is
/// published).
pub(crate) fn write_new_atomically_dated(path: &Path, bytes: &[u8], modified: SystemTime) -> io::Result<()> {
    write_via_temp_file(path, bytes, |tmp_path, path| {
        set_modified_durably(tmp_path, modified)?;
        publish_without_replacing(tmp_path, path)
    })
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

/// [`write_atomically`] with `publish` moving the finished temp file to
/// `path` (e.g. `fs::rename`), for tests that make it fail.
pub(crate) fn write_via_temp_file(
    path: &Path,
    bytes: &[u8],
    publish: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let file_name = file_name_of(path)?;
    let dir = ensure_parent_dir(path)?;
    let tmp_path = temp_path(dir, file_name)?;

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

/// A unique temp file name for `file_name` in `dir`: `.<file name>.tmp-<pid>-<random>`.
fn temp_path(dir: &Path, file_name: &str) -> io::Result<PathBuf> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(dir.join(format!(".{file_name}.tmp-{}-{suffix}", std::process::id())))
}

/// How [`link_or_copy`] put the file in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Placed {
    /// A hard link: the same file under a second name, no bytes written.
    Linked,
    /// A copy (where the file system has no hard links, or `src` is on
    /// another one): a reflink where the file system offers one, else the
    /// bytes.
    Copied,
}

/// Puts the content of `src` at `dst`, which must not exist (also not as
/// a symlink; [`io::ErrorKind::AlreadyExists`] then): a hard link where
/// possible, else a copy whose modification time is `src`'s, so either way
/// `dst`'s modification time is the time of its content. Durable when it
/// returns (file and directory synced); creates `dst`'s directory
/// owner-only if needed. Safe for files that are only ever replaced by
/// rename, never edited in place, as Kontofux's are: a later replacement
/// of `src` leaves `dst` alone.
pub(crate) fn link_or_copy(src: &Path, dst: &Path) -> io::Result<Placed> {
    place_via_temp_file(src, dst, |src, tmp| fs::hard_link(src, tmp), publish_without_replacing)
}

/// [`link_or_copy`], but replacing `dst` if it exists (atomically, by
/// rename): for the rolling backup.
pub(crate) fn replace_with_link_or_copy(src: &Path, dst: &Path) -> io::Result<Placed> {
    place_via_temp_file(src, dst, |src, tmp| fs::hard_link(src, tmp), |tmp, dst| fs::rename(tmp, dst))
}

/// Links `src` to a temp name next to `dst` with `link` (any error: copies
/// instead), then moves it to `dst` with `publish`. `link` and `publish`
/// are parameters so tests can make them fail. A symlink at `src` is
/// copied, never linked: a hard link to it would be another symlink (on
/// Linux), not the file's content.
fn place_via_temp_file(
    src: &Path,
    dst: &Path,
    link: impl FnOnce(&Path, &Path) -> io::Result<()>,
    publish: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<Placed> {
    let file_name = file_name_of(dst)?;
    let dir = ensure_parent_dir(dst)?;
    let tmp_path = temp_path(dir, file_name)?;

    let placed = (|| -> io::Result<Placed> {
        let linked = !fs::symlink_metadata(src)?.file_type().is_symlink() && link(src, &tmp_path).is_ok();
        let placed = if linked {
            Placed::Linked
        } else {
            copy_to_new_file(src, &tmp_path)?;
            Placed::Copied
        };
        publish(&tmp_path, dst)?;
        Ok(placed)
    })();
    // Also after publishing: renaming a name onto another link of the same
    // file does nothing on Unix, leaving the temp name.
    match fs::remove_file(&tmp_path) {
        // Published: the temp name is only a leftover, removed under the
        // lock at the next unlock.
        Err(e) if e.kind() != io::ErrorKind::NotFound && placed.is_ok() => {
            log::warn!("Could not remove the temp name of a file just put in place: {e}");
        }
        _ => {}
    }
    let placed = placed?;
    sync_dir(dir)?;
    Ok(placed)
}

/// Copies `src` to `tmp_path` (which must not exist), owner-only, with
/// `src`'s modification time, synced. `fs::copy` uses the system's copy
/// call (`copy_file_range` on Linux, `fclonefileat`/`fcopyfile` on macOS),
/// which shares the blocks where the file system can (a reflink).
fn copy_to_new_file(src: &Path, tmp_path: &Path) -> io::Result<()> {
    let modified = fs::metadata(src)?.modified()?;
    // Created owner-only first, so it never exists with wider permissions.
    drop(create_owner_only_file(tmp_path)?);
    fs::copy(src, tmp_path)?;
    let file = OpenOptions::new().write(true).open(tmp_path)?;
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    file.set_modified(modified)?;
    file.sync_all()
}

/// Sets the modification time of the existing file at `path` to `time`,
/// synced (a directory fsync would not make another inode's times
/// durable, e.g. on btrfs). The content is not touched.
pub(crate) fn set_modified_durably(path: &Path, time: SystemTime) -> io::Result<()> {
    let file = open_to_set_times(path)?;
    file.set_modified(time)?;
    file.sync_all()
}

/// Opened read-only: the owner may set a file's times without write
/// permission (a document restored read-only still gets them).
#[cfg(unix)]
fn open_to_set_times(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// Opened for writing: setting times and flushing need write access.
#[cfg(not(unix))]
fn open_to_set_times(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).open(path)
}

/// Deletes leftover temp files in `dir` whose names `is_temp` accepts
/// (regular files only, never through a symlink). Only call this when no
/// write in `dir` can be in flight. Returns how many were removed.
pub(crate) fn remove_temp_files_in(dir: &Path, is_temp: impl Fn(&str) -> bool) -> io::Result<usize> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        if !entry.file_name().to_str().is_some_and(&is_temp) || !entry.file_type()?.is_file() {
            continue;
        }
        match fs::remove_file(entry.path()) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(removed)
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
    match rename_without_replacing(from, to) {
        Ok(()) => Ok(()),
        Err(e) if !is_unsupported(&e) => Err(e),
        Err(_) => rename_if_absent(from, to),
    }
}

/// Renames `from` to `to` if nothing (also no symlink) is at `to`, checked
/// just before: not atomic, so only for names only Kontofux writes, under
/// the database's lock (or unguessable ones).
fn rename_if_absent(from: &Path, to: &Path) -> io::Result<()> {
    refuse_if_present(fs::symlink_metadata(to))?;
    fs::rename(from, to)
}

/// Refuses (fails closed) unless `lookup`, a look at a name, found nothing
/// there: anything found is [`io::ErrorKind::AlreadyExists`]; an error
/// other than [`io::ErrorKind::NotFound`] (no access, a delete pending on
/// Windows) is returned as it is, as nothing proves the name free.
fn refuse_if_present<T>(lookup: io::Result<T>) -> io::Result<()> {
    match lookup {
        Ok(_) => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Creates the directory `dir` owner-only (0700); its parent must exist.
/// An existing directory is used as it is; anything else of that name (a
/// file, a symlink, also one to a directory) fails with
/// [`io::ErrorKind::AlreadyExists`].
pub(crate) fn create_private_dir(dir: &Path) -> io::Result<()> {
    match owner_only_dir_builder().create(dir) {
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

/// Writes `bytes` as the new file `name` in the owner-only directory `dir`
/// (created if missing; its parent must exist), atomically and durably
/// (temp file, fsync, a rename that never replaces, directory fsync):
/// never replacing anything at that name
/// ([`io::ErrorKind::AlreadyExists`]), and never through a symlink, neither
/// `dir` nor the file. `name` must be a plain file name. For files the app
/// takes in from elsewhere, e.g. an installed plugin bundle.
pub fn write_new_private_file(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let plain = !name.is_empty()
        && !name.starts_with('.')
        && Path::new(name).file_name() == Some(OsStr::new(name))
        && !name.contains(['/', '\\']);
    if !plain {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a plain file name"));
    }
    create_private_dir(dir)?;
    let path = dir.join(name);
    write_new_atomically(&path, bytes)?;
    Ok(path)
}

/// A builder of directories that are owner-only (0700) from the start.
#[cfg(unix)]
fn owner_only_dir_builder() -> fs::DirBuilder {
    use std::os::unix::fs::DirBuilderExt;

    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    builder
}

/// No mode bits off Unix (docs/architecture.md, "Portability").
#[cfg(not(unix))]
fn owner_only_dir_builder() -> fs::DirBuilder {
    fs::DirBuilder::new()
}

/// Moves `tmp_path` to `path` unless `path` exists, failing with
/// [`io::ErrorKind::AlreadyExists`] then. Atomically where the system
/// offers a rename that never replaces ([`rename_without_replacing`]), else by a
/// hard link (which never replaces either) and removal of the temp name;
/// where there are no hard links either (FAT, exFAT, some network and FUSE
/// file systems), by a rename checked just before ([`rename_if_absent`]:
/// every caller writes under the database's lock or an unguessable name).
fn publish_without_replacing(tmp_path: &Path, path: &Path) -> io::Result<()> {
    publish_without_replacing_with(tmp_path, path, rename_without_replacing, |tmp, path| fs::hard_link(tmp, path))
}

/// [`publish_without_replacing`] with the system's rename that never
/// replaces and its hard link as parameters, so tests can take them away.
fn publish_without_replacing_with(
    tmp_path: &Path,
    path: &Path,
    rename_no_replace: impl FnOnce(&Path, &Path) -> io::Result<()>,
    hard_link: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    match rename_no_replace(tmp_path, path) {
        Ok(()) => return Ok(()),
        Err(e) if !is_unsupported(&e) => return Err(e),
        Err(_) => {}
    }
    match hard_link(tmp_path, path) {
        Ok(()) => {
            // Published; a temp name that can't be removed is only a leftover.
            let _ = fs::remove_file(tmp_path);
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        Err(_) => rename_if_absent(tmp_path, path),
    }
}

/// Renames `from` to `to`, failing with [`io::ErrorKind::AlreadyExists`]
/// if anything is at `to`: also a symlink, and also another hard link of
/// `from`'s own file, which the systems' renames below don't all refuse.
///
/// Windows' `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` refuses an
/// existing name only if it belongs to another file: onto another link of
/// the same file it succeeds, deleting that link and renaming `from` in
/// its place ([MS-FSA] 2.1.5.15.11 FileRenameInformation: "If
/// TargetExistsSameFile is FALSE and InputBuffer.ReplaceIfExists is FALSE,
/// the operation MUST be failed with STATUS_OBJECT_NAME_COLLISION", else
/// the target link is deleted). macOS documents `RENAME_EXCL` only as
/// failing if the target exists, and XNU has a shortcut for two links of
/// the same file (nothing to do on case-sensitive volumes), so it isn't
/// relied on for that case either. [`link_or_copy`]'s temp name is such a
/// link to its source, and its target may be one too: a backup linked
/// from the same file in the same second.
///
/// So `to` is looked at first ([`refuse_if_present`]; on Windows that
/// lookup, like the rename's, ignores case and also finds a short name),
/// then the system's rename refuses atomically any other file that
/// appears after the look. Only another link of `from`'s own file
/// appearing in between could still be renamed onto, and its content is
/// `from`'s; every caller works under the database's lock or with an
/// unguessable name.
///
/// [MS-FSA]: https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fsa/87f86c9b-6c2a-4803-84b7-131a74a434fa
fn rename_without_replacing(from: &Path, to: &Path) -> io::Result<()> {
    rename_without_replacing_with(from, to, rename_no_replace)
}

/// [`rename_without_replacing`] with the system's rename as a parameter,
/// so tests can give it Windows' behaviour.
fn rename_without_replacing_with(
    from: &Path,
    to: &Path,
    rename_no_replace: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    refuse_if_present(fs::symlink_metadata(to))?;
    rename_no_replace(from, to)
}

/// Renames `from` to `to`, failing with [`io::ErrorKind::AlreadyExists`]
/// instead of replacing anything at `to` (also a symlink), atomically:
/// `renameat2(RENAME_NOREPLACE)` on Linux (which checks for the target
/// before it checks whether both names are links of the same file).
#[cfg(target_os = "linux")]
#[allow(unsafe_code)] // core's unsafe code is in this file's system calls (lib.rs)
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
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

/// Renames `from` to `to` unless something is at `to`, atomically:
/// `renamex_np(RENAME_EXCL)` on macOS (APFS and HFS+ support it; other file
/// systems fail with `ENOTSUP`). Not for two links of the same file
/// ([`rename_without_replacing`]).
#[cfg(target_os = "macos")]
#[allow(unsafe_code)] // core's unsafe code is in this file's system calls (lib.rs)
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: both paths are valid NUL-terminated strings that outlive the
    // call; renamex_np only reads them.
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Renames `from` to `to` unless another file is at `to`, atomically:
/// `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` (`fs::rename` always
/// replaces), which every Windows file system supports. Another link of
/// `from`'s own file at `to` is replaced ([`rename_without_replacing`]
/// checks for that). Written through, as Windows has no directory fsync
/// ([`sync_dir`]). Like `fs::rename`, it renames a symlink itself. Paths
/// longer than `MAX_PATH` need Windows' long path support (Kontofux's data
/// directory is far shorter).
#[cfg(windows)]
#[allow(unsafe_code)] // core's unsafe code is in this file's system calls (lib.rs)
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};

    let wide = |path: &Path| -> io::Result<Vec<u16>> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        wide.push(0);
        Ok(wide)
    };
    let (from, to) = (wide(from)?, wide(to)?);
    // SAFETY: both are valid NUL-terminated UTF-16 strings that outlive the
    // call; MoveFileExW only reads them.
    let moved = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if moved != 0 {
        Ok(())
    } else {
        // ERROR_ALREADY_EXISTS and ERROR_FILE_EXISTS are `AlreadyExists`.
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn rename_no_replace(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// `path` as a C string, for the system calls above.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;

    std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

/// Whether [`rename_no_replace`] failed only because the kernel, the file
/// system or a seccomp filter doesn't offer it.
fn is_unsupported(error: &io::Error) -> bool {
    #[cfg(target_os = "linux")]
    if let Some(code) = error.raw_os_error() {
        return matches!(code, libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP | libc::EPERM);
    }
    #[cfg(target_os = "macos")]
    if let Some(code) = error.raw_os_error() {
        return matches!(code, libc::ENOTSUP | libc::EINVAL);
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

    #[test]
    fn a_new_private_file_never_replaces_one_and_needs_a_plain_name() {
        let dir = TempDir::new("private-file");
        let plugins = dir.join("plugins");

        let path = write_new_private_file(&plugins, "a.kfxplugin", b"first").unwrap();
        let error = write_new_private_file(&plugins, "a.kfxplugin", b"second").unwrap_err();

        assert_eq!(path, plugins.join("a.kfxplugin"));
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"first");
        for name in ["", ".hidden", "../a", "sub/a", "sub\\a", ".."] {
            let refused = write_new_private_file(&plugins, name, b"x").unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{name:?}");
        }
        let names: Vec<String> =
            fs::read_dir(&plugins).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into()).collect();
        assert_eq!(names, ["a.kfxplugin"], "no temp file is left");
    }

    #[cfg(unix)]
    #[test]
    fn a_new_private_file_is_never_written_through_a_symlinked_directory() {
        let dir = TempDir::new("private-file-link");
        let elsewhere = dir.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.join("plugins")).unwrap();

        let error = write_new_private_file(&dir.join("plugins"), "a.kfxplugin", b"x").unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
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

    fn modified(path: &Path) -> SystemTime {
        fs::metadata(path).unwrap().modified().unwrap()
    }

    #[cfg(unix)]
    fn inode(path: &Path) -> u64 {
        std::os::unix::fs::MetadataExt::ino(&fs::metadata(path).unwrap())
    }

    fn content_from_a_week_ago(dir: &TempDir) -> (PathBuf, SystemTime) {
        let src = dir.join("db.kfxdb");
        fs::write(&src, b"content").unwrap();
        let week_ago = SystemTime::now() - std::time::Duration::from_secs(7 * 86_400);
        File::options().write(true).open(&src).unwrap().set_modified(week_ago).unwrap();
        (src, week_ago)
    }

    #[test]
    fn link_or_copy_links_where_it_can_and_never_replaces() {
        let dir = TempDir::new("atomic-link");
        let (src, week_ago) = content_from_a_week_ago(&dir);
        let dst = dir.join("backups").join("copy.kfxdb");

        assert_eq!(link_or_copy(&src, &dst).unwrap(), Placed::Linked);

        assert_eq!(fs::read(&dst).unwrap(), b"content");
        assert_eq!(modified(&dst), week_ago, "the content's time");
        #[cfg(unix)]
        assert_eq!(inode(&dst), inode(&src), "the same file");
        let error = link_or_copy(&src, &dst).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(leftover_temp_files(&dir).is_empty());
        assert!(fs::read_dir(dir.join("backups")).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".tmp-")));
    }

    #[test]
    fn without_hard_links_the_file_is_copied_with_its_time() {
        let dir = TempDir::new("atomic-copy");
        let (src, week_ago) = content_from_a_week_ago(&dir);
        let dst = dir.join("copy.kfxdb");
        let no_links = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::Unsupported));

        let placed = place_via_temp_file(&src, &dst, no_links, publish_without_replacing).unwrap();

        assert_eq!(placed, Placed::Copied);
        assert_eq!(fs::read(&dst).unwrap(), b"content");
        assert_eq!(modified(&dst), week_ago);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(inode(&dst), inode(&src), "a copy");
            assert_eq!(fs::metadata(&dst).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let copied_again = place_via_temp_file(&src, &dst, no_links, publish_without_replacing);
        assert_eq!(copied_again.unwrap_err().kind(), io::ErrorKind::AlreadyExists, "a copy never replaces either");
        assert_eq!(leftover_temp_files(&dir), Vec::<String>::new());
    }

    fn unsupported(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// FAT, exFAT and many network file systems: no hard links, and (on
    /// Linux) maybe no `RENAME_NOREPLACE` either. The copy is published
    /// all the same, still never replacing.
    #[test]
    fn without_hard_links_or_a_no_replace_rename_the_copy_is_still_published() {
        let dir = TempDir::new("atomic-copy-plain-rename");
        let (src, week_ago) = content_from_a_week_ago(&dir);
        let dst = dir.join("copy.kfxdb");
        let publish = |tmp: &Path, dst: &Path| publish_without_replacing_with(tmp, dst, unsupported, unsupported);

        let placed = place_via_temp_file(&src, &dst, unsupported, publish).unwrap();

        assert_eq!(placed, Placed::Copied);
        assert_eq!(fs::read(&dst).unwrap(), b"content");
        assert_eq!(modified(&dst), week_ago);
        fs::write(&src, b"newer content").unwrap();
        let again = place_via_temp_file(&src, &dst, unsupported, publish);
        assert_eq!(again.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&dst).unwrap(), b"content", "never replaced");
        assert_eq!(leftover_temp_files(&dir), Vec::<String>::new());
    }

    /// Systems without a rename that never replaces publish by a hard link.
    #[test]
    fn without_a_no_replace_rename_a_hard_link_publishes() {
        let dir = TempDir::new("atomic-publish-link");
        let (tmp, dst) = (dir.join(".file.tmp-1-ab"), dir.join("file"));
        fs::write(&tmp, b"new").unwrap();
        let link = |tmp: &Path, dst: &Path| fs::hard_link(tmp, dst);

        publish_without_replacing_with(&tmp, &dst, unsupported, link).unwrap();

        assert_eq!(fs::read(&dst).unwrap(), b"new");
        assert!(!tmp.exists(), "the temp name is gone");
        fs::write(&tmp, b"newer").unwrap();
        let error = publish_without_replacing_with(&tmp, &dst, unsupported, link).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&dst).unwrap(), b"new");
    }

    /// The system's own rename that never replaces (Linux, macOS, Windows;
    /// a file system may lack it, then there is nothing to check here).
    #[test]
    fn the_systems_no_replace_rename_never_replaces() {
        let dir = TempDir::new("atomic-no-replace");
        let (from, to) = (dir.join("from"), dir.join("to"));
        fs::write(&from, b"from").unwrap();
        fs::write(&to, b"to").unwrap();

        match rename_no_replace(&from, &to) {
            Err(e) if is_unsupported(&e) => return,
            result => assert_eq!(result.unwrap_err().kind(), io::ErrorKind::AlreadyExists),
        }
        assert_eq!(fs::read(&to).unwrap(), b"to");

        fs::remove_file(&to).unwrap();
        rename_no_replace(&from, &to).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"from");
        assert!(!from.exists());
        fs::create_dir(dir.join("folder")).unwrap();
        rename_no_replace(&dir.join("folder"), &dir.join("moved")).unwrap();
        assert!(dir.join("moved").is_dir(), "directories too");
    }

    /// Windows' rename without `MOVEFILE_REPLACE_EXISTING` (MS-FSA
    /// FileRenameInformation) succeeds onto another link of the same file,
    /// deleting that link: given to the check as the system's rename here,
    /// so the check is tested on every system.
    fn rename_like_windows_onto_a_link_of_the_same_file(from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    #[test]
    fn a_rename_onto_another_link_of_the_same_file_is_refused() {
        let dir = TempDir::new("atomic-same-file");
        let (from, to) = (dir.join(".to.tmp-1-ab"), dir.join("to"));
        fs::write(&from, b"content").unwrap();
        fs::hard_link(&from, &to).unwrap();

        let error =
            rename_without_replacing_with(&from, &to, rename_like_windows_onto_a_link_of_the_same_file).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(from.exists() && to.exists(), "both links stay");
    }

    /// The same through every path that publishes or moves, with the
    /// system's own calls (on Windows, CI's run checks the real case).
    #[test]
    fn nothing_that_never_replaces_takes_over_another_link_of_the_same_file() {
        let dir = TempDir::new("atomic-same-file-callers");
        let (from, to) = (dir.join(".to.tmp-1-ab"), dir.join("to"));
        fs::write(&from, b"content").unwrap();
        fs::hard_link(&from, &to).unwrap();
        type Move = fn(&Path, &Path) -> io::Result<()>;
        let moves: [(&str, Move); 3] = [
            ("rename_without_replacing", rename_without_replacing),
            ("rename_new", rename_new),
            ("publish_without_replacing", publish_without_replacing),
        ];

        for (name, rename) in moves {
            let error = rename(&from, &to).expect_err(name);

            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{name}");
            assert!(from.exists() && to.exists(), "{name}: both links stay");
        }
    }

    #[test]
    fn only_a_name_proven_free_is_taken() {
        let not_found = || Err::<(), _>(io::Error::from(io::ErrorKind::NotFound));
        let denied = || Err::<(), _>(io::Error::from(io::ErrorKind::PermissionDenied));

        assert!(refuse_if_present(not_found()).is_ok());
        assert_eq!(refuse_if_present(Ok(())).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(refuse_if_present(denied()).unwrap_err().kind(), io::ErrorKind::PermissionDenied, "fails closed");
    }

    #[test]
    fn without_hard_links_the_rolling_backup_is_replaced_by_a_copy() {
        let dir = TempDir::new("atomic-replace-copy");
        let (src, week_ago) = content_from_a_week_ago(&dir);
        let dst = dir.join("db.kfxdb.bak");
        fs::write(&dst, b"older backup").unwrap();

        let placed = place_via_temp_file(&src, &dst, unsupported, |tmp, dst| fs::rename(tmp, dst)).unwrap();

        assert_eq!(placed, Placed::Copied);
        assert_eq!(fs::read(&dst).unwrap(), b"content");
        assert_eq!(modified(&dst), week_ago);
        assert_eq!(leftover_temp_files(&dir), Vec::<String>::new());
    }

    /// Once the file is in place, a temp name that can't be removed is only
    /// a leftover (removed at the next unlock), no failure.
    #[test]
    fn a_temp_name_left_after_publishing_is_no_failure() {
        let dir = TempDir::new("atomic-temp-left");
        let (src, _) = content_from_a_week_ago(&dir);
        let dst = dir.join("db.kfxdb.bak");
        // A directory where the temp name was can't be removed as a file.
        let publish = |tmp: &Path, dst: &Path| fs::rename(tmp, dst).and_then(|()| fs::create_dir(tmp));

        let placed = place_via_temp_file(&src, &dst, |src, tmp| fs::hard_link(src, tmp), publish);

        assert_eq!(placed.unwrap(), Placed::Linked);
        assert_eq!(fs::read(&dst).unwrap(), b"content");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_source_is_copied_not_linked() {
        let dir = TempDir::new("atomic-symlink-source");
        let (target, week_ago) = content_from_a_week_ago(&dir);
        let src = dir.join("link.kfxdb");
        std::os::unix::fs::symlink(&target, &src).unwrap();
        let dst = dir.join("backups").join("copy.kfxdb");

        assert_eq!(link_or_copy(&src, &dst).unwrap(), Placed::Copied);

        assert!(fs::symlink_metadata(&dst).unwrap().file_type().is_file(), "the content, not a second symlink");
        assert_eq!(fs::read(&dst).unwrap(), b"content");
        assert_eq!(modified(&dst), week_ago, "the content's time");
    }

    #[test]
    fn setting_a_files_time_keeps_its_content() {
        let dir = TempDir::new("atomic-set-time");
        let path = dir.join("blob");
        fs::write(&path, b"content").unwrap();
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);

        set_modified_durably(&path, at).unwrap();

        assert_eq!(modified(&path), at);
        assert_eq!(fs::read(&path).unwrap(), b"content");
        assert_eq!(set_modified_durably(&dir.join("absent"), at).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_file_still_gets_its_time() {
        let dir = TempDir::new("atomic-set-time-read-only");
        let path = dir.join("blob");
        fs::write(&path, b"content").unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);

        set_modified_durably(&path, at).unwrap();

        assert_eq!(modified(&path), at);
    }

    #[test]
    fn replace_with_link_or_copy_replaces_the_target() {
        let dir = TempDir::new("atomic-replace-link");
        let (src, week_ago) = content_from_a_week_ago(&dir);
        let dst = dir.join("db.kfxdb.bak");
        fs::write(&dst, b"older backup").unwrap();

        assert_eq!(replace_with_link_or_copy(&src, &dst).unwrap(), Placed::Linked);
        assert_eq!(fs::read(&dst).unwrap(), b"content");
        assert_eq!(modified(&dst), week_ago);

        // Again while both names are the same file: no temp name is left.
        assert_eq!(replace_with_link_or_copy(&src, &dst).unwrap(), Placed::Linked);
        assert!(leftover_temp_files(&dir).is_empty(), "{:?}", leftover_temp_files(&dir));
    }

    #[test]
    fn temp_files_in_a_directory_are_removed_by_name() {
        let dir = TempDir::new("atomic-temp-in-dir");
        for name in [".a.kfxdb.tmp-1-ab", ".b.kfxdb.tmp-2-cd", "c.kfxdb", ".d.kfxdb"] {
            fs::write(dir.join(name), b"x").unwrap();
        }
        fs::create_dir(dir.join(".e.kfxdb.tmp-3-dir")).unwrap();

        let removed = remove_temp_files_in(dir.path(), |name| name.starts_with('.') && name.contains(".tmp-")).unwrap();

        assert_eq!(removed, 2);
        assert!(
            dir.join("c.kfxdb").exists() && dir.join(".d.kfxdb").exists() && dir.join(".e.kfxdb.tmp-3-dir").exists()
        );
        assert_eq!(remove_temp_files_in(&dir.join("absent"), |_| true).unwrap(), 0);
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
