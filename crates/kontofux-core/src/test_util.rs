/* test_util.rs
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

// Test-only helpers shared across this crate's test modules.

use std::fs;
use std::path::{Path, PathBuf};

/// A unique, self-cleaning, owner-only temp directory for a single test.
///
/// The name carries 128 random bits and the directory is created with
/// `create_dir` (never reusing an existing path), so another local user
/// can't pre-create or symlink it in the shared temp directory.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(label: &str) -> Self {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).expect("system random number generator failed");
        let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("kontofux-test-{label}-{suffix}"));
        create_private_dir(&dir);
        TempDir(dir)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(dir).expect("failed to create test temp dir");
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) {
    fs::create_dir(dir).expect("failed to create test temp dir");
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The day demo data ends on in tests (`Database::seeded`).
pub(crate) const DEMO_DAY: crate::Date = crate::Date::new(2026, 5, 20).unwrap();
