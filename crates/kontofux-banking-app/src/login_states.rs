/* login_states.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Logins live in their backend states, which the database keeps (one per
//! backend and login); bank connections refer to them by their
//! `backend_ref`. Removing a login is removing its state: no bank contact.
//!
//! A login setup creates the login's state first and records the bank
//! connection only once the user confirms; an abandoned setup removes the
//! state again. If the app stops in between (crash, power loss), the state
//! stays with nothing referring to it: [`remove_unused`] deletes such states
//! when the database is opened. A login in use ([`is_in_use`]) keeps its
//! state: a setup creating it anew must not replace it.

use kontofux_core::{BackendId, Database};

/// Whether a bank connection of `backend` in `database` uses the login
/// `login` (its reference).
pub fn is_in_use(database: &Database, backend: &BackendId, login: &str) -> bool {
    database
        .bank_connections
        .iter()
        .any(|connection| connection.backend == *backend && connection.backend_ref.as_deref() == Some(login))
}

/// Whether `backend` may act on the login `login`: `Err` with the backend
/// that owns it if only connections of another backend use it.
/// Connections keep naming the backend that created them, and only that
/// one can read their references and state (`docs/architecture.md` §10): a
/// connection of another backend has to be set up again. A login no
/// connection uses yet (one being set up) is the running backend's.
pub fn owner_check(database: &Database, backend: &BackendId, login: &str) -> Result<(), BackendId> {
    let mut owners = database
        .bank_connections
        .iter()
        .filter(|connection| connection.backend_ref.as_deref() == Some(login))
        .map(|connection| &connection.backend);
    match owners.clone().find(|owner| *owner == backend) {
        Some(_) => Ok(()),
        None => owners.next().map_or(Ok(()), |other| Err(other.clone())),
    }
}

/// Removes the backend states no bank connection refers to; how many.
///
/// Only while no login setup is in progress: the login of a running setup
/// has no connection yet either.
pub fn remove_unused(database: &mut Database) -> usize {
    let unused: Vec<(BackendId, String)> = database
        .backend_states
        .iter()
        .filter(|state| !is_in_use(database, &state.backend, &state.login))
        .map(|state| (state.backend.clone(), state.login.clone()))
        .collect();
    for (backend, login) in &unused {
        database.remove_backend_state(backend, login);
    }
    unused.len()
}

#[cfg(test)]
mod tests {
    use kontofux_core::{BackendState, ConnectionKind, FinTsPinTan, Timestamp};

    use super::*;

    fn kind(user: &str) -> ConnectionKind {
        ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.invalid/".into(),
            user_id: user.into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        })
    }

    fn backend() -> BackendId {
        BackendId::new("fake").unwrap()
    }

    fn state(backend: BackendId, login: &str) -> BackendState {
        BackendState { backend, login: login.into(), format: 1, data: vec![1], captured_at: Timestamp(0) }
    }

    #[test]
    fn a_login_is_in_use_by_a_connection_of_its_backend() {
        let mut db = Database::default();
        db.add_bank_connection("Bank".into(), kind("1"), backend(), Some("1".into()));
        assert!(is_in_use(&db, &backend(), "1"));
        assert!(!is_in_use(&db, &backend(), "2"));
        assert!(!is_in_use(&db, &BackendId::new("other").unwrap(), "1"));
    }

    /// A connection keeps naming the backend that created it: after a
    /// switch, another backend must not get its login.
    #[test]
    fn a_login_of_another_backends_connection_is_not_this_backends() {
        let (old, new) = (BackendId::new("old").unwrap(), BackendId::new("new").unwrap());
        let mut db = Database::default();
        db.add_bank_connection("Bank".into(), kind("1"), old.clone(), Some("1".into()));

        assert_eq!(owner_check(&db, &new, "1"), Err(old.clone()));
        assert_eq!(owner_check(&db, &old, "1"), Ok(()));
        assert_eq!(owner_check(&db, &new, "2"), Ok(()), "no connection yet: a login being set up");
        db.add_bank_connection("Bank".into(), kind("2"), new.clone(), Some("1".into()));
        assert_eq!(owner_check(&db, &new, "1"), Ok(()), "the same reference, also a connection of this backend");
    }

    #[test]
    fn states_without_a_connection_are_removed() {
        let other = BackendId::new("other").unwrap();
        let mut db = Database::default();
        db.add_bank_connection("Bank".into(), kind("1"), backend(), Some("1".into()));
        db.set_backend_state(state(backend(), "1"));
        db.set_backend_state(state(backend(), "2"));
        // Same reference, but another backend's state.
        db.set_backend_state(state(other.clone(), "1"));

        assert_eq!(remove_unused(&mut db), 2);

        assert!(db.backend_state(&backend(), "1").is_some());
        assert!(db.backend_state(&backend(), "2").is_none());
        assert!(db.backend_state(&other, "1").is_none());
        assert_eq!(remove_unused(&mut db), 0, "nothing left to remove");
    }
}
