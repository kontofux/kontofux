/* secret.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! A PIN, password or TAN on its way between the user and the backend.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

/// Secret text (PIN, password, TAN). Its memory is wiped when dropped, and
/// `Debug` never shows the content. Deliberately neither `Clone` nor
/// `Display`, so it doesn't end up in logs or stray copies by accident.
///
/// It is serialised as a plain string: protocol frames carrying secrets are
/// themselves held in zeroizing buffers (see [`crate::framing`]).
pub struct Secret(Zeroizing<String>);

impl Secret {
    /// Wraps a secret string. The `String` is moved, not copied.
    pub fn new(secret: String) -> Self {
        Self(Zeroizing::new(secret))
    }

    /// The secret text.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Length in bytes.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the secret is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<Zeroizing<String>> for Secret {
    fn from(secret: Zeroizing<String>) -> Self {
        Self(secret)
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl PartialEq for Secret {
    fn eq(&self, other: &Self) -> bool {
        // Not constant-time: only used to compare protocol messages in
        // tests, never to check a secret against a stored one.
        self.0 == other.0
    }
}

impl Eq for Secret {}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Secret::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_is_redacted() {
        let secret = Secret::new("12345".to_owned());
        assert_eq!(format!("{secret:?}"), "Secret(<redacted>)");
        assert_eq!(secret.expose(), "12345");
        assert_eq!(secret.len(), 5);
    }

    #[test]
    fn serde_round_trip() {
        let bytes = postcard::to_stdvec(&Secret::new("4711".to_owned())).unwrap();
        let decoded: Secret = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(decoded.expose(), "4711");
    }
}
