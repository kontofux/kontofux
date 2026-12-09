/* directory.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The bank directory: from a bank code to the bank's name and server.
//!
//! The directory decides where a user's PIN is sent, so it answers only
//! from data meant for the mode: in dev mode the demo bank's own directory
//! ([`demo::lookup`], loopback servers only, which the demo connector
//! insists on), otherwise the library's official directory (the FinTS
//! institute list of Die Deutsche Kreditwirtschaft, [`Directory::embedded`])
//! and never its synthetic sample. A server is offered only as an `https`
//! address that FinTS settings accept; the user sees the bank's name and
//! may correct the address before anything is sent (docs/architecture.md,
//! "Login setup").

use kontofux_banking::types::BankDirectoryEntry;
use kontofux_fints_banking::directory::{DataKind, Directory};
use kontofux_fints_banking::BankCode;
use kontofux_model::fints;

use crate::demo;

/// The directory of real banks.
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

/// The bank in `directory`, unless that is sample data.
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
        server_url: bank.pin_tan_url().and_then(server_url),
    })
}

/// `url` as FinTS settings take it, if they accept it: `https`, within
/// bounds. The library's directory holds only `https` addresses; this
/// keeps the rule here too.
fn server_url(url: &str) -> Option<String> {
    fints::normalize_server_url(url).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_banks_come_from_the_official_directory() {
        assert_eq!(directory().info().kind(), DataKind::Official);
        let bank = look_up("de", "12030000", false).expect("a bank of the FinTS institute list");
        assert!(bank.name.is_some_and(|name| !name.is_empty()));
        assert!(bank.server_url.is_some_and(|url| url.starts_with("https://")));
        assert_eq!(look_up("DE", "12030000", false), look_up("de", "12030000", false));
    }

    #[test]
    fn the_sample_data_is_never_offered() {
        // The sample knows "00000001", but its banks don't exist.
        let sample = Directory::sample();
        assert!(sample.by_bank_code(&BankCode::germany("00000001").unwrap()).is_some());
        assert_eq!(look_up_in(&sample, "00000001"), None);
        assert_eq!(look_up("de", "00000001", false), None);
        assert_eq!(look_up("de", "00000001", true), None);
    }

    #[test]
    fn every_server_offered_is_one_fints_settings_accept() {
        let directory = directory();
        assert!(directory.len() > 1000, "the whole institute list");
        for bank in directory.iter() {
            let code = bank.bank_code().code();
            let offered = look_up_in(&directory, code).unwrap();
            if let Some(url) = &offered.server_url {
                assert!(url.starts_with("https://") && !fints::is_loopback_server(url), "{code}");
            }
        }
    }

    #[test]
    fn only_https_addresses_are_offered() {
        assert_eq!(server_url("https://fints.example.com/fints").as_deref(), Some("https://fints.example.com/fints"));
        assert_eq!(server_url("http://fints.example.com/fints"), None);
        assert_eq!(server_url("ftp://fints.example.com/fints"), None);
        assert_eq!(server_url(""), None);
    }

    #[test]
    fn unknown_and_invalid_bank_codes_find_nothing() {
        assert_eq!(look_up("de", "00000000", false), None);
        assert_eq!(look_up("de", "1203000", false), None);
        assert_eq!(look_up("de", "abcdefgh", false), None);
        assert_eq!(look_up("at", "12030000", false), None, "German bank codes only");
    }

    #[test]
    fn dev_mode_knows_the_demo_banks_and_no_real_one() {
        let bank = look_up("de", "99912345", true).unwrap();
        assert_eq!(bank.server_url.as_deref(), Some("https://127.0.0.1:3443/fints/demo"));
        assert_eq!(bank.name.as_deref(), Some("Kontofux Demobank"));
        assert_eq!(look_up("de", "12030000", true), None, "never a real bank's server in dev mode");
        assert_eq!(look_up("at", "99912345", true), None, "German bank codes only");
    }

    #[test]
    fn the_demo_banks_are_not_real_ones() {
        assert_eq!(look_up("de", "99912345", false), None);
        assert_eq!(look_up("de", "99987654", false), None);
    }
}
