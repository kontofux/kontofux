/* bundle.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! ZIP archives of statement files (e.g. a month of daily camt files).
//!
//! Every entry is unpacked into memory, never onto a disk, and recognised
//! by its content alone: names are never used as paths (only to tell a
//! spreadsheet, itself a ZIP archive, from a bundle). Entries that are no
//! statement (a PDF beside the camt files, a read-me) are left out. The
//! archive is bounded before anything is unpacked ([`MAX_ENTRIES`], no
//! ZIP64) and while it is ([`MAX_UNPACKED`] in all, [`MAX_RATIO`] per
//! entry, [`kontofux_banking::validate::MAX_IMPORT_FILE_LEN`] per entry);
//! an archive inside the archive, an encrypted entry or one that doesn't
//! unpack cleanly fails the whole file rather than leaving a part of it
//! out unnoticed.

use std::io::{Cursor, Read};

use kontofux_banking::types::ImportedFile;
use kontofux_banking::validate::{MAX_IMPORTED_STATEMENTS, MAX_IMPORT_FILE_LEN, MAX_TRANSACTIONS_TOTAL};
use kontofux_banking::{BankError, BankErrorKind};

/// Most entries of an archive.
pub const MAX_ENTRIES: usize = 1_000;
/// Most bytes all entries of an archive unpack to.
pub const MAX_UNPACKED: u64 = 64 << 20;
/// Most an entry may unpack to for each byte it takes in the archive.
pub const MAX_RATIO: u64 = 100;

/// The local header of an entry, and the end of an empty archive.
const ENTRY_MAGIC: &[u8] = b"PK\x03\x04";
const EMPTY_MAGIC: &[u8] = b"PK\x05\x06";
/// The end of the central directory, and the locator of its ZIP64 form.
const END_MAGIC: &[u8] = b"PK\x05\x06";
const ZIP64_LOCATOR_MAGIC: &[u8] = b"PK\x06\x07";
const END_LEN: usize = 22;

/// Whether `data` is a ZIP archive.
pub fn sniff(data: &[u8]) -> bool {
    data.starts_with(ENTRY_MAGIC) || data.starts_with(EMPTY_MAGIC)
}

fn invalid(detail: impl Into<String>) -> BankError {
    BankError::new(BankErrorKind::InvalidRequest, detail)
}

/// Checks the entry count the archive's end record names before the
/// archive is opened (which builds a list of every entry).
fn check_directory(data: &[u8]) -> Result<(), BankError> {
    // The end record is the last 22 bytes, followed by a comment of at most
    // 65535 bytes.
    let search = data.len().saturating_sub(END_LEN + u16::MAX as usize);
    let end = data
        .get(search..)
        .and_then(|tail| tail.windows(END_MAGIC.len()).rposition(|window| window == END_MAGIC))
        .map(|at| search + at)
        .ok_or_else(|| invalid("not a ZIP archive: no end record"))?;
    let record = data.get(end..end + END_LEN).ok_or_else(|| invalid("not a ZIP archive: its end record is cut off"))?;
    let entries = u16::from_le_bytes([record[10], record[11]]);
    let zip64 = end >= 20 && data.get(end - 20..end - 16) == Some(ZIP64_LOCATOR_MAGIC);
    if zip64 || entries == u16::MAX {
        return Err(invalid("ZIP64 archives aren't read"));
    }
    if usize::from(entries) > MAX_ENTRIES {
        return Err(invalid("the archive has too many entries"));
    }
    Ok(())
}

/// Whether the archive is a spreadsheet (Office Open XML or OpenDocument)
/// rather than a bundle of statements.
fn is_spreadsheet<R: Read + std::io::Seek>(archive: &zip::ZipArchive<R>) -> bool {
    archive.file_names_raw().any(|name| name == b"[Content_Types].xml" || name == b"mimetype")
}

/// Reads the statement files in a ZIP archive with `read_entry`, which
/// gets each entry's content and returns its statements, `None` for an
/// entry that is no statement file, or an error that fails the archive.
/// `check_cancelled` is asked between entries.
pub fn read(
    data: &[u8],
    read_entry: &mut dyn FnMut(Vec<u8>) -> Result<Option<ImportedFile>, BankError>,
    check_cancelled: &dyn Fn() -> Result<(), BankError>,
) -> Result<ImportedFile, BankError> {
    check_directory(data)?;
    let mut archive =
        zip::ZipArchive::new(Cursor::new(data)).map_err(|e| invalid(format!("not a readable ZIP archive: {e}")))?;
    if archive.len() > MAX_ENTRIES {
        return Err(invalid("the archive has too many entries"));
    }
    if is_spreadsheet(&archive) {
        return Err(BankError::unsupported("reading spreadsheet files"));
    }
    let mut unpacked: u64 = 0;
    let mut bundle: Option<ImportedFile> = None;
    let mut transactions = 0usize;
    for index in 0..archive.len() {
        check_cancelled()?;
        let content = {
            let mut entry = archive
                .by_index(index)
                .map_err(|e| invalid(format!("entry {index} of the archive can't be read: {e}")))?;
            if entry.is_dir() {
                continue;
            }
            let ratio_limit = entry.compressed_size().max(1).saturating_mul(MAX_RATIO);
            let limit = (MAX_IMPORT_FILE_LEN as u64).min(MAX_UNPACKED - unpacked).min(ratio_limit);
            let mut content = Vec::new();
            (&mut entry)
                .take(limit + 1)
                .read_to_end(&mut content)
                .map_err(|e| invalid(format!("entry {index} of the archive doesn't unpack: {e}")))?;
            if content.len() as u64 > limit {
                return Err(invalid(format!("entry {index} of the archive unpacks to too much")));
            }
            unpacked += content.len() as u64;
            content
        };
        if sniff(&content) {
            return Err(invalid("archives inside the archive aren't read"));
        }
        let Some(file) = read_entry(content)? else { continue };
        transactions +=
            file.accounts.iter().map(|account| account.data.transactions.as_ref().map_or(0, Vec::len)).sum::<usize>();
        let bundle = bundle.get_or_insert_with(|| ImportedFile { format: file.format, accounts: Vec::new() });
        if bundle.format != file.format {
            return Err(invalid("the archive holds statements of different formats"));
        }
        if bundle.accounts.len() + file.accounts.len() > MAX_IMPORTED_STATEMENTS
            || transactions > MAX_TRANSACTIONS_TOTAL
        {
            return Err(invalid("the archive holds more statements than one import may"));
        }
        bundle.accounts.extend(file.accounts);
    }
    bundle.ok_or_else(|| invalid("the archive holds no statement files"))
}
