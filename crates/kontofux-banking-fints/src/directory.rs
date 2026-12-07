/* directory.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The bank directory: from a bank code to the bank's name and server.
//!
//! In dev mode the demo bank's own directory ([`demo::lookup`]). Otherwise
//! the library's directory data, as long as it is real: the data the
//! library embeds today is a synthetic sample, which is never offered, so
//! the user enters the server (docs/architecture.md, "Login setup"). Real
//! data only needs `directory()` to load it; nothing else changes.

use kontofux_banking::types::BankDirectoryEntry;
use kontofux_fints_banking::directory::{DataKind, Directory};
use kontofux_fints_banking::BankCode;

use crate::demo;

/// The directory's data.
fn directory() -> Directory {
    Directory::embedded()
}

/// The bank with `bank_code` in `country` (ISO 3166 alpha-2), if the
/// directory knows it; `demo` for dev mode's directory.
pub fn look_up(country: &str, bank_code: &str, demo: bool) -> Option<BankDirectoryEntry> {
    if !country.eq_ignore_ascii_case("de") {
        return None;
    }
    if demo {
        return demo::lookup(bank_code).map(|bank| BankDirectoryEntry {
            name: Some(bank.name),
            bic: None,
            location: None,
            server_url: Some(bank.server_url),
        });
    }
    look_up_in(&directory(), bank_code)
}

fn look_up_in(directory: &Directory, bank_code: &str) -> Option<BankDirectoryEntry> {
    if directory.info().kind() == DataKind::Sample {
        return None;
    }
    let bank = directory.by_bank_code(&BankCode::germany(bank_code).ok()?)?;
    let present = |text: &str| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
    Some(BankDirectoryEntry {
        name: present(bank.name()),
        bic: bank.bic().map(|bic| bic.as_str().to_owned()),
        location: present(bank.location()),
        server_url: bank.pin_tan_url().map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sample_data_is_never_offered() {
        // The embedded data knows "00000001", but only as a sample.
        assert_eq!(look_up_in(&directory(), "00000001"), None);
        assert_eq!(look_up("de", "00000001", false), None);
    }

    #[test]
    fn dev_mode_knows_the_demo_banks() {
        let bank = look_up("de", "99912345", true).unwrap();
        assert_eq!(bank.server_url.as_deref(), Some("https://127.0.0.1:3443/fints/demo"));
        assert_eq!(bank.name.as_deref(), Some("Kontofux Demobank"));
        assert_eq!(look_up("de", "12030000", true), None);
        assert_eq!(look_up("at", "99912345", true), None, "German bank codes only");
    }
}
