/* login_pin.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The optionally stored login PIN of a bank connection.
//!
//! Remembering a connection's PIN (or password) is the user's choice, per
//! connection, and off by default. A stored PIN lives only inside the
//! encrypted database, protected by the data key like everything else in
//! it; in memory it is wiped when dropped and never printed. TANs are never
//! stored: they are valid once.
//!
//! [`PinStorage`] is a connection's setting, [`PinChange`] the only way it
//! changes, so the rules live in one place: a PIN is stored only after the
//! bank accepted it, and a stored PIN the bank rejects is deleted at once
//! (so it is never sent again), while the wish to remember stays.

use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

use crate::database::Database;

/// A bank login's PIN or password, as stored at the user's request.
///
/// The text lives in memory that is wiped when the value is dropped, and
/// `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct LoginSecret(Zeroizing<String>);

/// Why a text can't be stored as a [`LoginSecret`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginSecretError {
    Empty,
    TooLong,
    ContainsNul,
}

impl fmt::Display for LoginSecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LoginSecretError::Empty => "the PIN is empty",
            LoginSecretError::TooLong => "the PIN is too long",
            LoginSecretError::ContainsNul => "the PIN contains a NUL character",
        })
    }
}

impl std::error::Error for LoginSecretError {}

impl LoginSecret {
    /// Longest secret, in bytes: room for a plugin login's credentials (an
    /// API key with its key file). A PIN or password is limited further, to
    /// what the helper protocol carries (1 KiB).
    pub const MAX_LEN: usize = 8 * 1024;

    /// Takes ownership of `text` (no copy is left behind).
    pub fn new(text: String) -> Result<Self, LoginSecretError> {
        let text = Zeroizing::new(text);
        if text.is_empty() {
            Err(LoginSecretError::Empty)
        } else if text.len() > Self::MAX_LEN {
            Err(LoginSecretError::TooLong)
        } else if text.contains('\0') {
            Err(LoginSecretError::ContainsNul)
        } else {
            Ok(Self(text))
        }
    }

    /// The secret itself. Copy it only into memory that is wiped as well.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for LoginSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LoginSecret(<redacted>)")
    }
}

impl Serialize for LoginSecret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for LoginSecret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // `String`'s visitor allocates exactly once; the value is wrapped
        // (and so wiped on drop) before anything else can fail.
        let text = String::deserialize(deserializer)?;
        LoginSecret::new(text).map_err(D::Error::custom)
    }
}

/// Whether Kontofux remembers a connection's login PIN.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PinStorage {
    /// The PIN is asked for every time (the default).
    #[default]
    Off,
    /// The user wants the PIN remembered; the next PIN the bank accepts is
    /// stored.
    Pending,
    /// This PIN answers the connection's PIN prompts.
    Stored(LoginSecret),
}

/// A change to a connection's [`PinStorage`], see [`PinStorage::apply`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinChange {
    /// The user turned remembering on.
    Remember,
    /// The user turned remembering off: any stored PIN is deleted.
    Forget,
    /// The bank accepted this PIN, which the user typed and wants
    /// remembered.
    Accepted(LoginSecret),
    /// The bank rejected the stored PIN.
    StoredRejected,
}

impl PinStorage {
    /// Whether the user wants the PIN remembered.
    pub fn is_on(&self) -> bool {
        !matches!(self, PinStorage::Off)
    }

    /// The stored PIN, if there is one.
    pub fn stored(&self) -> Option<&LoginSecret> {
        match self {
            PinStorage::Stored(pin) => Some(pin),
            PinStorage::Off | PinStorage::Pending => None,
        }
    }

    /// Applies `change`; returns whether anything changed.
    ///
    /// - `Remember` turns `Off` into `Pending` (a stored PIN stays).
    /// - `Forget` turns everything `Off`, deleting a stored PIN.
    /// - `Accepted` stores the PIN, unless remembering is off (the user
    ///   turned it off meanwhile): a PIN is never stored against the
    ///   user's current choice.
    /// - `StoredRejected` deletes a stored PIN and keeps remembering on, so
    ///   the next PIN the bank accepts replaces it.
    pub fn apply(&mut self, change: PinChange) -> bool {
        let next = match (&*self, change) {
            (PinStorage::Off, PinChange::Remember) => PinStorage::Pending,
            (PinStorage::Pending | PinStorage::Stored(_), PinChange::Forget) => PinStorage::Off,
            (PinStorage::Pending, PinChange::Accepted(pin)) => PinStorage::Stored(pin),
            (PinStorage::Stored(old), PinChange::Accepted(pin)) if *old != pin => PinStorage::Stored(pin),
            (PinStorage::Stored(_), PinChange::StoredRejected) => PinStorage::Pending,
            _ => return false,
        };
        *self = next;
        true
    }
}

impl Database {
    /// Applies `change` to the PIN storage of the bank connection `id`.
    /// Returns whether it changed, `None` if there is no such connection.
    pub fn change_pin_storage(&mut self, id: u64, change: PinChange) -> Option<bool> {
        self.bank_connection_mut(id).map(|connection| connection.pin.apply(change))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(text: &str) -> LoginSecret {
        LoginSecret::new(text.to_owned()).unwrap()
    }

    #[test]
    fn secrets_are_validated_and_never_printed() {
        assert_eq!(LoginSecret::new(String::new()), Err(LoginSecretError::Empty));
        assert_eq!(LoginSecret::new("a\0b".into()), Err(LoginSecretError::ContainsNul));
        assert_eq!(LoginSecret::new("1".repeat(LoginSecret::MAX_LEN + 1)), Err(LoginSecretError::TooLong));
        assert!(LoginSecret::new("1".repeat(8 * 1024)).is_ok(), "a plugin's credentials fit");
        let secret = pin("12345");
        assert_eq!(secret.expose(), "12345");
        assert_eq!(format!("{secret:?}"), "LoginSecret(<redacted>)");
        let storage = PinStorage::Stored(secret);
        assert!(!format!("{storage:?}").contains("12345"));
    }

    #[test]
    fn secrets_round_trip_and_invalid_ones_are_refused_when_decoded() {
        let bytes = postcard::to_stdvec(&pin("4711")).unwrap();
        assert_eq!(postcard::from_bytes::<LoginSecret>(&bytes).unwrap(), pin("4711"));
        assert!(postcard::from_bytes::<LoginSecret>(&postcard::to_stdvec("").unwrap()).is_err());
    }

    #[test]
    fn remembering_is_off_by_default() {
        assert_eq!(PinStorage::default(), PinStorage::Off);
        assert!(!PinStorage::default().is_on());
    }

    #[test]
    fn a_pin_is_stored_only_while_remembering_is_on() {
        let mut storage = PinStorage::Off;
        assert!(!storage.apply(PinChange::Accepted(pin("1234"))));
        assert_eq!(storage, PinStorage::Off);

        assert!(storage.apply(PinChange::Remember));
        assert_eq!(storage, PinStorage::Pending);
        assert!(storage.apply(PinChange::Accepted(pin("1234"))));
        assert_eq!(storage.stored(), Some(&pin("1234")));

        // The same PIN again changes nothing; a new one replaces it.
        assert!(!storage.apply(PinChange::Accepted(pin("1234"))));
        assert!(storage.apply(PinChange::Accepted(pin("5678"))));
        assert_eq!(storage.stored(), Some(&pin("5678")));
        // Turning remembering on again keeps the stored PIN.
        assert!(!storage.apply(PinChange::Remember));
        assert_eq!(storage.stored(), Some(&pin("5678")));
    }

    #[test]
    fn a_rejected_pin_is_deleted_but_remembering_stays_on() {
        let mut storage = PinStorage::Stored(pin("1234"));
        assert!(storage.apply(PinChange::StoredRejected));
        assert_eq!(storage, PinStorage::Pending);
        assert!(!storage.apply(PinChange::StoredRejected));
        assert!(storage.apply(PinChange::Accepted(pin("9999"))));
        assert_eq!(storage.stored(), Some(&pin("9999")));
    }

    #[test]
    fn forgetting_deletes_the_pin_and_turns_remembering_off() {
        for mut storage in [PinStorage::Stored(pin("1234")), PinStorage::Pending] {
            assert!(storage.apply(PinChange::Forget));
            assert_eq!(storage, PinStorage::Off);
        }
        let mut off = PinStorage::Off;
        assert!(!off.apply(PinChange::Forget));
        assert!(!off.apply(PinChange::StoredRejected));
    }

    #[test]
    fn changes_reach_only_the_named_connection() {
        let mut db = Database::default();
        let kind = crate::schema::tests::sample_database().bank_connections[0].kind.clone();
        let backend = crate::BackendId::new("example").unwrap();
        let first = db.add_bank_connection("A".into(), kind.clone(), backend.clone(), Some("1".into()));
        let second = db.add_bank_connection("B".into(), kind, backend, Some("2".into()));
        assert_eq!(db.bank_connection(first).unwrap().pin, PinStorage::Off);

        assert_eq!(db.change_pin_storage(first, PinChange::Remember), Some(true));
        assert_eq!(db.change_pin_storage(first, PinChange::Accepted(pin("1234"))), Some(true));
        assert_eq!(db.bank_connection(first).unwrap().pin.stored(), Some(&pin("1234")));
        assert_eq!(db.bank_connection(second).unwrap().pin, PinStorage::Off);
        assert_eq!(db.change_pin_storage(99, PinChange::Forget), None);

        // Removing the connection removes its PIN with it.
        let removed = db.remove_bank_connection(first).unwrap();
        assert!(removed.pin.stored().is_some());
        assert!(db.bank_connections.iter().all(|c| c.pin.stored().is_none()));
    }
}
