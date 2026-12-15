/* i18n.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Translations of the shared code, and the languages the app offers (with
//! the month names and currency symbols, which depend on them or on
//! nothing). The texts are English msgids of the one catalog every Kontofux
//! app uses (`po/`), marked with the gettext functions below. They have the gettext library's names and arguments, so
//! `xgettext` extracts these files like the GNOME app's (the files are
//! listed in `po/POTFILES.in`).
//!
//! The app installs a [`Translator`] once at start-up, right after it has
//! chosen the language (the GNOME app: gettext, set up by its `i18n::init`).
//! Without one every text stays the English msgid, and the singular is used
//! for exactly one (`n == 1`): what the tests see.

use std::fmt;
use std::sync::OnceLock;

use kontofux_core::Language;

/// Looks texts up in the app's message catalog. Called from any thread
/// (texts are also made on worker threads).
pub trait Translator: Send + Sync {
    /// The translation of `msgid`, or `msgid` itself.
    fn gettext(&self, msgid: &str) -> String;
    /// The translation of `msgid` or `msgid_plural`, whichever form the
    /// language uses for `n`.
    fn ngettext(&self, msgid: &str, msgid_plural: &str, n: u32) -> String;
    /// The translation of `msgid` in `context`.
    fn pgettext(&self, context: &str, msgid: &str) -> String;
    /// [`Translator::ngettext`] in `context`.
    fn npgettext(&self, context: &str, msgid: &str, msgid_plural: &str, n: u32) -> String;
}

/// The translator in use, once installed.
static TRANSLATOR: OnceLock<&'static dyn Translator> = OnceLock::new();

/// A translator was installed already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranslatorAlreadySet;

impl fmt::Display for TranslatorAlreadySet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a translator is installed already")
    }
}

impl std::error::Error for TranslatorAlreadySet {}

/// Installs `translator` for the rest of the process. Once, at start-up,
/// before anything is translated: the language is fixed per run.
pub fn set_translator(translator: &'static dyn Translator) -> Result<(), TranslatorAlreadySet> {
    TRANSLATOR.set(translator).map_err(|_| TranslatorAlreadySet)
}

fn translator() -> Option<&'static dyn Translator> {
    TRANSLATOR.get().copied()
}

/// The translation of `msgid`.
pub fn gettext(msgid: impl AsRef<str>) -> String {
    let msgid = msgid.as_ref();
    match translator() {
        Some(translator) => translator.gettext(msgid),
        None => msgid.to_owned(),
    }
}

/// The translation of `msgid` (singular) or `msgid_plural` for `n`.
pub fn ngettext(msgid: impl AsRef<str>, msgid_plural: impl AsRef<str>, n: u32) -> String {
    let (msgid, msgid_plural) = (msgid.as_ref(), msgid_plural.as_ref());
    match translator() {
        Some(translator) => translator.ngettext(msgid, msgid_plural, n),
        None => untranslated_plural(msgid, msgid_plural, n).to_owned(),
    }
}

/// The translation of `msgid` in `context`, which tells apart texts that
/// are the same in English (e.g. "May" the month and the verb).
pub fn pgettext(context: impl AsRef<str>, msgid: impl AsRef<str>) -> String {
    let (context, msgid) = (context.as_ref(), msgid.as_ref());
    match translator() {
        Some(translator) => translator.pgettext(context, msgid),
        None => msgid.to_owned(),
    }
}

/// [`ngettext`] in `context`.
pub fn npgettext(context: impl AsRef<str>, msgid: impl AsRef<str>, msgid_plural: impl AsRef<str>, n: u32) -> String {
    let (context, msgid, msgid_plural) = (context.as_ref(), msgid.as_ref(), msgid_plural.as_ref());
    match translator() {
        Some(translator) => translator.npgettext(context, msgid, msgid_plural, n),
        None => untranslated_plural(msgid, msgid_plural, n).to_owned(),
    }
}

/// The English form for `n`.
fn untranslated_plural<'a>(msgid: &'a str, msgid_plural: &'a str, n: u32) -> &'a str {
    if n == 1 {
        msgid
    } else {
        msgid_plural
    }
}

/// Marks a string as translatable without translating it — a pure
/// extraction hint for `xgettext`, which is a default keyword (part of
/// standard GNU gettext) recognized like `gettext`/`pgettext`/etc, but
/// unlike those it does nothing at runtime.
///
/// Needed for `const` tables of (value, label) pairs read back out through
/// a variable (e.g. the GNOME app's `account_dialog::ACCOUNT_TYPES`,
/// `settings_dialog::DECIMAL_SEPARATORS`): `xgettext` can only see string
/// *literals* passed directly to a keyword function, so a later
/// `gettext(*label)` call — `label` being a variable — is invisible to it.
/// Wrapping each literal in the table declaration with this marks it for
/// extraction; the actual translation still happens at the point of use,
/// via that ordinary `gettext()` call, which works with a runtime value
/// just fine.
pub const fn gettext_noop(msgid: &'static str) -> &'static str {
    msgid
}

/// One entry in the Preferences window's Language dropdown.
pub struct LanguageInfo {
    pub language: Language,
    /// The gettext `LANGUAGE` value that selects this language's catalog
    /// (see the GNOME app's `i18n::init`) — matches a `po/<locale_code>.po` file name,
    /// except for English, which needs no catalog since it's the language
    /// the source strings are already written in.
    pub(crate) locale_code: &'static str,
    /// Shown in the dropdown in the language's own name (e.g. "Deutsch"
    /// for German), never translated: the standard convention for
    /// language pickers, so a user's own language stays legible no matter
    /// which language happens to be active right now.
    pub native_name: &'static str,
}

/// Every language the app can be switched to besides the system's
/// (`Language::System`, the default). To add another one: add a
/// variant to `kontofux_core::settings::Language`, add its entry here, add
/// its locale code to `po/LINGUAS`, and add the matching `po/<code>.po`
/// translation file (`ninja kontofux-pot` / `msginit` to get started).
pub const AVAILABLE_LANGUAGES: &[LanguageInfo] = &[
    LanguageInfo { language: Language::English, locale_code: "en", native_name: "English" },
    LanguageInfo { language: Language::German, locale_code: "de", native_name: "Deutsch" },
];

/// The gettext `LANGUAGE` value for `language` (see [`LanguageInfo`]);
/// `None` for the system's language, which gettext finds itself.
pub fn locale_code(language: Language) -> Option<&'static str> {
    if language == Language::System {
        return None;
    }
    Some(AVAILABLE_LANGUAGES.iter().find(|info| info.language == language).map_or("en", |info| info.locale_code))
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
pub fn month_abbr(month: u32) -> String {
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
pub fn currency_symbol(code: &str) -> String {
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

    // No test installs a translator: the texts of every test in this crate
    // are the msgids. (The texts below are variables, not literals, so that
    // `xgettext` doesn't take them for the app's.)

    #[test]
    fn without_a_translator_texts_are_the_msgids() {
        let (context, msgid) = ("a context", "A text");
        assert_eq!(gettext(msgid), msgid);
        assert_eq!(gettext(String::from(msgid)), msgid);
        assert_eq!(pgettext(context, msgid), msgid);
        assert_eq!(gettext_noop(msgid), msgid);
    }

    #[test]
    fn without_a_translator_exactly_one_is_singular() {
        let (context, one, many) = ("a context", "{n} day", "{n} days");
        for (n, form) in [(0, many), (1, one), (2, many), (u32::MAX, many)] {
            assert_eq!(ngettext(one, many, n), form, "{n}");
            assert_eq!(npgettext(context, one, many, n), form, "{n}");
        }
    }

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
