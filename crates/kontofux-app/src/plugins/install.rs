/* install.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! "Install from File…" and "Remove": a bundle file the user chose is
//! copied into the user's plugin directory, and a bundle there removed.
//!
//! The chosen file is untrusted. It is opened only if it is a regular file
//! (never through a symlink), read bounded, and checked exactly as the
//! catalog checks an installed bundle ([`read_bundle`](super::read_bundle)): its layout and
//! bounds, its signature with the key it carries, and only for a trusted
//! signer (or, in dev mode, unsigned) its manifest; a parsed one's code
//! must have the hash its manifest names. Nothing of it runs. A bundle
//! whose signer isn't trusted is copied too (its manifest unread): it is
//! listed by its signer's fingerprint until the user trusts that key.
//!
//! The copy is written atomically, owner-only, under a new name made from
//! its content (`<id>-<version>-<hash>.kfxplugin`, or, while its manifest is
//! unread, the chosen file's name made safe and the hash), and never
//! replaces a file:
//! the same file installed again is found as installed already; another
//! file of that name is left as it is and the install refused. Neither
//! the directory nor the file is written through a symlink.
//!
//! Installing and removing change nothing in the database: an installed
//! plugin runs only once the user approves it, and the connections of a
//! removed one stay with their accounts and transactions ("Plugin not
//! installed"). All of this is file I/O: run it on a worker thread.

use std::fs;
use std::io::{self, Cursor, Read};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};

use kontofux_core::displayable_file_name;
use sha2::{Digest, Sha256};

use super::bundle::{self, BundleError};
use super::catalog::{classify, Listed, Problem, ReadContext, BUNDLE_EXTENSION, MAX_BUNDLE_LEN};

/// A bundle file that was installed (or was installed already).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// The copy in the user's plugin directory, as the catalog lists it.
    pub listed: Listed,
    /// The same file was installed already; nothing was written.
    pub already: bool,
}

/// Why a bundle file was not installed. Nothing was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// It isn't a regular file of at most [`MAX_BUNDLE_LEN`] bytes (or
    /// can't be read).
    NotAFile,
    /// It isn't a usable bundle.
    Unusable(Problem),
    /// It is unsigned, which only dev mode accepts.
    Unsigned,
    /// Another file of the name it would get is in the plugin directory.
    NameTaken,
    /// The plugin directory isn't a directory of its own (e.g. a symlink).
    DirectoryNotUsable,
    /// Writing the copy failed.
    Io(io::ErrorKind),
    /// The database is locked: whose trusted keys count is unknown.
    Locked,
}

/// Why a bundle file was not removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveError {
    /// It isn't a bundle file the user installed: only those in the user's
    /// plugin directory are removed, never a system plugin.
    NotUserInstalled,
    Io(io::ErrorKind),
}

/// Reads the file at `source` (regular, at most [`MAX_BUNDLE_LEN`] bytes).
fn read_source(source: &Path) -> Result<Vec<u8>, InstallError> {
    let file = kontofux_platform::files::open_regular_file(source).map_err(|_| InstallError::NotAFile)?;
    let len = file.metadata().map_err(|_| InstallError::NotAFile)?.len();
    if len > MAX_BUNDLE_LEN {
        return Err(InstallError::NotAFile);
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    // Bounded also if the file grows while it is read.
    file.take(MAX_BUNDLE_LEN + 1).read_to_end(&mut bytes).map_err(|_| InstallError::NotAFile)?;
    if bytes.len() as u64 > MAX_BUNDLE_LEN {
        return Err(InstallError::NotAFile);
    }
    Ok(bytes)
}

/// The bundle in `bytes` as it would be listed at `path`, its code checked
/// if its manifest was read.
fn check(bytes: &[u8], path: &Path, file_name: String, context: &ReadContext<'_>) -> Result<Listed, InstallError> {
    let mut reader = Cursor::new(bytes);
    let head = bundle::read_head(&mut reader).map_err(|error| InstallError::Unusable(Problem::of_bundle(error)))?;
    let listed = classify(&head, path, file_name, context);
    match &listed {
        Listed::Plugin(plugin) => {
            bundle::read_code(&mut reader, &head, &plugin.manifest.code_sha256).map_err(|error| match error {
                BundleError::CodeChanged => InstallError::Unusable(Problem::Bundle(BundleError::CodeChanged)),
                error => InstallError::Unusable(Problem::Bundle(error)),
            })?;
        }
        Listed::Untrusted { .. } => {}
        Listed::Unsigned { .. } => return Err(InstallError::Unsigned),
        Listed::Unusable { problem, .. } => return Err(InstallError::Unusable(*problem)),
    }
    Ok(listed)
}

/// Most bytes of the chosen file's name kept in the copy's name.
const MAX_KEPT_NAME_LEN: usize = 40;

/// The chosen file's name (without its extension) as part of a file name:
/// ASCII letters, digits, `-` and `_` only (others become `-`), at most
/// [`MAX_KEPT_NAME_LEN`] bytes, never starting with `-`; `plugin` if
/// nothing is left.
fn safe_stem(source: &Path) -> String {
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    let safe: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '-' })
        .take(MAX_KEPT_NAME_LEN)
        .collect();
    let safe = safe.trim_matches('-');
    if safe.is_empty() {
        "plugin".to_owned()
    } else {
        safe.to_owned()
    }
}

/// The name the copy of the bundle `bytes` (listed as `listed`, chosen as
/// `source`) gets.
fn installed_name(listed: &Listed, source: &Path, bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let hash: String = digest[..6].iter().map(|byte| format!("{byte:02x}")).collect();
    match listed {
        Listed::Plugin(plugin) => {
            format!("{}-{}-{hash}.{BUNDLE_EXTENSION}", plugin.manifest.id, plugin.manifest.version)
        }
        _ => format!("{}-{hash}.{BUNDLE_EXTENSION}", safe_stem(source)),
    }
}

/// Held around every copy into the user's plugin directory ([`install`])
/// and around the removal of stale temporary copies
/// ([`remove_stale_temp_files`]), so the removal never takes the temporary
/// file of a copy being made in this process. (Two Kontofux processes never
/// share a data directory: the database's lock keeps a second one out.)
static DIRECTORY: Mutex<()> = Mutex::new(());

/// Holds [`DIRECTORY`], waiting for it.
fn hold_directory() -> MutexGuard<'static, ()> {
    // Guards no data: a panic while held leaves nothing inconsistent.
    DIRECTORY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether `name` is one of the temporary files a copy into the plugin
/// directory makes (`.<name>.kfxplugin.tmp-<pid>-<random>`).
fn is_temp_copy(name: &str) -> bool {
    name.starts_with('.') && name.contains(&format!(".{BUNDLE_EXTENSION}.tmp-"))
}

/// Removes what an interrupted install left in `user_dir`: the temporary
/// copies of its bundles (regular files only; a symlink or directory of
/// that name is left alone, never followed). Not while a copy is being made
/// (`None` then: it is left for the next time). Returns how many it
/// removed.
pub fn remove_stale_temp_files(user_dir: &Path) -> Option<usize> {
    let _held = match DIRECTORY.try_lock() {
        Ok(held) => held,
        Err(TryLockError::Poisoned(held)) => held.into_inner(),
        Err(TryLockError::WouldBlock) => return None,
    };
    Some(remove_stale_in(user_dir))
}

/// [`remove_stale_temp_files`] without the lock. A `user_dir` that is a
/// symlink (or no directory) is left alone, as [`install`] refuses it.
fn remove_stale_in(user_dir: &Path) -> usize {
    if !fs::symlink_metadata(user_dir).is_ok_and(|metadata| metadata.file_type().is_dir()) {
        return 0;
    }
    let Ok(entries) = fs::read_dir(user_dir) else { return 0 };
    let mut removed = 0;
    for entry in entries.filter_map(Result::ok) {
        let regular = entry.file_type().is_ok_and(|kind| kind.is_file());
        if regular && is_temp_copy(&entry.file_name().to_string_lossy()) && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Whether the file at `path` holds exactly `bytes` (read as an untrusted
/// file: regular, bounded).
fn holds(path: &Path, bytes: &[u8]) -> bool {
    read_source(path).is_ok_and(|existing| existing == bytes)
}

/// Installs the bundle file `source` into `user_dir` (the user's plugin
/// directory, see [`crate::paths::AppDirs::user_plugins_dir`]), checked
/// with `context` as the module documentation says.
pub fn install(source: &Path, user_dir: &Path, context: &ReadContext<'_>) -> Result<Installed, InstallError> {
    let bytes = read_source(source)?;
    let source_name = displayable_file_name(&source.file_name().unwrap_or_default().to_string_lossy());
    let listed = check(&bytes, source, source_name, context)?;
    let name = installed_name(&listed, source, &bytes);
    let target = user_dir.join(&name);
    let installed = |already| -> Result<Installed, InstallError> {
        let listed = check(&bytes, &target, name.clone(), context)?;
        Ok(Installed { listed, already })
    };
    match fs::symlink_metadata(user_dir) {
        Ok(metadata) if !metadata.file_type().is_dir() => return Err(InstallError::DirectoryNotUsable),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(InstallError::Io(error.kind())),
    }
    // Held until the copy is in place or refused: its temporary file is
    // never taken for a stale one.
    let _held = hold_directory();
    match kontofux_core::write_new_private_file(user_dir, &name, &bytes) {
        Ok(_) => installed(false),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(user_dir).is_ok_and(|metadata| !metadata.file_type().is_dir()) {
                return Err(InstallError::DirectoryNotUsable);
            }
            if holds(&target, &bytes) {
                installed(true)
            } else {
                Err(InstallError::NameTaken)
            }
        }
        Err(error) => Err(InstallError::Io(error.kind())),
    }
}

/// Removes the bundle file `path` if it is one the user installed: a
/// regular `*.kfxplugin` file right in `user_dir` (a symlink there is
/// removed as the link, never followed).
pub fn remove(path: &Path, user_dir: &Path) -> Result<(), RemoveError> {
    let in_user_dir = path.parent() == Some(user_dir);
    let is_bundle = path.extension().is_some_and(|extension| extension == BUNDLE_EXTENSION);
    if !in_user_dir || !is_bundle {
        return Err(RemoveError::NotUserInstalled);
    }
    match fs::symlink_metadata(user_dir) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => return Err(RemoveError::NotUserInstalled),
        Err(error) => return Err(RemoveError::Io(error.kind())),
    }
    let metadata = fs::symlink_metadata(path).map_err(|error| RemoveError::Io(error.kind()))?;
    if metadata.file_type().is_dir() {
        return Err(RemoveError::NotUserInstalled);
    }
    fs::remove_file(path).map_err(|error| RemoveError::Io(error.kind()))
}

/// Whether the bundle file `path` was installed by the user (lies right in
/// `user_dir`), so it may be removed.
pub fn is_user_installed(path: &Path, user_dir: &Path) -> bool {
    path.parent() == Some(user_dir)
}

#[cfg(test)]
mod tests {
    use super::super::bundle::pack;
    use super::super::catalog::discover;
    use super::super::manifest::tests::aggregator;
    use super::super::signature::{Trust, TrustRoots};
    use super::super::test_bundles::{TempDir, TestKey};
    use super::*;
    use kontofux_core::Database;
    use std::path::PathBuf;

    /// The files in `dir` (none if it is missing).
    fn bundle_files(dir: &Path) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = fs::read_dir(dir)
            .map(|entries| entries.filter_map(Result::ok).map(|entry| entry.path()).collect())
            .unwrap_or_default();
        files.sort();
        files
    }

    fn code_hash(code: &[u8]) -> String {
        Sha256::digest(code).iter().map(|byte| format!("{byte:02x}")).collect()
    }

    struct Setup {
        dir: TempDir,
        roots: TrustRoots,
        database: Database,
        project: TestKey,
    }

    impl Setup {
        fn new(label: &str) -> Self {
            let project = TestKey::new();
            Self {
                dir: TempDir::new(label),
                roots: TrustRoots::of(vec![project.signer()]),
                database: Database::empty(),
                project,
            }
        }

        fn source(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let downloads = self.dir.join("downloads");
            fs::create_dir_all(&downloads).unwrap();
            let path = downloads.join(name);
            fs::write(&path, bytes).unwrap();
            path
        }

        fn user_dir(&self) -> PathBuf {
            self.dir.join("plugins")
        }

        fn install(&self, source: &Path, dev_mode: bool) -> Result<Installed, InstallError> {
            let context = ReadContext { roots: &self.roots, registry: self.database.plugins(), dev_mode };
            install(source, &self.user_dir(), &context)
        }

        fn signed(&self, id: &str, version: &str, code: &[u8]) -> Vec<u8> {
            self.project.bundle(aggregator(id, version, &code_hash(code)).as_bytes(), code)
        }
    }

    #[test]
    fn a_signed_bundle_is_copied_and_listed_by_the_catalog() {
        let setup = Setup::new("install-signed");
        let bytes = setup.signed("example-service", "1.0.0", b"code");
        let source = setup.source("Service.kfxplugin", &bytes);

        let installed = setup.install(&source, false).unwrap();

        assert!(!installed.already);
        let Listed::Plugin(plugin) = &installed.listed else { panic!("{:?}", installed.listed) };
        assert_eq!(plugin.trust, Trust::Project);
        assert!(plugin.file_name.starts_with("example-service-1.0.0-"), "{}", plugin.file_name);
        assert_eq!(plugin.path.parent(), Some(setup.user_dir().as_path()));
        assert_eq!(fs::read(&plugin.path).unwrap(), bytes);
        let context = ReadContext { roots: &setup.roots, registry: setup.database.plugins(), dev_mode: false };
        assert_eq!(discover(&[setup.user_dir()], &context), vec![installed.listed.clone()]);
        assert_eq!(bundle_files(&setup.user_dir()).len(), 1, "no temp file is left");
    }

    #[cfg(unix)]
    #[test]
    fn the_copy_and_its_directory_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let setup = Setup::new("install-private");
        let source = setup.source("a.kfxplugin", &setup.signed("example-service", "1.0.0", b"code"));
        let installed = setup.install(&source, false).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&setup.user_dir()), 0o700);
        assert_eq!(mode(installed.listed.path()), 0o600);
    }

    #[test]
    fn the_same_file_again_is_installed_already_and_nothing_is_written() {
        let setup = Setup::new("install-again");
        let source = setup.source("a.kfxplugin", &setup.signed("example-service", "1.0.0", b"code"));
        let first = setup.install(&source, false).unwrap();

        let second = setup.install(&source, false).unwrap();

        assert!(second.already);
        assert_eq!(second.listed, first.listed);
        assert_eq!(bundle_files(&setup.user_dir()).len(), 1);
    }

    /// A file of the name the copy would get is never replaced, even when
    /// it is another plugin's.
    #[test]
    fn another_file_of_the_same_name_is_never_overwritten() {
        let setup = Setup::new("install-taken");
        let bytes = setup.signed("example-service", "1.0.0", b"code");
        let source = setup.source("a.kfxplugin", &bytes);
        let name = installed_name(
            &check(
                &bytes,
                &source,
                String::new(),
                &ReadContext { roots: &setup.roots, registry: setup.database.plugins(), dev_mode: false },
            )
            .unwrap(),
            &source,
            &bytes,
        );
        fs::create_dir(setup.user_dir()).unwrap();
        let other = setup.user_dir().join(&name);
        fs::write(&other, b"another plugin's file").unwrap();

        assert_eq!(setup.install(&source, false), Err(InstallError::NameTaken));
        assert_eq!(fs::read(&other).unwrap(), b"another plugin's file");
        assert_eq!(bundle_files(&setup.user_dir()), vec![other]);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_at_the_name_is_never_followed_or_replaced() {
        let setup = Setup::new("install-link-name");
        let bytes = setup.signed("example-service", "1.0.0", b"code");
        let source = setup.source("a.kfxplugin", &bytes);
        let context = ReadContext { roots: &setup.roots, registry: setup.database.plugins(), dev_mode: false };
        let name = installed_name(&check(&bytes, &source, String::new(), &context).unwrap(), &source, &bytes);
        fs::create_dir(setup.user_dir()).unwrap();
        let victim = setup.dir.join("victim");
        fs::write(&victim, b"precious").unwrap();
        std::os::unix::fs::symlink(&victim, setup.user_dir().join(&name)).unwrap();

        assert_eq!(setup.install(&source, false), Err(InstallError::NameTaken));
        assert_eq!(fs::read(&victim).unwrap(), b"precious");
        assert!(fs::symlink_metadata(setup.user_dir().join(&name)).unwrap().file_type().is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_plugin_directory_is_never_written_into() {
        let setup = Setup::new("install-link-dir");
        let elsewhere = setup.dir.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, setup.user_dir()).unwrap();
        let source = setup.source("a.kfxplugin", &setup.signed("example-service", "1.0.0", b"code"));

        assert_eq!(setup.install(&source, false), Err(InstallError::DirectoryNotUsable));
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_source_is_not_read() {
        let setup = Setup::new("install-link-source");
        let real = setup.source("real.kfxplugin", &setup.signed("example-service", "1.0.0", b"code"));
        let link = setup.dir.join("downloads").join("link.kfxplugin");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert_eq!(setup.install(&link, false), Err(InstallError::NotAFile));
        assert!(!setup.user_dir().exists());
    }

    #[test]
    fn a_damaged_or_tampered_bundle_is_refused_and_nothing_is_written() {
        let setup = Setup::new("install-damaged");
        let mut wrong_code = setup.signed("example-service", "1.0.0", b"code");
        let last = wrong_code.len() - 1;
        wrong_code[last] ^= 1;
        let mut tampered_manifest = setup.signed("example-service", "1.0.0", b"code");
        let position = tampered_manifest.windows(7).position(|window| window == b"Example").unwrap();
        tampered_manifest[position] = b'e';
        let mut truncated = setup.signed("example-service", "1.0.0", b"code");
        truncated.pop();

        for (name, bytes) in
            [("code", wrong_code), ("manifest", tampered_manifest), ("truncated", truncated), ("text", b"hi".to_vec())]
        {
            let source = setup.source(&format!("{name}.kfxplugin"), &bytes);
            let refused = setup.install(&source, false);
            assert!(matches!(refused, Err(InstallError::Unusable(_))), "{name}: {refused:?}");
        }
        assert!(!setup.user_dir().exists());
    }

    #[test]
    fn an_unsigned_bundle_is_installed_only_in_dev_mode() {
        let setup = Setup::new("install-unsigned");
        let code = b"code";
        let bytes = pack(None, aggregator("demo-service", "1.0.0", &code_hash(code)).as_bytes(), None, code);
        let source = setup.source("demo.kfxplugin", &bytes);

        assert_eq!(setup.install(&source, false), Err(InstallError::Unsigned));
        assert!(!setup.user_dir().exists());
        let installed = setup.install(&source, true).unwrap();
        assert!(matches!(installed.listed, Listed::Plugin(ref plugin) if plugin.trust == Trust::Unsigned));
    }

    /// A stranger's bundle is copied with its manifest unread (even one
    /// that isn't a manifest), and listed by its fingerprint.
    #[test]
    fn an_untrusted_bundle_is_copied_unread() {
        let setup = Setup::new("install-untrusted");
        let stranger = TestKey::new();
        let not_a_manifest = b"\xff\xfe not toml";
        let bytes = pack(Some(&stranger.public_key()), not_a_manifest, Some(&stranger.sign(not_a_manifest)), b"x");
        let source = setup.source("stranger.kfxplugin", &bytes);

        let installed = setup.install(&source, false).unwrap();

        let Listed::Untrusted { signer, file_name, .. } = &installed.listed else { panic!("{:?}", installed.listed) };
        assert_eq!(*signer, stranger.signer());
        assert!(file_name.starts_with("stranger-"), "the chosen file's name stays: {file_name}");
    }

    #[test]
    fn the_chosen_name_is_kept_safe() {
        for (chosen, kept) in [
            ("Amex DE (1).kfxplugin", "Amex-DE--1"),
            ("../../etc/passwd", "passwd"),
            ("..kfxplugin", "plugin"),
            (".hidden.kfxplugin", "hidden"),
            ("ü.kfxplugin", "plugin"),
        ] {
            assert_eq!(safe_stem(Path::new(chosen)), kept, "{chosen}");
        }
        assert_eq!(safe_stem(Path::new(&format!("{}.kfxplugin", "a".repeat(80)))).len(), MAX_KEPT_NAME_LEN);
    }

    /// An interrupted install's temporary copies go; nothing else does,
    /// and a symlink of that name is never followed.
    #[test]
    fn stale_temp_copies_are_removed() {
        let setup = Setup::new("install-stale");
        let dir = setup.user_dir();
        fs::create_dir(&dir).unwrap();
        let stale = dir.join(".a-1.0.0-abcdef.kfxplugin.tmp-42-0011223344556677");
        fs::write(&stale, b"half a copy").unwrap();
        let bundle = dir.join("a-1.0.0-abcdef.kfxplugin");
        fs::write(&bundle, b"bundle").unwrap();
        let other = dir.join(".notes.tmp-1");
        fs::write(&other, b"x").unwrap();
        #[cfg(unix)]
        let victim = {
            let victim = setup.dir.join("victim");
            fs::write(&victim, b"precious").unwrap();
            std::os::unix::fs::symlink(&victim, dir.join(".b.kfxplugin.tmp-1-ff")).unwrap();
            victim
        };

        assert_eq!(remove_stale_in(&dir), 1);
        assert!(!stale.exists() && bundle.exists() && other.exists());
        #[cfg(unix)]
        {
            assert_eq!(fs::read(&victim).unwrap(), b"precious");
            assert!(fs::symlink_metadata(dir.join(".b.kfxplugin.tmp-1-ff")).is_ok());
        }
        assert_eq!(remove_stale_in(&setup.dir.join("missing")), 0);
    }

    /// A symlinked plugin directory is not cleaned: a matching file in its
    /// target stays.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_plugin_directory_is_not_cleaned() {
        let setup = Setup::new("install-stale-link");
        let elsewhere = setup.dir.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let target = elsewhere.join(".a-1.0.0-abcdef.kfxplugin.tmp-42-0011223344556677");
        fs::write(&target, b"someone's file").unwrap();
        std::os::unix::fs::symlink(&elsewhere, setup.user_dir()).unwrap();

        assert_eq!(remove_stale_in(&setup.user_dir()), 0);
        assert_eq!(fs::read(&target).unwrap(), b"someone's file");
    }

    /// While a copy is being made, nothing is cleaned.
    #[test]
    fn nothing_is_cleaned_while_a_copy_is_made() {
        let setup = Setup::new("install-stale-busy");
        let dir = setup.user_dir();
        fs::create_dir(&dir).unwrap();
        let temp = dir.join(".a-1.0.0-abcdef.kfxplugin.tmp-42-0011223344556677");
        fs::write(&temp, b"a copy being made").unwrap();

        let held = hold_directory();
        let cleaned = std::thread::scope(|scope| scope.spawn(|| remove_stale_temp_files(&dir)).join().unwrap());
        drop(held);

        assert_eq!(cleaned, None);
        assert!(temp.exists());
    }

    #[test]
    fn a_too_large_file_is_not_read() {
        let setup = Setup::new("install-large");
        let source = setup.source("large.kfxplugin", b"");
        fs::File::options().write(true).open(&source).unwrap().set_len(MAX_BUNDLE_LEN + 1).unwrap();

        assert_eq!(setup.install(&source, false), Err(InstallError::NotAFile));
    }

    #[test]
    fn only_a_bundle_the_user_installed_is_removed() {
        let setup = Setup::new("install-remove");
        let source = setup.source("a.kfxplugin", &setup.signed("example-service", "1.0.0", b"code"));
        let installed = setup.install(&source, false).unwrap();
        let system = setup.dir.join("system");
        fs::create_dir(&system).unwrap();
        let system_bundle = system.join("b.kfxplugin");
        fs::write(&system_bundle, b"x").unwrap();
        let other_file = setup.user_dir().join("notes.txt");
        fs::write(&other_file, b"x").unwrap();

        assert_eq!(remove(&system_bundle, &setup.user_dir()), Err(RemoveError::NotUserInstalled));
        assert_eq!(remove(&other_file, &setup.user_dir()), Err(RemoveError::NotUserInstalled));
        assert!(system_bundle.exists() && other_file.exists());
        assert!(is_user_installed(installed.listed.path(), &setup.user_dir()));
        remove(installed.listed.path(), &setup.user_dir()).unwrap();
        assert!(!installed.listed.path().exists());
    }

    #[cfg(unix)]
    #[test]
    fn removing_a_symlinked_bundle_removes_only_the_link() {
        let setup = Setup::new("install-remove-link");
        fs::create_dir(setup.user_dir()).unwrap();
        let target = setup.dir.join("target.kfxplugin");
        fs::write(&target, b"precious").unwrap();
        let link = setup.user_dir().join("link.kfxplugin");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        remove(&link, &setup.user_dir()).unwrap();

        assert!(fs::symlink_metadata(&link).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"precious");
    }
}
