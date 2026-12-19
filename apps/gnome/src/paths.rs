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
// - the bank helper is the one the build installed (`config::BANK_HELPER`),
//   the plugin host, the build's plugins and the plugin extensions
//   directory likewise, if it has them.

use std::path::PathBuf;

use gtk::glib;
use kontofux_app::paths::AppDirs;

/// Kontofux's directories; `dev_mode::init` must have run.
pub(crate) fn app_dirs() -> AppDirs {
    AppDirs::new(
        glib::user_data_dir(),
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
        PathBuf::from(crate::config::BANK_HELPER),
    )
    .with_plugins(crate::config::PLUGIN_HOST.map(PathBuf::from), crate::config::PLUGINS_DIR.map(PathBuf::from))
    .with_plugin_extensions(crate::config::PLUGIN_EXTENSIONS_DIR.map(PathBuf::from))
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
