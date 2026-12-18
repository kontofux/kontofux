/* robustness.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Mutation tests of the profile file parser, which the bank helper runs
//! on profile files from elsewhere: whatever the bytes, it returns, in
//! bounded time and memory, and a profile it returns keeps its limits.

use kontofux_fuzz::{Campaign, TrackingAllocator};
use kontofux_import::profile::{parse, MAX_PROFILE_FILE_LEN};

#[global_allocator]
static ALLOCATOR: TrackingAllocator = TrackingAllocator;

const FULL: &str = r#"format = "kontofux-import-profile"
format_version = 1
id = "musterbank-giro"
name = "Musterbank Girokonto"
version = 2
verified = "2026-12"
sources = ["Musterbank's help pages"]
encoding = "windows-1252"
delimiter = ";"
date_format = "dd.mm.yy"
number_format = "decimal-comma"
sign = "direction"
columns = ["booking-date", "value-date", "counterparty", "purpose", "amount", "direction", "status"]

[match]
header = ["Buchungstag", "Valuta", "Empfänger", "Verwendungszweck", "Betrag", "S/H", "Status"]
preamble_labels = ["Kontonummer:", "Zeitraum:"]

[direction]
outgoing = ["S"]
incoming = ["H"]

[[status]]
text = "Gebucht"
meaning = "booked"

[[status]]
text = "Vorgemerkt"
meaning = "pending"

[[metadata]]
label = "Kontonummer:"
field = "iban"
"#;

const MINIMAL: &str = r#"format = "kontofux-import-profile"
format_version = 1
name = "x"
date_format = "iso-timestamp"
number_format = "decimal-point"
sign = "reversed"
columns = ["amount"]
[match]
header = ["Amount"]
"#;

const TOKENS: &[&str] = &[
    "[",
    "]",
    "[[",
    "]]",
    "{",
    "}",
    "=",
    ",",
    "\"",
    "'",
    "'''",
    "\"\"\"",
    "\\u0000",
    "\\n",
    "#",
    "\n",
    "1e400",
    "-1",
    "4294967296",
    "true",
    "1979-05-27T07:32:00Z",
    "inf",
    "nan",
    "format_version",
    "columns",
    "header",
    "sign",
    "direction",
    "outgoing",
    "incoming",
    "status",
    "meaning",
    "metadata",
    "field",
    "[match]",
    "[direction]",
    "[[status]]",
    "[[metadata]]",
    "\u{202E}",
    "\u{feff}",
];

#[test]
fn profile_files_parse_safely() {
    Campaign::new("profile files", [FULL, MINIMAL])
        .dictionary(TOKENS)
        .iterations(4_000)
        .max_len(MAX_PROFILE_FILE_LEN + 64)
        // The TOML parser lists the tokens first, about 24 bytes for each
        // byte of the file: about 1.5 MiB for the largest one.
        .max_allocation(4 << 20)
        .run(|data| {
            if let Ok(file) = parse(data) {
                assert_eq!(file.profile.check(), Ok(()));
            }
        });
}

/// Nesting as deep as the largest file allows is refused, not recursed
/// into until the stack overflows.
#[test]
fn deeply_nested_values_return() {
    for (open, close) in [("[", "]"), ("{a=", "}")] {
        let depth = (MAX_PROFILE_FILE_LEN - 16) / (open.len() + close.len());
        let document = format!("x = {}{}", open.repeat(depth), close.repeat(depth));
        assert!(document.len() <= MAX_PROFILE_FILE_LEN);
        assert!(parse(document.as_bytes()).is_err());
    }
}
