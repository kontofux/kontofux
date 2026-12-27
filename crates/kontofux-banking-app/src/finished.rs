/* finished.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! What a finished request changes in the database: the backend's state of
//! the login and what it reported about the login. The app applies them in
//! one change together with what the request's outcome means (for an
//! order: [`crate::payments::finish_sending`]), so one save holds all of
//! them. Saved apart, a crash between them could keep the backend's record
//! of a definite answer (the order's intent cleared) while the order stays
//! `Sending`, which the next start would turn into an unknown outcome that
//! nothing resolves.

use kontofux_banking::LoginReport;
use kontofux_core::extras::keys;
use kontofux_core::{BackendId, BackendState, Database, Date, Timestamp};

use crate::login_states;
use crate::orders::{self, Reconciled};

/// What a request returned besides its response.
#[derive(Debug, Clone)]
pub struct FinishedRequest<'a> {
    /// The backend that ran it.
    pub backend: &'a BackendId,
    /// The existing login it ran on, the only one with a report.
    pub login: Option<&'a str>,
    /// The request created the login.
    pub new_login: bool,
    /// The login's latest state, if the backend returned one.
    pub state: Option<BackendState>,
    pub report: Option<LoginReport>,
    /// The order the request sent, left to its own outcome when the tracked
    /// orders are reconciled.
    pub in_flight: Option<u64>,
    /// What it said about the consent behind its login.
    pub consent: ConsentReport,
}

/// What a request said about the user's consent at an account-information
/// service behind its login (a plugin's `consent-expires`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConsentReport {
    /// Nothing to keep: the request isn't one of such a plugin that read
    /// the login, or it failed.
    #[default]
    Unsaid,
    /// Such a plugin read the login and said the consent ends on that day;
    /// `None`: it didn't say so, so the consent doesn't end soon (any
    /// earlier word on it is no longer true).
    Read(Option<Date>),
}

/// What became of a backend state the helper returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateStored {
    Stored,
    /// The state of a new login would replace the state of a login a bank
    /// connection uses (its record of orders included): refused.
    LoginInUse,
}

/// What [`apply`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// What became of the state, if there was one.
    pub state: Option<StateStored>,
    /// What reconciling the tracked orders found, if the report's login
    /// still has a connection.
    pub reconciled: Option<Reconciled>,
}

/// Stores `state` of a login; `new_login`: the request created the login.
pub fn store_state(database: &mut Database, state: BackendState, new_login: bool) -> StateStored {
    if new_login && login_states::is_in_use(database, &state.backend, &state.login) {
        return StateStored::LoginInUse;
    }
    database.set_backend_state(state);
    StateStored::Stored
}

/// Applies `finished` to `database`: the state, then the report (what the
/// bank offers each account, the tracked orders reconciled with the
/// payment orders but the one in flight).
pub fn apply(database: &mut Database, finished: FinishedRequest<'_>, at: Timestamp) -> Applied {
    let FinishedRequest { backend, login, new_login, state, report, in_flight, consent } = finished;
    let state = state.map(|state| store_state(database, state, new_login));
    if let (ConsentReport::Read(until), Some(login)) = (consent, login) {
        keep_consent(database, backend, login, until);
    }
    let reconciled = match (report, login) {
        (Some(report), Some(login)) => apply_report(database, backend, login, report, in_flight, at),
        _ => None,
    };
    Applied { state, reconciled }
}

/// Keeps on the bank connection that uses `login` (if there still is one)
/// the day its consent ends, or that it doesn't end soon (`None`).
fn keep_consent(database: &mut Database, backend: &BackendId, login: &str, until: Option<Date>) {
    let Some(connection) = database
        .bank_connections
        .iter_mut()
        .find(|connection| connection.backend == *backend && connection.backend_ref.as_deref() == Some(login))
    else {
        return;
    };
    if connection.extras.get(keys::CONSENT_VALID_UNTIL) == until {
        return;
    }
    let mut extras = connection.extras.edit();
    extras.remove(keys::CONSENT_VALID_UNTIL.number());
    if let Some(until) = until {
        extras.put(keys::CONSENT_VALID_UNTIL, until);
    }
    connection.extras = extras.build();
}

/// Keeps what the backend reported about `login` with the bank connection
/// that uses it (if there still is one) and reconciles its tracked orders.
fn apply_report(
    database: &mut Database,
    backend: &BackendId,
    login: &str,
    report: LoginReport,
    in_flight: Option<u64>,
    at: Timestamp,
) -> Option<Reconciled> {
    let connection = database
        .bank_connections
        .iter()
        .find(|connection| connection.backend == *backend && connection.backend_ref.as_deref() == Some(login))
        .map(|connection| connection.id)?;
    crate::services::apply_report(database, connection, &report);
    Some(orders::apply_report(database, connection, report.tracked_orders, in_flight, at))
}

#[cfg(test)]
mod tests {
    use kontofux_core::{ConnectionKind, FinTsPinTan, TrackedOrder, TrackedStatus};

    use super::*;

    fn backend() -> BackendId {
        BackendId::new("fake").unwrap()
    }

    fn kind() -> ConnectionKind {
        ConnectionKind::FinTsPinTan(FinTsPinTan {
            bank_code: "12030000".into(),
            bic: None,
            server_url: "https://fints.invalid/".into(),
            user_id: "user".into(),
            customer_id: None,
            tan_method: None,
            tan_medium: None,
        })
    }

    fn state(login: &str, data: &[u8]) -> BackendState {
        BackendState {
            backend: backend(),
            login: login.into(),
            format: 1,
            data: data.to_vec(),
            captured_at: Timestamp(0),
        }
    }

    fn finished<'a>(
        backend: &'a BackendId,
        login: Option<&'a str>,
        state: Option<BackendState>,
        report: Option<LoginReport>,
    ) -> FinishedRequest<'a> {
        FinishedRequest {
            backend,
            login,
            new_login: false,
            state,
            report,
            in_flight: None,
            consent: ConsentReport::Unsaid,
        }
    }

    #[test]
    fn state_and_report_are_applied_together() {
        let mut db = Database::default();
        let connection = db.add_bank_connection("Bank".into(), kind(), backend(), Some("7".into()));
        let tracked = TrackedOrder {
            entry: "1".into(),
            order_ref: None,
            status: TrackedStatus::Accepted,
            recorded_at: Timestamp(0),
        };
        let report =
            LoginReport { services: Default::default(), accounts: vec![], tracked_orders: vec![tracked.clone()] };

        let backend = backend();
        let applied =
            apply(&mut db, finished(&backend, Some("7"), Some(state("7", b"v2")), Some(report)), Timestamp(1));

        assert_eq!(applied.state, Some(StateStored::Stored));
        assert_eq!(applied.reconciled.map(|found| found.unrecognised), Some(1));
        assert_eq!(db.backend_state(&backend, "7").map(|state| state.data.clone()), Some(b"v2".to_vec()));
        assert_eq!(db.bank_connection(connection).unwrap().tracked_orders, [tracked]);
    }

    #[test]
    fn a_report_of_a_login_without_a_connection_changes_no_connection() {
        let mut db = Database::default();
        let report = LoginReport { services: Default::default(), accounts: vec![], tracked_orders: vec![] };
        let backend = backend();
        let applied = apply(&mut db, finished(&backend, Some("9"), None, Some(report)), Timestamp(1));
        assert_eq!(applied, Applied::default());
    }

    #[test]
    fn a_new_login_never_replaces_one_in_use() {
        let mut db = Database::default();
        db.add_bank_connection("Bank".into(), kind(), backend(), Some("7".into()));
        db.set_backend_state(state("7", b"in use"));
        let backend = backend();
        let new = FinishedRequest { new_login: true, ..finished(&backend, None, Some(state("7", b"new")), None) };

        assert_eq!(apply(&mut db, new, Timestamp(1)).state, Some(StateStored::LoginInUse));
        assert_eq!(db.backend_state(&backend, "7").map(|state| state.data.clone()), Some(b"in use".to_vec()));
    }

    #[test]
    fn a_consent_s_end_is_kept_on_its_connection_and_cleared_when_no_longer_said() {
        let mut db = Database::default();
        let connection = db.add_bank_connection("Service".into(), kind(), backend(), Some("7".into()));
        let other = db.add_bank_connection("Other".into(), kind(), backend(), Some("8".into()));
        let backend = backend();
        let until = Date::new(2026, 12, 30).unwrap();
        let said = |consent| FinishedRequest { consent, ..finished(&backend, Some("7"), None, None) };
        let kept = |db: &Database, id| db.bank_connection(id).unwrap().extras.get(keys::CONSENT_VALID_UNTIL);

        apply(&mut db, said(ConsentReport::Read(Some(until))), Timestamp(1));
        assert_eq!((kept(&db, connection), kept(&db, other)), (Some(until), None));

        apply(&mut db, said(ConsentReport::Unsaid), Timestamp(2));
        assert_eq!(kept(&db, connection), Some(until), "a request that didn't read keeps it");

        apply(&mut db, said(ConsentReport::Read(None)), Timestamp(3));
        assert_eq!(kept(&db, connection), None, "renewed meanwhile");
    }

    #[test]
    fn a_consent_s_end_is_kept_only_on_its_backend_s_connection() {
        let mut db = Database::default();
        let other_backend = BackendId::new("other").unwrap();
        let other = db.add_bank_connection("Other".into(), kind(), other_backend, Some("7".into()));
        let backend = backend();
        let until = Date::new(2026, 12, 30).unwrap();
        let said =
            FinishedRequest { consent: ConsentReport::Read(Some(until)), ..finished(&backend, Some("7"), None, None) };
        apply(&mut db, said, Timestamp(1));
        assert_eq!(db.bank_connection(other).unwrap().extras.get(keys::CONSENT_VALID_UNTIL), None);
    }

    #[test]
    fn a_consent_s_end_of_a_login_without_a_connection_is_kept_nowhere() {
        let mut db = Database::default();
        let connection = db.add_bank_connection("Service".into(), kind(), backend(), Some("7".into()));
        let backend = backend();
        let until = Date::new(2026, 12, 30).unwrap();
        let new = FinishedRequest { consent: ConsentReport::Read(Some(until)), ..finished(&backend, None, None, None) };
        apply(&mut db, new, Timestamp(1));
        let other =
            FinishedRequest { consent: ConsentReport::Read(Some(until)), ..finished(&backend, Some("9"), None, None) };
        apply(&mut db, other, Timestamp(1));
        assert_eq!(db.bank_connection(connection).unwrap().extras.get(keys::CONSENT_VALID_UNTIL), None);
    }
}
