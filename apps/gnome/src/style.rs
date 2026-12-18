/* style.rs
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

// The app's own small stylesheet, for looks no libadwaita style class
// gives, the one way amounts are marked as negative, warning badges, and
// the colour palette the user chose.
//
// Every rule uses libadwaita's colour variables or `currentColor`, never
// fixed colours, so light, dark and high-contrast styles all apply. The
// red-green-safe palette (`palette.rs`) replaces libadwaita's error,
// destructive, warning and success colours with a second stylesheet,
// rebuilt when the palette, the dark style or high contrast changes; the
// charts draw with the same colours (`chart_style.rs`) and are redrawn.

use std::cell::{Cell, RefCell};

use gtk::prelude::*;
use gtk::{gdk, glib};
use kontofux_core::reports::AlertLevel;
use kontofux_core::ColorPalette;

use kontofux_app::development::Development;
use kontofux_app::palette::{self, Variant};
use kontofux_app::report_text::Badge;

/// - A month heading's own look (its padding is [`MONTH_HEADER_PADDING`]) and an expanded transaction's marker.
/// - Negative amounts and spending: the theme's error colour, on a label
///   or on a row's subtitle (the sidebar's balances).
/// - A development that is better (a gain, less spent than usual): the
///   theme's success colour; one that is worse is negative's.
///   (`kontofux_app::development`; light green misses 4.5:1 only on the
///   sidebar, where no development is shown.)
/// - A group's row in the sidebar: its name in bold.
/// - Where a dragged account or group goes in the sidebar: a straight line
///   in the gap between two rows (a widget of its own over the list), or
///   the whole group row it goes into (not GTK's frame around the whole
///   list); the picture of the row that is dragged gets a background.
/// - An unreviewed transaction's dot: the accent colour.
/// - A pending transaction: faint diagonal stripes (its "Pending" label
///   says it in words).
/// - A selected transaction: a tint of the accent colour (its check box
///   says it too).
/// - Warning badges: a filled pill with an icon and words, amber when
///   approaching a limit, red when over it (with light text, so the two
///   differ in more than hue); a border in high contrast.
const CUSTOM_CSS: &str = "
.kontofux-month-header {
  background-color: alpha(currentColor, 0.05); border-radius: 6px; padding-left: 14px; padding-right: 14px;
}
.kontofux-expanded-transaction { background-color: alpha(currentColor, 0.08); }
label.kontofux-negative, row.kontofux-negative .subtitle { color: var(--error-color); }
label.kontofux-better { color: var(--success-color); }
row.kontofux-sidebar-group .title { font-weight: bold; }
list.navigation-sidebar:drop(active) { box-shadow: none; }
.kontofux-drop-line { min-height: 3px; background-color: var(--accent-bg-color); }
row.kontofux-drop-into {
  background-color: alpha(var(--accent-bg-color), 0.18); box-shadow: inset 0 0 0 2px var(--accent-bg-color);
}
.kontofux-dragged-row { background-color: var(--popover-bg-color); color: var(--popover-fg-color); border-radius: 9px; }
.kontofux-unreviewed-dot {
  min-width: 8px; min-height: 8px; border-radius: 9999px; background-color: var(--accent-bg-color);
}
.kontofux-pending-transaction {
  background-image: repeating-linear-gradient(135deg, alpha(currentColor, 0.07), alpha(currentColor, 0.07) 6px,
    transparent 6px, transparent 12px);
}
.kontofux-selected-transaction { background-color: alpha(var(--accent-bg-color), 0.18); }
.kontofux-badge { border-radius: 9999px; padding: 2px 8px 2px 6px; }
.kontofux-badge.approaching { background-color: var(--warning-bg-color); color: var(--warning-fg-color); }
.kontofux-badge.over { background-color: var(--error-bg-color); color: var(--error-fg-color); }
";

/// A month heading's padding at its sides, which puts its chevron in the
/// column of the arrows of the rows below it (see `crate::transactions`).
pub(crate) const MONTH_HEADER_PADDING: i32 = 14;

/// Added in high contrast (with the palette's CSS, which follows it).
const HIGH_CONTRAST_CSS: &str = " .kontofux-badge { box-shadow: inset 0 0 0 1px currentColor; }";

/// The style class of a negative amount; see [`mark_negative`].
const NEGATIVE: &str = "kontofux-negative";
/// The style class of a better development; see [`mark_development`].
const BETTER: &str = "kontofux-better";

/// The app's stylesheets and the palette shown, on the main thread.
struct Styles {
    palette: Cell<ColorPalette>,
    /// The palette's replacements of libadwaita's colours (and the high
    /// contrast additions).
    palette_provider: gtk::CssProvider,
    /// Drawn widgets to redraw when the palette changes (CSS changes
    /// restyle the others).
    areas: RefCell<Vec<glib::WeakRef<gtk::DrawingArea>>>,
    /// Gone areas are dropped when the list reaches this length.
    prune_at: Cell<usize>,
}

/// Areas start being pruned from this many on.
const MIN_PRUNE_AT: usize = 64;

thread_local! {
    static STYLES: Styles = Styles {
        palette: Cell::new(ColorPalette::Standard),
        palette_provider: gtk::CssProvider::new(),
        areas: RefCell::default(),
        prune_at: Cell::new(MIN_PRUNE_AT),
    };
}

/// Installs the stylesheets for the whole app, once; they follow the dark
/// style and high contrast from then on.
pub(crate) fn ensure_loaded() {
    thread_local!(static LOADED: Cell<bool> = const { Cell::new(false) });
    if LOADED.with(|loaded| loaded.replace(true)) {
        return;
    }
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let provider = gtk::CssProvider::new();
    provider.load_from_string(CUSTOM_CSS);
    gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    STYLES.with(|styles| {
        gtk::style_context_add_provider_for_display(
            &display,
            &styles.palette_provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    });
    let manager = adw::StyleManager::default();
    // The style manager lives as long as the app: nothing to disconnect.
    manager.connect_dark_notify(|_| load_palette());
    manager.connect_high_contrast_notify(|_| load_palette());
    load_palette();
}

/// The palette colours are shown in.
pub(crate) fn palette() -> ColorPalette {
    STYLES.with(|styles| styles.palette.get())
}

/// Shows every colour in `palette` from now on: widgets restyle, charts
/// and other drawn widgets redraw.
pub(crate) fn set_palette(palette: ColorPalette) {
    if STYLES.with(|styles| styles.palette.replace(palette)) == palette {
        return;
    }
    load_palette();
    let areas: Vec<gtk::DrawingArea> =
        STYLES.with(|styles| styles.areas.borrow().iter().filter_map(glib::WeakRef::upgrade).collect());
    for area in areas {
        area.queue_draw();
    }
}

/// Loads the palette's CSS for the current style (and the high contrast
/// additions).
fn load_palette() {
    let manager = adw::StyleManager::default();
    let variant = Variant { dark: manager.is_dark(), high_contrast: manager.is_high_contrast() };
    STYLES.with(|styles| {
        let mut css = palette::css(styles.palette.get(), variant);
        if variant.high_contrast {
            css.push_str(HIGH_CONTRAST_CSS);
        }
        styles.palette_provider.load_from_string(&css);
    });
}

/// Redraws `area` when the palette changes (as long as it exists).
pub(crate) fn redraw_on_palette_change(area: &gtk::DrawingArea) {
    STYLES.with(|styles| {
        let mut areas = styles.areas.borrow_mut();
        if areas.len() >= styles.prune_at.get() {
            areas.retain(|area| area.upgrade().is_some());
            styles.prune_at.set((areas.len() * 2).max(MIN_PRUNE_AT));
        }
        areas.push(area.downgrade());
    });
}

/// Shows the amount on `widget` (a label, or a row's subtitle) in the
/// negative style, or not. Every negative amount and every spending figure
/// is shown so; the minus sign or the figure's name says it without
/// colour.
pub(crate) fn mark_negative(widget: &impl IsA<gtk::Widget>, negative: bool) {
    if negative {
        widget.add_css_class(NEGATIVE);
    } else {
        widget.remove_css_class(NEGATIVE);
    }
}

/// Shows the development on `label` in its colour: better green (or the
/// red-green-safe palette's blue), worse red, no change in the default
/// colour. Its sign or words say it without colour.
pub(crate) fn mark_development(label: &gtk::Label, development: Development) {
    let (better, worse) = match development {
        Development::Better => (true, false),
        Development::Worse => (false, true),
        Development::Same => (false, false),
    };
    if better {
        label.add_css_class(BETTER);
    } else {
        label.remove_css_class(BETTER);
    }
    mark_negative(label, worse);
}

/// The icon of a warning at `level`: a triangle when approaching, a
/// round sign when over, so the shapes differ too.
pub(crate) fn alert_icon_name(level: AlertLevel) -> &'static str {
    match level {
        AlertLevel::Approaching => "dialog-warning-symbolic",
        AlertLevel::Over => "dialog-error-symbolic",
    }
}

/// A warning badge: a filled pill with an icon and `badge`'s words, read
/// by screen readers as its accessible text.
pub(crate) fn badge(badge: &Badge) -> gtk::Box {
    let pill = gtk::Box::builder()
        .spacing(4)
        .halign(gtk::Align::Start)
        .valign(gtk::Align::Center)
        .css_classes([
            "kontofux-badge",
            match badge.level {
                AlertLevel::Approaching => "approaching",
                AlertLevel::Over => "over",
            },
        ])
        .build();
    let icon = gtk::Image::from_icon_name(alert_icon_name(badge.level));
    icon.set_accessible_role(gtk::AccessibleRole::Presentation);
    pill.append(&icon);
    let label =
        gtk::Label::builder().label(&badge.text).wrap(true).xalign(0.0).css_classes(["caption-heading"]).build();
    label.update_property(&[gtk::accessible::Property::Label(&badge.accessible)]);
    pill.append(&label);
    pill
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// The files under `dir` (recursively).
    fn files(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("failed to read {}: {e}", dir.display())) {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.extend(files(&path));
            } else {
                found.push(path);
            }
        }
        found
    }

    #[test]
    fn a_better_development_is_marked_only_through_mark_development() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let style = root.join("src").join("style.rs");
        // Built from parts, so this test's own source doesn't name it.
        let class = format!("kontofux-{}", "better");
        let offenders: Vec<PathBuf> = [root.join("src"), root.join("resources")]
            .iter()
            .flat_map(|dir| files(dir))
            .filter(|path| *path != style)
            .filter(|path| std::fs::read_to_string(path).is_ok_and(|text| text.contains(&class)))
            .collect();
        assert!(offenders.is_empty(), "{class} set outside style::mark_development: {offenders:?}");
        let source = std::fs::read_to_string(&style).unwrap();
        assert_eq!(source.matches(&class).count(), 2, "the CSS rule and the constant");
        // The constant: defined, and used in mark_development only.
        let production = without_tests(&source);
        assert_eq!(production.matches("BETTER").count(), 3, "the constant, adding and removing it");
        let marking = &production[production.find("fn mark_development").unwrap()..];
        let marking = &marking[..marking.find("\n}").unwrap()];
        assert_eq!(marking.matches("BETTER").count(), 2, "both uses in mark_development");
    }

    /// `text` without its test module, if it has one inline.
    fn without_tests(text: &str) -> &str {
        text.split("#[cfg(test)]").next().unwrap_or(text)
    }

    #[test]
    fn no_widget_takes_libadwaitas_success_colour_on_its_own() {
        // Green says "better": only `mark_development` gives it, by the
        // class whose CSS uses the success colour.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let class = ["\"", "suc", "cess", "\""].concat();
        let ui_class = ["name=", &class].concat();
        let offenders: Vec<PathBuf> = [root.join("src"), root.join("resources")]
            .iter()
            .flat_map(|dir| files(dir))
            .filter(|path| {
                std::fs::read_to_string(path).is_ok_and(|text| text.contains(&class) || text.contains(&ui_class))
            })
            .collect();
        assert!(offenders.is_empty(), "the success style class outside mark_development: {offenders:?}");
    }

    #[test]
    fn a_better_development_is_only_made_by_its_constructors() {
        // `Development::Better` may be matched anywhere, but made only by
        // `development.rs`, which knows which way is better for each thing.
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let value = ["Development", "::", "Better"].concat();
        let mut offenders = Vec::new();
        for dir in [root.join("src"), root.join("../../crates/kontofux-app/src")] {
            for path in files(&dir) {
                let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
                if name == "tests.rs" || name == "development.rs" || path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                for line in without_tests(&text).lines() {
                    let Some(at) = line.find(&value) else { continue };
                    // A pattern of a match arm is followed by `=>`.
                    if !line[at..].contains("=>") {
                        offenders.push(format!("{}: {}", path.display(), line.trim()));
                    }
                }
            }
        }
        assert!(offenders.is_empty(), "made outside development.rs: {offenders:#?}");
    }
}
