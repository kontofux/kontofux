/* lib.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Kontofux's import of table files (CSV and the like): how a bank's table
//! is read, written down as an import profile.
//!
//! The bank helper reads a file's bytes into checked text cells
//! (`kontofux-import-readers`); this crate works on what comes out of that
//! and on profiles. For now it holds the profile file format ([`profile`]),
//! which the helper parses when the user imports a profile file and the
//! app uses for the profiles built into it.
//!
//! Pure and portable: no file access, no database. The bank helper links
//! it, so it must never depend on `kontofux-core`.

#![forbid(unsafe_code)]

pub mod profile;
