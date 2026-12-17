/* change_ratchet.rs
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

// The GNOME app changes the database through the closures of
// `kontofux_app::application::App` (`mutate`, `try_mutate`,
// `mutate_with_undo`) only where its modules haven't moved to named
// commands in kontofux-app yet (docs/architecture.md, "Application
// layer"). Their number must not grow: a new change of the database
// belongs in kontofux-app, where every app shares it. When a module moves
// to commands, lower `MOST_CALLS` to the new count.

use std::fs;
use std::path::{Path, PathBuf};

/// The call sites there are now.
const MOST_CALLS: usize = 60;

const CLOSURE_CALLS: [&str; 3] = [".mutate(", ".try_mutate(", ".mutate_with_undo("];

/// How often the sources of this crate call the closures, by file (its
/// path below `src`), in every directory below `src`.
fn calls() -> Vec<(String, usize)> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut calls = Vec::new();
    for path in sources(&src) {
        // This file names them without calling them.
        if path.ends_with("change_ratchet.rs") && path.parent() == Some(src.as_path()) {
            continue;
        }
        let source = fs::read_to_string(&path).expect("a readable source");
        let count = CLOSURE_CALLS.iter().map(|call| source.matches(call).count()).sum();
        if count > 0 {
            let name = path.strip_prefix(&src).expect("below src").to_string_lossy().replace('\\', "/");
            calls.push((name, count));
        }
    }
    calls.sort();
    calls
}

/// The Rust files in `dir` and every directory below it.
fn sources(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).expect("the crate's sources") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }
    found
}

#[test]
fn database_changes_in_the_gnome_app_do_not_grow() {
    let calls = calls();
    let total: usize = calls.iter().map(|(_, count)| count).sum();

    assert!(
        total <= MOST_CALLS,
        "{total} calls of App::mutate, try_mutate and mutate_with_undo, at most {MOST_CALLS} allowed: \
         change the database through a command of kontofux-app instead ({calls:?})"
    );
    assert!(total == MOST_CALLS, "{total} calls now: lower MOST_CALLS to {total}");
}

#[test]
fn the_sources_are_found() {
    assert!(calls().iter().any(|(name, _)| name == "window.rs"), "{:?}", calls());
}

#[test]
fn sources_in_subdirectories_are_found() {
    let dir = std::env::temp_dir().join(format!("kontofux-ratchet-{}", std::process::id()));
    fs::create_dir_all(dir.join("nested/deeper")).unwrap();
    fs::write(dir.join("top.rs"), "").unwrap();
    fs::write(dir.join("nested/deeper/inner.rs"), "").unwrap();
    fs::write(dir.join("nested/notes.txt"), "").unwrap();

    let mut found: Vec<PathBuf> =
        sources(&dir).iter().map(|path| path.strip_prefix(&dir).unwrap().to_path_buf()).collect();
    fs::remove_dir_all(&dir).unwrap();

    found.sort();
    assert_eq!(found, [Path::new("nested").join("deeper").join("inner.rs"), PathBuf::from("top.rs")]);
}
