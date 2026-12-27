/* dependencies.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The crate graph follows the process boundary: only the sign-in window
//! links WebKit, and the window links nothing that opens, decrypts or
//! writes the user's database, no banking library and no plugin runtime.
//! Checked on the resolved graph of normal (linked) dependencies.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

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

fn is_web_engine(name: &str) -> bool {
    name.starts_with("webkit6") || name.starts_with("soup3") || name.starts_with("javascriptcore6")
}

#[test]
fn the_window_links_no_storage_banking_library_or_plugin_runtime() {
    let crates = linked_crates("kontofux-login-window");
    let forbidden = |name: &str| {
        name == "kontofux-fints"
            || name.starts_with("kontofux-fints-")
            || name.starts_with("wasmtime")
            || [
                "kontofux-core",
                "kontofux-app",
                "kontofux-banking-app",
                "kontofux-banking-fints",
                "kontofux-plugin-host",
                "kontofux-platform",
                "argon2",
                "chacha20poly1305",
                "ring",
                "openssl",
                "openssl-sys",
                "native-tls",
            ]
            .contains(&name)
    };
    let found: Vec<_> = crates.iter().filter(|name| forbidden(name)).collect();
    assert!(found.is_empty(), "the sign-in window links {found:?}");
    assert!(crates.iter().any(|name| is_web_engine(name)), "the check sees WebKit");
}

/// The app's process, the helpers and the runner never link WebKit.
#[test]
fn only_the_window_links_webkit() {
    for package in [
        "kontofux-gnome",
        "kontofux-app",
        "kontofux-platform",
        "kontofux-banking",
        "kontofux-bank-helper",
        "kontofux-plugin-host",
        "kontofux-plugin-dev",
    ] {
        let crates = linked_crates(package);
        let found: Vec<_> = crates.iter().filter(|name| is_web_engine(name)).collect();
        assert!(found.is_empty(), "{package} links {found:?}");
    }
}
