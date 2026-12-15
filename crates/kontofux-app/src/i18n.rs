/* i18n.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Translations of the shared code. Its texts are English msgids of the one
//! catalog every Kontofux app uses (`po/`), marked with the gettext
//! functions below. They have the gettext library's names and arguments, so
//! `xgettext` extracts these files like the GNOME app's (the files are
//! listed in `po/POTFILES.in`).
//!
//! The app installs a [`Translator`] once at start-up, right after it has
//! chosen the language (the GNOME app: gettext, set up by its `i18n::init`).
//! Without one every text stays the English msgid, and the singular is used
//! for exactly one (`n == 1`): what the tests see.

use std::fmt;
use std::sync::OnceLock;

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
}
