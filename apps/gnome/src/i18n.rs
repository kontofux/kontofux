/* i18n.rs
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

// The one place that ties the app's `Settings::language` to actual gettext
// behavior. The translated *text* itself lives entirely in `po/*.po` (see
// that directory for how to add a language); this module sets gettext up
// for the chosen language at startup and lets the shared code
// (`kontofux_app::i18n`, which also has the list of languages and the month
// names) translate through it.
//
// By default the desktop's language applies (gettext reads the locale);
// the user may choose another one in Preferences.
//
// The language is applied once per run, at startup: a change in
// Preferences takes effect after a restart (the Preferences window says
// so). Switching at runtime would mean changing the process environment
// (`LANGUAGE`) while GTK, GIO and worker threads may read it concurrently,
// which is undefined behaviour.

use gettextrs::{bind_textdomain_codeset, bindtextdomain, setlocale, textdomain, LocaleCategory};
use kontofux_app::dates;
use kontofux_app::i18n::locale_code;
use kontofux_core::{DateStyle, Language};

use crate::config::{GETTEXT_PACKAGE, LOCALEDIR};

/// Whether a `setlocale` result names the "C"/"POSIX" locale family, in
/// which GNU gettext ignores `LANGUAGE` (its `dcigettext.c` treats "C"
/// followed by nothing or a `.` as plain "C", so "C.UTF-8" counts too).
fn is_c_locale(name: Option<&[u8]>) -> bool {
    match name {
        Some(name) => name == b"C" || name == b"POSIX" || name.starts_with(b"C."),
        None => true,
    }
}

/// Whether the texts need another base locale than the environment gives
/// them: `messages` is what the C library made of it, `chosen` the
/// environment's `LC_MESSAGES`. If that names a locale, `LANG` can't change
/// the texts, only what else it decides (dates, numbers, sorting).
fn needs_base_locale(messages: Option<&[u8]>, chosen: Option<&str>) -> bool {
    is_c_locale(messages) && chosen.is_none_or(str::is_empty)
}

/// Every category the app or its libraries use, for a locale that can't be
/// set as a whole.
const CATEGORIES: [LocaleCategory; 6] = [
    LocaleCategory::LcCType,
    LocaleCategory::LcCollate,
    LocaleCategory::LcMessages,
    LocaleCategory::LcMonetary,
    LocaleCategory::LcNumeric,
    LocaleCategory::LcTime,
];

/// Sets the locale the environment names and returns the one of the
/// messages.
///
/// If the system lacks the data of one category's locale (a Flatpak runtime
/// only has those of the installed languages, e.g. none for `LC_TIME=fr_FR`
/// next to English texts), the C library sets none at all; each category is
/// then set by itself, so that only that one stays "C".
///
/// # Safety
///
/// As [`init`].
unsafe fn set_locale() -> Option<Vec<u8>> {
    // SAFETY: single-threaded, guaranteed by the caller.
    unsafe {
        if setlocale(LocaleCategory::LcAll, "").is_none() {
            for category in CATEGORIES {
                setlocale(category, "");
            }
        }
        setlocale(LocaleCategory::LcMessages, "")
    }
}

/// The locale the user set for dates, from the variables that name it, in
/// the order the C library takes them.
fn date_locale(variable: impl Fn(&str) -> Option<String>) -> Option<String> {
    ["LC_ALL", "LC_TIME", "LANG"].into_iter().find_map(|name| variable(name).filter(|value| !value.is_empty()))
}

/// The style of the system's dates: GLib writes a sample day in the locale's
/// format if its data is there, else the locale's name tells.
///
/// # Safety
///
/// As [`init`]; call it before anything but the environment decides the
/// locale.
unsafe fn system_date_style() -> Option<DateStyle> {
    let locale = date_locale(|name| std::env::var(name).ok())?;
    // SAFETY: single-threaded, guaranteed by the caller.
    let has_data = unsafe { setlocale(LocaleCategory::LcTime, "") }.is_some();
    let sample = || crate::dates::to_glib(dates::sample_day())?.format("%x").ok();
    let sample = if has_data { sample() } else { None };
    dates::system_style(&locale, sample.as_deref())
}

/// Sets up the locale and gettext for this run: the system's language, or
/// `language`'s catalog selected independently of the system locale. The
/// language stays fixed until the app is restarted. Also installs the
/// translator of the shared code (`kontofux_app::i18n`) and tells it the
/// system's date format, which is independent of the language (`LC_TIME`).
///
/// Selects the catalog through the `LANGUAGE` environment variable rather
/// than `setlocale(LC_MESSAGES, ...)`: `LANGUAGE` only requires a matching
/// `.mo` catalog under the bound text domain, while `setlocale` would also
/// require that exact locale (e.g. `de_DE.UTF-8`) to be installed, which
/// minimal or sandboxed systems often lack. As GNU gettext ignores
/// `LANGUAGE` in the "C" locale, a system without any locale configured
/// gets `en_US.UTF-8` as base locale (only an anchor off "C", not a
/// language choice; if even that isn't installed, or `LC_MESSAGES` itself
/// asks for "C", the app shows the English source strings).
///
/// # Safety
///
/// Modifies the process environment, so no other thread may exist (or be
/// reading the environment, including C code calling `getenv`). Call it
/// from `main` before GTK/GLib are initialised and before anything spawns
/// a thread.
pub(crate) unsafe fn init(language: Language) {
    // SAFETY (the `setlocale` calls and `set_var`s): single-threaded,
    // guaranteed by the caller.
    let messages = unsafe { set_locale() };
    // Before the anchor below, which says nothing about the user's dates.
    dates::set_system_style(unsafe { system_date_style() });
    if needs_base_locale(messages.as_deref(), std::env::var("LC_MESSAGES").ok().as_deref()) {
        unsafe {
            std::env::set_var("LANG", "en_US.UTF-8");
            set_locale();
        }
    }
    if let Some(code) = locale_code(language) {
        unsafe { std::env::set_var("LANGUAGE", code) };
    }

    if let Err(e) = bindtextdomain(GETTEXT_PACKAGE, LOCALEDIR)
        .and_then(|_| bind_textdomain_codeset(GETTEXT_PACKAGE, "UTF-8"))
        .and_then(|_| textdomain(GETTEXT_PACKAGE))
    {
        // Not fatal: the app then shows the English source strings.
        log::error!("Could not set up translations: {e}");
    }
    // Here, not in `main`: the shared texts can't be left untranslated by
    // a forgotten or misplaced second call.
    install_translator();
}

/// The shared code's translator (`kontofux_app::i18n`): this app's gettext
/// catalog, as [`init`] set it up.
struct Gettext;

impl kontofux_app::i18n::Translator for Gettext {
    fn gettext(&self, msgid: &str) -> String {
        gettextrs::gettext(msgid)
    }

    fn ngettext(&self, msgid: &str, msgid_plural: &str, n: u32) -> String {
        gettextrs::ngettext(msgid, msgid_plural, n)
    }

    fn pgettext(&self, context: &str, msgid: &str) -> String {
        gettextrs::pgettext(context, msgid)
    }

    fn npgettext(&self, context: &str, msgid: &str, msgid_plural: &str, n: u32) -> String {
        gettextrs::npgettext(context, msgid, msgid_plural, n)
    }
}

/// Lets the shared code translate its texts through gettext. Called once,
/// at the end of [`init`]: one domain, one catalog for both crates.
fn install_translator() {
    static GETTEXT: Gettext = Gettext;
    if let Err(e) = kontofux_app::i18n::set_translator(&GETTEXT) {
        log::error!("Could not set up translations of the shared texts: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_locale_family_is_recognised() {
        for name in [&b"C"[..], b"POSIX", b"C.UTF-8", b"C.utf8"] {
            assert!(is_c_locale(Some(name)), "{}", String::from_utf8_lossy(name));
        }
        assert!(is_c_locale(None));
        for name in [&b"de_DE.UTF-8"[..], b"en_US.UTF-8", b"Ca_ES"] {
            assert!(!is_c_locale(Some(name)), "{}", String::from_utf8_lossy(name));
        }
    }

    #[test]
    fn a_base_locale_is_only_for_texts_nobody_chose_one_for() {
        assert!(needs_base_locale(Some(b"C"), None) && needs_base_locale(None, Some("")));
        assert!(!needs_base_locale(Some(b"de_DE.UTF-8"), None));
        assert!(!needs_base_locale(Some(b"C"), Some("C")) && !needs_base_locale(None, Some("xx_XX.UTF-8")));
    }

    /// `LC_MESSAGES=C` means untranslated texts, not American numbers.
    #[test]
    fn texts_in_the_c_locale_leave_the_other_categories_alone() {
        if is_child() {
            // SAFETY: only this test runs in this process, on one thread.
            let (before, after) = unsafe {
                let number = || setlocale(LocaleCategory::LcNumeric, "");
                let before = number();
                init(Language::System);
                (before, number())
            };
            assert_eq!(std::env::var("LANG").as_deref(), Ok("de_DE.UTF-8"));
            assert_eq!(before, after);
            return;
        }
        run_child(
            "texts_in_the_c_locale_leave_the_other_categories_alone",
            &[("LANG", "de_DE.UTF-8"), ("LC_MESSAGES", "C")],
        );
    }

    #[test]
    fn the_locale_for_dates_is_named_by_the_first_variable_set() {
        let named = |set: &'static [(&str, &str)]| {
            date_locale(|name| set.iter().find(|(variable, _)| *variable == name).map(|(_, value)| value.to_string()))
        };
        let system = &[("LANG", "en_US.UTF-8"), ("LC_TIME", "de_DE.UTF-8")];
        assert_eq!(named(system).as_deref(), Some("de_DE.UTF-8"));
        let one_for_all = &[("LANG", "en_US.UTF-8"), ("LC_TIME", "de_DE.UTF-8"), ("LC_ALL", "sv_SE.UTF-8")];
        assert_eq!(named(one_for_all).as_deref(), Some("sv_SE.UTF-8"));
        assert_eq!(named(&[("LANG", "en_US.UTF-8"), ("LC_TIME", ""), ("LC_ALL", "")]).as_deref(), Some("en_US.UTF-8"));
        assert_eq!(named(&[]), None);
    }

    /// The variable that makes a test process the child of the tests below,
    /// which set the locale of a whole process.
    const LOCALE_CHILD: &str = "KONTOFUX_LOCALE_TEST";

    fn is_child() -> bool {
        std::env::var_os(LOCALE_CHILD).is_some()
    }

    /// Runs the test `name` of this module alone in a process with only the
    /// locale variables `locale`.
    fn run_child(name: &str, locale: &[(&str, &str)]) {
        let mut child = std::process::Command::new(std::env::current_exe().expect("the test binary"));
        child.args(["--exact", &format!("i18n::tests::{name}"), "--nocapture", "--test-threads=1"]);
        for variable in ["LC_ALL", "LC_CTYPE", "LC_TIME", "LC_MESSAGES", "LC_NUMERIC", "LC_MONETARY", "LC_COLLATE"] {
            child.env_remove(variable);
        }
        let output = child
            .env_remove("LANG")
            .env_remove("LANGUAGE")
            .envs(locale.iter().copied())
            .env(LOCALE_CHILD, "1")
            .output()
            .expect("the test binary runs");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{locale:?}: {stdout}{}", String::from_utf8_lossy(&output.stderr));
        assert!(stdout.contains("1 passed"), "{locale:?}: the child ran the test: {stdout}");
    }

    /// The date format is the one of `LC_TIME`, not of the texts, also where
    /// the system has no data for it (`xx` stands for such a language, which
    /// only the name could tell; German dates are known by name). The other
    /// categories are set even then.
    #[test]
    fn the_date_format_follows_lc_time_even_without_its_data() {
        use kontofux_app::dates::format_date;
        let day = kontofux_core::Date::new(2026, 12, 28).unwrap();
        if is_child() {
            // SAFETY: only this test runs in this process, on one thread.
            let (messages, has_english) = unsafe {
                init(Language::System);
                let messages = setlocale(LocaleCategory::LcMessages, "");
                // Both languages used below end there, and a small system
                // (a container) may not have it.
                (messages, setlocale(LocaleCategory::LcMessages, "en_US.UTF-8").is_some())
            };
            assert_eq!(format_date(day), std::env::var("EXPECTED").unwrap());
            assert!(messages.is_some() || !has_english, "the language of the texts is set");
            return;
        }
        for (lang, time, expected) in [
            ("en_US.UTF-8", "de_DE.UTF-8", "28.12.2026"),
            // No system has the data of this one.
            ("en_US.UTF-8", "de_XX.UTF-8", "28.12.2026"),
            ("C.UTF-8", "en_ZZ.UTF-8", "28/12/2026"),
            ("C.UTF-8", "sv_XX.UTF-8", "2026-12-28"),
            ("en_US.UTF-8", "xx_XX.UTF-8", "2026-12-28"),
            // Nobody's choice: the language's, not the United States'.
            ("C.UTF-8", "C.UTF-8", "2026-12-28"),
        ] {
            run_child(
                "the_date_format_follows_lc_time_even_without_its_data",
                &[("LANG", lang), ("LC_TIME", time), ("EXPECTED", expected)],
            );
        }
    }

    /// What `kontofux_app` knows about locales by name is what the C library
    /// says of those installed here (on some systems only a few).
    #[test]
    fn the_formats_known_by_name_are_the_installed_ones() {
        if is_child() {
            let sample = crate::dates::to_glib(dates::sample_day()).unwrap();
            let names = std::env::var("LOCALES").unwrap();
            let mut compared = 0;
            for name in names.split_whitespace() {
                // SAFETY: only this test runs in this process, on one thread.
                if unsafe { setlocale(LocaleCategory::LcTime, name) }.is_none() {
                    continue;
                }
                let written = sample.format("%x").unwrap();
                let read = dates::system_style(name, Some(&written));
                if let Some(known) = dates::system_style(name, None) {
                    assert_eq!(read, Some(known), "{name} writes {written}");
                    compared += 1;
                }
            }
            eprintln!("{compared} locales compared");
            return;
        }
        let Ok(output) = std::process::Command::new("locale").arg("-a").output() else {
            eprintln!("skipped: no list of locales");
            return;
        };
        let utf8 = |name: &&str| name.to_ascii_lowercase().replace('-', "").contains("utf8");
        let all = String::from_utf8_lossy(&output.stdout).into_owned();
        let names: Vec<&str> = all.lines().filter(utf8).collect();
        run_child(
            "the_formats_known_by_name_are_the_installed_ones",
            &[("LANG", "C.UTF-8"), ("LOCALES", &names.join(" "))],
        );
    }

    fn repo_root() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn potfiles() -> Vec<String> {
        let path = repo_root().join("po/POTFILES.in");
        let content =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        content.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_owned).collect()
    }

    /// The files under `dir` (relative to the repository, recursively) with
    /// `extension` that contain `marker`, relative to the repository.
    fn files_containing(dir: &str, extension: &str, marker: &str, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(repo_root().join(dir)).unwrap() {
            let path = entry.unwrap().path();
            let name = format!("{dir}/{}", path.file_name().unwrap().to_string_lossy());
            if path.is_dir() {
                files_containing(&name, extension, marker, found);
            } else if path.extension().is_some_and(|e| e == extension)
                && std::fs::read_to_string(&path).unwrap().contains(marker)
            {
                found.push(name);
            }
        }
    }

    /// The source files with translatable strings: this crate's and
    /// kontofux-app's, whose texts are in the same catalog.
    fn files_with_translatable_strings() -> Vec<String> {
        let mut found = Vec::new();
        for (dir, extension, marker) in [
            ("apps/gnome/src", "rs", "gettext("),
            ("apps/gnome/resources", "ui", "translatable=\"yes\""),
            ("crates/kontofux-app/src", "rs", "gettext("),
        ] {
            files_containing(dir, extension, marker, &mut found);
        }
        assert!(found.iter().any(|file| file.starts_with("crates/")), "kontofux-app's files are searched");
        found.sort();
        found
    }

    #[test]
    fn every_file_with_translatable_strings_is_in_potfiles() {
        // Strings in files missing from POTFILES.in never reach the
        // translators (and xgettext gives no warning).
        let listed = potfiles();
        let missing: Vec<_> = files_with_translatable_strings().into_iter().filter(|f| !listed.contains(f)).collect();
        assert!(missing.is_empty(), "add to po/POTFILES.in: {missing:?}");
        for file in &listed {
            assert!(repo_root().join(file).is_file(), "po/POTFILES.in lists a missing file: {file}");
        }
    }

    /// The string literals passed directly to a gettext-family call
    /// starting at `call` (`gettext("a")`, `pgettext("ctx", "b")`,
    /// `ngettext("c", "d", n)`), as written in the source.
    fn literal_arguments(call: &str) -> Vec<&str> {
        let mut literals = Vec::new();
        let mut rest = &call[call.find('(').map_or(call.len(), |i| i + 1)..];
        while let Some(body) = rest.trim_start().strip_prefix('"') {
            // Up to the closing quote, skipping escaped characters.
            let mut escaped = false;
            let Some(end) = body.char_indices().find_map(|(i, c)| {
                let closes = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                closes.then_some(i)
            }) else {
                break;
            };
            literals.push(&body[..end]);
            match body[end + 1..].trim_start().strip_prefix(',') {
                Some(after_comma) => rest = after_comma,
                None => break,
            }
        }
        literals
    }

    #[test]
    fn literal_arguments_are_found() {
        assert_eq!(literal_arguments("gettext(\"a \\\"b\\\"\")"), ["a \\\"b\\\""]);
        assert_eq!(literal_arguments("pgettext(\"ctx\", \"Jan\")"), ["ctx", "Jan"]);
        assert_eq!(literal_arguments("ngettext(\"{} x\",\n \"{} xs\", n)"), ["{} x", "{} xs"]);
        assert_eq!(literal_arguments("gettext(*label) + \"not an argument\""), Vec::<&str>::new());
        // What the guard below looks for: a backslash-newline in a literal.
        let continued = literal_arguments("gettext(\"first \\\n     second\")");
        assert!(continued[0].contains("\\\n"), "{continued:?}");
    }

    #[test]
    fn translatable_literals_are_not_line_continued() {
        // xgettext parses Rust as C, which keeps the indentation after a
        // `\`-newline in the msgid, so the runtime lookup (where Rust drops
        // it) would never find the translation.
        for file in potfiles().iter().filter(|f| f.ends_with(".rs")) {
            let source = std::fs::read_to_string(repo_root().join(file)).unwrap();
            for (start, _) in source.match_indices("gettext(") {
                for literal in literal_arguments(&source[start..]) {
                    assert!(!literal.contains("\\\n"), "{file}: line-continued gettext literal: {literal}");
                }
            }
        }
    }
}
