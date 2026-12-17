/* disk.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The free space of a file system, for the check before a backup: through
//! `statvfs` on Unix and `GetDiskFreeSpaceExW` on Windows. Other systems
//! don't say (`None`): backups are made there without the check.

use std::path::Path;

/// The bytes an unprivileged process may still write on the file system
/// `dir` is on; `None` if the system can't say (or `dir` can't be read).
pub fn available_space(dir: &Path) -> Option<u64> {
    system_available_space(dir)
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn system_available_space(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` is plain data (integers), for which all zeros is a
    // valid value.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is a NUL-terminated string that lives for the call,
    // and `stats` is valid for writes; the call writes only into it.
    let result = unsafe { libc::statvfs(path.as_ptr(), &mut stats) };
    if result != 0 {
        return None;
    }
    // The field types differ between systems (and are already `u64` on
    // some): widened, never truncated.
    #[allow(clippy::useless_conversion)]
    let (blocks, block_size) = (u64::from(stats.f_bavail), u64::from(stats.f_frsize));
    Some(blocks.saturating_mul(block_size))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn system_available_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return None;
    }
    wide.push(0);
    let mut free_to_caller: u64 = 0;
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that lives for the
    // call; `free_to_caller` is valid for writes, and the two other
    // results are not asked for (null is allowed for them).
    let succeeded =
        unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free_to_caller, std::ptr::null_mut(), std::ptr::null_mut()) };
    (succeeded != 0).then_some(free_to_caller)
}

#[cfg(not(any(unix, windows)))]
fn system_available_space(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    #[test]
    fn a_directory_has_some_space_and_a_missing_one_none() {
        let dir = std::env::current_dir().unwrap();
        assert!(available_space(&dir).is_some_and(|free| free > 0));
        assert_eq!(available_space(&dir.join("no such directory here")), None);
        assert_eq!(available_space(Path::new("a\0b")), None, "no C string");
    }
}
