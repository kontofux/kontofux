/* dependencies.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Plugins stay an add-on: no crate of the app, the bank helper or the
//! plugin host links the plugin kit (SDK, test kit) or this runner; only
//! the runner does. Checked on the resolved graph of normal dependencies.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

fn linked_crates(package: &str) -> BTreeSet<String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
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
    tree.lines().filter_map(|line| line.split_whitespace().next()).map(str::to_owned).collect()
}

const PLUGIN_KIT: [&str; 3] = ["kontofux-plugin-sdk", "kontofux-plugin-testkit", "kontofux-plugin-dev"];

#[test]
fn nothing_but_the_runner_links_the_plugin_kit() {
    for package in [
        "kontofux-gnome",
        "kontofux-app",
        "kontofux-platform",
        "kontofux-core",
        "kontofux-model",
        "kontofux-banking",
        "kontofux-banking-app",
        "kontofux-bank-helper",
        "kontofux-plugin-host",
        "kontofux-import",
        "kontofux-import-readers",
    ] {
        let crates = linked_crates(package);
        assert!(crates.contains(package), "{package} is in its own tree");
        let found: Vec<_> = PLUGIN_KIT.iter().filter(|kit| crates.contains(**kit)).collect();
        assert!(found.is_empty(), "{package} links {found:?}");
    }
    let runner = linked_crates("kontofux-plugin-dev");
    assert!(runner.contains("kontofux-plugin-testkit") && runner.contains("kontofux-plugin-host"));
}
