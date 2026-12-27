/* dependencies.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The crate graph follows the process boundary (docs/architecture.md,
//! "Crates" and §10): the bank helper, which parses
//! bank data and must be assumed compromisable, links no code that opens,
//! decrypts or writes the user's database, and the app and the neutral
//! crates link no banking library, TLS stack or backend. Checked on the
//! resolved graph of normal (linked) dependencies, so a new path through any
//! crate is caught too.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

/// Names of the crates `package` links (normal dependencies, transitively,
/// for the host target), from `cargo tree`.
fn linked_crates(package: &str) -> BTreeSet<String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| env!("CARGO").into());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let output = Command::new(cargo)
        .args(["tree", "--offline", "--locked", "--edges", "normal", "--prefix", "none", "--format", "{p}"])
        .arg("--manifest-path")
        .arg(&manifest)
        .args(["--package", package])
        .output()
        .expect("cargo tree runs");
    assert!(output.status.success(), "cargo tree failed: {}", String::from_utf8_lossy(&output.stderr));
    let tree = String::from_utf8(output.stdout).expect("cargo tree prints UTF-8");
    let crates: BTreeSet<String> =
        tree.lines().filter_map(|line| line.split_whitespace().next()).map(str::to_owned).collect();
    assert!(crates.contains(package), "{package} not in its own tree: {tree}");
    crates
}

fn assert_not_linked(package: &str, forbidden: impl Fn(&str) -> bool) {
    let crates = linked_crates(package);
    let found: Vec<_> = crates.iter().filter(|name| forbidden(name)).collect();
    assert!(found.is_empty(), "{package} links {found:?}");
}

/// Whether `name` is a crate of the banking library: every crate of its
/// family (`kontofux-fints`, `-banking`, `-types`, `-banks`, `-keys`, …),
/// whether or not it pulls in the others.
fn is_banking_library(name: &str) -> bool {
    name == "kontofux-fints" || name.starts_with("kontofux-fints-")
}

/// The database, its cryptography and the app's side (its banking, its
/// application layer) stay out of the helper and of everything a banking
/// backend is built from.
#[test]
fn the_helper_links_no_storage_or_cryptography() {
    let storage = ["kontofux-core", "kontofux-banking-app", "kontofux-app", "argon2", "blake2", "chacha20poly1305"];
    for package in [
        "kontofux-bank-helper",
        "kontofux-banking-fints",
        "kontofux-banking-demo",
        "kontofux-import-readers",
        "kontofux-import",
        "kontofux-banking",
        "kontofux-model",
    ] {
        assert_not_linked(package, |name| storage.contains(&name));
    }
}

/// The parsers of untrusted import files: CSV, ZIP (and its inflate
/// code), text encodings, spreadsheets, and the crate that holds them.
/// (The app reads its own settings file with quick-xml: that is no
/// imported file.)
const FILE_PARSERS: [&str; 8] =
    ["kontofux-import-readers", "csv", "csv-core", "zip", "flate2", "zlib-rs", "encoding_rs", "calamine"];

/// Imported files are parsed in the helper only (docs/architecture.md,
/// "File import"): the app and the neutral crates link no parser of a file
/// format (the profiles built into the app are trusted data, so TOML is
/// allowed).
#[test]
fn the_app_links_no_parser_of_imported_files() {
    for package in [
        "kontofux-gnome",
        "kontofux-app",
        "kontofux-platform",
        "kontofux-core",
        "kontofux-banking-app",
        "kontofux-banking",
        "kontofux-import",
        "kontofux-model",
    ] {
        assert_not_linked(package, |name| FILE_PARSERS.contains(&name));
    }
}

/// The backends, the helper, the TLS stack and the decoders of TAN images.
const BANKING: [&str; 11] = [
    "kontofux-banking-fints",
    "kontofux-banking-demo",
    "kontofux-bank-helper",
    "rustls",
    "rustls-platform-verifier",
    "rustls-native-certs",
    "rustls-webpki",
    "aws-lc-rs",
    "aws-lc-sys",
    "png",
    "zune-jpeg",
];

/// The banking library, its TLS stack, the backends and the decoders of
/// TAN images are linked only into the helper: the app and the neutral
/// crates stay backend-neutral, and the app decodes no image from a bank.
#[test]
fn the_app_links_no_banking_library() {
    for package in [
        "kontofux-gnome",
        "kontofux-app",
        "kontofux-platform",
        "kontofux-core",
        "kontofux-banking",
        "kontofux-banking-app",
        "kontofux-model",
    ] {
        assert_not_linked(package, |name| is_banking_library(name) || BANKING.contains(&name));
    }
}

/// Dev mode's offline demo backend links no banking library, other backend
/// or TLS stack: it can't reach a bank, whatever it is asked.
#[test]
fn the_offline_demo_links_nothing_that_reaches_a_bank() {
    assert_not_linked("kontofux-banking-demo", |name| {
        is_banking_library(name) || (BANKING.contains(&name) && name != "kontofux-banking-demo")
    });
}

/// The check itself sees through crate boundaries: the app links the
/// database through `kontofux-core` and the helper links the library's TLS
/// stack through the backend.
#[test]
fn the_dependency_check_finds_transitive_crates() {
    assert!(linked_crates("kontofux-gnome").contains("argon2"));
    let helper = linked_crates("kontofux-bank-helper");
    assert!(helper.contains("kontofux-fints-banking") && helper.contains("rustls"));
    // Leaves of the library's family that pull in nothing of it are caught
    // by their name.
    assert!(helper.contains("kontofux-fints-types") && is_banking_library("kontofux-fints-types"));
    assert!(!is_banking_library("kontofux-banking-fints"), "the adapter is listed by its own name");
    assert!(helper.contains("png") && helper.contains("zune-jpeg"), "the helper decodes TAN images");
    for parser in ["kontofux-import-readers", "csv-core", "zip", "encoding_rs"] {
        assert!(helper.contains(parser), "the helper reads imported files with {parser}");
    }
}
