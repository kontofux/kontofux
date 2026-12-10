/* build.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Embeds the FinTS product registration number, if the build has one.
//!
//! The number comes from the file `fints-product-id` in the repository's
//! root (git-ignored; a release workflow writes it from a secret,
//! docs/building.md). Without the file the build has no number and the
//! bank helper refuses to contact real banks. The number is written into
//! `OUT_DIR` obfuscated (`build/product_id.rs`) and never printed: not in
//! a warning, not in an error.
//!
//! Cargo reruns this script when the file changes or disappears. It can't
//! watch for a file that doesn't exist yet without rebuilding the crate on
//! every build, so adding the file to an existing build directory needs
//! `cargo clean -p kontofux-banking-fints` (docs/building.md).

use std::env;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[path = "build/product_id.rs"]
mod product_id;

/// The file's name in the repository's root.
const FILE_NAME: &str = "fints-product-id";

/// More than any one-line number file: a larger file isn't read whole.
const MAX_FILE_LEN: u64 = 1024;

fn main() -> ExitCode {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/product_id.rs");
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            // Never the file's contents.
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or("CARGO_MANIFEST_DIR is not set")?);
    let path = manifest_dir.join("../..").join(FILE_NAME);
    let contents = read(&path).map_err(|e| format!("can't read {FILE_NAME} in the repository's root: {e}"))?;
    if contents.is_some() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let number = match &contents {
        None => None,
        Some(contents) => Some(product_id::parse(contents).map_err(|e| {
            format!("{FILE_NAME} in the repository's root is no FinTS product registration number: {e}")
        })?),
    };
    // Derived from the build, so the mask differs between versions and
    // targets but the same build is reproducible.
    let seed =
        format!("{} {}", env::var("CARGO_PKG_VERSION").unwrap_or_default(), env::var("TARGET").unwrap_or_default());
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    std::fs::write(out_dir.join("product_id.rs"), product_id::generate(number, &seed))
        .map_err(|e| format!("can't write the generated product_id.rs: {e}"))
}

/// The file's contents, `None` if it doesn't exist; at most
/// [`MAX_FILE_LEN`] + 1 bytes, so an oversized file fails as too long.
fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut contents = Vec::new();
    file.take(MAX_FILE_LEN + 1).read_to_end(&mut contents)?;
    Ok(Some(contents))
}
