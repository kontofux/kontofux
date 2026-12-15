/* iban_font.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// The font IBANs are shown in (`crate::iban_text`): the capital letters and
// digits of Adwaita Mono, plus a wide form of each with a gap on its right.
// `build-aux/iban-font/build.py` makes it; it is installed with the app's
// data and known to this process only, never to the desktop.

use std::cell::Cell;
use std::path::Path;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::config::PKGDATADIR;

/// The font's family name.
pub(crate) const FAMILY: &str = "Kontofux IBAN";

/// The font's copyright notices, its source's (adwaita-fonts) included.
pub(crate) const COPYRIGHT: &str = "\
© 2026 The Kontofux contributors
© 2016 The Inter Project Authors (https://github.com/rsms/inter)
© 2015-2025 Renzhi Li (aka. Belleve Invis, belleve@typeof.net)
© 2025 Jamie Gravendeel (https://jamie.garden)
© 2025 Florian Müllner";

/// The OpenType feature that gives a character its wide form, as Pango
/// takes it: the font's stylistic set 1.
pub(crate) const WIDE_FORMS: &str = "ss01";

/// The font file, in the app's data directory.
const FILE: &str = "fonts/KontofuxIBAN-Regular.ttf";

thread_local! {
    /// Whether the font is there. By thread, like the font map it is in
    /// (`pango_cairo_font_map_get_default`); widgets have just the one.
    static LOADED: Cell<bool> = const { Cell::new(false) };
}

/// Whether the font can be used. Without it IBANs are shown like any other
/// text.
pub(crate) fn is_loaded() -> bool {
    LOADED.get()
}

/// Loads the installed font, on GTK's thread and before the first widget
/// is made (about a millisecond).
pub(crate) fn load_installed() {
    load_or_warn(&installed_file());
    // When fonts are installed or removed while the app runs, GTK makes
    // Pango read the list of fonts anew, and Pango from 1.57 on forgets the
    // ones added to it. GTK's own handler of this property runs first, and
    // nothing is laid out in between.
    if let Some(settings) = gtk::Settings::default() {
        settings.connect_gtk_fontconfig_timestamp_notify(|_| {
            if is_loaded() && !is_listed() {
                load_or_warn(&installed_file());
            }
        });
    }
}

fn installed_file() -> std::path::PathBuf {
    Path::new(PKGDATADIR).join(FILE)
}

fn load_or_warn(file: &Path) {
    if load(file).is_err() {
        // Not the error: it names the path, which may be in a home
        // directory.
        log::warn!("Could not load {FILE}: IBANs are shown without gaps");
    }
}

/// Adds the font in `file` to the fonts of this thread's widgets.
pub(crate) fn load(file: &Path) -> Result<(), glib::Error> {
    // Pango also takes a damaged file, in which it then finds no font.
    let result = pangocairo::FontMap::default().add_font_file(file).and_then(|()| {
        let damaged = || glib::Error::new(gio::IOErrorEnum::InvalidData, "the file doesn't hold the font");
        is_listed().then_some(()).ok_or_else(damaged)
    });
    LOADED.set(result.is_ok());
    result
}

/// Whether the font map (still) has the font.
fn is_listed() -> bool {
    pangocairo::FontMap::default().list_families().iter().any(|family| family.name() == FAMILY)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::display_test::with_fonts;
    use gtk::pango;

    /// The font in the source tree.
    pub(crate) fn source_file() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets").join(FILE)
    }

    /// Runs `test` as if the font hadn't loaded (on the thread of
    /// `display_test`, where it has).
    pub(crate) fn without_font<R>(test: impl FnOnce() -> R) -> R {
        LOADED.set(false);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(test));
        LOADED.set(true);
        result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    /// The font size the tests lay text out in, in pixels: the font's own
    /// units, so that nothing is rounded.
    const UNITS: i32 = 1000;

    /// A character as laid out, in font units: its glyph's number, how far
    /// the next one is, and where its ink starts and how wide it is.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Shape {
        glyph: u32,
        advance: i32,
        ink: (i32, i32),
    }

    fn layout(text: &str, attributes: &[pango::Attribute]) -> pango::Layout {
        let layout = pango::Layout::new(&pangocairo::FontMap::default().create_context());
        let mut font = pango::FontDescription::from_string(FAMILY);
        font.set_absolute_size(f64::from(UNITS * pango::SCALE));
        layout.set_font_description(Some(&font));
        let list = pango::AttrList::new();
        attributes.iter().for_each(|attribute| list.insert(attribute.clone()));
        layout.set_attributes(Some(&list));
        layout.set_text(text);
        layout
    }

    /// `character` as the font has it, in its wide form if `wide`.
    fn shape(character: char, wide: bool) -> Shape {
        let features: Option<pango::Attribute> = wide.then(|| pango::AttrFontFeatures::new(WIDE_FORMS).into());
        let layout = layout(&character.to_string(), features.as_slice());
        assert_eq!(layout.unknown_glyphs_count(), 0, "{character}");
        let run = layout.iter().run_readonly().expect("the text has one run");
        let family = run.item().analysis().font().describe().family().map(String::from);
        assert_eq!(family.as_deref(), Some(FAMILY), "{character} comes from another font");
        let (ink, logical) = layout.extents();
        let units = |value: i32| value / pango::SCALE;
        Shape {
            glyph: run.glyph_string().glyph_info()[0].glyph(),
            advance: units(logical.width()),
            ink: (units(ink.x()), units(ink.width())),
        }
    }

    #[test]
    fn every_character_of_an_iban_has_a_wide_form_with_a_gap_on_its_right_only() {
        with_fonts(|| {
            for character in ('A'..='Z').chain('0'..='9') {
                let normal = shape(character, false);
                let wide = shape(character, true);

                assert_eq!(normal.advance, 600, "{character}: one width for all");
                assert_ne!(wide.glyph, normal.glyph, "{character}");
                assert_eq!(wide.advance, normal.advance + 340, "{character}");
                assert_eq!(wide.ink, normal.ink, "{character} stays where it is");
                let (left, width) = normal.ink;
                assert!(left >= 0 && width > 0 && left + width <= normal.advance, "{character}: {normal:?}");
            }
        });
    }

    #[test]
    fn a_line_is_as_tall_as_in_gnomes_interface_font() {
        with_fonts(|| {
            let layout = layout("DE02", &[]);

            // Adwaita Sans: 0.969 of the font size above the baseline, 0.241
            // below it.
            assert_eq!(layout.baseline() / pango::SCALE, 969);
            assert_eq!(layout.size().1 / pango::SCALE, 969 + 241);
        });
    }

    #[test]
    fn a_missing_or_broken_font_is_an_error_and_is_not_used() {
        with_fonts(|| {
            assert!(is_loaded() && is_listed());
            let no_font = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
            for file in [Path::new("/nonexistent/font.ttf"), &no_font] {
                let (result, used) = without_font(|| {
                    LOADED.set(true);
                    (load(file), is_loaded())
                });

                assert!(result.is_err(), "{}", file.display());
                assert!(!used, "{}", file.display());
            }
        });
    }

    /// A font once loaded is there for the whole process, so this needs one
    /// of its own: the test starts itself again.
    #[test]
    fn a_damaged_font_is_an_error_and_is_not_used() {
        const DAMAGED: &str = "KONTOFUX_TEST_DAMAGED_FONT";
        if let Some(damaged) = std::env::var_os(DAMAGED) {
            assert!(load(Path::new(&damaged)).is_err());
            assert!(!is_loaded());
            load(&source_file()).expect("the whole font loads");
            assert!(is_loaded());
            return;
        }
        let damaged = std::env::temp_dir().join(format!("kontofux-damaged-font-{}.ttf", std::process::id()));
        let font = std::fs::read(source_file()).unwrap();
        std::fs::write(&damaged, &font[..font.len() / 2]).unwrap();

        let name = "iban_font::tests::a_damaged_font_is_an_error_and_is_not_used";
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(DAMAGED, &damaged)
            .output();
        let _ = std::fs::remove_file(&damaged);

        let run = run.unwrap();
        let output = String::from_utf8_lossy(&run.stdout).into_owned() + &String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success() && output.contains("1 passed"), "{output}");
    }

    /// The licence asks that every copy carries the notices.
    #[test]
    fn the_notices_shown_are_those_of_the_installed_licence() {
        let licence = std::fs::read_to_string(source_file().with_file_name("KontofuxIBAN-LICENSE.txt")).unwrap();

        let notices: Vec<String> = licence
            .lines()
            .map_while(|line| line.strip_prefix("Copyright (c) "))
            .map(|notice| format!("© {}", notice.replacen(", ", " ", 1)))
            .collect();

        assert_eq!(notices.join("\n"), COPYRIGHT);
        assert!(licence.contains("SIL OPEN FONT LICENSE Version 1.1"));
    }

    #[test]
    fn the_font_is_installed_where_it_is_looked_for() {
        let meson = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("meson.build")).unwrap();

        assert!(meson.contains(&format!("meson.project_source_root() / 'assets/{FILE}'")));
        assert!(meson.contains("install_dir: pkgdatadir / 'fonts'"));
        assert!(FILE.starts_with("fonts/"));
    }
}
