/* dev_mode.rs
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

// Whether this run is a `--dev` one — see the GNOME app's `main()`, which
// parses the flag and calls `init` with it before anything else happens.
// Kept as a small global rather than threaded through every call site that
// needs it (`paths::AppDirs`, the window title, whether `App::create` seeds
// demo data, ...) since those live in otherwise-unrelated modules with no
// natural shared owner to carry a `bool` through.
//
// Development mode exists so a developer can run or test the app without
// ever touching a real user's app-data directory — see `is_dev_mode`'s doc
// comment for the guarantee that gives `cargo test` specifically.

use std::sync::OnceLock;

static DEV_MODE: OnceLock<bool> = OnceLock::new();

/// Records whether this run is in development mode. Must be called
/// exactly once, before anything else in the app calls [`is_dev_mode`] —
/// `main()` does this as its very first action, ahead of even parsing
/// locale/gettext setup, so nothing can observe an uninitialized value.
pub fn init(dev: bool) {
    DEV_MODE.set(dev).expect("dev_mode::init() called more than once");
}

/// Whether this run should treat itself as a development run: use a
/// `kontofux_dev` app-data directory instead of `kontofux` (see
/// `paths::AppDirs`), seed a freshly created database with demo data, and
/// show a "DEMO" prefix in the window title.
///
/// Always `true` when compiled as a test (`cfg!(test)`, true for any
/// `cargo test` run, regardless of `init()` ever having been called) —
/// nobody running the test suite should have to remember to opt into
/// isolation from their own real app data first; it's the default
/// nothing can accidentally bypass. `cfg!(test)` holds only for this
/// crate's own tests, so the crates that use this one enable the
/// `test-support` feature in their `[dev-dependencies]`, which does the
/// same for their tests (`paths` checks it here, the GNOME app with the
/// directories it really passes, and this crate's tests in `tests/`
/// enable it the same way). Outside of
/// tests, this reflects whichever value `init()` was called with — see
/// `--dev` in `main()`.
pub fn is_dev_mode() -> bool {
    if cfg!(any(test, feature = "test-support")) {
        return true;
    }
    *DEV_MODE.get().expect("dev_mode::init() must run before is_dev_mode() is called")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_dev_mode_is_always_true_under_test_regardless_of_init() {
        // `init()` is deliberately never called in this test binary's
        // `main()` (tests don't go through `main()` at all) — this is
        // exactly the "can't forget to opt in" guarantee `is_dev_mode`
        // documents, exercised directly.
        assert!(is_dev_mode());
    }
}
