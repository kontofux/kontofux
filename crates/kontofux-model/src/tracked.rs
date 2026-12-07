/* tracked.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The orders a banking backend keeps track of for a login
//! (docs/architecture.md, "Tracked orders"): every order the bank accepted and every
//! order whose outcome isn't known, until the app has taken note of it.
//!
//! The backend's record is its safety net: it is written before an order
//! leaves, so a crash at any point leaves the order in it. The backend
//! reports the record with every request on the login; the app reconciles
//! it with its own payment orders and tells the backend which entries it
//! has settled, so they leave the record.

use serde::{Deserialize, Serialize};

use crate::date::Timestamp;

/// One order of a backend's record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedOrder {
    /// The backend's reference of the record entry, unique within the
    /// login: what the app names to settle it. Opaque to the app, like
    /// every other reference a backend hands out.
    pub entry: String,
    /// The app's reference of the order (its payment order id), if the
    /// order carries one the backend can read.
    pub order_ref: Option<u64>,
    pub status: TrackedStatus,
    /// When the backend recorded the order (UTC).
    pub recorded_at: Timestamp,
}

/// What the backend knows about a tracked order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackedStatus {
    /// The bank accepted it.
    Accepted,
    /// It may or may not have been executed: the user has to check the
    /// account. Never sent again on this basis.
    InDoubt(DoubtReason),
}

/// Why the outcome of an order is in doubt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DoubtReason {
    /// The order may have reached the bank, and no answer arrived.
    NoAnswer,
    /// An answer arrived that couldn't be read.
    UnreadableAnswer,
    /// The bank's answer left the outcome open.
    AnswerOpen,
    /// Asking whether an approval was given failed.
    StatusUnknown,
    /// A pending approval was given up (cancelled, or left over from an
    /// operation that ended); it may have been given all the same.
    ChallengeDropped,
    /// The operation was interrupted while the order was on its way (a
    /// cancellation, a crash).
    Interrupted,
    /// A reason this version doesn't know.
    Other,
}
