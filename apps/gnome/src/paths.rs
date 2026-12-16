/* paths.rs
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

// Where Kontofux's files are, as GLib and the environment say: the base
// directories handed to `kontofux_app::paths::AppDirs`, which appends the
// names (`kontofux`, `kontofux_dev` for `--dev`):
//
// - the data directory is the XDG one (`glib::user_data_dir()`), not
//   `$HOME`: natively `~/.local/share/kontofux`, in the Flatpak
//   `~/.var/app/io.github.kontofux.Kontofux/data/kontofux` (Flatpak points
//   `XDG_DATA_HOME` into the app's own sandbox directory, so this works
//   there without any filesystem permission; a plain `$HOME` path would be
//   unwritable inside the sandbox);
// - the runtime directory is `$XDG_RUNTIME_DIR`, the user's private,
//   memory-backed one (in the Flatpak a private one of the sandbox); unlike
//   `glib::user_runtime_dir()` there is deliberately no fallback to a
//   disk-backed or shared directory (viewing documents is then unavailable);
// - the bank helper is the one the build installed (`config::BANK_HELPER`).
//
// Also the checks of a private directory, for the copies of opened
// documents (`crate::documents`).

use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use gtk::glib;
use kontofux_app::paths::AppDirs;

/// Kontofux's directories; `dev_mode::init` must have run.
pub(crate) fn app_dirs() -> AppDirs {
    AppDirs::new(
        glib::user_data_dir(),
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
        PathBuf::from(crate::config::BANK_HELPER),
    )
}

/// Creates `dir` (0700) if needed, with any missing parents (0700 as
/// well), and checks that it is a real directory of this user that nobody
/// else can enter.
pub(crate) fn ensure_private_dir(dir: &Path) -> io::Result<()> {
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
pub(crate) fn check_private(metadata: &fs::Metadata) -> io::Result<()> {
    // SAFETY: getuid has no preconditions and can't fail.
    let uid = unsafe { libc::getuid() };
    if !metadata.is_dir() || metadata.uid() != uid || metadata.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "not a private directory of this user"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole point of `dev_mode::is_dev_mode()` being always `true`
    /// in tests (this crate enables kontofux-app's `test-support`) is that
    /// the paths automatically point away from a real user's data during
    /// `cargo test`: this is that guarantee, checked directly rather than
    /// just trusted, with the directories this app really passes.
    #[test]
    fn paths_use_the_dev_directory_under_test() {
        let dirs = app_dirs();
        let dev_dir = glib::user_data_dir().join("kontofux_dev");

        assert_eq!(dirs.app_data_dir(), dev_dir);
        assert_eq!(dirs.database_path(), dev_dir.join("database.kfxdb"));
        assert_eq!(dirs.settings_path(), dev_dir.join("settings.xml"));
        if let Some(runtime_dir) = dirs.runtime_dir() {
            assert!(runtime_dir.ends_with("kontofux_dev"), "{}", runtime_dir.display());
        }
    }
}
