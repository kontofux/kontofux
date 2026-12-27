/* state.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! The login's state: what the plugin keeps from one operation to the next
//! (a session, the provider's ids of the accounts), in a format of its own,
//! at most 32 MiB. Kontofux stores it in its encrypted database with the
//! operation's outcome.
//!
//! The `format` number is the plugin's: a new version of a plugin reads
//! the formats its older versions wrote, or fails with
//! `PluginError::Other` and asks the user to set the connection up again;
//! a format newer than it knows it refuses.

pub use crate::bindings::kontofux::plugin::host::State;
use crate::sys;
use crate::types::PluginError;

/// The longest state, in bytes.
pub const MAX_STATE_LEN: usize = 32 << 20;

/// The login's state as the plugin last stored it.
pub fn load() -> Option<State> {
    sys::load_state()
}

/// Replaces the login's state.
pub fn store(state: &State) -> Result<(), PluginError> {
    if state.data.len() > MAX_STATE_LEN {
        return Err(PluginError::Other(format!("a state is at most {MAX_STATE_LEN} bytes")));
    }
    sys::store_state(state).map_err(PluginError::Other)
}

#[cfg(feature = "json")]
impl State {
    /// `value` as JSON, in `format`.
    pub fn json<T: serde::Serialize>(format: u32, value: &T) -> Result<Self, PluginError> {
        let data = serde_json::to_vec(value).map_err(|e| PluginError::Other(format!("can't keep the state: {e}")))?;
        Ok(State { format, data })
    }

    /// The state's data read as JSON.
    pub fn read_json<T: serde::de::DeserializeOwned>(&self) -> Result<T, PluginError> {
        serde_json::from_slice(&self.data).map_err(|e| PluginError::Other(format!("can't read the state: {e}")))
    }
}
