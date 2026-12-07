/* tier.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The backend uses only the library's stable application API (tier 1 of
//! `kontofux-fints/crates/kontofux-fints/docs/API.md`): never the protocol
//! crate itself nor its unstable protocol tier, which `cargo test
//! --workspace` would make compile (the testkit's dev-dependency turns on
//! `unstable-protocol` for the whole build). Checked on the source text.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Paths into the protocol crate and its tier-2 modules.
const FORBIDDEN: &[&str] = &["kontofux_fints::", "v3::", "dialog::", "security::", "op::Custom"];

fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

#[test]
fn the_backend_uses_only_the_stable_api() {
    let mut files = Vec::new();
    sources(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
    assert!(!files.is_empty());
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        for (number, line) in text.lines().enumerate() {
            for forbidden in FORBIDDEN {
                assert!(!line.contains(forbidden), "{}:{}: uses {forbidden}", file.display(), number + 1);
            }
        }
    }
}

/// The crates the backend depends on directly (normal dependencies, for
/// the host target), by package name, from `cargo tree`: so a renamed
/// dependency, a `[dependencies.x]` table or a target-specific one counts
/// as what it is.
fn direct_dependencies() -> BTreeSet<String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| env!("CARGO").into());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let output = Command::new(cargo)
        .args(["tree", "--offline", "--locked", "--edges", "normal", "--depth", "1", "--prefix", "none"])
        .args(["--format", "{p}", "--package", env!("CARGO_PKG_NAME"), "--manifest-path"])
        .arg(&manifest)
        .output()
        .expect("cargo tree runs");
    assert!(output.status.success(), "cargo tree failed: {}", String::from_utf8_lossy(&output.stderr));
    let tree = String::from_utf8(output.stdout).expect("cargo tree prints UTF-8");
    tree.lines().filter_map(|line| line.split_whitespace().next()).map(str::to_owned).collect()
}

#[test]
fn the_backend_depends_on_no_protocol_crate() {
    let dependencies = direct_dependencies();
    assert!(dependencies.contains("kontofux-fints-banking"), "{dependencies:?}");
    for name in dependencies.iter().filter(|name| name.starts_with("kontofux-fints")) {
        assert!(
            ["kontofux-fints-banking", "kontofux-fints-http", "kontofux-fints-formats"].contains(&name.as_str()),
            "{name} is not part of the application API"
        );
    }
}
