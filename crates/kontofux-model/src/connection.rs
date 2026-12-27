/* connection.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What identifies a bank connection and its banking backend, shared by
//! the app, the bank helper and every backend. Persisted in the database
//! (part of its on-disk format, see `kontofux_core`'s `model`) and sent
//! between app and helper.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::date::Timestamp;
use crate::plugin::PluginLogin;

/// Identifies a banking backend: the component that implements the
/// connection to banks behind Kontofux's backend-neutral boundary (see
/// docs/architecture.md, "How to replace the banking backend").
///
/// Persisted with every bank connection and [`BackendState`], so a
/// backend's id must never change. Valid ids are 1 to [`Self::MAX_LEN`]
/// characters of ASCII lowercase letters, digits, `-` and `_`, starting
/// with a letter.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BackendId(String);

impl BackendId {
    pub const MAX_LEN: usize = 32;

    /// Validates `id` (see the type documentation for the rules).
    pub fn new(id: &str) -> Result<Self, BackendIdError> {
        let valid_char = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_';
        let bytes = id.as_bytes();
        let valid = bytes.len() <= Self::MAX_LEN
            && bytes.first().is_some_and(u8::is_ascii_lowercase)
            && bytes.iter().copied().all(valid_char);
        if valid {
            Ok(BackendId(id.to_string()))
        } else {
            Err(BackendIdError)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BackendId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for BackendId {
    type Error = BackendIdError;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        BackendId::new(&id)
    }
}

impl From<BackendId> for String {
    fn from(id: BackendId) -> Self {
        id.0
    }
}

/// A string that is not a valid [`BackendId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendIdError;

impl fmt::Display for BackendIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "a backend id must be 1 to {} ASCII lowercase letters, digits, '-' or '_', starting with a letter",
            BackendId::MAX_LEN
        )
    }
}

impl std::error::Error for BackendIdError {}

/// How a bank connection authenticates with the bank, with the
/// protocol's own connection settings. New kinds (EBICS, OFX, a PSD2 API,
/// …) are added as new variants at the end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionKind {
    /// FinTS (formerly HBCI) with PIN/TAN authentication.
    FinTsPinTan(FinTsPinTan),
    /// A login through a plugin (see [`crate::plugin`]); never served by the
    /// bank helper.
    Plugin(PluginLogin),
}

impl ConnectionKind {
    /// The FinTS settings, if this is a FinTS login.
    pub fn fints(&self) -> Option<&FinTsPinTan> {
        match self {
            ConnectionKind::FinTsPinTan(settings) => Some(settings),
            ConnectionKind::Plugin(_) => None,
        }
    }

    /// Like [`Self::fints`], for changing them.
    pub fn fints_mut(&mut self) -> Option<&mut FinTsPinTan> {
        match self {
            ConnectionKind::FinTsPinTan(settings) => Some(settings),
            ConnectionKind::Plugin(_) => None,
        }
    }

    /// The plugin login, if this is one.
    pub fn plugin(&self) -> Option<&PluginLogin> {
        match self {
            ConnectionKind::Plugin(login) => Some(login),
            ConnectionKind::FinTsPinTan(_) => None,
        }
    }
}

/// A FinTS TAN method ("Zwei-Schritt-Verfahren") of a login.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinTsTanMethod {
    /// The FinTS security function code, e.g. 921. Identifies the method.
    pub function: u32,
    /// The bank's name for it (e.g. "pushTAN 2.0"), if known; only for
    /// display.
    pub name: Option<String>,
}

/// Settings of a FinTS PIN/TAN login. These are FinTS concepts, the same
/// for every FinTS implementation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinTsPinTan {
    /// Bank sort code ("Bankleitzahl"/BLZ) — FinTS's routing identifier.
    pub bank_code: String,
    pub bic: Option<String>,
    /// The bank's FinTS server URL.
    pub server_url: String,
    /// The login identifier ("Benutzerkennung"/"Anmeldename").
    pub user_id: String,
    /// The customer id ("Kunden-ID"), where the bank distinguishes it from
    /// `user_id`.
    pub customer_id: Option<String>,
    /// The selected TAN method.
    pub tan_method: Option<FinTsTanMethod>,
    /// The selected TAN medium (e.g. the name of a TAN generator or phone).
    pub tan_medium: Option<String>,
}

/// Persistent data a banking backend needs between operations for one
/// login (for FinTS e.g. bank parameters, the system id, the account list
/// and the record of orders sent), kept inside the encrypted database so it
/// never rests unencrypted on disk. The content is opaque to everything but
/// the backend named by `backend`; the database holds at most one state per
/// backend and login, and an operation only ever gets the state of its own
/// login.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendState {
    pub backend: BackendId,
    /// The login the state belongs to: the backend's reference to it (the
    /// bank connection's `backend_ref`).
    pub login: String,
    /// Version of the backend's own encoding of `data`, defined by the
    /// backend so it can recognise state written by an older version.
    pub format: u32,
    #[serde(with = "crate::exact_bytes")]
    pub data: Vec<u8>,
    pub captured_at: Timestamp,
}

impl fmt::Debug for BackendState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print the content: it holds bank user data.
        f.debug_struct("BackendState")
            .field("backend", &self.backend)
            .field("login_len", &self.login.len())
            .field("format", &self.format)
            .field("len", &self.data.len())
            .field("captured_at", &self.captured_at)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_state_debug_does_not_print_its_content() {
        let state = BackendState {
            backend: BackendId::new("example").unwrap(),
            login: "secret login".into(),
            format: 1,
            data: b"secret user data".to_vec(),
            captured_at: Timestamp(0),
        };
        let debug = format!("{state:?}");
        assert!(!debug.contains("secret"));
        assert!(debug.contains("len: 16"));
        assert!(debug.contains("example"));
    }

    #[test]
    fn backend_ids_accept_lowercase_identifiers_only() {
        for valid in ["a", "examplebank", "fints-native", "psd2_api", "x2", &"a".repeat(BackendId::MAX_LEN)] {
            assert_eq!(BackendId::new(valid).map(String::from).as_deref(), Ok(valid), "{valid}");
        }
        for invalid in ["", "ExampleBank", "2fa", "-a", "a b", "a.b", "a/b", "ä", &"a".repeat(BackendId::MAX_LEN + 1)]
        {
            assert_eq!(BackendId::new(invalid), Err(BackendIdError), "{invalid}");
        }
    }

    #[test]
    fn backend_ids_are_validated_when_decoded() {
        let id = BackendId::new("example").unwrap();
        let bytes = postcard::to_stdvec(&id).unwrap();
        assert_eq!(postcard::from_bytes::<BackendId>(&bytes).unwrap(), id);

        let bad = postcard::to_stdvec("Not Valid").unwrap();
        assert!(postcard::from_bytes::<BackendId>(&bad).is_err());
    }
}
