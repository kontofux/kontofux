/* fixtures_are_made_up.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! Every fixture of the in-tree plugins (`plugins/*/tests/fixtures`) reads,
//! and the review finds nothing personal in it: no IBAN or card number
//! but made-up ones, no e-mail address but at the example domains, no
//! phone number, no long number (docs/plugins.md, "Fixtures").

use std::path::Path;

use kontofux_plugin_testkit::fixture::read_dir;
use kontofux_plugin_testkit::scrub::review;

#[test]
fn the_in_tree_fixtures_are_made_up() {
    let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut checked = 0;
    for entry in std::fs::read_dir(plugins).unwrap() {
        let fixtures = entry.unwrap().path().join("tests/fixtures");
        if !fixtures.is_dir() {
            continue;
        }
        let exchanges = read_dir(&fixtures).unwrap_or_else(|e| panic!("{e}"));
        let findings = review(&exchanges, &[]);
        assert!(
            findings.is_empty(),
            "{}:\n{}",
            fixtures.display(),
            findings.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n")
        );
        checked += exchanges.len();
    }
    assert!(checked > 0, "the template's fixtures are found");
}
