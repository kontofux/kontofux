/* extras_examples.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

// Examples of extras and what the plugin host does with each, run by the
// test kit's tests (checks.rs) and by the plugin host's own
// (crates/kontofux-plugin-host/src/extras.rs, through `include!`), so the
// kit's copy of the host's checks can't drift from them. Plain data only:
// no `use`, no inner attributes.

/// `(about, key, value, outcome)`: what the extra is about
/// (`transaction`, `account-data`, `account`), and what the plugin host
/// does with it alone:
///
/// - `kept`: read, or ignored (a key not read there, a blank value, a zero
///   amount); the test kit reports nothing;
/// - `left-out`: left out and logged, the answer stands; the test kit
///   reports it;
/// - `fails`: the answer fails; the test kit reports it;
/// - `kit-reports`: the host keeps or ignores it, the test kit, stricter,
///   reports it (a value that isn't one plain line under any key, an amount
///   written loosely).
pub(crate) const EXTRAS_EXAMPLES: &[(&str, &str, &str, &str)] = &[
    // One line of plain text.
    ("transaction", "ultimate-party", "Example GmbH", "kept"),
    ("transaction", "terminal-name", "Café am Markt", "kept"),
    ("transaction", "address", "   ", "kept"),
    ("transaction", "ultimate-party", "two\nlines", "left-out"),
    ("transaction", "ultimate-party", "tab\there", "left-out"),
    // Invisible formatting, each end of every range the host refuses, and
    // their visible neighbours.
    ("transaction", "ultimate-party", "a\u{061C}b", "left-out"),
    ("transaction", "ultimate-party", "a\u{200B}b", "left-out"),
    ("transaction", "ultimate-party", "a\u{200F}b", "left-out"),
    ("transaction", "ultimate-party", "a\u{2028}b", "left-out"),
    ("transaction", "ultimate-party", "a\u{202E}b", "left-out"),
    ("transaction", "ultimate-party", "a\u{2060}b", "left-out"),
    ("transaction", "ultimate-party", "a\u{2064}b", "left-out"),
    ("transaction", "ultimate-party", "a\u{2066}b", "left-out"),
    ("transaction", "ultimate-party", "a\u{2069}b", "left-out"),
    ("transaction", "ultimate-party", "\u{FEFF}ab", "left-out"),
    ("transaction", "ultimate-party", "a\u{FFF9}b", "left-out"),
    ("transaction", "ultimate-party", "a\u{FFFB}b", "left-out"),
    ("transaction", "ultimate-party", "a\u{200A}b", "kept"),
    ("transaction", "ultimate-party", "a\u{2027}b", "kept"),
    ("transaction", "ultimate-party", "a\u{2065}b", "kept"),
    ("transaction", "ultimate-party", "a\u{FFFC}b", "kept"),
    // A masked card number.
    ("transaction", "card-number", "4111 11** **** 1111", "kept"),
    ("transaction", "card-number", "•••• 1111", "kept"),
    ("transaction", "card-number", "4111111111111111", "left-out"),
    ("transaction", "card-number", "4111 11ab **** 1111", "left-out"),
    ("transaction", "card-number", "**** ****", "left-out"),
    // A UUID.
    ("transaction", "uetr", "123e4567-e89b-12d3-a456-426614174000", "kept"),
    ("transaction", "uetr", "123e4567-e89b-12d3-a456-42661417400", "left-out"),
    ("transaction", "uetr", "123e4567e89b12d3a456426614174000", "left-out"),
    ("transaction", "uetr", "123e4567-e89b-12d3-a456-426614174000-0000", "left-out"),
    // An amount without a sign, exactly in its currency's minor units.
    ("transaction", "charges", "1.50 EUR", "kept"),
    ("transaction", "charges", "1.500 EUR", "kept"),
    ("transaction", "charges", "150 JPY", "kept"),
    ("transaction", "charges", "1.234 KWD", "kept"),
    ("transaction", "charges", "0.00 EUR", "kept"),
    ("transaction", "charges", "92233720368547758.07 EUR", "kept"),
    ("transaction", "charges", "92233720368547758.08 EUR", "left-out"),
    ("transaction", "charges", "9223372036854775808 JPY", "left-out"),
    ("transaction", "charges", "92233720368547759 EUR", "left-out"),
    ("transaction", "charges", "99999999999999999999999999999999999999999 EUR", "left-out"),
    ("transaction", "charges", "1.50", "left-out"),
    ("transaction", "charges", "1,50 EUR", "left-out"),
    ("transaction", "charges", "1.505 EUR", "left-out"),
    ("transaction", "charges", "1.5 JPY", "left-out"),
    ("transaction", "charges", "1.50 eur", "left-out"),
    ("transaction", "charges", "1.50 XYZ1", "left-out"),
    ("transaction", "charges", "-1.50 EUR", "left-out"),
    ("transaction", "charges", "1.50  EUR", "left-out"),
    ("transaction", "charges", "EUR 1.50", "left-out"),
    ("transaction", "charges", "free", "left-out"),
    ("transaction", "charges", "+1.50 EUR", "kit-reports"),
    ("transaction", "charges", "1. EUR", "kit-reports"),
    ("transaction", "charges", ".50 EUR", "kit-reports"),
    // An amount with its sign.
    ("account-data", "pending-balance", "-12.34 EUR", "kept"),
    ("account-data", "pending-balance", "-0.01 EUR", "kept"),
    ("account-data", "pending-balance", "-92233720368547758.08 EUR", "kept"),
    ("account-data", "pending-balance", "-92233720368547758.09 EUR", "left-out"),
    ("account-data", "credit-line", "5000 EUR", "kept"),
    ("account-data", "credit-line", "-1.00 EUR", "left-out"),
    // A day.
    ("account-data", "due-date", "2027-01-15", "kept"),
    ("account-data", "due-date", "15.01.2027", "left-out"),
    ("account-data", "due-date", "2027-02-30", "left-out"),
    ("account-data", "product-name", "Gold Card", "kept"),
    // Kontofux's own keys, whatever the extra is about.
    ("transaction", "possible-duplicate", "yes", "left-out"),
    ("transaction", "learned-iban", "DE02120300000000202051", "left-out"),
    ("account-data", "consent-valid-until", "2027-01-15", "left-out"),
    ("account", "plugin-version", "1.0.0", "left-out"),
    // Not read there, or not at all (yet): ignored.
    ("transaction", "loyalty-points", "120", "kept"),
    ("transaction", "card-holder", "Someone Else", "kept"),
    ("transaction", "original-amount", "9.99 USD", "kept"),
    ("transaction", "product-name", "a transaction's", "kept"),
    ("account-data", "card-number", "1234567890123456", "kept"),
    ("account", "credit-line", "not even an amount", "kept"),
    ("account", "product-name", "Gold Card", "kept"),
    ("transaction", "later-key", "two\nlines", "kit-reports"),
    ("transaction", "later-key", "a\u{202E}b", "kit-reports"),
    // Malformed keys.
    ("transaction", "Bad", "x", "fails"),
    ("transaction", "under_score", "x", "fails"),
    ("transaction", "1st", "x", "fails"),
    ("account", "", "x", "fails"),
];
