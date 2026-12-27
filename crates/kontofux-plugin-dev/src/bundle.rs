/* bundle.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Making a plugin's bundle (`.kfxplugin`) and checking one, with
//! Kontofux's own reader, signature check and manifest parser
//! (`kontofux_app::plugins`), so what the runner accepts Kontofux accepts.

use std::fmt::Write as _;
use std::io::Cursor;
use std::path::Path;

use kontofux_app::plugins::bundle::{self, MAX_CODE_LEN, MAX_MANIFEST_LEN, MAX_SIGNATURE_LEN};
use kontofux_app::plugins::manifest::{self, Manifest};
use kontofux_app::plugins::signature::{self, decode_public_key, Signer};
use kontofux_app::plugins::{fingerprint_text, key_id_text};
use sha2::{Digest, Sha256};

use crate::args::Signing;

/// Reads at most `max` bytes of `path`.
pub fn read_bounded(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() > max {
        return Err(format!("{}: larger than {max} bytes", path.display()));
    }
    Ok(bytes)
}

pub fn read_code(path: &Path) -> Result<Vec<u8>, String> {
    read_bounded(path, MAX_CODE_LEN)
}

pub fn read_manifest(path: &Path) -> Result<String, String> {
    String::from_utf8(read_bounded(path, MAX_MANIFEST_LEN)?).map_err(|_| format!("{}: not UTF-8", path.display()))
}

/// The SHA-256 of `code`, as a manifest's `code` names it.
pub fn code_hash(code: &[u8]) -> String {
    Sha256::digest(code).iter().fold(String::with_capacity(64), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// `manifest` with its top-level `code = "…"` line naming `hash`; its
/// other lines as they are.
pub fn with_code(manifest: &str, hash: &str) -> Result<String, String> {
    let mut found = false;
    let mut in_table = false;
    let mut out = String::with_capacity(manifest.len());
    for line in manifest.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            in_table = true;
        }
        let is_code = !in_table && trimmed.strip_prefix("code").is_some_and(|rest| rest.trim_start().starts_with('='));
        if is_code && !found {
            found = true;
            out.push_str(&format!("code = \"{hash}\"\n"));
        } else {
            out.push_str(line);
        }
    }
    if !found {
        return Err("the manifest has no top-level `code = \"…\"` line to set".into());
    }
    Ok(out)
}

/// The manifest parsed as Kontofux parses it.
pub fn parse_manifest(text: &str) -> Result<Manifest, String> {
    manifest::parse(text.as_bytes()).map_err(|e| format!("the manifest: {e}"))
}

/// Whether `code` is built for the plugin interface `manifest` names (the
/// SDK's `API` it was built with): Kontofux runs it only as exactly that.
pub fn check_api(manifest: &Manifest, code: &[u8]) -> Result<(), String> {
    let built = kontofux_plugin_host::runtime::built_for(code)?;
    if built != manifest.api {
        return Err(format!(
            "the manifest says api = \"{}\", but the code is built for {built} (the SDK's API): set api = \"{built}\"",
            manifest.api
        ));
    }
    Ok(())
}

/// What a Kontofux older than the manifest `text` says it needs wouldn't
/// read: one line for each key newer than its `min_kontofux`.
pub fn warnings(text: &str) -> Vec<String> {
    manifest::newer_keys(text, manifest::KEYS_SINCE)
        .into_iter()
        .map(|(key, since)| {
            format!(
                "warning: the manifest uses {key}, which Kontofux {since} reads first: set about.min_kontofux = \"{since}\" \
                 (older versions refuse the manifest)"
            )
        })
        .collect()
}

/// The bundle of `manifest` and `code`, signed as `signing` says: checked
/// the way Kontofux reads it (its parts, the signature with the carried
/// key and the plugin's id and version, the manifest, the code's hash).
/// An unsigned bundle's manifest gets the code's hash set; a signed one's
/// must name it already (the signature covers it).
pub fn pack(manifest: &str, code: &[u8], signing: &Signing) -> Result<(Vec<u8>, Manifest), String> {
    let hash = code_hash(code);
    let (manifest, key, signature) = match signing {
        Signing::Unsigned => (with_code(manifest, &hash)?, None, None),
        Signing::Signed { public_key, signature } => {
            let key_file =
                String::from_utf8(read_bounded(public_key, 4096)?).map_err(|_| "the public key is not text")?;
            let line = key_file.lines().find(|line| !line.starts_with("untrusted comment:")).unwrap_or_default();
            let key = decode_public_key(line).ok_or("the public key file holds no minisign public key")?;
            let signature = String::from_utf8(read_bounded(signature, MAX_SIGNATURE_LEN)?)
                .map_err(|_| "the signature is not text".to_owned())?;
            (manifest.to_owned(), Some(key), Some(signature))
        }
    };
    let bytes = bundle::bundle_bytes(key.as_ref(), manifest.as_bytes(), signature.as_deref(), code)
        .map_err(|e| format!("can't pack it: {e}"))?;
    let checked = check_bytes(&bytes)?;
    Ok((bytes, checked.manifest))
}

/// What a bundle says about itself.
#[derive(Debug)]
pub struct Checked {
    pub manifest: Manifest,
    pub signer: Signer,
    /// Keys an older Kontofux than the manifest says doesn't read.
    pub warnings: Vec<String>,
}

/// Reads `bytes` as Kontofux reads a bundle (but for trusting its key).
pub fn check_bytes(bytes: &[u8]) -> Result<Checked, String> {
    let mut reader = Cursor::new(bytes);
    let head = bundle::read_head(&mut reader).map_err(|e| format!("not a readable bundle: {e}"))?;
    let verified = signature::verify(&head).map_err(|e| format!("the signature: {e}"))?;
    let manifest = manifest::parse(head.manifest()).map_err(|e| format!("the manifest: {e}"))?;
    if !verified.signed_for(&manifest.id, manifest.version) {
        return Err(format!(
            "the signature is not for this plugin and version: sign with -t \"{}\"",
            signature::purpose(&manifest.id, manifest.version)
        ));
    }
    let code = bundle::read_code(&mut reader, &head, &manifest.code_sha256)
        .map_err(|e| format!("the code: {e} (set the manifest's code with `kontofux-plugin-dev manifest`)"))?;
    check_api(&manifest, &code)?;
    let warnings = warnings(&String::from_utf8_lossy(head.manifest()));
    Ok(Checked { manifest, signer: verified.signer, warnings })
}

/// A summary of a checked bundle for the developer.
pub fn describe(checked: &Checked) -> String {
    let manifest = &checked.manifest;
    let signer = match &checked.signer {
        Signer::Unsigned => "unsigned (only dev mode runs it)".to_owned(),
        Signer::Key { signer, key_id } => {
            format!("signer {} (key id {}, unverified)", fingerprint_text(signer), key_id_text(key_id))
        }
    };
    let permissions = &manifest.permissions;
    format!(
        "{} {} ({}), {:?}\n{signer}\nhosts: {}\nsign-in hosts: {}\nlogins: {}\nsecret: {:?}",
        manifest.id,
        manifest.version,
        manifest.name,
        permissions.kind,
        permissions.hosts.join(", "),
        if permissions.login_hosts.is_empty() { "none".into() } else { permissions.login_hosts.join(", ") },
        permissions.logins.iter().map(|login| login.id.as_str()).collect::<Vec<_>>().join(", "),
        permissions.credentials,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = include_str!("../../../plugins/template/manifest.toml");

    #[test]
    fn the_code_line_is_set_and_nothing_else_changes() {
        let hash = code_hash(b"\0asm");
        assert_eq!(hash.len(), 64);
        let set = with_code(MANIFEST, &hash).unwrap();
        assert!(set.contains(&format!("code = \"{hash}\"\n")));
        assert_eq!(set.lines().count(), MANIFEST.lines().count());
        assert_eq!(parse_manifest(&set).unwrap().code_sha256, <[u8; 32]>::from(Sha256::digest(b"\0asm")));
        assert!(with_code("id = \"x\"\n[about]\ncode = \"x\"\n", &hash).is_err(), "only a top-level line");
        assert!(with_code("id = \"x\"\n", &hash).is_err());
    }

    /// A plugin built for the plugin interface 1.0 (the host's
    /// compatibility plugin).
    const CODE_1_0: &[u8] = include_bytes!("../../kontofux-plugin-host/tests/worlds/1.0/plugin.wasm");

    #[test]
    fn an_unsigned_bundle_is_packed_and_reads_back() {
        let code = CODE_1_0;
        let (bytes, manifest) = pack(MANIFEST, code, &Signing::Unsigned).unwrap();
        assert_eq!(manifest.id.as_str(), "example-api");
        let checked = check_bytes(&bytes).unwrap();
        assert_eq!(checked.signer, Signer::Unsigned);
        assert!(describe(&checked).contains("unsigned"));
        let mut tampered = bytes.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(check_bytes(&tampered).unwrap_err().starts_with("the code"));
        assert!(pack("id = \"bad id\"\ncode = \"0\"\n", code, &Signing::Unsigned).is_err());
    }

    /// The manifest names the interface the code is built for: the SDK's.
    #[test]
    fn the_manifest_s_api_is_the_code_s() {
        let manifest = parse_manifest(&with_code(MANIFEST, &code_hash(CODE_1_0)).unwrap()).unwrap();
        assert_eq!(check_api(&manifest, CODE_1_0), Ok(()));
        let other = Manifest { api: kontofux_banking::plugin::PluginApi { major: 1, minor: 1 }, ..manifest.clone() };
        let error = check_api(&other, CODE_1_0).unwrap_err();
        assert!(error.contains("built for 1.0") && error.contains("set api = \"1.0\""), "{error}");
        let packed = pack(&MANIFEST.replace("api = \"1.0\"", "api = \"1.1\""), CODE_1_0, &Signing::Unsigned);
        assert!(packed.is_err(), "a later api needs a newer Kontofux anyway");
        assert!(check_api(&manifest, b"\0asm\x0d\0\x01\0").is_err(), "not a component");
        // Packing checks it too: code of another world under a 1.0 manifest.
        let mut later = CODE_1_0.to_vec();
        let (from, to) = (b"@1.0.0", b"@1.1.0");
        let mut at = 0;
        while let Some(found) = later[at..].windows(from.len()).position(|window| window == from) {
            later[at + found..at + found + from.len()].copy_from_slice(to);
            at += found + from.len();
        }
        let error = pack(MANIFEST, &later, &Signing::Unsigned).unwrap_err();
        assert!(error.contains("but the code is built for 1.1"), "{error}");
    }

    #[test]
    fn keys_a_kontofux_older_than_min_kontofux_doesn_t_read_are_warned_of() {
        assert!(warnings(MANIFEST).is_empty(), "every key so far came with the first Kontofux with plugins");
    }
}
