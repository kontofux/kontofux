/* builtin.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The profiles built into Kontofux: one TOML file per bank format in
//! `profiles/` (see `docs/import-profiles.md`), compiled in and parsed
//! once. They are trusted data, written from documented facts (column
//! names, delimiters; see `NOTICE`), each tested against a made-up sample
//! file in `tests/fixtures/`.

use std::sync::OnceLock;

use crate::matching::{ProfileCandidate, ProfileOrigin};
use crate::profile::{parse, ProfileFile};

/// The profile files, by id (each file's name and `id`).
const FILES: &[(&str, &str)] = &[
    ("sparkasse-csv-camt-v2", include_str!("../profiles/sparkasse-csv-camt-v2.toml")),
    ("sparkasse-kreditkarte", include_str!("../profiles/sparkasse-kreditkarte.toml")),
    ("ing-giro", include_str!("../profiles/ing-giro.toml")),
    ("dkb-giro", include_str!("../profiles/dkb-giro.toml")),
    ("dkb-giro-legacy", include_str!("../profiles/dkb-giro-legacy.toml")),
    ("n26-en", include_str!("../profiles/n26-en.toml")),
    ("n26-en-legacy", include_str!("../profiles/n26-en-legacy.toml")),
    ("n26-de", include_str!("../profiles/n26-de.toml")),
    ("deutsche-bank", include_str!("../profiles/deutsche-bank.toml")),
    ("consorsbank", include_str!("../profiles/consorsbank.toml")),
    ("revolut", include_str!("../profiles/revolut.toml")),
    ("wise", include_str!("../profiles/wise.toml")),
    ("paypal-de", include_str!("../profiles/paypal-de.toml")),
];

/// A built-in profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltinProfile {
    pub origin: ProfileOrigin,
    pub file: ProfileFile,
}

/// Every built-in profile, in a fixed order. A file that doesn't parse, or
/// whose id isn't its name or that has no version, is left out (the tests
/// make sure none is).
pub fn builtin_profiles() -> &'static [BuiltinProfile] {
    static PROFILES: OnceLock<Vec<BuiltinProfile>> = OnceLock::new();
    PROFILES.get_or_init(|| {
        FILES
            .iter()
            .filter_map(|(id, text)| {
                let file = parse(text.as_bytes()).ok()?;
                let version = file.version?;
                (file.id.as_deref() == Some(*id))
                    .then(|| BuiltinProfile { origin: ProfileOrigin::BuiltIn { id: (*id).to_owned(), version }, file })
            })
            .collect()
    })
}

/// The built-in profiles as candidates for detection, after the user's.
pub fn builtin_candidates() -> Vec<ProfileCandidate<'static>> {
    builtin_profiles()
        .iter()
        .map(|builtin| ProfileCandidate { origin: &builtin.origin, profile: &builtin.file.profile })
        .collect()
}

/// The built-in profile `id`.
pub fn builtin_profile(id: &str) -> Option<&'static BuiltinProfile> {
    builtin_profiles()
        .iter()
        .find(|builtin| matches!(&builtin.origin, ProfileOrigin::BuiltIn { id: known, .. } if known == id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_profile_file_is_built_in() {
        assert_eq!(builtin_profiles().len(), FILES.len(), "a profile file doesn't parse or its id isn't its name");
        for (id, text) in FILES {
            if let Err(error) = parse(text.as_bytes()) {
                panic!("{id}: {error}");
            }
        }
        assert!(builtin_profile("ing-giro").is_some());
        assert!(builtin_profile("nope").is_none());
    }

    /// Built-in profiles are what Kontofux knows, not what someone checked:
    /// each names its sources, and none claims a check against a real file
    /// it didn't have.
    #[test]
    fn every_profile_names_its_sources() {
        for builtin in builtin_profiles() {
            assert!(!builtin.file.sources.is_empty(), "{:?}", builtin.origin);
        }
    }
}
