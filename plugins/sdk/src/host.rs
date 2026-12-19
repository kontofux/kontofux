/* host.rs
 *
 * Copyright 2026 The Kontofux contributors
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */

//! What the host tells a plugin besides HTTP and prompts: today, the
//! user's language, whether to stop; and what the plugin tells it: its
//! progress, and when the user's consent at the provider ends.

pub use crate::bindings::kontofux::plugin::host::Step;
use crate::sys;
use crate::types::Date;

/// Today, in the user's time zone.
pub fn today() -> Date {
    sys::today()
}

/// The user interface's language (e.g. `de-DE`), for the plugin's own
/// messages.
pub fn locale() -> String {
    sys::locale()
}

/// Whether the user asked to stop: return `PluginError::Cancelled` soon.
pub fn cancelled() -> bool {
    sys::cancelled()
}

/// What the plugin turns to now, so Kontofux can say so.
pub fn progress(step: Step) {
    sys::progress(step)
}

/// The user's consent at the provider ends on `until` (an aggregator says
/// so from about two weeks before), so Kontofux can remind the user to
/// renew it in time.
pub fn consent_expires(until: Date) {
    sys::consent_expires(until)
}
