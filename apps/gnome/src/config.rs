/* config.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Build configuration: where the installed data lives (the version is
// `kontofux_app::VERSION`).
//
// Meson passes the install locations to its `cargo build` as environment
// variables (see this crate's meson.build), read here at compile time, so
// nothing in the source tree is generated or rewritten by a build. A plain
// `cargo build` falls back to Meson's default prefix, `/usr/local`; such a
// binary only runs if Kontofux was also installed there (the GResource bundle,
// translations and the bank helper are loaded from these paths).

/// The application id: GApplication's D-Bus name, and the name of the
/// desktop file, AppStream metadata, icons and D-Bus service (`data/`,
/// named after `application_id` in the top-level `meson.build`).
pub const APP_ID: &str = "io.github.kontofux.Kontofux";

/// The application id in dev mode (`--dev`), so that a dev instance never
/// D-Bus-activates a running real one (see `main.rs`). Inside the Flatpak
/// the sandbox may own it as well: it extends [`APP_ID`].
pub const DEVEL_APP_ID: &str = "io.github.kontofux.Kontofux.Devel";

/// Prefix of the GResource bundle (`resources/kontofux.gresource.xml`):
/// [`APP_ID`] as a path. `#[template(resource = …)]` attributes need
/// literals and spell it out.
pub const RESOURCE_BASE_PATH: &str = "/io/github/kontofux/Kontofux";

/// The gettext text domain.
pub const GETTEXT_PACKAGE: &str = "kontofux";

/// Where the compiled translations are installed.
pub const LOCALEDIR: &str = match option_env!("KONTOFUX_LOCALEDIR") {
    Some(dir) => dir,
    None => "/usr/local/share/locale",
};

/// Where the GResource bundle is installed.
pub const PKGDATADIR: &str = match option_env!("KONTOFUX_PKGDATADIR") {
    Some(dir) => dir,
    None => "/usr/local/share/kontofux",
};

/// The bank helper executable (`kontofux-bank-helper`, installed to
/// libexecdir), which runs the banking backend in its own process.
pub const BANK_HELPER: &str = match option_env!("KONTOFUX_BANK_HELPER") {
    Some(path) => path,
    None => "/usr/local/libexec/kontofux-bank-helper",
};

/// The plugin host executable (`kontofux-plugin-host`, installed to
/// libexecdir), which runs plugins in their own process; `None` in a build
/// without plugin support (meson option `plugin_host`).
pub const PLUGIN_HOST: Option<&str> = option_env!("KONTOFUX_PLUGIN_HOST");

/// The sign-in window of website plugins (`kontofux-login-window`,
/// installed to libexecdir); `None` in a build without it (meson option
/// `login_window`).
pub const LOGIN_WINDOW: Option<&str> = option_env!("KONTOFUX_LOGIN_WINDOW");

/// Where the build installs its plugins (`<libdir>/kontofux/plugins`);
/// `None` in a build without plugin support.
pub const PLUGINS_DIR: Option<&str> = option_env!("KONTOFUX_PLUGINS_DIR");

/// Where plugin extensions are found (meson option `plugin_extensions_dir`;
/// the Flatpak's `/app/plugins`, its extension point
/// `io.github.kontofux.Kontofux.Plugin`): each subdirectory holds one
/// extension's bundles. `None` in a build without them.
pub const PLUGIN_EXTENSIONS_DIR: Option<&str> = option_env!("KONTOFUX_PLUGIN_EXTENSIONS_DIR");

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn read(path: &str) -> String {
        std::fs::read_to_string(repo_root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    #[test]
    fn the_devel_id_extends_the_app_id() {
        assert_eq!(DEVEL_APP_ID.strip_prefix(APP_ID), Some(".Devel"));
        assert!(gtk::gio::Application::id_is_valid(APP_ID));
        assert!(gtk::gio::Application::id_is_valid(DEVEL_APP_ID));
    }

    #[test]
    fn the_resource_base_path_is_the_app_id_as_a_path() {
        assert_eq!(RESOURCE_BASE_PATH, format!("/{}", APP_ID.replace('.', "/")));
        let resources = read("apps/gnome/resources/kontofux.gresource.xml");
        assert!(resources.contains(&format!("prefix=\"{RESOURCE_BASE_PATH}\"")), "GResource prefix");
    }

    #[test]
    fn meson_and_the_data_files_use_the_app_id() {
        assert!(read("meson.build").contains(&format!("application_id = '{APP_ID}'")));
        for suffix in [".desktop.in", ".metainfo.xml.in", ".gschema.xml", ".service.in"] {
            let file = format!("apps/gnome/data/{APP_ID}{suffix}");
            assert!(repo_root().join(&file).is_file(), "missing {file}");
        }
        assert!(read(&format!("apps/gnome/data/{APP_ID}.metainfo.xml.in")).contains(&format!("<id>{APP_ID}</id>")));
        assert!(read(&format!("apps/gnome/data/{APP_ID}.desktop.in")).contains(&format!("Icon={APP_ID}\n")));
        assert!(read(&format!("apps/gnome/data/{APP_ID}.service.in")).contains(&format!("Name={APP_ID}\n")));
        assert!(read(&format!("{APP_ID}.json")).contains(&format!("\"id\" : \"{APP_ID}\"")));
    }

    /// The first `"`- or `'`-quoted text after `key` in `text`.
    fn quoted_after<'a>(text: &'a str, key: &str) -> Option<&'a str> {
        let rest = &text[text.find(key)? + key.len()..];
        let quote = rest.find(['"', '\''])?;
        let delimiter = rest[quote..].chars().next()?;
        let value = &rest[quote + 1..];
        Some(&value[..value.find(delimiter)?])
    }

    /// Cargo.toml is the version's one source; what has to repeat it must
    /// agree: meson's project version, the metainfo's newest release and
    /// the changelog's newest section (the release workflow checks the tag
    /// against them), and every crate inherits the workspace's.
    #[test]
    fn every_statement_of_the_version_agrees() {
        let version = kontofux_app::VERSION;
        let meson = read("meson.build");
        assert_eq!(quoted_after(&meson, "version:"), Some(version), "meson.build");
        let metainfo = read(&format!("apps/gnome/data/{APP_ID}.metainfo.xml.in"));
        assert_eq!(quoted_after(&metainfo, "<release "), Some(version), "the metainfo's newest release");
        let changelog = read("CHANGELOG.md");
        let newest =
            changelog.lines().find_map(|line| line.strip_prefix("## [").filter(|l| !l.starts_with("Unreleased")));
        assert_eq!(newest.and_then(|section| section.split(']').next()), Some(version), "CHANGELOG.md");
        assert!(changelog.contains(&format!("\n[{version}]: ")), "CHANGELOG.md links the section");
        let workspace = read("Cargo.toml");
        let members = workspace
            .lines()
            .filter_map(|line| line.trim().strip_prefix('"')?.strip_suffix("\","))
            .filter(|member| member.starts_with("crates/") || member.starts_with("apps/"));
        let mut count = 0;
        for member in members {
            let manifest = read(&format!("{member}/Cargo.toml"));
            assert!(manifest.contains("\nversion.workspace = true\n"), "{member} inherits the version");
            count += 1;
        }
        assert!(count >= 10, "the workspace's members were found");
    }
}
