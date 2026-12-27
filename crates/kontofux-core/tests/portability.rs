/* portability.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The portable crates stay portable (docs/architecture.md, "Portability"):
//! the crates of the workspace's `default-members`, which CI builds and
//! tests on Linux, macOS and Windows, contain no system-specific code and
//! link no GUI toolkit. System-specific code lives in `fs_atomic.rs` (durable
//! writes are part of the storage format's guarantees), in
//! `kontofux-platform`'s functions (one implementation per system of what
//! `std` doesn't give) and in a few Unix-only tests, listed in [`ALLOWED`];
//! everything else that needs the operating system belongs to an app or to
//! the bank helper's crates.
//!
//! The source check reads the code only: comments and string literals are
//! left out, so they may name anything.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// System-specific code the portable crates may contain: (file relative to
/// the workspace, pattern, why).
const ALLOWED: &[(&str, &str, &str)] = &[
    ("crates/kontofux-core/src/fs_atomic.rs", "libc", "renames that never replace on Linux and macOS"),
    ("crates/kontofux-core/src/fs_atomic.rs", "windows_sys", "MoveFileExW, the rename that never replaces"),
    ("crates/kontofux-core/src/fs_atomic.rs", "std::os", "the renames' paths, owner-only permissions on Unix"),
    ("crates/kontofux-core/src/fs_atomic.rs", "cfg(target_os)", "the renames on Linux and macOS"),
    ("crates/kontofux-core/src/fs_atomic.rs", "cfg(unix)", "permissions, times and directory fsync, Unix tests"),
    ("crates/kontofux-core/src/fs_atomic.rs", "cfg(windows)", "MoveFileExW on Windows"),
    ("crates/kontofux-core/src/storage.rs", "cfg(unix)", "tests of the files' permissions, a symlinked database"),
    ("crates/kontofux-core/src/storage.rs", "std::os", "tests of the files' permissions, a symlinked database"),
    ("crates/kontofux-core/src/backups.rs", "cfg(unix)", "test that symlinked backups count"),
    ("crates/kontofux-core/src/backups.rs", "std::os", "test that symlinked backups count"),
    ("crates/kontofux-core/src/test_util.rs", "cfg(unix)", "owner-only test directories"),
    ("crates/kontofux-core/src/test_util.rs", "std::os", "owner-only test directories"),
    ("crates/kontofux-core/src/attachments.rs", "cfg(unix)", "test that symlinks are never followed"),
    ("crates/kontofux-core/src/attachments.rs", "std::os", "test that symlinks are never followed"),
    ("crates/kontofux-core/src/leftovers.rs", "cfg(unix)", "test that symlinks are moved, never followed"),
    ("crates/kontofux-core/src/leftovers.rs", "std::os", "test that symlinks are moved, never followed"),
    ("crates/kontofux-platform/src/files.rs", "cfg(unix)", "O_NOFOLLOW and O_NONBLOCK on Unix, its tests"),
    ("crates/kontofux-platform/src/files.rs", "libc", "O_NOFOLLOW and O_NONBLOCK"),
    ("crates/kontofux-platform/src/files.rs", "std::os", "OpenOptionsExt, the symlink test"),
    ("crates/kontofux-app/src/plugins/catalog.rs", "cfg(unix)", "test that symlinked plugins are never read"),
    ("crates/kontofux-app/src/plugins/catalog.rs", "std::os", "test that symlinked plugins are never read"),
    ("crates/kontofux-app/src/plugins/install.rs", "cfg(unix)", "tests: owner-only copies, symlinks never followed"),
    ("crates/kontofux-app/src/plugins/install.rs", "std::os", "tests: owner-only copies, symlinks never followed"),
    ("crates/kontofux-app/src/plugin_setup.rs", "cfg(unix)", "test that a symlinked credential file is not read"),
    ("crates/kontofux-app/src/plugin_setup.rs", "std::os", "test that a symlinked credential file is not read"),
    ("crates/kontofux-app/src/paths.rs", "cfg(unix)", "test that a symlinked plugin extension is not read"),
    ("crates/kontofux-app/src/paths.rs", "std::os", "test that a symlinked plugin extension is not read"),
    ("crates/kontofux-app/tests/statement_files.rs", "cfg(unix)", "tests with symlinks, a FIFO, a read-only folder"),
    ("crates/kontofux-app/tests/statement_files.rs", "std::os", "tests with symlinks, a FIFO, a read-only folder"),
    ("crates/kontofux-platform/src/time.rs", "libc", "the C library's local time (std knows no time zones)"),
    ("crates/kontofux-platform/src/time.rs", "cfg(unix)", "localtime_r on Unix, the time zone test"),
    ("crates/kontofux-platform/src/time.rs", "cfg(windows)", "localtime_s on Windows"),
    ("crates/kontofux-platform/src/disk.rs", "libc", "statvfs for the free space before a backup"),
    ("crates/kontofux-platform/src/disk.rs", "std::os", "the path's bytes for statvfs, UTF-16 on Windows"),
    ("crates/kontofux-platform/src/disk.rs", "cfg(unix)", "statvfs on Unix"),
    ("crates/kontofux-platform/src/disk.rs", "windows_sys", "GetDiskFreeSpaceExW on Windows"),
    ("crates/kontofux-platform/src/disk.rs", "cfg(windows)", "GetDiskFreeSpaceExW on Windows"),
    ("crates/kontofux-platform/src/documents.rs", "libc", "getuid, O_NOFOLLOW, unlinkat for the private directory"),
    ("crates/kontofux-platform/src/documents.rs", "std::os", "owner and modes of the private directory and copies"),
    ("crates/kontofux-platform/src/documents.rs", "cfg(unix)", "private directory checks and removal on Unix"),
    ("crates/kontofux-platform/src/documents.rs", "cfg(target_os)", "copies only on Linux"),
    ("crates/kontofux-platform/src/helper.rs", "cfg(unix)", "the bank helper's start on Unix"),
    ("crates/kontofux-platform/src/helper.rs", "cfg(windows)", "the bank helper's start on Windows"),
    ("crates/kontofux-platform/src/helper/unix.rs", "libc", "descriptors, signals and waiting in the child's start"),
    ("crates/kontofux-platform/src/helper/unix.rs", "std::os", "Command::pre_exec"),
    ("crates/kontofux-platform/src/helper/unix.rs", "cfg(target_os)", "close_range on Linux"),
    ("crates/kontofux-platform/src/helper/tests.rs", "cfg(unix)", "descriptor and signal checks of the started child"),
    ("crates/kontofux-platform/src/helper/tests.rs", "cfg(windows)", "the Windows working directory and SystemRoot"),
    ("crates/kontofux-platform/src/helper/tests.rs", "libc", "unmarked descriptor; fstat, rlimit in the child"),
    ("crates/kontofux-platform/src/helper/tests.rs", "std::os", "the file's inode, raw descriptors, SIGKILL status"),
];

/// Configuration predicates that select an operating system.
const SYSTEM_PREDICATES: [&str; 6] = ["unix", "windows", "target_os", "target_family", "target_vendor", "target_env"];

/// Modules of `std::os`.
const OS_MODULES: [&str; 12] =
    ["unix", "windows", "fd", "linux", "macos", "darwin", "ios", "android", "freebsd", "wasi", "raw", "fortanix_sgx"];

/// Crate names of GNOME's toolkit and gettext as they appear in source
/// (`gtk::…`, `gtk4::…`, `adw::…`).
const TOOLKIT_PATHS: [&str; 13] =
    ["gtk", "gtk4", "gdk", "gdk4", "gsk", "gsk4", "glib", "gio", "gobject", "pango", "cairo", "adw", "gettextrs"];

/// Package families of GNOME's toolkit and gettext as they appear in the
/// dependency graph (`gtk4`, `gtk4-sys`, `glib-macros`, `gettext-rs`, …).
const TOOLKIT_PACKAGES: [&str; 12] = [
    "gtk4",
    "gdk4",
    "gsk4",
    "gdk-pixbuf",
    "glib",
    "gio",
    "gobject",
    "pango",
    "cairo",
    "graphene",
    "libadwaita",
    "gettext",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The portable crates' directories relative to the workspace: the
/// `default-members` of the workspace's Cargo.toml.
fn portable_crates() -> Vec<String> {
    let manifest = fs::read_to_string(workspace_root().join("Cargo.toml")).expect("the workspace's Cargo.toml");
    let list = manifest
        .split_once("\ndefault-members = [")
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(list, _)| list)
        .expect("Cargo.toml has `default-members = [...]`");
    let crates: Vec<String> = list
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim().trim_end_matches(','))
        .filter(|entry| !entry.is_empty())
        .map(|entry| entry.trim_matches('"').to_owned())
        .collect();
    assert!(crates.len() >= 6, "default-members lists the portable crates: {crates:?}");
    for dir in &crates {
        assert!(workspace_root().join(dir).join("Cargo.toml").is_file(), "{dir} is a crate");
    }
    crates
}

/// The package name in a crate's Cargo.toml.
fn package_name(crate_dir: &str) -> String {
    let manifest = fs::read_to_string(workspace_root().join(crate_dir).join("Cargo.toml")).unwrap();
    manifest
        .lines()
        .find_map(|line| line.strip_prefix("name = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or_else(|| panic!("{crate_dir}/Cargo.toml names its package"))
        .to_owned()
}

/// The `.rs` files under `dir`, recursively.
fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("reading {}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

/// `path` relative to the workspace, with `/` on every system.
fn workspace_relative(path: &Path) -> String {
    let root = workspace_root();
    let relative = path.strip_prefix(&root).unwrap_or(path);
    relative.components().map(|part| part.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// `source` with comments and the contents of string and character literals
/// replaced by spaces (line breaks kept, so line numbers stay right).
fn code_only(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut code = String::with_capacity(source.len());
    let blank = |c: char| if c == '\n' { '\n' } else { ' ' };
    let mut i = 0;
    while i < chars.len() {
        let rest = &chars[i..];
        if rest.starts_with(&['/', '/']) {
            while i < chars.len() && chars[i] != '\n' {
                code.push(' ');
                i += 1;
            }
        } else if rest.starts_with(&['/', '*']) {
            let mut depth = 0;
            while i < chars.len() {
                if chars[i..].starts_with(&['/', '*']) {
                    depth += 1;
                    code.push_str("  ");
                    i += 2;
                } else if chars[i..].starts_with(&['*', '/']) {
                    depth -= 1;
                    code.push_str("  ");
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    code.push(blank(chars[i]));
                    i += 1;
                }
            }
        } else if let Some(hashes) = raw_string_start(rest) {
            // r"…", r#"…"#, br#"…"#: no escapes, ends at the quote and as many hashes.
            let open = rest.iter().position(|&c| c == '"').unwrap() + 1;
            let close: Vec<char> = std::iter::once('"').chain(std::iter::repeat_n('#', hashes)).collect();
            code.extend(std::iter::repeat_n(' ', open));
            i += open;
            while i < chars.len() && !chars[i..].starts_with(&close) {
                code.push(blank(chars[i]));
                i += 1;
            }
            code.extend(std::iter::repeat_n(' ', close.len()));
            i += close.len();
        } else if chars[i] == '"' {
            code.push(' ');
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                let skip = if chars[i] == '\\' { 2 } else { 1 };
                for c in chars.iter().skip(i).take(skip) {
                    code.push(blank(*c));
                }
                i += skip;
            }
            code.push(' ');
            i += 1;
        } else if chars[i] == '\'' && (rest.get(1) == Some(&'\\') || rest.get(2) == Some(&'\'')) {
            // A character literal ('x', '\n', '\'', '\u{…}'), not a lifetime.
            let first_possible_end = if rest[1] == '\\' { 3 } else { 2 };
            let len = rest
                .iter()
                .skip(first_possible_end)
                .position(|&c| c == '\'')
                .map_or(rest.len(), |end| first_possible_end + end + 1);
            code.extend(std::iter::repeat_n(' ', len));
            i += len;
        } else {
            code.push(chars[i]);
            i += 1;
        }
    }
    code
}

/// The number of `#` of a raw string literal starting at `rest[0]`
/// (`r"`, `r#"`, `br"`, `cr#"`, …), if one starts there.
fn raw_string_start(rest: &[char]) -> Option<usize> {
    let after_prefix = match rest {
        ['r', ..] => &rest[1..],
        ['b' | 'c', 'r', ..] => &rest[2..],
        _ => return None,
    };
    let hashes = after_prefix.iter().take_while(|&&c| c == '#').count();
    (after_prefix.get(hashes) == Some(&'"')).then_some(hashes)
}

/// The identifiers of `code` with their byte offsets.
fn identifiers(code: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    let mut start = None;
    for (offset, c) in code.char_indices().chain(std::iter::once((code.len(), ' '))) {
        let part_of_identifier = c.is_alphanumeric() || c == '_';
        match (start, part_of_identifier) {
            (None, true) => start = Some(offset),
            (Some(begin), false) => {
                let word = &code[begin..offset];
                if !word.starts_with(|c: char| c.is_ascii_digit()) {
                    found.push((begin, word));
                }
                start = None;
            }
            _ => {}
        }
    }
    found
}

/// The system-specific patterns in `source` (Rust code), each with the line
/// it is on: `libc`, `windows_sys`, `std::os`, `cfg(unix)` (and the other predicates of
/// [`SYSTEM_PREDICATES`], also inside `cfg!`, `cfg_attr`, `not`, `any`), and
/// toolkit paths such as `gtk::`.
fn system_specific_code(source: &str) -> Vec<(usize, String)> {
    let code = code_only(source);
    let line_of = |offset: usize| code[..offset].matches('\n').count() + 1;
    let words = identifiers(&code);
    let mut found = Vec::new();
    for (index, &(offset, word)) in words.iter().enumerate() {
        let after = code[offset + word.len()..].trim_start();
        let path_continues = after.starts_with("::");
        let next_word = words.get(index + 1).map(|&(_, next)| next);
        let pattern = match word {
            "libc" | "windows_sys" => Some(word.to_owned()),
            "os" if path_continues && next_word.is_some_and(|next| OS_MODULES.contains(&next)) => {
                Some("std::os".to_owned())
            }
            "cfg" | "cfg_attr" if after.starts_with('(') || after.starts_with("!(") => {
                let arguments = balanced_parentheses(&after[after.find('(').unwrap()..]);
                identifiers(arguments)
                    .into_iter()
                    .find(|(_, predicate)| SYSTEM_PREDICATES.contains(predicate))
                    .map(|(_, predicate)| format!("cfg({predicate})"))
            }
            _ if path_continues && TOOLKIT_PATHS.contains(&word) => Some(format!("{word}::")),
            _ => None,
        };
        if let Some(pattern) = pattern {
            found.push((line_of(offset), pattern));
        }
    }
    found
}

/// The text from the opening parenthesis `text` starts with to its matching
/// closing one.
fn balanced_parentheses(text: &str) -> &str {
    let mut depth = 0;
    for (offset, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return &text[..=offset];
                }
            }
            _ => {}
        }
    }
    text
}

#[test]
fn the_portable_crates_contain_no_system_specific_code() {
    let mut violations = Vec::new();
    let mut used = BTreeSet::new();
    let mut scanned = 0;
    for crate_dir in portable_crates() {
        let mut files = Vec::new();
        rust_files(&workspace_root().join(&crate_dir), &mut files);
        for file in files {
            let source = fs::read_to_string(&file).unwrap_or_else(|e| panic!("reading {}: {e}", file.display()));
            let name = workspace_relative(&file);
            scanned += 1;
            for (line, pattern) in system_specific_code(&source) {
                match ALLOWED
                    .iter()
                    .position(|&(allowed, allowed_pattern, _)| allowed == name && allowed_pattern == pattern)
                {
                    Some(entry) => {
                        used.insert(entry);
                    }
                    None => violations.push(format!("{name}:{line}: {pattern}")),
                }
            }
        }
    }
    assert!(scanned > 100, "only {scanned} files found");
    assert!(
        violations.is_empty(),
        "system-specific code in a portable crate (move it to an app or the bank helper's crates, or, if it really \
         belongs here, add it to ALLOWED with a reason):\n{}",
        violations.join("\n")
    );
    let unused: Vec<_> =
        ALLOWED.iter().enumerate().filter(|(entry, _)| !used.contains(entry)).map(|(_, entry)| entry).collect();
    assert!(unused.is_empty(), "entries of ALLOWED that match nothing any more (remove them): {unused:?}");
}

#[test]
fn the_source_check_finds_system_specific_code() {
    let source = r#"
use std::os::unix::fs::PermissionsExt;
use std::{fs, os::windows::io::AsRawHandle};
#[cfg(not(unix))]
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn f() { if cfg!(windows) { unsafe { libc::sync() }; } let window = gtk::Window::new(); }
use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
"#;
    let found = system_specific_code(source);
    let expected = [
        (2, "std::os"),
        (3, "std::os"),
        (4, "cfg(unix)"),
        (5, "cfg(target_os)"),
        (6, "cfg(windows)"),
        (6, "libc"),
        (6, "gtk::"),
        (7, "windows_sys"),
    ];
    assert_eq!(found, expected.map(|(line, pattern)| (line, pattern.to_owned())));
}

#[test]
fn the_source_check_ignores_comments_strings_and_lookalikes() {
    let source = r##"
// std::os::unix and #[cfg(unix)] in a comment
/* libc::flock, /* nested */ gtk::Window */
/// glibc's wrapper; `cfg(windows)` in documentation
fn f() -> &'static str {
    let _ = ('"', '\'', b"gtk::", r#"cfg(unix) "quoted""#, "libc::x \" std::os::fd");
    let os = cfg_value(); // a variable named os
    #[cfg(test)]
    let unix_time = os.unix;
    "#[cfg(windows)]"
}
"##;
    assert_eq!(system_specific_code(source), []);
}

/// Names of the packages `package` links (normal dependencies, transitively,
/// for the host target), from `cargo tree`.
fn linked_packages(package: &str) -> BTreeSet<String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| env!("CARGO").into());
    let output = Command::new(cargo)
        .args(["tree", "--offline", "--locked", "--edges", "normal", "--prefix", "none", "--format", "{p}"])
        .arg("--manifest-path")
        .arg(workspace_root().join("Cargo.toml"))
        .args(["--package", package])
        .output()
        .expect("cargo tree runs");
    assert!(output.status.success(), "cargo tree failed: {}", String::from_utf8_lossy(&output.stderr));
    let tree = String::from_utf8(output.stdout).expect("cargo tree prints UTF-8");
    let packages: BTreeSet<String> =
        tree.lines().filter_map(|line| line.split_whitespace().next()).map(str::to_owned).collect();
    assert!(packages.contains(package), "{package} not in its own tree: {tree}");
    packages
}

/// Whether `name` is a package of GNOME's toolkit or of gettext.
fn is_toolkit_package(name: &str) -> bool {
    TOOLKIT_PACKAGES
        .iter()
        .any(|family| name == *family || name.strip_prefix(family).is_some_and(|rest| rest.starts_with('-')))
}

#[test]
fn the_portable_crates_link_no_toolkit() {
    for crate_dir in portable_crates() {
        let package = package_name(&crate_dir);
        let toolkit: Vec<_> = linked_packages(&package).into_iter().filter(|name| is_toolkit_package(name)).collect();
        assert!(toolkit.is_empty(), "{package} (portable) links {toolkit:?}");
    }
}

#[test]
fn the_dependency_check_finds_transitive_packages_and_the_toolkit() {
    let core = linked_packages("kontofux-core");
    assert!(core.contains("kontofux-model") && core.contains("argon2"), "{core:?}");
    for name in ["gtk4", "gtk4-sys", "libadwaita", "glib-macros", "gio", "cairo-rs", "gettext-rs", "gettext-sys"] {
        assert!(is_toolkit_package(name), "{name}");
    }
    for name in ["kontofux-core", "getrandom", "glob", "giom", "pangolin"] {
        assert!(!is_toolkit_package(name), "{name}");
    }
}
