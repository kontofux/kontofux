/* files.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Opening a file of unknown origin for reading: only a regular file, never
//! through a symlink, and never waiting on something that only looks like a
//! file (a FIFO or device would block or answer endlessly).

use std::fs::File;
use std::io;
use std::path::Path;

/// Opens the regular file `path` for reading. Fails (without blocking) for a
/// symlink, a directory, a FIFO, a socket or a device. On Unix the check is
/// made on what was opened (`O_NOFOLLOW | O_NONBLOCK`, then `fstat`), so no
/// entry swapped in meanwhile is followed; elsewhere the entry is checked
/// before and the opened file after opening.
pub fn open_regular_file(path: &Path) -> io::Result<File> {
    let file = open_without_following(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok(file)
}

#[cfg(unix)]
fn open_without_following(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    // O_NONBLOCK keeps opening a FIFO from waiting for a writer; it has no
    // effect on reading a regular file.
    std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)
}

#[cfg(not(unix))]
fn open_without_following(path: &Path) -> io::Result<File> {
    if !std::fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    File::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    struct Dir(std::path::PathBuf);

    impl Dir {
        fn new() -> Self {
            let mut random = [0u8; 8];
            getrandom::fill(&mut random).unwrap();
            let dir = std::env::temp_dir().join(format!("kontofux-files-{:016x}", u64::from_le_bytes(random)));
            std::fs::create_dir(&dir).unwrap();
            Dir(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_regular_file_is_opened_and_read() {
        let dir = Dir::new();
        let path = dir.0.join("a.kfxplugin");
        std::fs::write(&path, b"bytes").unwrap();
        let mut read = Vec::new();
        open_regular_file(&path).unwrap().read_to_end(&mut read).unwrap();
        assert_eq!(read, b"bytes");
    }

    #[test]
    fn a_directory_or_missing_file_is_refused() {
        let dir = Dir::new();
        assert!(open_regular_file(&dir.0).is_err());
        assert!(open_regular_file(&dir.0.join("missing")).is_err());
    }

    /// A symlink is never followed, and a FIFO is refused at once instead of
    /// waiting for a writer.
    #[cfg(unix)]
    #[test]
    fn a_symlink_or_fifo_is_refused_without_waiting() {
        let dir = Dir::new();
        let target = dir.0.join("target");
        std::fs::write(&target, b"bytes").unwrap();
        let link = dir.0.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(open_regular_file(&link).is_err());

        let fifo = dir.0.join("fifo");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success());
        let (sent, opened) = std::sync::mpsc::channel();
        let path = fifo.clone();
        let opener = std::thread::spawn(move || sent.send(open_regular_file(&path).is_err()).unwrap());
        let refused = opened.recv_timeout(std::time::Duration::from_secs(5));
        if refused.is_err() {
            // It waits for a writer: give it one, so the test ends.
            drop(std::fs::OpenOptions::new().write(true).open(&fifo));
        }
        opener.join().unwrap();
        assert_eq!(refused, Ok(true), "refused at once");
    }
}
