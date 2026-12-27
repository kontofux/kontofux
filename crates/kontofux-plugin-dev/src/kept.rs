/* kept.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The login's state between runs, in the developer's throwaway
//! directory, only with `--keep-state`: one file, readable by its owner
//! only, written atomically, and not encrypted (unlike Kontofux's
//! database), which the runner says.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use base64ct::{Base64, Encoding};
use kontofux_banking::validate::MAX_STATE_LEN;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// The file's name in the state directory.
pub const FILE_NAME: &str = "kontofux-plugin-dev-state.toml";

/// A login's state as the plugin stored it.
#[derive(Clone, PartialEq, Eq)]
pub struct Kept {
    /// The login's reference (the app's choice, `p1.…`).
    pub login: String,
    pub format: u32,
    pub data: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Kept({}, format {}, {} bytes)", self.login, self.format, self.data.len())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    login: String,
    format: u32,
    data_base64: String,
}

fn path(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

/// The state kept in `dir`, if there is one.
pub fn load(dir: &Path) -> Result<Option<Kept>, String> {
    let path = path(dir);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let mut text = Zeroizing::new(String::new());
    let max = (MAX_STATE_LEN as u64) * 4 / 3 + 4096;
    fs::File::open(&path)
        .and_then(|file| file.take(max + 1).read_to_string(&mut text))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let file: File = toml::from_str(&text).map_err(|e| format!("{}: {}", path.display(), e.message()))?;
    let data =
        Zeroizing::new(Base64::decode_vec(&file.data_base64).map_err(|_| format!("{}: data_base64", path.display()))?);
    if !kontofux_model::is_plugin_login_ref(&file.login) || data.len() > MAX_STATE_LEN {
        return Err(format!("{}: not a state this runner kept", path.display()));
    }
    Ok(Some(Kept { login: file.login, format: file.format, data }))
}

/// Keeps `kept` in `dir`: a new file, owner-only, synced, then renamed
/// over the old one.
pub fn save(dir: &Path, kept: &Kept) -> Result<PathBuf, String> {
    let file = File { login: kept.login.clone(), format: kept.format, data_base64: Base64::encode_string(&kept.data) };
    let text = Zeroizing::new(toml::to_string(&file).map_err(|e| e.to_string())?);
    let target = path(dir);
    let temporary = dir.join(format!(".{FILE_NAME}.{}", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&temporary).and_then(|mut out| {
        out.write_all(text.as_bytes())?;
        out.sync_all()
    });
    if let Err(e) = written.and_then(|()| fs::rename(&temporary, &target)) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("{}: {e}", target.display()));
    }
    Ok(target)
}

/// Removes the state kept in `dir`, if there is one.
pub fn remove(dir: &Path) -> Result<(), String> {
    match fs::remove_file(path(dir)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path(dir).display())),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_state_is_kept_owner_only_and_removed() {
        let dir = std::env::temp_dir().join(format!("kontofux-plugin-dev-kept-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        assert_eq!(load(&dir), Ok(None));
        let kept = Kept { login: "p1.AAECAwQFBgcICQoLDA0ODw".into(), format: 3, data: Zeroizing::new(vec![0, 1, 255]) };
        let path = save(&dir, &kept).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(load(&dir), Ok(Some(kept.clone())));
        save(&dir, &Kept { format: 4, ..kept.clone() }).unwrap();
        assert_eq!(load(&dir).unwrap().unwrap().format, 4, "replaced");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temporary file left");
        fs::write(&path, "login = \"not-a-ref\"\nformat = 1\ndata_base64 = \"\"\n").unwrap();
        assert!(load(&dir).is_err());
        remove(&dir).unwrap();
        assert_eq!(load(&dir), Ok(None));
        remove(&dir).unwrap();
        fs::remove_dir(&dir).unwrap();
    }
}
