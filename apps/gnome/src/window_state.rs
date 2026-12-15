/* window_state.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Remembers the main window's size and whether it was maximized, in
// GSettings (`data/io.github.kontofux.Kontofux.gschema.xml`): restored when a
// window opens, stored when it closes.
//
// The schema is found where it is installed (also an uninstalled-prefix
// install such as `_install`); without it (a plain `cargo run`, the tests)
// nothing is remembered. In dev mode the values stay in memory, so a
// `--dev` run never changes what the real app remembers.

use std::path::Path;

use adw::prelude::*;
use gtk::gio;

use crate::config::{APP_ID, PKGDATADIR};

/// The smallest window Kontofux lays out for (GNOME's mobile size).
pub(crate) const MIN_WIDTH: i32 = 360;
pub(crate) const MIN_HEIGHT: i32 = 294;
/// Larger stored sizes are nonsense (or tampered with) and not restored.
const MAX_SIDE: i32 = 16_384;

/// The window state settings, if the schema is installed.
pub(crate) fn settings() -> Option<gio::Settings> {
    let schema = schema_source()?.lookup(APP_ID, true)?;
    let backend = kontofux_app::dev_mode::is_dev_mode().then(gio::memory_settings_backend_new);
    Some(gio::Settings::new_full(&schema, backend.as_ref(), None))
}

/// The installation's own schemas (they may lie outside the system's data
/// directories), with the system's as fallback.
fn schema_source() -> Option<gio::SettingsSchemaSource> {
    let system = gio::SettingsSchemaSource::default();
    let installed = Path::new(PKGDATADIR).parent().map(|share| share.join("glib-2.0").join("schemas"));
    let own = installed
        .filter(|dir| dir.join("gschemas.compiled").is_file())
        .and_then(|dir| gio::SettingsSchemaSource::from_directory(dir, system.as_ref(), false).ok());
    own.or(system)
}

/// A stored size as it may be restored: within the sizes the window can
/// have, else the default.
pub(crate) fn restorable_size(width: i32, height: i32) -> Option<(i32, i32)> {
    ((MIN_WIDTH..=MAX_SIDE).contains(&width) && (MIN_HEIGHT..=MAX_SIDE).contains(&height)).then_some((width, height))
}

/// Applies the stored state to `window`.
pub(crate) fn restore(settings: &gio::Settings, window: &impl IsA<gtk::Window>) {
    if let Some((width, height)) = restorable_size(settings.int("window-width"), settings.int("window-height")) {
        window.set_default_size(width, height);
    }
    if settings.boolean("window-maximized") {
        window.maximize();
    }
}

/// Stores `window`'s state (its unmaximized size and whether it is
/// maximized).
pub(crate) fn store(settings: &gio::Settings, window: &impl IsA<gtk::Window>) {
    let (width, height) = window.default_size();
    let mut result = settings.set_boolean("window-maximized", window.is_maximized());
    if let Some((width, height)) = restorable_size(width, height) {
        result = result
            .and_then(|()| settings.set_int("window-width", width))
            .and_then(|()| settings.set_int("window-height", height));
    }
    if let Err(e) = result {
        log::warn!("Could not remember the window size: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sensible_sizes_are_restored() {
        assert_eq!(restorable_size(1100, 700), Some((1100, 700)));
        assert_eq!(restorable_size(MIN_WIDTH, MIN_HEIGHT), Some((MIN_WIDTH, MIN_HEIGHT)));
        for (width, height) in [(0, 700), (-1, -1), (1100, 100), (100_000, 700), (MIN_WIDTH - 1, 700)] {
            assert_eq!(restorable_size(width, height), None, "{width}×{height}");
        }
    }

    #[test]
    fn the_schema_has_the_window_keys() {
        let schema = include_str!("../data/io.github.kontofux.Kontofux.gschema.xml");
        assert!(schema.contains(&format!("<schema id=\"{APP_ID}\"")));
        for key in ["window-width", "window-height", "window-maximized"] {
            assert!(schema.contains(&format!("<key name=\"{key}\"")), "{key}");
        }
    }
}
