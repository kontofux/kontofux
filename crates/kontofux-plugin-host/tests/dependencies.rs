/* dependencies.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The crate graph follows the process boundary: the plugin host, which
//! runs code nobody reviewed for this machine, links nothing that opens,
//! decrypts or writes the user's database, no banking library and no other
//! backend; and only it links the plugin runtime and its HTTP client.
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

#[test]
fn the_host_links_no_storage_banking_library_or_other_backend() {
    let crates = linked_crates("kontofux-plugin-host");
    let forbidden = |name: &str| {
        name == "kontofux-fints"
            || name.starts_with("kontofux-fints-")
            || [
                "kontofux-core",
                "kontofux-app",
                "kontofux-banking-app",
                "kontofux-banking-fints",
                "kontofux-banking-demo",
                "kontofux-import-readers",
                "kontofux-platform",
                "argon2",
                "blake2",
                "chacha20poly1305",
                "ring",
                "openssl",
                "openssl-sys",
                "native-tls",
            ]
            .contains(&name)
    };
    let found: Vec<_> = crates.iter().filter(|name| forbidden(name)).collect();
    assert!(found.is_empty(), "the plugin host links {found:?}");
    // The check sees what the host does link.
    assert!(crates.contains("wasmtime") && crates.contains("rustls") && crates.contains("kontofux-sandbox"));
}

/// The plugin runtime and the host's HTTP client stay in the host: the
/// app, the bank helper and the neutral crates don't link them.
#[test]
fn only_the_host_links_the_plugin_runtime() {
    for package in [
        "kontofux-gnome",
        "kontofux-app",
        "kontofux-platform",
        "kontofux-core",
        "kontofux-banking",
        "kontofux-banking-app",
        "kontofux-bank-helper",
        "kontofux-model",
    ] {
        let crates = linked_crates(package);
        let found: Vec<_> =
            crates.iter().filter(|name| name.starts_with("wasmtime") || name.starts_with("ureq")).collect();
        assert!(found.is_empty(), "{package} links {found:?}");
    }
}
