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
// that directory for how to add a language); this module only holds the
// small, code-side bits that can't live in a `.po` file: which languages
// the Preferences window offers, how gettext is set up for one of them at
// startup, and the couple of translated strings (month names) that
// `kontofux-core` can't own itself since it has no gettext dependency by
// design.
//
// By default the desktop's language applies (gettext reads the locale);
// the user may choose another one in Preferences.
//
// The language is applied once per run, at startup: a change in
// Preferences takes effect after a restart (the Preferences window says
// so). Switching at runtime would mean changing the process environment
// (`LANGUAGE`) while GTK, GIO and worker threads may read it concurrently,
// which is undefined behaviour.

use gettextrs::{bind_textdomain_codeset, bindtextdomain, gettext, pgettext, setlocale, textdomain, LocaleCategory};
use kontofux_core::Language;

use crate::config::{GETTEXT_PACKAGE, LOCALEDIR};

/// Marks a string as translatable without translating it — a pure
/// extraction hint for `xgettext`, which is a default keyword (part of
/// standard GNU gettext) recognized like `gettext`/`pgettext`/etc, but
/// unlike those it does nothing at runtime.
///
/// Needed for `const` tables of (value, label) pairs read back out through
/// a variable (e.g. `account_dialog::ACCOUNT_TYPES`,
/// `settings_dialog::DECIMAL_SEPARATORS`): `xgettext` can only see string
/// *literals* passed directly to a keyword function, so a later
/// `gettext(*label)` call — `label` being a variable — is invisible to it.
/// Wrapping each literal in the table declaration with this marks it for
/// extraction; the actual translation still happens at the point of use,
/// via that ordinary `gettext()` call, which works with a runtime value
/// just fine.
pub(crate) const fn gettext_noop(msgid: &'static str) -> &'static str {
    msgid
}

/// One entry in the Preferences window's Language dropdown.
pub(crate) struct LanguageInfo {
    pub(crate) language: Language,
    /// The gettext `LANGUAGE` value that selects this language's catalog
    /// (see `init`) — matches a `po/<locale_code>.po` file name,
    /// except for English, which needs no catalog since it's the language
    /// the source strings are already written in.
    pub(crate) locale_code: &'static str,
    /// Shown in the dropdown in the language's own name (e.g. "Deutsch"
    /// for German), never translated: the standard convention for
    /// language pickers, so a user's own language stays legible no matter
    /// which language happens to be active right now.
    pub(crate) native_name: &'static str,
}

/// Every language the app can be switched to besides the system's
/// (`Language::System`, the default). To add another one: add a
/// variant to `kontofux_core::settings::Language`, add its entry here, add
/// its locale code to `po/LINGUAS`, and add the matching `po/<code>.po`
/// translation file (`ninja kontofux-pot` / `msginit` to get started).
pub(crate) const AVAILABLE_LANGUAGES: &[LanguageInfo] = &[
    LanguageInfo { language: Language::English, locale_code: "en", native_name: "English" },
    LanguageInfo { language: Language::German, locale_code: "de", native_name: "Deutsch" },
];

/// The gettext `LANGUAGE` value for `language` (see [`LanguageInfo`]);
/// `None` for the system's language, which gettext finds itself.
fn locale_code(language: Language) -> Option<&'static str> {
    if language == Language::System {
        return None;
    }
    Some(AVAILABLE_LANGUAGES.iter().find(|info| info.language == language).map_or("en", |info| info.locale_code))
}

/// Whether a `setlocale` result names the "C"/"POSIX" locale family, in
/// which GNU gettext ignores `LANGUAGE` (its `dcigettext.c` treats "C"
/// followed by nothing or a `.` as plain "C", so "C.UTF-8" counts too).
fn is_c_locale(name: Option<&[u8]>) -> bool {
    match name {
        Some(name) => name == b"C" || name == b"POSIX" || name.starts_with(b"C."),
        None => true,
    }
}

/// Sets up the locale and gettext for this run: the system's language, or
/// `language`'s catalog selected independently of the system locale. The
/// language stays fixed until the app is restarted.
///
/// Selects the catalog through the `LANGUAGE` environment variable rather
/// than `setlocale(LC_MESSAGES, ...)`: `LANGUAGE` only requires a matching
/// `.mo` catalog under the bound text domain, while `setlocale` would also
/// require that exact locale (e.g. `de_DE.UTF-8`) to be installed, which
/// minimal or sandboxed systems often lack. As GNU gettext ignores
/// `LANGUAGE` in the "C" locale, a system without any locale configured
/// gets `en_US.UTF-8` as base locale (only an anchor off "C", not a
/// language choice; if even that isn't installed, the app shows the
/// English source strings).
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
    if is_c_locale(unsafe { setlocale(LocaleCategory::LcAll, "") }.as_deref()) {
        unsafe {
            std::env::set_var("LANG", "en_US.UTF-8");
            setlocale(LocaleCategory::LcAll, "");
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
/// right after [`init`]: one domain, one catalog for both crates.
pub(crate) fn install_translator() {
    static GETTEXT: Gettext = Gettext;
    if let Err(e) = kontofux_app::i18n::set_translator(&GETTEXT) {
        log::error!("Could not set up translations of the shared texts: {e}");
    }
}

/// Localized full month name ("January".."December"), for spots like the
/// transaction list's month headers and the financial summary's period
/// label.
pub(crate) fn month_name(month: u32) -> String {
    match month {
        1 => gettext("January"),
        2 => gettext("February"),
        3 => gettext("March"),
        4 => gettext("April"),
        5 => gettext("May"),
        6 => gettext("June"),
        7 => gettext("July"),
        8 => gettext("August"),
        9 => gettext("September"),
        10 => gettext("October"),
        11 => gettext("November"),
        12 => gettext("December"),
        _ => gettext("Unknown"),
    }
}

/// Localized abbreviated month name ("Jan".."Dec"), for the space-constrained
/// balance chart's axis labels. Uses a translator context (`pgettext`)
/// since three-letter abbreviations are exactly the kind of short string
/// liable to collide with an unrelated word in another language.
pub(crate) fn month_abbr(month: u32) -> String {
    // The context argument has to be a literal at every call site, not a
    // shared variable: `xgettext` only extracts `pgettext`'s `msgctxt` when
    // it can read it statically, so factoring it out would silently drop
    // every one of these from the translation template.
    match month {
        1 => pgettext("month abbreviation", "Jan"),
        2 => pgettext("month abbreviation", "Feb"),
        3 => pgettext("month abbreviation", "Mar"),
        4 => pgettext("month abbreviation", "Apr"),
        5 => pgettext("month abbreviation", "May"),
        6 => pgettext("month abbreviation", "Jun"),
        7 => pgettext("month abbreviation", "Jul"),
        8 => pgettext("month abbreviation", "Aug"),
        9 => pgettext("month abbreviation", "Sep"),
        10 => pgettext("month abbreviation", "Oct"),
        11 => pgettext("month abbreviation", "Nov"),
        12 => pgettext("month abbreviation", "Dec"),
        _ => pgettext("month abbreviation", "?"),
    }
}

/// A display symbol for an ISO 4217 currency code, e.g. "EUR" -> "€". Falls
/// back to the code itself (with a trailing space, so it reads the same as
/// a symbol would: "120.00 USD" vs "120.00 $") for anything not in the
/// small set of currencies this app's users are likely to actually hold.
///
/// Deliberately not localized: currency symbols are the same string in
/// every language (unlike month names), so this has nothing for gettext to
/// translate.
pub(crate) fn currency_symbol(code: &str) -> String {
    match code {
        "EUR" => "€".to_string(),
        "USD" => "$".to_string(),
        "GBP" => "£".to_string(),
        "CHF" => "CHF".to_string(),
        "JPY" => "¥".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_variant_has_a_distinct_available_languages_entry() {
        for &language in &[Language::English, Language::German] {
            assert_eq!(AVAILABLE_LANGUAGES.iter().filter(|info| info.language == language).count(), 1);
        }
    }

    #[test]
    fn locale_codes() {
        assert_eq!(locale_code(Language::German), Some("de"));
        assert_eq!(locale_code(Language::English), Some("en"));
        // The locale decides; nothing overrides it.
        assert_eq!(locale_code(Language::System), None);
    }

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

    fn repo_root() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn potfiles() -> Vec<String> {
        let path = repo_root().join("po/POTFILES.in");
        let content =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        content.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(str::to_owned).collect()
    }

    /// The source files of this crate with translatable strings.
    fn files_with_translatable_strings() -> Vec<String> {
        let mut found = Vec::new();
        for (dir, extension, marker) in [("src", "rs", "gettext("), ("resources", "ui", "translatable=\"yes\"")] {
            let dir_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
            for entry in std::fs::read_dir(&dir_path).unwrap() {
                let path = entry.unwrap().path();
                if path.extension().is_some_and(|e| e == extension)
                    && std::fs::read_to_string(&path).unwrap().contains(marker)
                {
                    found.push(format!("apps/gnome/{dir}/{}", path.file_name().unwrap().to_string_lossy()));
                }
            }
        }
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

    #[test]
    fn available_languages_matches_po_linguas() {
        // Keeps the Preferences dropdown and `po/LINGUAS` from silently
        // drifting apart: every non-English entry here needs a matching
        // `.po` file to actually translate anything, and every language
        // listed in LINGUAS should be reachable from the dropdown.
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let linguas_path = manifest_dir.join("../../po/LINGUAS");
        let linguas = std::fs::read_to_string(&linguas_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", linguas_path.display()));
        let linguas_codes: Vec<&str> =
            linguas.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')).collect();

        let dropdown_codes: Vec<&str> =
            AVAILABLE_LANGUAGES.iter().map(|info| info.locale_code).filter(|&code| code != "en").collect();

        assert_eq!(
            linguas_codes, dropdown_codes,
            "po/LINGUAS and i18n::AVAILABLE_LANGUAGES (excluding English) must list the same \
             codes in the same order"
        );
    }
}
