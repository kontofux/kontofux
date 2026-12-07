/* store.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The library's store, kept by the app (docs/architecture.md,
//! "Backend state per login").
//!
//! The library keeps one *record* per access: its state, a pending
//! challenge and the write-ahead intents of orders, replaced as a whole
//! with compare-and-swap on a generation. Here that record is the login's
//! [`BackendState`](kontofux_model::BackendState) in the app's encrypted
//! database (`data` = postcard `(generation, record)`, [`STATE_FORMAT`]):
//! [`OperationStore`] loads it from the operation's state and hands every
//! write to the app ([`Operation::store_state`]). The helper writes nothing
//! to disk.
//!
//! The app runs one bank operation at a time, so the operation is the
//! record's only writer and the generation kept here is the stored one.
//! The library says per write whether it must be durable before it goes on
//! ([`Durability`]): the write-ahead intent of an order, and the changes the
//! app asks for (settling orders, discarding a challenge). During a request
//! that may checkpoint (it may send an order or acknowledge documents,
//! [`Checkpoints::Available`]) such a write is stored by the app first
//! ([`Operation::checkpoint`]); if it can't be, the write fails and the
//! library sends nothing. Every other write travels to the app with the
//! response. Reading requests can't checkpoint: their required writes are
//! settlements and discarded challenges, which the library reports again
//! after a crash, and they never carry an order's intent
//! (docs/architecture.md, "Backend state per login").

use kontofux_banking::validate::MAX_STATE_LEN;
use kontofux_banking::{BankError, BankErrorKind, Operation};
use kontofux_fints_banking::blocking::Store;
use kontofux_fints_banking::store::{Durability, Error, Generation, Kind, Record};
use kontofux_fints_banking::AccessId;
use serde::{Deserialize, Serialize};

/// The version of this encoding, stored as `BackendState::format`.
pub const STATE_FORMAT: u32 = 1;

/// Whether the running request can make writes durable at once
/// ([`Request::may_checkpoint`](kontofux_banking::Request::may_checkpoint)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checkpoints {
    /// Required writes are stored by the app before the library goes on.
    Available,
    /// Every write goes to the app with the response.
    Unavailable,
}

/// The record as the state's data encodes it.
#[derive(Serialize, Deserialize)]
struct StoredRecord<'a> {
    generation: u64,
    #[serde(borrow)]
    record: &'a [u8],
}

/// The library's [`Store`] for one login, over the running operation.
pub struct OperationStore {
    op: Operation,
    access: AccessId,
    login: String,
    checkpoints: Checkpoints,
    /// The record the app has (or will have with the response).
    record: Option<Record>,
}

impl OperationStore {
    /// The store of the login `login` (its reference) with the identity
    /// `access`, holding what the operation's state holds.
    ///
    /// # Errors
    ///
    /// [`BankErrorKind::InvalidState`] if the operation's state is of
    /// another login or can't be read.
    pub fn new(op: &Operation, access: AccessId, login: &str, checkpoints: Checkpoints) -> Result<Self, BankError> {
        let record = match op.backend_state() {
            None => None,
            Some(state) if state.login != login => {
                return Err(BankError::new(BankErrorKind::InvalidState, "the backend state is of another login"))
            }
            Some(state) => Some(decode(state.format, &state.data)?),
        };
        Ok(Self { op: op.clone(), access, login: login.to_owned(), checkpoints, record })
    }

    fn check_access(&self, access: &AccessId) -> Result<(), Error> {
        if *access == self.access {
            Ok(())
        } else {
            // This store keeps one login's record and no other.
            Err(Error::new(Kind::Other))
        }
    }

    /// Hands `record` to the app as the login's state.
    fn hand_over(&self, record: &Record) -> Result<(), Error> {
        let data = encode(record)?;
        self.op.store_state(&self.login, STATE_FORMAT, data);
        Ok(())
    }
}

impl Store for OperationStore {
    fn load(&mut self, access: &AccessId) -> Result<Option<Record>, Error> {
        self.check_access(access)?;
        Ok(self.record.clone())
    }

    fn replace(
        &mut self,
        access: &AccessId,
        expected: Option<Generation>,
        record: &Record,
        durability: Durability,
    ) -> Result<(), Error> {
        self.check_access(access)?;
        if expected != self.record.as_ref().map(Record::generation) {
            return Err(Error::new(Kind::Conflict));
        }
        self.hand_over(record)?;
        if durability == Durability::Required && self.checkpoints == Checkpoints::Available {
            if let Err(error) = self.op.checkpoint() {
                // The old record stays what the app gets with the response:
                // a failed replacement leaves the old record in place.
                if let Some(old) = &self.record {
                    self.hand_over(old)?;
                }
                return Err(Error::new(Kind::Io).with_source(error));
            }
        }
        self.record = Some(record.clone());
        Ok(())
    }
}

fn encode(record: &Record) -> Result<Vec<u8>, Error> {
    let stored = StoredRecord { generation: record.generation().get(), record: record.bytes() };
    let data = postcard::to_stdvec(&stored).map_err(|e| Error::new(Kind::Other).with_source(e))?;
    if data.len() > MAX_STATE_LEN {
        return Err(Error::new(Kind::TooLarge));
    }
    Ok(data)
}

fn decode(format: u32, data: &[u8]) -> Result<Record, BankError> {
    let unreadable = |detail: &str| BankError::new(BankErrorKind::InvalidState, detail);
    if format != STATE_FORMAT {
        return Err(unreadable("the backend state has an unknown format"));
    }
    let stored: StoredRecord<'_> =
        postcard::from_bytes(data).map_err(|_| unreadable("the backend state is damaged"))?;
    Ok(Record::new(Generation::new(stored.generation), stored.record.to_vec()))
}

#[cfg(test)]
mod tests {
    use kontofux_banking::testing::ScriptedInteraction;
    use kontofux_banking::Interrupted;
    use kontofux_fints_banking::{BankCode, UserId};
    use kontofux_model::{BackendId, BackendState, Timestamp};

    use super::*;

    fn backend() -> BackendId {
        BackendId::new(crate::BACKEND_ID).unwrap()
    }

    fn access() -> AccessId {
        AccessId::new(BankCode::germany("99912345").unwrap(), UserId::new("alice").unwrap(), None)
    }

    fn record(generation: u64, bytes: &[u8]) -> Record {
        Record::new(Generation::new(generation), bytes.to_vec())
    }

    fn state_of(record: &Record) -> BackendState {
        BackendState {
            backend: backend(),
            login: "alice".into(),
            format: STATE_FORMAT,
            data: encode(record).unwrap(),
            captured_at: Timestamp(0),
        }
    }

    fn store(script: &ScriptedInteraction, state: Option<BackendState>, checkpoints: Checkpoints) -> OperationStore {
        let op = Operation::new(backend(), Box::new(script.clone()), state);
        OperationStore::new(&op, access(), "alice", checkpoints).unwrap()
    }

    #[test]
    fn a_record_round_trips_through_the_login_state() {
        let script = ScriptedInteraction::new();
        let mut first = store(&script, None, Checkpoints::Available);
        assert_eq!(first.load(&access()).unwrap(), None);

        first.replace(&access(), None, &record(1, b"state"), Durability::BestEffort).unwrap();
        let handed_over = first.op.backend_state().unwrap();
        assert_eq!((handed_over.login.as_str(), handed_over.format), ("alice", STATE_FORMAT));

        let mut second = store(&script, Some(handed_over), Checkpoints::Available);
        assert_eq!(second.load(&access()).unwrap(), Some(record(1, b"state")));
        assert!(script.checkpoints().is_empty(), "best effort never waits for the app");
    }

    #[test]
    fn a_replacement_needs_the_stored_generation() {
        let script = ScriptedInteraction::new();
        let mut store = store(&script, Some(state_of(&record(3, b"old"))), Checkpoints::Available);

        for stale in [None, Some(Generation::new(2)), Some(Generation::new(4))] {
            let error = store.replace(&access(), stale, &record(4, b"new"), Durability::BestEffort).unwrap_err();
            assert_eq!(error.kind(), Kind::Conflict, "{stale:?}");
        }
        assert_eq!(store.load(&access()).unwrap(), Some(record(3, b"old")), "nothing changed");

        store.replace(&access(), Some(Generation::new(3)), &record(4, b"new"), Durability::BestEffort).unwrap();
        assert_eq!(store.load(&access()).unwrap(), Some(record(4, b"new")));
    }

    #[test]
    fn a_required_write_is_stored_by_the_app_before_it_succeeds() {
        let script = ScriptedInteraction::new();
        let mut store = store(&script, None, Checkpoints::Available);

        store.replace(&access(), None, &record(1, b"intent"), Durability::Required).unwrap();

        let checkpoints = script.checkpoints();
        let [Some(stored)] = checkpoints.as_slice() else { panic!("one checkpoint with the record: {checkpoints:?}") };
        assert_eq!((stored.login.as_str(), &stored.data), ("alice", &state_of(&record(1, b"intent")).data));
    }

    #[test]
    fn a_required_write_of_a_request_that_cannot_checkpoint_goes_with_the_response() {
        let script = ScriptedInteraction::new();
        let mut store = store(&script, None, Checkpoints::Unavailable);

        store.replace(&access(), None, &record(1, b"settled"), Durability::Required).unwrap();

        assert!(script.checkpoints().is_empty());
        assert_eq!(store.op.backend_state().unwrap().data, state_of(&record(1, b"settled")).data);
    }

    #[test]
    fn a_required_write_the_app_could_not_store_fails_and_keeps_the_old_record() {
        for refuse in [ScriptedInteraction::refuse_checkpoint as fn(&ScriptedInteraction), |s| {
            s.fail_checkpoint(Interrupted::TimedOut)
        }] {
            let script = ScriptedInteraction::new();
            let mut store = store(&script, Some(state_of(&record(1, b"old"))), Checkpoints::Available);
            refuse(&script);

            let error = store
                .replace(&access(), Some(Generation::new(1)), &record(2, b"intent"), Durability::Required)
                .unwrap_err();

            assert_eq!(error.kind(), Kind::Io);
            assert_eq!(store.load(&access()).unwrap(), Some(record(1, b"old")));
            let response_state = store.op.backend_state().unwrap();
            assert_eq!(response_state.data, state_of(&record(1, b"old")).data, "the response carries the old record");
        }
    }

    #[test]
    fn another_access_is_refused() {
        let script = ScriptedInteraction::new();
        let mut store = store(&script, None, Checkpoints::Available);
        let other = AccessId::new(BankCode::germany("99912345").unwrap(), UserId::new("bob").unwrap(), None);
        assert_eq!(store.load(&other).unwrap_err().kind(), Kind::Other);
        assert_eq!(
            store.replace(&other, None, &record(1, b"x"), Durability::Required).unwrap_err().kind(),
            Kind::Other
        );
    }

    #[test]
    fn an_unreadable_state_is_refused() {
        let op = |state| Operation::new(backend(), Box::new(ScriptedInteraction::new()), Some(state));
        let good = state_of(&record(1, b"x"));
        for bad in [
            BackendState { format: STATE_FORMAT + 1, ..good.clone() },
            BackendState { data: vec![0xff; 3], ..good.clone() },
            BackendState { login: "bob".into(), ..good },
        ] {
            let error = OperationStore::new(&op(bad), access(), "alice", Checkpoints::Available).err().unwrap();
            assert_eq!(error.kind, BankErrorKind::InvalidState);
        }
    }
}
