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

/// Kontofux's data directories of this user, from `HOME` and
/// `XDG_DATA_HOME`; none can be told without `HOME`, so then every
/// directory is refused.
pub fn this_user_s_data_dirs() -> Result<Vec<PathBuf>, String> {
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|home| home.is_absolute());
    let home = home.ok_or("HOME isn't set to an absolute path: can't tell where Kontofux's data is")?;
    let xdg = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    Ok(kontofux_data_dirs(&home, xdg.as_deref()))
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
