/* extras.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A plugin's extras: further data of an account, its balances or a
//! transaction under the keys docs/plugins.md ("Extras") lists, each kept as
//! the Kontofux extras key it names (`KNOWN`, listed by [`known`]).
//!
//! The rules, so that a plugin of the world 1.0 can send what a later
//! Kontofux reads, and nothing reaches the app around the typed fields:
//!
//! - at most [`MAX_EXTRAS`] per account, account data or transaction; a key
//!   is lowercase ASCII letters, digits and `-` (a letter first), at most
//!   [`MAX_KEY_LEN`] bytes, each once; a value at most [`MAX_VALUE_LEN`]
//!   bytes: anything else fails the answer (these rules are 1.0's and stay);
//! - an extra under a key Kontofux adds itself (a key of its extras the
//!   helper may never send, such as `possible-duplicate`) is left out and
//!   logged (one line per answer, [`Tally`]);
//! - a known key's value must have its form (one line of plain text, a
//!   masked card number, an amount, a day): one that hasn't is left out and
//!   logged; a blank text or a zero amount says nothing;
//! - any other key is ignored: one a later Kontofux knows, or a field the
//!   records have (`card-holder`: the field counts).
//!
//! Leaving out instead of failing keeps a plugin working when a later
//! Kontofux reads a key the plugin already sends in another form, or makes
//! a key its own; nothing left out reaches the app either way. The
//! developer's runner and the test kit report them as errors.

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use kontofux_model::extras::{keys, ExactAmount, ExtrasBuilder, Key};
use kontofux_model::text::is_invisible_format;
use kontofux_model::{Currency, Date, Money};

use crate::bindings::plugin::kontofux::plugin::types::Extra;

/// The most extras of one account, account data or transaction.
pub const MAX_EXTRAS: usize = 16;
/// The longest key, in bytes.
pub const MAX_KEY_LEN: usize = 64;
/// The longest value, in bytes.
pub const MAX_VALUE_LEN: usize = 512;

/// What a set of extras is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Of {
    /// An account as `refresh-accounts` lists it: no key is read yet.
    Account,
    /// What `fetch` read of an account with its balances.
    AccountData,
    Transaction,
}

/// How a known key's value is written, and where it goes.
#[derive(Clone, Copy)]
enum Form {
    /// One line of plain text.
    Text(Key<str>),
    /// A card number, masked: digits (at most ten: the first six and the
    /// last four), `*`, `x`, `X`, `•`, spaces and `-`.
    CardNumber(Key<str>),
    /// A UUID, `8-4-4-4-12` hexadecimal digits.
    Uuid(Key<str>),
    /// `<decimal> <ISO 4217>` (`12.50 EUR`), not negative.
    Magnitude(Key<ExactAmount>),
    /// `<decimal> <ISO 4217>` (`-12.50 EUR`), with its sign.
    Amount(Key<ExactAmount>),
    /// `YYYY-MM-DD`.
    Day(Key<Date>),
}

/// The keys Kontofux reads: name, what they are about, form. Never one a
/// record has a field for. Documented in docs/plugins.md, "Extras"; a key
/// is only ever added, never changed or removed.
const KNOWN: &[(&str, Of, Form)] = &[
    ("ultimate-party", Of::Transaction, Form::Text(keys::ULTIMATE_PARTY)),
    ("own-ultimate-party", Of::Transaction, Form::Text(keys::OWN_ULTIMATE_PARTY)),
    ("initiating-party", Of::Transaction, Form::Text(keys::INITIATING_PARTY)),
    ("address", Of::Transaction, Form::Text(keys::ADDRESS)),
    ("creditor-reference", Of::Transaction, Form::Text(keys::CREDITOR_REFERENCE)),
    ("bank-name", Of::Transaction, Form::Text(keys::BANK_NAME)),
    ("card-number", Of::Transaction, Form::CardNumber(keys::CARD_NUMBER)),
    ("card-brand", Of::Transaction, Form::Text(keys::CARD_BRAND)),
    ("terminal-name", Of::Transaction, Form::Text(keys::TERMINAL_NAME)),
    ("terminal-id", Of::Transaction, Form::Text(keys::TERMINAL_ID)),
    ("uetr", Of::Transaction, Form::Uuid(keys::UETR)),
    ("charges", Of::Transaction, Form::Magnitude(keys::CHARGES)),
    ("product-name", Of::AccountData, Form::Text(keys::PRODUCT_NAME)),
    ("credit-line", Of::AccountData, Form::Magnitude(keys::CREDIT_LINE)),
    ("pending-balance", Of::AccountData, Form::Amount(keys::PENDING_BALANCE)),
    ("due-date", Of::AccountData, Form::Day(keys::DUE_DATE)),
];

/// Every key Kontofux reads of `of`, by name.
pub fn known(of: Of) -> impl Iterator<Item = &'static str> {
    KNOWN.iter().filter(move |(_, about, _)| *about == of).map(|(name, _, _)| *name)
}

/// The names of the extras keys only Kontofux sets (`possible-duplicate`).
fn kontofux_s_own() -> &'static HashSet<String> {
    static OWN: OnceLock<HashSet<String>> = OnceLock::new();
    OWN.get_or_init(|| {
        keys::ALL
            .iter()
            .filter(|spec| !spec.comes_from_the_helper())
            .map(|spec| spec.name.to_ascii_lowercase().replace('_', "-"))
            .collect()
    })
}

fn is_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    (1..=MAX_KEY_LEN).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// The text of `value` if it is one line of plain text; `Some("")` for a
/// blank one.
fn plain(value: &str) -> Option<&str> {
    let shown = |c: char| !c.is_control() && !is_invisible_format(c);
    value.chars().all(shown).then(|| value.trim())
}

fn card_number(text: &str) -> bool {
    let allowed = |c: char| c.is_ascii_digit() || matches!(c, '*' | 'x' | 'X' | '•' | ' ' | '-');
    let digits = text.chars().filter(char::is_ascii_digit).count();
    text.chars().all(allowed) && (1..=10).contains(&digits)
}

fn uuid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, len)| group.len() == len && group.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// `<decimal> <ISO 4217>`, exactly in that currency's minor units.
fn amount(text: &str) -> Option<Money> {
    let (number, code) = text.split_once(' ')?;
    let currency = Currency::new(code).ok()?;
    Money::parse_decimal(number, currency).ok()
}

/// An extra left out though its structure is right: its key (checked to
/// be one, so safe to log) and why. Never its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
    pub key: String,
    pub why: &'static str,
}

/// Puts the value of a known key of `form` into `into`, or says why it is
/// left out; checked before anything is written.
fn read_value(form: Form, value: &str, into: &mut ExtrasBuilder) -> Result<(), &'static str> {
    let text = plain(value).ok_or("its value isn't one line of plain text")?;
    if text.is_empty() {
        return Ok(());
    }
    match form {
        Form::Text(target) => {
            into.text(target, text);
        }
        Form::CardNumber(target) => {
            if !card_number(text) {
                return Err("an unmasked or invalid card number");
            }
            into.text(target, text);
        }
        Form::Uuid(target) => {
            if !uuid(text) {
                return Err("not a UUID");
            }
            into.text(target, text);
        }
        Form::Magnitude(target) | Form::Amount(target) => {
            let money = amount(text).ok_or("not an amount in its currency")?;
            if matches!(form, Form::Magnitude(_)) && money.is_negative() {
                return Err("a negative amount where it has no sign");
            }
            if money.minor() != 0 {
                into.put(target, ExactAmount::of(money));
            }
        }
        Form::Day(target) => {
            into.put(target, Some(Date::parse_iso(text).ok_or("not a day")?));
        }
    }
    Ok(())
}

/// What becomes of an extra [`apply`] leaves out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LeftOut {
    /// Logged (its key and why, never its value; one line per answer, see
    /// [`Tally`]); the answer stands. The plugin host's way.
    #[default]
    Logged,
    /// The answer fails: the developer's runner, so the author sees it.
    Fails,
}

/// What one answer of a plugin (its account list, or what a fetch read)
/// left out of its extras, so the plugin host logs it in one line per
/// answer, counted by key and why, not a line per extra and transaction.
#[derive(Debug, Default)]
pub struct Tally {
    left_out: LeftOut,
    /// By key and why. Bounded: only Kontofux's own and its known keys are
    /// ever left out, each for one of a few reasons.
    counts: BTreeMap<(String, &'static str), usize>,
}

impl Tally {
    pub fn new(left_out: LeftOut) -> Self {
        Tally { left_out, counts: BTreeMap::new() }
    }

    /// [`apply`], with what it leaves out handled as the tally's
    /// [`LeftOut`] says: counted, or the problem the answer fails with.
    pub fn keep(&mut self, of: Of, extras: &[Extra], into: &mut ExtrasBuilder) -> Result<(), String> {
        let dropped = apply(of, extras, into)?;
        if let (LeftOut::Fails, Some(Dropped { key, why })) = (self.left_out, dropped.first()) {
            return Err(format!("the extra {key}: {why}"));
        }
        for Dropped { key, why } in dropped {
            *self.counts.entry((key, why)).or_default() += 1;
        }
        Ok(())
    }

    /// The line naming what was left out (each key with why and how often,
    /// never a value); `None` if nothing was.
    pub fn summary(&self) -> Option<String> {
        if self.counts.is_empty() {
            return None;
        }
        let each: Vec<String> =
            self.counts.iter().map(|((key, why), count)| format!("{key}: {why} ({count})")).collect();
        Some(format!("A plugin's answer had extras left out (key: why (how often)): {}", each.join("; ")))
    }

    /// Logs [`Self::summary`], once the answer is read.
    pub fn log(&self) {
        if let Some(line) = self.summary() {
            log::warn!("{line}");
        }
    }
}

/// Puts what `extras` of `of` say into `into`. Fails only on the structure
/// 1.0 fixed (more than [`MAX_EXTRAS`], a malformed key, a key twice, a
/// value over [`MAX_VALUE_LEN`] bytes); an extra under a key only Kontofux
/// sets, or a known key's value not in its form, is left out and returned,
/// so that a plugin never breaks when a later Kontofux reads a key it
/// already sends, or adds a key of its own (see the module docs).
pub fn apply(of: Of, extras: &[Extra], into: &mut ExtrasBuilder) -> Result<Vec<Dropped>, &'static str> {
    if extras.len() > MAX_EXTRAS {
        return Err("more than 16 extras");
    }
    let mut seen: Vec<&str> = Vec::with_capacity(extras.len());
    let mut dropped = Vec::new();
    for Extra { key, value } in extras {
        if !is_key(key) {
            return Err("an extra with a malformed key");
        }
        if seen.contains(&key.as_str()) {
            return Err("an extra's key twice");
        }
        seen.push(key);
        if value.len() > MAX_VALUE_LEN {
            return Err("an extra's value longer than 512 bytes");
        }
        if kontofux_s_own().contains(key.as_str()) {
            dropped.push(Dropped { key: key.clone(), why: "a key only Kontofux sets" });
            continue;
        }
        let Some(&(_, _, form)) = KNOWN.iter().find(|(name, about, _)| *name == key.as_str() && *about == of) else {
            // Unknown here: a later Kontofux's key, or a field's.
            continue;
        };
        if let Err(why) = read_value(form, value, into) {
            dropped.push(Dropped { key: key.clone(), why });
        }
    }
    Ok(dropped)
}

#[cfg(test)]
mod tests {
    use kontofux_model::extras::{BankExtras, Scope};

    use super::*;

    fn extra(key: &str, value: &str) -> Extra {
        Extra { key: key.into(), value: value.into() }
    }

    /// What `extras` say, if nothing was left out.
    fn read(of: Of, extras: &[Extra]) -> Result<BankExtras, &'static str> {
        let (read, dropped) = read_dropping(of, extras)?;
        assert_eq!(dropped, [], "nothing left out");
        Ok(read)
    }

    fn read_dropping(of: Of, extras: &[Extra]) -> Result<(BankExtras, Vec<Dropped>), &'static str> {
        let mut builder = BankExtras::builder();
        let dropped = apply(of, extras, &mut builder)?;
        Ok((builder.build(), dropped))
    }

    /// The plugin host counts what it leaves out (for one log line per
    /// answer) and keeps the answer; the developer's runner fails it, naming
    /// the extra.
    #[test]
    fn what_is_left_out_is_counted_or_fails_the_answer() {
        let extras = [extra("charges", "free"), extra("possible-duplicate", "yes"), extra("card-brand", "Visa")];
        let mut builder = BankExtras::builder();
        let mut tally = Tally::new(LeftOut::Logged);
        assert_eq!(tally.keep(Of::Transaction, &extras, &mut builder), Ok(()));
        assert_eq!(tally.keep(Of::Transaction, &extras[..1], &mut BankExtras::builder()), Ok(()));
        assert_eq!(builder.build().text(keys::CARD_BRAND), Some("Visa"));
        let summary = tally.summary().unwrap();
        assert!(
            summary.ends_with(
                "charges: not an amount in its currency (2); possible-duplicate: a key only Kontofux sets (1)"
            ),
            "{summary}"
        );
        assert!(!summary.contains("free") && !summary.contains("yes"), "never a value: {summary}");
        let mut one = Tally::default();
        assert_eq!(one.keep(Of::Transaction, &extras[1..2], &mut BankExtras::builder()), Ok(()));
        assert!(one.summary().is_some_and(|line| line.ends_with("possible-duplicate: a key only Kontofux sets (1)")));
        let error = Tally::new(LeftOut::Fails).keep(Of::Transaction, &extras, &mut BankExtras::builder()).unwrap_err();
        assert_eq!(error, "the extra charges: not an amount in its currency");
        let malformed = [extra("Bad", "x")];
        for left_out in [LeftOut::Logged, LeftOut::Fails] {
            let mut tally = Tally::new(left_out);
            let error = tally.keep(Of::Transaction, &malformed, &mut BankExtras::builder()).unwrap_err();
            assert_eq!(error, "an extra with a malformed key", "the structure always fails");
        }
        assert_eq!(LeftOut::default(), LeftOut::Logged);
    }

    #[test]
    fn known_keys_become_kontofux_s_extras() {
        let read = read(
            Of::Transaction,
            &[
                extra("ultimate-party", "Example GmbH"),
                extra("card-number", "4111 11** **** 1111"),
                extra("terminal-name", "Café am Markt"),
                extra("uetr", "123e4567-e89b-12d3-a456-426614174000"),
                extra("charges", "1.50 EUR"),
            ],
        )
        .unwrap();
        assert_eq!(read.text(keys::ULTIMATE_PARTY), Some("Example GmbH"));
        assert_eq!(read.text(keys::CARD_NUMBER), Some("4111 11** **** 1111"));
        assert_eq!(read.text(keys::TERMINAL_NAME), Some("Café am Markt"));
        assert_eq!(read.text(keys::UETR), Some("123e4567-e89b-12d3-a456-426614174000"));
        let eur = Currency::new("EUR").unwrap();
        assert_eq!(read.get(keys::CHARGES), ExactAmount::of(Money::from_minor(150, eur)));
        assert!(read.check(Scope::Transaction).is_ok());

        let account = read_account(&[
            extra("product-name", "Gold Card"),
            extra("credit-line", "5000 EUR"),
            extra("pending-balance", "-123.45 EUR"),
            extra("due-date", "2027-01-15"),
        ]);
        assert_eq!(account.text(keys::PRODUCT_NAME), Some("Gold Card"));
        assert_eq!(account.get(keys::CREDIT_LINE), ExactAmount::of(Money::from_minor(500_000, eur)));
        assert_eq!(account.get(keys::PENDING_BALANCE), ExactAmount::of(Money::from_minor(-12_345, eur)));
        assert_eq!(account.get(keys::DUE_DATE), Date::new(2027, 1, 15));
        assert!(account.check(Scope::Account).is_ok());
    }

    fn read_account(extras: &[Extra]) -> BankExtras {
        read(Of::AccountData, extras).unwrap()
    }

    /// A later Kontofux's key, a field's name, a key of another scope and
    /// every key of a listed account are ignored, as are blank values and
    /// zero amounts.
    #[test]
    fn what_kontofux_doesn_t_read_here_is_ignored() {
        let ignored = [
            extra("loyalty-points", "120"),
            extra("card-holder", "Someone Else"),
            extra("original-amount", "9.99 USD"),
            extra("product-name", "a transaction's"),
            extra("address", "   "),
            extra("charges", "0.00 EUR"),
        ];
        assert!(read(Of::Transaction, &ignored).unwrap().is_empty());
        assert!(read(Of::AccountData, &[extra("card-number", "1234")]).unwrap().is_empty());
        let listed = [extra("product-name", "Gold Card"), extra("credit-line", "not even an amount")];
        assert!(read(Of::Account, &listed).unwrap().is_empty());
        assert_eq!(known(Of::Account).count(), 0);
    }

    #[test]
    fn extras_are_bounded_and_each_key_comes_once() {
        let many: Vec<Extra> = (0..=MAX_EXTRAS).map(|n| extra(&format!("later-{n}"), "x")).collect();
        assert_eq!(read(Of::Transaction, &many).unwrap_err(), "more than 16 extras");
        assert!(read(Of::Transaction, &many[..MAX_EXTRAS]).is_ok());
        let twice = [extra("later", "a"), extra("later", "b")];
        assert_eq!(read(Of::Transaction, &twice).unwrap_err(), "an extra's key twice");
        for key in ["", "Upper", "1st", "with space", "under_score", "ümlaut", &"k".repeat(MAX_KEY_LEN + 1)] {
            assert_eq!(read(Of::Account, &[extra(key, "x")]).unwrap_err(), "an extra with a malformed key", "{key:?}");
        }
        assert!(read(Of::Account, &[extra(&"k".repeat(MAX_KEY_LEN), "x")]).is_ok());
        let long = "x".repeat(MAX_VALUE_LEN + 1);
        assert!(read(Of::Account, &[extra("later", &long)]).is_err(), "unknown keys are bounded too");
        assert!(read(Of::Transaction, &[extra("address", &long[1..])]).is_ok());
    }

    /// The SDK offers every key Kontofux reads, with the same bounds, and
    /// docs/plugins.md lists them.
    #[test]
    fn every_known_key_is_in_the_sdk_and_documented() {
        let sdk = include_str!("../../../plugins/sdk/src/extras.rs");
        let docs = include_str!("../../../docs/plugins.md");
        for (name, _, _) in KNOWN {
            assert!(sdk.contains(&format!("= \"{name}\";")), "the SDK lacks {name}");
            assert!(docs.contains(&format!("| `{name}` |")), "docs/plugins.md lacks {name}");
        }
        // The test kit reports what the host leaves out: the same keys,
        // forms and own keys.
        let kit = include_str!("../../../plugins/testkit/src/checks.rs");
        for (name, of, form) in KNOWN {
            let form = match form {
                Form::Text(_) => "Text",
                Form::CardNumber(_) => "CardNumber",
                Form::Uuid(_) => "Uuid",
                Form::Magnitude(_) => "Magnitude",
                Form::Amount(_) => "Amount",
                Form::Day(_) => "Day",
            };
            let line = format!("(\"{name}\", ExtrasOf::{of:?}, Form::{form}),");
            assert!(kit.contains(&line), "the test kit lacks {line}");
        }
        let start = kit.find("const KONTOFUX_ONLY").unwrap();
        let block = &kit[start..start + kit[start..].find("];").unwrap()];
        let mut listed: Vec<&str> = block.split('"').skip(1).step_by(2).collect();
        let mut own: Vec<&str> = kontofux_s_own().iter().map(String::as_str).collect();
        listed.sort_unstable();
        own.sort_unstable();
        assert_eq!(listed, own, "the test kit's KONTOFUX_ONLY");
        for bound in [
            format!("MAX_EXTRAS: usize = {MAX_EXTRAS};"),
            format!("MAX_KEY_LEN: usize = {MAX_KEY_LEN};"),
            format!("MAX_VALUE_LEN: usize = {MAX_VALUE_LEN};"),
        ] {
            assert!(sdk.contains(&bound), "the SDK says otherwise than {bound}");
        }
    }

    /// An extra under a key only Kontofux sets is left out, and the answer
    /// stands: a later Kontofux may make a key its own that a plugin sends.
    #[test]
    fn kontofux_s_own_keys_are_left_out() {
        for key in ["possible-duplicate", "learned-iban", "consent-valid-until", "plugin-version"] {
            let (read, dropped) =
                read_dropping(Of::Transaction, &[extra(key, "x"), extra("terminal-name", "Kept")]).unwrap();
            assert_eq!(dropped, [Dropped { key: key.into(), why: "a key only Kontofux sets" }], "{key}");
            assert_eq!(read.text(keys::TERMINAL_NAME), Some("Kept"), "{key}: the rest is kept");
        }
    }

    /// A known key's value not in its form is left out (and named), the
    /// rest of the answer stands: a later Kontofux may read a key a plugin
    /// sends in another form.
    #[test]
    fn a_known_key_s_value_not_in_its_form_is_left_out() {
        let left_out = |of, key: &str, value: &str| {
            let (read, dropped) = read_dropping(of, &[extra(key, value), extra("later-key", "x")]).unwrap();
            assert!(read.is_empty(), "{key} {value:?}: nothing of it kept");
            matches!(&dropped[..], [Dropped { key: dropped, .. }] if dropped == key)
        };
        assert!(left_out(Of::Transaction, "ultimate-party", "two\nlines"));
        assert!(left_out(Of::Transaction, "ultimate-party", "invisible\u{202e}"));
        for card in ["4111111111111111", "4111 11ab **** 1111", "**** ****"] {
            assert!(left_out(Of::Transaction, "card-number", card), "{card}");
        }
        assert!(left_out(Of::Transaction, "uetr", "123e4567-e89b-12d3-a456-42661417400"));
        assert!(left_out(Of::Transaction, "uetr", "123e4567e89b12d3a456426614174000"));
        assert!(left_out(Of::Transaction, "uetr", "123e4567-e89b-12d3-a456-426614174000-0000"));
        for amount in ["1.50", "1,50 EUR", "1.505 EUR", "1.50 eur", "1.50 XYZ1", "-1.50 EUR", "1.50  EUR", "EUR 1.50"] {
            assert!(left_out(Of::Transaction, "charges", amount), "{amount}");
        }
        assert!(left_out(Of::AccountData, "due-date", "15.01.2027"));
        assert!(left_out(Of::AccountData, "due-date", "2027-02-30"));
        let (read, dropped) = read_dropping(Of::AccountData, &[extra("pending-balance", "-0.01 EUR")]).unwrap();
        assert!(dropped.is_empty() && !read.is_empty(), "a balance has a sign");
        // One left out, the others kept.
        let (read, dropped) = read_dropping(
            Of::Transaction,
            &[extra("charges", "free"), extra("card-brand", "Visa"), extra("uetr", "nope")],
        )
        .unwrap();
        assert_eq!(read.text(keys::CARD_BRAND), Some("Visa"));
        assert!(read.get(keys::CHARGES).is_none() && read.text(keys::UETR).is_none());
        let why: Vec<&str> = dropped.iter().map(|d| d.why).collect();
        assert_eq!(why, ["not an amount in its currency", "not a UUID"]);
    }

    include!("../../../plugins/testkit/src/extras_examples.rs");

    /// The examples the test kit's tests run too, so its copy of these
    /// checks can't drift from the host's.
    #[test]
    fn the_shared_examples_are_read_as_they_say() {
        for &(about, key, value, outcome) in EXTRAS_EXAMPLES {
            let of = match about {
                "transaction" => Of::Transaction,
                "account-data" => Of::AccountData,
                "account" => Of::Account,
                other => panic!("no such scope {other:?}"),
            };
            let example = format!("{about} {key} {value:?}");
            let result = read_dropping(of, &[extra(key, value)]);
            match outcome {
                "kept" | "kit-reports" => {
                    assert_eq!(result.map(|(_, dropped)| dropped), Ok(vec![]), "{example}");
                }
                "left-out" => {
                    let (read, dropped) = result.expect(&example);
                    assert!(read.is_empty(), "{example}: nothing of it kept");
                    assert!(matches!(&dropped[..], [Dropped { key: named, .. }] if named == key), "{example}");
                }
                "fails" => assert!(result.is_err(), "{example}"),
                other => panic!("no such outcome {other:?}"),
            }
        }
    }
}
