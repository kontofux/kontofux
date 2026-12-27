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
//! (`kontofux-import-readers`, a [`kontofux_banking::TableRead`]); the app
//! works on those here:
//!
//! - [`detect`](mod@detect): where the header is, what each column holds and how
//!   sure that is, the formats of dates and numbers, the sign rule, the
//!   preamble, and which profile (the user's, then the [`builtin`] ones)
//!   describes the table ([`matching`]);
//! - [`mapping`]: rows to proposed bookings with per-row errors, for the
//!   preview of the first rows and for the import (as the neutral
//!   [`kontofux_banking::types::ImportedAccount`] that
//!   `kontofux-banking-app` turns into the database's statements);
//! - [`profile`] and [`export`](mod@export): the profile file format, which the helper
//!   parses when the user imports a profile file, and the export of the
//!   user's profiles (structure only, never a value from a file);
//! - [`values`] and [`header`]: reading cells and header words.
//!
//! Pure and portable: no file access, no database, no time (the day of the
//! import is passed in). The bank helper links it, so it must never
//! depend on `kontofux-core`.

#![forbid(unsafe_code)]

pub mod builtin;
pub mod detect;
pub mod export;
pub mod header;
pub mod mapping;
pub mod matching;
pub mod profile;
pub mod values;

pub use builtin::{builtin_candidates, builtin_profile, builtin_profiles, BuiltinProfile};
pub use detect::{booking_end, detect, ColumnGuess, Detection, PreambleRow, ProfileMatch};
pub use export::{export, ExportError};
pub use mapping::{
    same_status, FileMetadata, MappedTable, Mapping, MappingProblem, RowError, RowOutcome, RowProblem, PREVIEW_ROWS,
};
pub use matching::{ProfileCandidate, ProfileOrigin};
