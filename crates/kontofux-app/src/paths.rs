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

// Where Kontofux's files are. The shell says where its system keeps the
// user's data and private runtime files (`AppDirs::new`; the GNOME app:
// the XDG data directory, which the Flatpak points into its sandbox, and
// `$XDG_RUNTIME_DIR`); the names below them are decided here, once for
// every app:
//
// - `kontofux` (or `kontofux_dev` for a `--dev` run, see `dev_mode`, which
//   keeps development and testing entirely separate from a real user's
//   data) in the data directory, holding `database.kfxdb`, `settings.xml`,
//   `attachments/` and the user's own plugins, `plugins/`;
// - `kontofux` (`kontofux_dev`) in the runtime directory, holding
//   `documents/`.
//
// Kontofux derives no other paths; core and the bank helper are given
// theirs.

use std::path::{Path, PathBuf};

/// Kontofux's directories and files, below the base directories the shell
/// passed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDirs {
    data: PathBuf,
    runtime: Option<PathBuf>,
    bank_helper: PathBuf,
    plugin_host: Option<PathBuf>,
    system_plugins: Option<PathBuf>,
    plugin_extensions: Option<PathBuf>,
}

impl AppDirs {
    /// `data_home`: where the system keeps the user's application data;
    /// `runtime_home`: the user's private, memory-backed runtime
    /// directory, if there is one (used only if it is an absolute path:
    /// there is deliberately no fallback to a disk-backed or shared one);
    /// `bank_helper`: the bank helper executable.
    ///
    /// Dev mode is decided here, so `dev_mode::init` must have run.
    pub fn new(data_home: PathBuf, runtime_home: Option<PathBuf>, bank_helper: PathBuf) -> Self {
        let name = dir_name();
        AppDirs {
            data: data_home.join(name),
            runtime: runtime_home.filter(|dir| dir.is_absolute()).map(|dir| dir.join(name)),
            bank_helper,
            plugin_host: None,
            system_plugins: None,
            plugin_extensions: None,
        }
    }

    /// The same directories with the build's plugin host executable
    /// (`None`: this build has none) and the directory of the plugins it
    /// installed (`None`: none).
    #[must_use]
    pub fn with_plugins(self, plugin_host: Option<PathBuf>, system_plugins: Option<PathBuf>) -> Self {
        AppDirs { plugin_host, system_plugins, ..self }
    }

    /// The same directories with the directory plugin extensions are found
    /// in (the Flatpak's `/app/plugins`): each of its subdirectories holds
    /// the bundles of one extension. `None`: there is none.
    #[must_use]
    pub fn with_plugin_extensions(self, plugin_extensions: Option<PathBuf>) -> Self {
        AppDirs { plugin_extensions, ..self }
    }

    /// The app-data directory. A future version may let the user pick a
    /// custom location instead.
    pub fn app_data_dir(&self) -> &Path {
        &self.data
    }

    /// The (encrypted) database file.
    ///
    /// `.kfxdb`, not the shorter `.kfx`: `.kfx` is already Amazon's
    /// extension for Kindle format books, and sharing it invites
    /// file-manager/"Open With" confusion with an unrelated app.
    pub fn database_path(&self) -> PathBuf {
        self.data.join("database.kfxdb")
    }

    /// The (plain XML) settings file.
    pub fn settings_path(&self) -> PathBuf {
        self.data.join("settings.xml")
    }

    /// Where the plugins the user installs are kept (plugin bundles, signed:
    /// nothing in them is trusted for being there).
    pub fn user_plugins_dir(&self) -> PathBuf {
        self.data.join("plugins")
    }

    /// The encrypted attachment blobs, next to the database.
    pub fn attachment_store(&self) -> kontofux_core::BlobStore {
        kontofux_core::BlobStore::beside_database(&self.database_path())
    }

    /// Kontofux's private runtime directory; `None` without one.
    pub fn runtime_dir(&self) -> Option<&Path> {
        self.runtime.as_deref()
    }

    /// Where documents (e.g. statements) are decrypted to while the user
    /// views them in another app: `documents` below [`Self::runtime_dir`],
    /// private, memory-backed and gone at logout. The bank helper's
    /// sandbox hides it. Emptied when Kontofux quits, starts and locks.
    pub fn opened_documents_dir(&self) -> Option<PathBuf> {
        self.runtime.as_ref().map(|dir| dir.join("documents"))
    }

    /// The bank helper executable.
    pub fn bank_helper(&self) -> &Path {
        &self.bank_helper
    }

    /// The plugin host executable, if this build has one.
    pub fn plugin_host(&self) -> Option<&Path> {
        self.plugin_host.as_deref()
    }

    /// Where plugin bundles are looked for ([`PluginDirs::list`]).
    pub fn plugin_dirs(&self) -> PluginDirs {
        PluginDirs {
            system: self.system_plugins.clone(),
            extensions: self.plugin_extensions.clone(),
            user: self.user_plugins_dir(),
        }
    }
}

/// The most plugin extensions read ([`PluginDirs::list`]).
pub const MAX_PLUGIN_EXTENSIONS: usize = 64;

/// Where plugin bundles are looked for. Every bundle is checked the same
/// way wherever it lies (signature, trusted key, approval): a directory
/// only says where to look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginDirs {
    system: Option<PathBuf>,
    extensions: Option<PathBuf>,
    user: PathBuf,
}

impl PluginDirs {
    /// The directories, in this order: the build's own (if any), each
    /// plugin extension's (the subdirectories of the extensions directory,
    /// by name, at most [`MAX_PLUGIN_EXTENSIONS`]; a symlink is not
    /// followed), then the user's. Reads the extensions directory: call it
    /// off the UI thread, where the bundles are read.
    pub fn list(&self) -> Vec<PathBuf> {
        let extensions = self.extensions.as_deref().map(extension_dirs).unwrap_or_default();
        self.system.iter().cloned().chain(extensions).chain([self.user.clone()]).collect()
    }
}

/// The subdirectories of `root`, by name; none if it can't be read.
fn extension_dirs(root: &Path) -> Vec<PathBuf> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            log::warn!("Can't read the plugin extensions directory {}: {error}", root.display());
            return Vec::new();
        }
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        // The entry's own type: a symlink is not followed.
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    if dirs.len() > MAX_PLUGIN_EXTENSIONS {
        log::warn!(
            "The plugin extensions directory {} has more than {MAX_PLUGIN_EXTENSIONS} extensions; the rest are left out",
            root.display()
        );
        dirs.truncate(MAX_PLUGIN_EXTENSIONS);
    }
    dirs
}

/// `kontofux`, or `kontofux_dev` in dev mode.
fn dir_name() -> &'static str {
    if crate::dev_mode::is_dev_mode() {
        "kontofux_dev"
    } else {
        "kontofux"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Absolute on every system (a path starting with `/` isn't on Windows).
    fn base(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    /// Dev mode is always on under test (`dev_mode::is_dev_mode`), so no
    /// test can reach a real user's data: checked here directly rather
    /// than just trusted.
    #[test]
    fn paths_use_the_dev_directory_under_test() {
        let dirs = AppDirs::new(base("data"), Some(base("runtime")), base("helper"));
        let dev_dir = base("data").join("kontofux_dev");

        assert_eq!(dirs.app_data_dir(), dev_dir);
        assert_eq!(dirs.database_path(), dev_dir.join("database.kfxdb"));
        assert_eq!(dirs.settings_path(), dev_dir.join("settings.xml"));
        assert_eq!(dirs.user_plugins_dir(), dev_dir.join("plugins"));
        assert_eq!(dirs.runtime_dir(), Some(base("runtime").join("kontofux_dev").as_path()));
        assert_eq!(dirs.opened_documents_dir(), Some(base("runtime").join("kontofux_dev").join("documents")));
        assert_eq!(dirs.bank_helper(), base("helper"));
        assert_eq!(dirs.plugin_host(), None, "no plugin host unless the build has one");
        assert_eq!(dirs.plugin_dirs().list(), vec![dev_dir.join("plugins")]);
    }

    #[test]
    fn a_build_s_plugins_come_before_the_user_s() {
        let dirs = AppDirs::new(base("data"), None, base("helper"))
            .with_plugins(Some(base("host")), Some(base("system-plugins")));
        assert_eq!(dirs.plugin_host(), Some(base("host").as_path()));
        let user = base("data").join("kontofux_dev").join("plugins");
        assert_eq!(dirs.plugin_dirs().list(), vec![base("system-plugins"), user]);
    }

    /// Each extension's directory is read, between the build's and the
    /// user's; files, symlinks and a missing extensions directory add none.
    #[test]
    fn each_plugin_extension_s_directory_is_read() {
        use crate::plugins::test_bundles::TempDir;
        let root = TempDir::new("extensions");
        for name in ["OpenBankingIo", "AmexDe"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        std::fs::write(root.join("stray.kfxplugin"), b"not a directory").unwrap();
        // Kept until the end: the link's target exists.
        #[cfg(unix)]
        let _elsewhere = {
            let elsewhere = TempDir::new("elsewhere");
            std::os::unix::fs::symlink(elsewhere.path(), root.join("Linked")).unwrap();
            elsewhere
        };
        let dirs = AppDirs::new(base("data"), None, base("helper"))
            .with_plugins(Some(base("host")), Some(base("system-plugins")))
            .with_plugin_extensions(Some(root.path().to_path_buf()));
        let user = base("data").join("kontofux_dev").join("plugins");
        assert_eq!(
            dirs.plugin_dirs().list(),
            vec![base("system-plugins"), root.join("AmexDe"), root.join("OpenBankingIo"), user.clone()]
        );
        let missing = dirs.clone().with_plugin_extensions(Some(root.join("missing")));
        assert_eq!(missing.plugin_dirs().list(), vec![base("system-plugins"), user]);
    }

    #[test]
    fn plugin_extensions_are_bounded() {
        use crate::plugins::test_bundles::TempDir;
        let root = TempDir::new("many-extensions");
        for n in 0..=MAX_PLUGIN_EXTENSIONS {
            std::fs::create_dir(root.join(&format!("E{n:03}"))).unwrap();
        }
        let dirs = AppDirs::new(base("data"), None, base("helper")).with_plugin_extensions(Some(root.path().into()));
        let listed = dirs.plugin_dirs().list();
        assert_eq!(listed.len(), MAX_PLUGIN_EXTENSIONS + 1, "the extensions read and the user's");
        assert_eq!(listed[0], root.join("E000"));
    }

    #[test]
    fn the_runtime_dir_needs_an_absolute_base() {
        let dirs =
            |runtime_home: Option<&str>| AppDirs::new(base("data"), runtime_home.map(PathBuf::from), base("helper"));

        assert_eq!(dirs(None).runtime_dir(), None);
        assert_eq!(dirs(Some("")).runtime_dir(), None);
        assert_eq!(dirs(Some("relative")).opened_documents_dir(), None);
    }
}
