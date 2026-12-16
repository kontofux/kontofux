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

// Where Kontofux's on-disk files live. Both the (encrypted) database and
// the (plain) settings file share one app-data directory, so their paths
// are kept together here rather than duplicated in window.rs/application.rs.
//
// The directory sits under the XDG data directory (`glib::user_data_dir()`)
// rather than directly in `$HOME`:
//
// - natively:  `~/.local/share/kontofux` (`kontofux_dev` for `--dev`)
// - Flatpak:   `~/.var/app/io.github.kontofux.Kontofux/data/kontofux` (likewise)
//
// Flatpak points `XDG_DATA_HOME` into the app's own sandbox directory, so
// this works there without any filesystem permission. A plain `$HOME` path
// would be unwritable inside the sandbox.

use std::ffi::OsString;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use gtk::glib;

/// Name of the app-data directory: `kontofux`, or `kontofux_dev` for a
/// `--dev` run (see `dev_mode`), which keeps development and testing
/// entirely separate from a real user's data.
fn dir_name() -> &'static str {
    if kontofux_app::dev_mode::is_dev_mode() {
        "kontofux_dev"
    } else {
        "kontofux"
    }
}

/// The app-data directory. A future version may let the user pick a
/// custom location instead.
pub(crate) fn app_data_dir() -> PathBuf {
    glib::user_data_dir().join(dir_name())
}

/// The path of the (encrypted) database file.
///
/// `.kfxdb`, not the shorter `.kfx`: `.kfx` is already Amazon's extension
/// for Kindle format books, and sharing it invites file-manager/"Open With"
/// confusion with an unrelated app.
pub(crate) fn database_path() -> PathBuf {
    app_data_dir().join("database.kfxdb")
}

/// The path of the (plain XML) settings file.
pub(crate) fn settings_path() -> PathBuf {
    app_data_dir().join("settings.xml")
}

/// Kontofux's private runtime directory: `$XDG_RUNTIME_DIR/kontofux`
/// (`kontofux_dev` for `--dev`). `$XDG_RUNTIME_DIR` is the user's private,
/// memory-backed runtime directory (in the Flatpak a private one of the
/// sandbox). It holds [`opened_documents_dir`] and nothing else.
///
/// `None` if it isn't set: unlike `glib::user_runtime_dir()`, there is
/// deliberately no fallback to a disk-backed or shared directory (viewing
/// documents is then unavailable).
fn runtime_dir() -> Option<PathBuf> {
    runtime_dir_below(std::env::var_os("XDG_RUNTIME_DIR"))
}

/// Where documents (e.g. statements) are decrypted to while the user views
/// them in another app: `documents` below [`runtime_dir`] — private,
/// memory-backed and gone at logout. The bank helper's sandbox hides it.
/// Kontofux empties it when it quits and when it starts.
pub(crate) fn opened_documents_dir() -> Option<PathBuf> {
    runtime_dir().map(|dir| documents_dir_in(&dir))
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

/// The encrypted attachment blobs, next to the database.
pub(crate) fn attachment_store() -> kontofux_core::BlobStore {
    kontofux_core::BlobStore::beside_database(&database_path())
}

fn runtime_dir_below(xdg_runtime_dir: Option<OsString>) -> Option<PathBuf> {
    let base = PathBuf::from(xdg_runtime_dir?);
    base.is_absolute().then(|| base.join(dir_name()))
}

fn documents_dir_in(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("documents")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole point of `dev_mode::is_dev_mode()` being hardcoded `true`
    /// under `cfg!(test)` is that paths like this one automatically point
    /// away from a real user's data during `cargo test` — this is that
    /// guarantee, checked directly rather than just trusted.
    #[test]
    fn paths_use_the_dev_directory_under_test() {
        let dev_dir = glib::user_data_dir().join("kontofux_dev");
        assert_eq!(app_data_dir(), dev_dir);
        assert_eq!(database_path(), dev_dir.join("database.kfxdb"));
        assert_eq!(settings_path(), dev_dir.join("settings.xml"));
    }

    #[test]
    fn the_runtime_dir_needs_an_absolute_xdg_runtime_dir() {
        assert_eq!(
            runtime_dir_below(Some("/run/user/1000".into())),
            Some(PathBuf::from("/run/user/1000/kontofux_dev"))
        );
        assert_eq!(runtime_dir_below(None), None);
        assert_eq!(runtime_dir_below(Some("".into())), None);
        assert_eq!(runtime_dir_below(Some("relative".into())), None);
    }
}
