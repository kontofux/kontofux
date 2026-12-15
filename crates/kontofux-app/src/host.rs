/* host.rs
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

// What a shell (the GNOME app, a later native app) provides to `App`: the
// UI thread's executor and timers, keeping the process alive, and asking
// the desktop session to wait (see docs/architecture.md, "Application
// layer"). Implemented once per shell with its toolkit; everything here is
// called on the UI thread only.

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

/// A future that runs on the UI thread; it need not be `Send`.
pub type LocalFuture = Pin<Box<dyn Future<Output = ()>>>;

/// Names a timer of [`Host::call_later`]; the host chooses the number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimerId(u64);

impl TimerId {
    pub fn new(id: u64) -> Self {
        TimerId(id)
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

/// Names what [`Host::inhibit_session_end`] got from the desktop; the host
/// chooses the number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionEndInhibitor(u64);

impl SessionEndInhibitor {
    pub fn new(id: u64) -> Self {
        SessionEndInhibitor(id)
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

/// Keeps the process from ending until dropped (see [`Host::keep_alive`]).
pub struct KeepAlive {
    _guard: Box<dyn Any>,
}

impl KeepAlive {
    /// The process may end once `guard` is dropped.
    pub fn new(guard: impl Any) -> Self {
        KeepAlive { _guard: Box::new(guard) }
    }
}

impl std::fmt::Debug for KeepAlive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeepAlive")
    }
}

/// The services of the shell's toolkit that `App` needs. Every method is
/// called on the UI thread, and every callback must run there.
pub trait Host {
    /// The time now. `App` reads the time only here, so tests can run a
    /// manual clock.
    fn now(&self) -> Instant;

    /// Runs `future` on the UI thread until it completes (GTK:
    /// `glib::spawn_future_local`).
    fn spawn(&self, future: LocalFuture);

    /// Calls `callback` once on the UI thread after `delay` (GTK:
    /// `glib::timeout_add_local_once`).
    fn call_later(&self, delay: Duration, callback: Box<dyn FnOnce()>) -> TimerId;

    /// Stops a timer of [`Self::call_later`] that hasn't fired; one that
    /// fired or is unknown is ignored.
    fn cancel(&self, timer: TimerId);

    /// Calls `callback` once on the UI thread when it has nothing more
    /// urgent to do, after work already pending (GTK:
    /// `glib::idle_add_local_once`).
    fn call_when_idle(&self, callback: Box<dyn FnOnce()>);

    /// Keeps the process running while the result lives, also when no
    /// window is open (GTK: `gio::Application::hold`).
    fn keep_alive(&self) -> KeepAlive;

    /// Asks the desktop to make the end of the session (logging out,
    /// shutting down) wait, showing `reason`; `None` if it offers no way
    /// to (GTK: `GtkApplication::inhibit` for logout).
    fn inhibit_session_end(&self, reason: String) -> Option<SessionEndInhibitor>;

    /// Gives back what [`Self::inhibit_session_end`] returned.
    fn release_session_end(&self, inhibitor: SessionEndInhibitor);
}
