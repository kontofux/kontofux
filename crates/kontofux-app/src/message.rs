/* message.rs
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

// What a person reads about an outcome or a failure, translated, the same
// in every app (see docs/architecture.md, "Application layer").

/// A message for the user: a toast or a label shows `body`, an alert
/// `heading` above it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserMessage {
    pub heading: Option<String>,
    pub body: String,
}

impl UserMessage {
    /// A message of one line.
    pub fn text(body: String) -> Self {
        UserMessage { heading: None, body }
    }

    /// An alert's heading and body.
    pub fn alert(heading: String, body: String) -> Self {
        UserMessage { heading: Some(heading), body }
    }
}

/// An alert that asks before something is done: its heading and body, and
/// the labels of its two responses (with mnemonics). Cancelling is the
/// default; `destructive` says the confirming response can't be undone,
/// so the shell marks it as such.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub message: UserMessage,
    pub cancel: String,
    pub confirm: String,
    pub destructive: bool,
}
