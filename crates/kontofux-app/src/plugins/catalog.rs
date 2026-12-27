/* catalog.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The plugin bundles installed: found in the plugin directories, each
//! read, its signature checked and, if its signer is trusted, its manifest
//! parsed. Reading a bundle runs no code of it: listing a plugin, even an
//! approved and enabled one, only reads its signature and manifest.
//!
//! Only regular `*.kfxplugin` files are read, never through a symlink, at
//! most [`MAX_BUNDLES_PER_DIRECTORY`] per directory, each at most
//! [`MAX_BUNDLE_LEN`] bytes. All of this is file I/O: run it on a worker
//! thread, never on the UI thread.

use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};

use kontofux_core::plugin::{PluginVersion, SignerId};
use kontofux_core::{displayable_file_name, PluginRegistry};

use super::bundle::{self, BundleError, BundleHead, MAX_CODE_LEN, MAX_MANIFEST_LEN, MAX_SIGNATURE_LEN, PUBLIC_KEY_LEN};
use super::manifest::{self, Manifest, ManifestError};
use super::signature::{verify, SignatureError, Signer, Trust, TrustRoots};

/// The extension of a plugin bundle.
pub const BUNDLE_EXTENSION: &str = "kfxplugin";
/// Most bundles read from one directory.
pub const MAX_BUNDLES_PER_DIRECTORY: usize = 256;
/// The largest bundle file.
pub const MAX_BUNDLE_LEN: u64 =
    (bundle::MAGIC.len() + 1 + 4 * 4 + PUBLIC_KEY_LEN + MAX_MANIFEST_LEN + MAX_SIGNATURE_LEN + MAX_CODE_LEN) as u64;

/// A bundle whose signature held (or, in dev mode, an unsigned one), from a
/// trusted signer, with its manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPlugin {
    pub path: PathBuf,
    /// The file's name, fit for display.
    pub file_name: String,
    pub signer: Signer,
    pub trust: Trust,
    pub manifest: Manifest,
    /// The SHA-256 of its manifest, as an approval holds it.
    pub manifest_hash: [u8; 32],
}

/// One bundle file as the list of plugins shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listed {
    Plugin(Box<VerifiedPlugin>),
    /// Signed by a key nobody vouched for. Only its file name and the
    /// signer's fingerprint (and, unverified, its key id) are shown; its
    /// manifest is not parsed until the user trusts that key.
    Untrusted {
        path: PathBuf,
        file_name: String,
        signer: SignerId,
        key_id: [u8; 8],
    },
    /// Unsigned: only dev mode reads it.
    Unsigned {
        path: PathBuf,
        file_name: String,
    },
    /// It can't be used, for `problem`.
    Unusable {
        path: PathBuf,
        file_name: String,
        problem: Problem,
    },
}

impl Listed {
    /// Where the bundle file is.
    pub fn path(&self) -> &Path {
        match self {
            Listed::Plugin(plugin) => &plugin.path,
            Listed::Untrusted { path, .. } | Listed::Unsigned { path, .. } | Listed::Unusable { path, .. } => path,
        }
    }

    /// The file's name, fit for display.
    pub fn file_name(&self) -> &str {
        match self {
            Listed::Plugin(plugin) => &plugin.file_name,
            Listed::Untrusted { file_name, .. }
            | Listed::Unsigned { file_name, .. }
            | Listed::Unusable { file_name, .. } => file_name,
        }
    }
}

/// Why a bundle file can't be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// Not a regular file of at most [`MAX_BUNDLE_LEN`] bytes.
    NotAFile,
    Bundle(BundleError),
    Signature(SignatureError),
    Manifest(ManifestError),
    /// It needs this or a later version of Kontofux.
    NeedsKontofux(PluginVersion),
    /// It is for a later plugin interface or bundle format than this
    /// version knows: a newer Kontofux runs it.
    NeedsNewerKontofux,
}

impl Problem {
    /// The problem of a bundle that can't be read for `error`: one of a
    /// later format needs a newer Kontofux.
    pub fn of_bundle(error: BundleError) -> Self {
        match error {
            BundleError::UnknownFormat(format) if format > bundle::FORMAT => Problem::NeedsNewerKontofux,
            error => Problem::Bundle(error),
        }
    }

    /// The problem of a manifest refused for `error`.
    pub fn of_manifest(error: ManifestError) -> Self {
        match error {
            ManifestError::NeedsNewerApi(_) => Problem::NeedsNewerKontofux,
            ManifestError::NeedsKontofux(version) => Problem::NeedsKontofux(version),
            error => Problem::Manifest(error),
        }
    }
}

/// What reading bundles depends on.
pub struct ReadContext<'a> {
    pub roots: &'a TrustRoots,
    pub registry: &'a PluginRegistry,
    pub dev_mode: bool,
}

/// Opens the regular file `path` (not a symlink) of at most
/// [`MAX_BUNDLE_LEN`] bytes.
fn open_bundle(path: &Path) -> Result<File, Problem> {
    // Checked on what was opened: never through a symlink, never waiting
    // on a FIFO or device swapped in.
    let file = kontofux_platform::files::open_regular_file(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => Problem::Bundle(error.into()),
        _ => Problem::NotAFile,
    })?;
    let opened = file.metadata().map_err(|error| Problem::Bundle(error.into()))?;
    if opened.len() > MAX_BUNDLE_LEN {
        return Err(Problem::NotAFile);
    }
    Ok(file)
}

fn read_head_of(path: &Path) -> Result<(BufReader<File>, BundleHead), Problem> {
    let mut reader = BufReader::new(open_bundle(path)?);
    let head = bundle::read_head(&mut reader).map_err(Problem::of_bundle)?;
    Ok((reader, head))
}

/// Reads the bundle at `path` as far as `context` lets it be read.
pub fn read_bundle(path: &Path, context: &ReadContext<'_>) -> Listed {
    let file_name = displayable_file_name(&path.file_name().unwrap_or_default().to_string_lossy());
    match read_head_of(path) {
        Ok((_, head)) => classify(&head, path, file_name, context),
        Err(problem) => Listed::Unusable { path: path.to_path_buf(), file_name, problem },
    }
}

/// What the bundle with the head `head`, to be listed as `file_name` at
/// `path`, is as far as `context` lets it be read: its signature checked
/// with the key it carries, and only for a trusted signer (or, in dev mode,
/// unsigned) its manifest parsed.
pub(crate) fn classify(head: &BundleHead, path: &Path, file_name: String, context: &ReadContext<'_>) -> Listed {
    let path_buf = path.to_path_buf();
    let unusable = |problem| Listed::Unusable { path: path.to_path_buf(), file_name: file_name.clone(), problem };
    let verified = match verify(head) {
        Ok(verified) => verified,
        Err(error) => return unusable(Problem::Signature(error)),
    };
    let signer = verified.signer;
    let trust = context.roots.trust(&signer, context.registry);
    match (&trust, signer) {
        (Trust::Untrusted, Signer::Key { signer, key_id }) => {
            return Listed::Untrusted { path: path_buf, file_name, signer, key_id };
        }
        (Trust::Unsigned, _) if !context.dev_mode => return Listed::Unsigned { path: path_buf, file_name },
        _ => {}
    }
    let manifest = match manifest::parse(&head.manifest) {
        Ok(manifest) => manifest,
        Err(error) => return unusable(Problem::of_manifest(error)),
    };
    if !verified.signed_for(&manifest.id, manifest.version) {
        return unusable(Problem::Signature(SignatureError::OtherPurpose));
    }
    if let Some(needed) = manifest.about.min_kontofux.filter(|needed| *needed > manifest::this_version()) {
        return unusable(Problem::NeedsKontofux(needed));
    }
    let manifest_hash = head.manifest_hash();
    Listed::Plugin(Box::new(VerifiedPlugin { path: path_buf, file_name, signer, trust, manifest, manifest_hash }))
}

/// The bundles in `directories` (a missing one has none), in the order of
/// the directories and, within one, of the file names.
pub fn discover(directories: &[PathBuf], context: &ReadContext<'_>) -> Vec<Listed> {
    let mut listed = Vec::new();
    for directory in directories {
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                log::warn!("Can't read the plugin directory {}: {error}", directory.display());
                continue;
            }
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            // The entry's own type: a symlink is not followed.
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == BUNDLE_EXTENSION))
            .collect();
        paths.sort();
        if paths.len() > MAX_BUNDLES_PER_DIRECTORY {
            log::warn!(
                "The plugin directory {} has more than {MAX_BUNDLES_PER_DIRECTORY} plugins; the rest are left out",
                directory.display()
            );
            paths.truncate(MAX_BUNDLES_PER_DIRECTORY);
        }
        listed.extend(paths.iter().map(|path| read_bundle(path, context)));
    }
    listed
}

/// Why a plugin's code can't be handed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeError {
    /// The file can't be read as a bundle.
    Unreadable(Problem),
    /// The file is no longer the approved bundle.
    NotApproved,
}

/// The code of `plugin`, read again from its file right before it is
/// handed to the plugin host: only if the file still holds the manifest
/// with the hash `approved` and the code that manifest names.
pub fn load_code(plugin: &VerifiedPlugin, approved: &[u8; 32]) -> Result<Vec<u8>, CodeError> {
    let (mut reader, head) = read_head_of(&plugin.path).map_err(CodeError::Unreadable)?;
    if head.manifest_hash() != *approved || plugin.manifest_hash != *approved {
        return Err(CodeError::NotApproved);
    }
    bundle::read_code(&mut reader, &head, &plugin.manifest.code_sha256).map_err(|error| match error {
        BundleError::CodeChanged => CodeError::NotApproved,
        error => CodeError::Unreadable(Problem::Bundle(error)),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::bundle::pack;
    use super::super::manifest::tests::{aggregator, website, CODE};
    use super::super::test_bundles::TempDir;
    use super::super::test_bundles::TestKey;
    use super::*;
    use kontofux_core::{Database, TrustedKey};
    use sha2::{Digest, Sha256};

    /// A verified website plugin as if read from a file, signed by
    /// `signer`; its manifest hash differs by id, version and signer.
    pub(crate) fn verified(id: &str, version: &str, signer: Signer, trust: Trust) -> VerifiedPlugin {
        let text = website(id, version, CODE);
        let mut hash: [u8; 32] = Sha256::digest(text.as_bytes()).into();
        hash[0] ^= signer.id().as_bytes()[0];
        VerifiedPlugin {
            path: PathBuf::from(format!("/plugins/{id}-{version}.kfxplugin")),
            file_name: format!("{id}-{version}.kfxplugin"),
            signer,
            trust,
            manifest: manifest::parse(text.as_bytes()).unwrap(),
            manifest_hash: hash,
        }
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
        fn new() -> Self {
            let project = TestKey::new();
            Self {
                dir: TempDir::new("plugin-catalog"),
                roots: TrustRoots::of(vec![project.signer()]),
                database: Database::empty(),
                project,
            }
        }

        fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.dir.join(name);
            fs::write(&path, bytes).unwrap();
            path
        }

        fn read(&self, path: &Path, dev_mode: bool) -> Listed {
            read_bundle(path, &ReadContext { roots: &self.roots, registry: self.database.plugins(), dev_mode })
        }
    }

    #[test]
    fn a_bundle_of_the_project_key_is_listed_with_its_manifest() {
        let setup = Setup::new();
        let manifest = aggregator("example-service", "1.0.0", &code_hash(b"code"));
        let path = setup.write("service.kfxplugin", &setup.project.bundle(manifest.as_bytes(), b"code"));
        let Listed::Plugin(plugin) = setup.read(&path, false) else { panic!() };
        assert_eq!(plugin.trust, Trust::Project);
        assert_eq!(plugin.manifest.id.as_str(), "example-service");
        assert_eq!(plugin.file_name, "service.kfxplugin");
        assert_eq!(plugin.manifest_hash, <[u8; 32]>::from(Sha256::digest(manifest.as_bytes())));
        assert_eq!(load_code(&plugin, &plugin.manifest_hash), Ok(b"code".to_vec()));
    }

    /// The manifest of a stranger's bundle is never parsed: even one that
    /// isn't a manifest at all lists as untrusted, by its fingerprint only.
    #[test]
    fn an_untrusted_signers_manifest_is_not_parsed() {
        let setup = Setup::new();
        let stranger = TestKey::new();
        let path = setup.write("x.kfxplugin", &stranger.bundle(b"\x00 not toml [[[", b"code"));
        assert_eq!(
            setup.read(&path, true),
            Listed::Untrusted {
                path: path.clone(),
                file_name: "x.kfxplugin".into(),
                signer: stranger.signer(),
                key_id: stranger.key_id()
            }
        );
        // Once the user trusts the key, it is read (and here refused).
        let mut setup = setup;
        setup.database.trust_signer(TrustedKey { signer: stranger.signer(), name: "Erika".into() });
        assert!(matches!(setup.read(&path, false), Listed::Unusable { problem: Problem::Manifest(_), .. }));
    }

    #[test]
    fn a_tampered_bundle_is_unusable() {
        let setup = Setup::new();
        let manifest = aggregator("example-service", "1.0.0", &code_hash(b"code"));
        let mut bytes = setup.project.bundle(manifest.as_bytes(), b"code");
        let at = bytes.windows(7).position(|window| window == b"example").unwrap();
        bytes[at] = b'E';
        let path = setup.write("t.kfxplugin", &bytes);
        assert!(matches!(
            setup.read(&path, true),
            Listed::Unusable { problem: Problem::Signature(SignatureError::Invalid), .. }
        ));
        let path = setup.write("u.kfxplugin", b"KFXPLUG1\x01garbage");
        assert!(matches!(setup.read(&path, true), Listed::Unusable { problem: Problem::Bundle(_), .. }));
    }

    /// A trusted key's signature made for another plugin or version, or
    /// for anything else, doesn't make a bundle of this manifest.
    #[test]
    fn a_signature_for_another_purpose_is_unusable() {
        let setup = Setup::new();
        let manifest = aggregator("example-service", "1.0.0", &code_hash(b"code"));
        for comment in ["kontofux-plugin example-service 0.9.0", "kontofux-plugin other 1.0.0", "timestamp:1\tfile:x"] {
            let signature = setup.project.sign_with(manifest.as_bytes(), comment);
            let bytes = pack(Some(&setup.project.public_key()), manifest.as_bytes(), Some(&signature), b"code");
            let path = setup.write("p.kfxplugin", &bytes);
            assert!(
                matches!(
                    setup.read(&path, true),
                    Listed::Unusable { problem: Problem::Signature(SignatureError::OtherPurpose), .. }
                ),
                "{comment}"
            );
        }
    }

    /// Unsigned bundles are a developer's own files: only dev mode reads them.
    #[test]
    fn an_unsigned_bundle_is_read_only_in_dev_mode() {
        let setup = Setup::new();
        let manifest = aggregator("example-service", "1.0.0", &code_hash(b"code"));
        let path = setup.write("dev.kfxplugin", &pack(None, manifest.as_bytes(), None, b"code"));
        assert_eq!(
            setup.read(&path, false),
            Listed::Unsigned { path: path.clone(), file_name: "dev.kfxplugin".into() }
        );
        let Listed::Plugin(plugin) = setup.read(&path, true) else { panic!() };
        assert_eq!((plugin.signer, plugin.trust), (Signer::Unsigned, Trust::Unsigned));
    }

    /// A bundle of a later plugin interface or bundle format, or a manifest
    /// with keys of a later Kontofux, needs a newer Kontofux.
    #[test]
    fn a_bundle_for_a_later_interface_or_format_needs_a_newer_kontofux() {
        let setup = Setup::new();
        let later_api = website("example-card", "1.0.0", &code_hash(b"c")).replace("api = \"1.0\"", "api = \"1.1\"");
        let path = setup.write("api.kfxplugin", &setup.project.bundle(later_api.as_bytes(), b"c"));
        assert!(matches!(setup.read(&path, false), Listed::Unusable { problem: Problem::NeedsNewerKontofux, .. }));

        let later_keys = website("example-card", "1.0.0", &code_hash(b"c"))
            .replace("min_kontofux = \"0.0.8\"", "min_kontofux = \"99.0.0\"\nreviewed = true");
        let path = setup.write("keys.kfxplugin", &setup.project.bundle(later_keys.as_bytes(), b"c"));
        let needed = PluginVersion { major: 99, minor: 0, patch: 0 };
        assert!(
            matches!(setup.read(&path, false), Listed::Unusable { problem: Problem::NeedsKontofux(v), .. } if v == needed)
        );

        let mut later_format =
            setup.project.bundle(website("example-card", "1.0.0", &code_hash(b"c")).as_bytes(), b"c");
        later_format[bundle::MAGIC.len()] = bundle::FORMAT + 1;
        let path = setup.write("format.kfxplugin", &later_format);
        assert!(matches!(setup.read(&path, false), Listed::Unusable { problem: Problem::NeedsNewerKontofux, .. }));
        later_format[bundle::MAGIC.len()] = 0;
        let path = setup.write("zero.kfxplugin", &later_format);
        assert!(matches!(
            setup.read(&path, false),
            Listed::Unusable { problem: Problem::Bundle(BundleError::UnknownFormat(0)), .. }
        ));
    }

    #[test]
    fn a_bundle_for_a_newer_kontofux_is_unusable() {
        let setup = Setup::new();
        let manifest = website("example-card", "1.0.0", &code_hash(b"c"))
            .replace("min_kontofux = \"0.0.8\"", "min_kontofux = \"99.0.0\"");
        let path = setup.write("new.kfxplugin", &setup.project.bundle(manifest.as_bytes(), b"c"));
        let needed = PluginVersion { major: 99, minor: 0, patch: 0 };
        assert!(
            matches!(setup.read(&path, false), Listed::Unusable { problem: Problem::NeedsKontofux(v), .. } if v == needed)
        );
    }

    /// The code goes out only if the file still holds exactly the approved
    /// manifest and the code it names.
    #[test]
    fn code_is_loaded_only_from_the_approved_bundle() {
        let setup = Setup::new();
        let manifest = aggregator("example-service", "1.0.0", &code_hash(b"code"));
        let path = setup.write("s.kfxplugin", &setup.project.bundle(manifest.as_bytes(), b"code"));
        let Listed::Plugin(plugin) = setup.read(&path, false) else { panic!() };
        assert_eq!(load_code(&plugin, &[0; 32]), Err(CodeError::NotApproved));

        // Replaced by another signed version after it was listed.
        let other = aggregator("example-service", "1.0.1", &code_hash(b"code"));
        setup.write("s.kfxplugin", &setup.project.bundle(other.as_bytes(), b"code"));
        assert_eq!(load_code(&plugin, &plugin.manifest_hash), Err(CodeError::NotApproved));

        // Same manifest, other code: the manifest's code hash catches it.
        setup.write("s.kfxplugin", &setup.project.bundle(manifest.as_bytes(), b"evil"));
        assert_eq!(load_code(&plugin, &plugin.manifest_hash), Err(CodeError::NotApproved));

        fs::remove_file(&path).unwrap();
        assert!(matches!(load_code(&plugin, &plugin.manifest_hash), Err(CodeError::Unreadable(_))));
    }

    #[test]
    fn only_regular_bundle_files_are_discovered() {
        let setup = Setup::new();
        let manifest = aggregator("example-service", "1.0.0", &code_hash(b"code"));
        let bytes = setup.project.bundle(manifest.as_bytes(), b"code");
        setup.write("b.kfxplugin", &bytes);
        setup.write("a.kfxplugin", &bytes);
        setup.write("notes.txt", b"x");
        setup.write("c.kfxplugin.part", &bytes);
        fs::create_dir(setup.dir.join("d.kfxplugin")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(setup.dir.join("a.kfxplugin"), setup.dir.join("link.kfxplugin")).unwrap();
        let context = ReadContext { roots: &setup.roots, registry: setup.database.plugins(), dev_mode: false };
        let missing = setup.dir.join("missing");

        let found = discover(&[missing, setup.dir.path().to_path_buf()], &context);

        let names: Vec<&str> = found
            .iter()
            .map(|listed| match listed {
                Listed::Plugin(plugin) => plugin.file_name.as_str(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(names, ["a.kfxplugin", "b.kfxplugin"]);
        #[cfg(unix)]
        assert!(matches!(
            setup.read(&setup.dir.join("link.kfxplugin"), false),
            Listed::Unusable { problem: Problem::NotAFile, .. }
        ));
    }

    #[test]
    fn file_names_are_shown_without_invisible_formatting() {
        let setup = Setup::new();
        let path = setup.write("evil\u{202E}nigulp.kfxplugin", b"x");
        let Listed::Unusable { file_name, .. } = setup.read(&path, false) else { panic!() };
        assert!(!file_name.contains('\u{202E}'), "{file_name}");
    }
}
