/* paths.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The runner's directories are throwaway ones: never one of Kontofux's
//! data directories, which hold a user's real, encrypted data, never inside
//! one and never one that holds one.

use std::path::{Component, Path, PathBuf};

/// Kontofux's data directories, native, Flatpak and old ones, for the
/// user whose home is `home` (and whose `XDG_DATA_HOME` is
/// `xdg_data_home`, if set).
pub fn kontofux_data_dirs(home: &Path, xdg_data_home: Option<&Path>) -> Vec<PathBuf> {
    let mut data_homes = vec![home.join(".local/share")];
    if let Some(xdg) = xdg_data_home.filter(|xdg| xdg.is_absolute()) {
        data_homes.push(xdg.to_path_buf());
    }
    let mut dirs = Vec::new();
    for data_home in data_homes {
        dirs.push(data_home.join("kontofux"));
        dirs.push(data_home.join("kontofux_dev"));
    }
    for app in ["io.github.kontofux.Kontofux", "io.github.NHoff95.Kontofux", "com.kontofux.app"] {
        dirs.push(home.join(".var/app").join(app));
    }
    dirs.push(home.join(".kontofux"));
    dirs.push(home.join(".kontofux_dev"));
    dirs
}

/// `path` with `.` and `..` taken out, without reading the file system.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// `path` as the file system resolves it (symbolic links followed), as far
/// as it exists; the rest as written.
fn resolved(path: &Path) -> PathBuf {
    let path = lexical(path);
    let mut existing = path.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = existing.canonicalize() {
            return rest.iter().rev().fold(real, |path, part: &&std::ffi::OsStr| path.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                existing = parent;
            }
            _ => return path,
        }
    }
}

/// `dir` (absolute, resolved) if it may be the runner's: neither one of
/// `forbidden`, nor inside one, nor holding one; else why not.
pub fn check_throwaway(dir: &Path, forbidden: &[PathBuf]) -> Result<PathBuf, String> {
    let absolute = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir().map_err(|e| format!("can't tell the current directory: {e}"))?.join(dir)
    };
    let dir = resolved(&absolute);
    for data in forbidden {
        // Both as written and as resolved: a link to it is it too.
        for data in [lexical(data), resolved(data)] {
            if dir.starts_with(&data) || data.starts_with(&dir) {
                return Err(format!(
                    "{} is or holds Kontofux's data directory {}: use a throwaway directory",
                    dir.display(),
                    data.display()
                ));
            }
        }
    }
    Ok(dir)
}

/// The buffer for this user's entry of the user database, first and at
/// most (long entries, an LDAP user's, need more).
const PASSWD_BUFFER: usize = 16 << 10;
const MAX_PASSWD_BUFFER: usize = 1 << 20;

/// This user's home directory as the system's user database names it
/// (`getpwuid_r`), whatever `HOME` says.
pub fn passwd_home() -> Option<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: an all-zero passwd is a valid value for getpwuid_r to fill.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    let (result, buffer) = grown_while_too_small(PASSWD_BUFFER, MAX_PASSWD_BUFFER, |buffer| {
        // SAFETY: valid pointers to `entry`, `buffer` (of its length) and
        // `found`; getpwuid_r keeps none of them, and its strings point into
        // `buffer`, which is returned and outlives their use below.
        unsafe { libc::getpwuid_r(libc::getuid(), &mut entry, buffer.as_mut_ptr().cast(), buffer.len(), &mut found) }
    });
    if result != 0 || found.is_null() || entry.pw_dir.is_null() {
        return None;
    }
    // SAFETY: a NUL-terminated string inside `buffer`, set by getpwuid_r.
    let dir = unsafe { CStr::from_ptr(entry.pw_dir) };
    let dir = PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes()));
    drop(buffer);
    dir.is_absolute().then_some(dir)
}

/// Calls `call` with a buffer of `start` bytes, and again with one twice as
/// large while it answers `ERANGE` (too small), up to `max`: its last
/// answer and buffer.
fn grown_while_too_small(start: usize, max: usize, mut call: impl FnMut(&mut [u8]) -> i32) -> (i32, Vec<u8>) {
    let mut size = start;
    loop {
        let mut buffer = vec![0u8; size];
        let result = call(&mut buffer);
        if result != libc::ERANGE || size >= max {
            return (result, buffer);
        }
        size = (size * 2).min(max);
    }
}

/// Kontofux's data directories of the users whose homes are `homes`.
pub fn data_dirs_of(homes: &[PathBuf], xdg_data_home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = homes.iter().flat_map(|home| kontofux_data_dirs(home, xdg_data_home)).collect();
    dirs.sort();
    dirs.dedup();
    dirs
}

/// Kontofux's data directories of this user: of the home `HOME` names and
/// of the one the user database names (a changed `HOME` doesn't hide the
/// real one), with `XDG_DATA_HOME`. Without either home every directory is
/// refused.
pub fn this_user_s_data_dirs() -> Result<Vec<PathBuf>, String> {
    let from_env = std::env::var_os("HOME").map(PathBuf::from).filter(|home| home.is_absolute());
    let homes: Vec<PathBuf> = from_env.into_iter().chain(passwd_home()).collect();
    if homes.is_empty() {
        return Err("neither HOME nor the user database names a home: can't tell where Kontofux's data is".into());
    }
    let xdg = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    Ok(data_dirs_of(&homes, xdg.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kontofux-plugin-dev-paths-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn every_kontofux_data_directory_is_named() {
        let dirs = kontofux_data_dirs(Path::new("/home/u"), Some(Path::new("/data")));
        for expected in [
            "/home/u/.local/share/kontofux",
            "/home/u/.local/share/kontofux_dev",
            "/data/kontofux",
            "/data/kontofux_dev",
            "/home/u/.var/app/io.github.kontofux.Kontofux",
            "/home/u/.var/app/io.github.NHoff95.Kontofux",
            "/home/u/.var/app/com.kontofux.app",
            "/home/u/.kontofux",
            "/home/u/.kontofux_dev",
        ] {
            assert!(dirs.contains(&PathBuf::from(expected)), "{expected}");
        }
        assert!(!kontofux_data_dirs(Path::new("/home/u"), Some(Path::new("relative")))
            .iter()
            .any(|d| d.starts_with("relative")));
    }

    #[test]
    fn a_buffer_too_small_for_the_user_s_entry_grows_to_a_bound() {
        let (result, buffer) =
            grown_while_too_small(16, 1024, |buffer| if buffer.len() < 64 { libc::ERANGE } else { 0 });
        assert_eq!((result, buffer.len()), (0, 64));
        let mut sizes = Vec::new();
        let (result, buffer) = grown_while_too_small(16, 100, |buffer| {
            // Fails at once (bounded memory) if the bound were missing.
            assert!(sizes.len() < 10, "never stops growing: {sizes:?}");
            sizes.push(buffer.len());
            libc::ERANGE
        });
        assert_eq!((result, buffer.len()), (libc::ERANGE, 100));
        assert_eq!(sizes, [16, 32, 64, 100], "bounded");
        let (result, _) = grown_while_too_small(16, 1024, |_| libc::EIO);
        assert_eq!(result, libc::EIO, "other errors aren't retried");
    }

    #[test]
    fn the_user_database_s_home_counts_too() {
        let home = passwd_home().expect("this user has a home in the user database");
        assert!(home.is_absolute());
        let dirs = data_dirs_of(&[PathBuf::from("/made/up/home"), home.clone()], None);
        assert!(dirs.contains(&PathBuf::from("/made/up/home/.local/share/kontofux")));
        assert!(dirs.contains(&home.join(".local/share/kontofux")));
        assert!(dirs.contains(&home.join(".var/app/io.github.kontofux.Kontofux")));
        // Computed only: nothing of the real home is touched.
    }

    #[test]
    fn a_data_directory_its_inside_and_what_holds_it_are_refused() {
        let home = temp("refused");
        let forbidden = kontofux_data_dirs(&home, None);
        let data = home.join(".local/share/kontofux");
        std::fs::create_dir_all(&data).unwrap();
        for refused in [
            data.clone(),
            data.join("plugins"),
            data.join("not/yet/there"),
            home.join(".local/share/kontofux/../kontofux"),
            home.clone(),
            home.join(".local"),
            home.join(".var/app/io.github.kontofux.Kontofux/data"),
            home.join(".kontofux_dev"),
        ] {
            assert!(check_throwaway(&refused, &forbidden).is_err(), "{}", refused.display());
        }
        let throwaway = home.join("throwaway");
        std::fs::create_dir(&throwaway).unwrap();
        assert_eq!(check_throwaway(&throwaway, &forbidden), Ok(throwaway.canonicalize().unwrap()));
        assert!(check_throwaway(&home.join(".local/share/other"), &forbidden).is_ok());
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_into_a_data_directory_is_refused() {
        let home = temp("link");
        let forbidden = kontofux_data_dirs(&home, None);
        let data = home.join(".local/share/kontofux");
        std::fs::create_dir_all(&data).unwrap();
        let link = home.join("innocent");
        std::os::unix::fs::symlink(&data, &link).unwrap();
        assert!(check_throwaway(&link, &forbidden).is_err());
        assert!(check_throwaway(&link.join("deeper"), &forbidden).is_err());
        std::fs::remove_dir_all(&home).unwrap();
    }

    /// A data directory that is itself a link (moved to another disk):
    /// where it points is refused too.
    #[cfg(unix)]
    #[test]
    fn where_a_linked_data_directory_points_is_refused() {
        let home = temp("moved");
        let forbidden = kontofux_data_dirs(&home, None);
        let moved = home.join("other-disk/kontofux");
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::create_dir_all(home.join(".local/share")).unwrap();
        std::os::unix::fs::symlink(&moved, home.join(".local/share/kontofux")).unwrap();
        assert!(check_throwaway(&moved.join("state"), &forbidden).is_err());
        assert!(check_throwaway(&home.join("other-disk"), &forbidden).is_err());
        assert!(check_throwaway(&home.join("other-disk/elsewhere"), &forbidden).is_ok());
        std::fs::remove_dir_all(&home).unwrap();
    }
}
