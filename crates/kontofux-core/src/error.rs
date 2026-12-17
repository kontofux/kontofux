/* error.rs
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

// Typed errors for creating, opening and saving the encrypted database
// file. Frontends match on the variant to show the right message (wrong
// password vs. damaged file vs. file from a newer version); the `Display`
// texts are English diagnostics for logs, never shown verbatim.

use std::fmt;
use std::io;
use std::path::PathBuf;

/// What was being done when an I/O error occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IoAction {
    Read,
    Write,
    /// Taking the lock that keeps other Kontofux processes away from the
    /// database (see [`DatabaseError::Locked`]).
    Lock,
}

/// Which version field of the file is newer than this build understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatVersion {
    /// The encryption envelope layout.
    Envelope(u8),
    /// The database schema inside the envelope.
    Schema(u32),
}

/// How a database file turned out to be damaged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corruption {
    /// Shorter than its header requires.
    Truncated,
    /// The key block doesn't match its check value (damaged on disk); not
    /// a wrong password.
    Header,
    /// Key-derivation parameters outside the accepted bounds (see
    /// `crypto::KdfParams`), which would otherwise allow a crafted file to
    /// exhaust memory or CPU before the password is even checked.
    KdfParameters,
    /// The password was right but the encrypted content fails
    /// authentication (bit rot, truncation, tampering).
    Payload,
    /// Decrypted fine but isn't a valid encoding of the schema it claims.
    Encoding,
    /// A schema version older than any build ever wrote.
    UnknownSchema(u32),
}

#[derive(Debug)]
#[non_exhaustive]
pub enum DatabaseError {
    EmptyPassword,
    /// [`crate::create_database`] never overwrites an existing file.
    AlreadyExists(PathBuf),
    /// [`crate::create_database`] refuses while backups of an earlier
    /// database are next to the missing file (see
    /// [`crate::database_leftovers`]): the new database's saves would
    /// replace or mix with them.
    LeftoversExist,
    Io {
        action: IoAction,
        source: io::Error,
    },
    /// Not a Kontofux database file at all (wrong magic bytes).
    NotADatabase,
    /// Written by a newer Kontofux; opening it could lose data.
    UnsupportedVersion(FormatVersion),
    /// The password doesn't unlock this file.
    WrongPassword,
    Corrupted(Corruption),
    /// The operating system's random number generator failed.
    Randomness,
    /// Deriving a key from the password failed while creating a database
    /// or changing its password (not expected to happen; a file's own
    /// parameters are reported as [`Corruption::KdfParameters`]).
    KeyDerivation,
    /// Encrypting failed (not expected to happen).
    Encryption,
    /// The database could not be encoded (not expected to happen).
    Encode(String),
    /// Another Kontofux process has the database open.
    Locked,
    /// The file was replaced since this session read or last wrote it
    /// (e.g. restored from a backup or by a sync tool); saving would
    /// overwrite that version.
    ChangedOnDisk,
}

impl fmt::Display for DatabaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DatabaseError::EmptyPassword => f.write_str("password must not be empty"),
            DatabaseError::AlreadyExists(path) => {
                write!(f, "refusing to overwrite existing file at {}", path.display())
            }
            DatabaseError::Io { action, source } => {
                let action = match action {
                    IoAction::Read => "read the database file",
                    IoAction::Write => "write the database file",
                    IoAction::Lock => "lock the database file",
                };
                write!(f, "failed to {action}: {source}")
            }
            DatabaseError::LeftoversExist => {
                f.write_str("backups of an earlier database are next to it; not creating a new one")
            }
            DatabaseError::NotADatabase => f.write_str("not a Kontofux database file"),
            DatabaseError::UnsupportedVersion(FormatVersion::Envelope(version)) => {
                write!(f, "unsupported database envelope version {version} (written by a newer Kontofux?)")
            }
            DatabaseError::UnsupportedVersion(FormatVersion::Schema(version)) => {
                write!(f, "unsupported database schema version {version} (written by a newer Kontofux?)")
            }
            DatabaseError::WrongPassword => f.write_str("incorrect password"),
            DatabaseError::Corrupted(corruption) => write!(f, "database file is damaged: {corruption:?}"),
            DatabaseError::Randomness => f.write_str("the system random number generator failed"),
            DatabaseError::KeyDerivation => f.write_str("the password key derivation failed"),
            DatabaseError::Encryption => f.write_str("encrypting failed"),
            DatabaseError::Encode(message) => write!(f, "failed to encode the database: {message}"),
            DatabaseError::Locked => f.write_str("the database is open in another Kontofux process"),
            DatabaseError::ChangedOnDisk => {
                f.write_str("the database file was changed by something else since it was opened; not overwriting it")
            }
        }
    }
}

impl std::error::Error for DatabaseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DatabaseError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
