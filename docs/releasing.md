# Releasing

Kontofux is published as a Flatpak in its own signed Flatpak repository,
<https://kontofux.github.io/flatpak/>, and as the `.flatpak` file of each
[GitHub release](https://github.com/kontofux/kontofux/releases). The
repository is built by
[kontofux/kontofux.github.io](https://github.com/kontofux/kontofux.github.io)
from the files of the published releases, and only from releases that meet
its [release contract](https://github.com/kontofux/kontofux.github.io#the-release-contract).
This repository's release workflow
([`.github/workflows/release.yml`](../.github/workflows/release.yml)) makes
such a release from a tag; the maintainer approves its build, checks the
draft, publishes it, and then starts the publishing workflow there.

Kontofux is not on Flathub, see [below](#why-not-flathub).

- [Once: setting up](#once-setting-up)
- [Preparing a release](#preparing-a-release)
- [Making the release](#making-the-release)
- [What the workflow does](#what-the-workflow-does)
- [Screenshots](#screenshots)
- [Why not Flathub](#why-not-flathub)

## Once: setting up

1. **The environment `release`** (Settings → Environments → New
   environment): as required reviewer the maintainer (with "Prevent
   self-review" off while the maintainer is also the one who tags);
   "Deployment branches and tags": selected tags only, the rule `v*`; as
   environment secret `FINTS_PRODUCT_ID` the FinTS product registration
   number. Keep the number only there, not as a repository secret: only the
   job that builds the release bundle uses the environment, and it waits for
   the reviewer's approval before it gets the secret.
2. **The Flatpak repository's public key.** Generate the signing key as
   kontofux.github.io's `docs/signing-key.md` describes
   (`tools/generate-signing-key.sh` there) and commit its public key
   `kontofux.gpg` twice: as `flatpak/kontofux.gpg` there and as
   [`build-aux/flatpak/kontofux.gpg`](../build-aux/flatpak/) here, the same
   bytes (binary, as exported). Every bundle carries it: installing a bundle
   adds the repository as the app's update source with this key (without
   it, Flatpak would add it with signature checks switched off). CI's
   "Release files" job checks the file on every pull request: exactly one
   public key, not expired or revoked, no secret key material
   (`build-aux/ci/check-public-key.sh`). Until it is committed, every release
   fails at its first job. When the key changes there, commit the new one
   here before the next release.
3. Recommended: a tag ruleset (Settings → Rules) that lets only
   maintainers create, update or delete tags `v*`.
4. **The plugin signing key** (once plugins are published). Kontofux
   trusts plugins signed by the project's key without asking; until it is
   set, `PROJECT_PUBLIC_KEY` in
   [`crates/kontofux-app/src/plugins/signature.rs`](../crates/kontofux-app/src/plugins/signature.rs)
   is `None` (a placeholder) and no plugin is trusted by default. On a
   machine of the maintainer's, not in this repository:
   1. `minisign -G -p kontofux-plugins.pub -s kontofux-plugins.key` makes the
      key pair. Protect the secret key with a strong password and keep it
      (and a backup) offline; it never enters a repository, CI or the
      Flatpak build.
   2. Put the second line of `kontofux-plugins.pub` (the base64 line
      starting with `RW`) into the constant as `Some("RW…")`.
      `cargo test -p kontofux-app plugins::signature` checks that it is a
      valid minisign public key.
   3. Compare the fingerprint Settings → Plugins shows for a plugin signed
      with it (the SHA-256 of the public key, in groups of four) with
      `sha256sum` of the key's 42 decoded bytes
      (`sed -n 2p kontofux-plugins.pub | base64 -d | sha256sum`), and publish
      it with the release notes.
   4. Sign each plugin's manifest with `minisign -S -s kontofux-plugins.key
      -m manifest.toml -t "kontofux-plugin <id> <version>"`, the manifest's
      own id and version (pre-hashed, minisign's default; legacy signatures
      are refused), and pack the bundle with its `.minisig`. Kontofux
      accepts a signature only with exactly this trusted comment, so
      nothing else the key signs can pass for a plugin; still use the key
      for plugins only.

   Changing the key later makes every plugin signed with the old one a
   plugin of another signer: users must forget it and set its connections
   up again (docs/architecture.md, "Plugins").

## Preparing a release

1. **Set the version** in `Cargo.toml` (`[workspace.package] version`, the
   one source every crate, the app and the bank helper take it from) and
   repeat it in `meson.build` (`project(… version:)`; meson can't read
   Cargo.toml, and `meson setup` refuses a different one). Add a release at
   the top of `<releases>` in
   `apps/gnome/data/io.github.kontofux.Kontofux.metainfo.xml.in`:
   `<release version="X.Y.Z" date="YYYY-MM-DD" type="stable">` with a short
   description (GNOME Software shows it as the release notes), and turn
   `CHANGELOG.md`'s "Unreleased" section into `## [X.Y.Z] - YYYY-MM-DD`
   (with its link at the end, and a new empty "Unreleased" section above);
   that section becomes the release notes on GitHub. A test
   (`every_statement_of_the_version_agrees` in
   `apps/gnome/src/config.rs`) and CI's "Release files" job
   (`build-aux/release.py check`) fail until all of them agree.
2. **Try the Flatpak by hand** (installed with `build-aux/flatpak/build.sh`,
   [building](building.md#flatpak)), with the FinTS product registration in
   `fints-product-id` for the parts that need a real bank: online banking
   with your bank (helper sandbox, TAN images, transfers with payee
   verification), importing and saving files through the file chooser,
   opening statements, locking on suspend; and everything else with
   `--dev`.
3. Merge the change into `main` through a pull request, and wait for CI.

## Making the release

1. **Tag** the commit on `main`, signed, and push the tag:

   ```sh
   git switch main && git pull --ff-only
   git tag -s vX.Y.Z -m "Kontofux X.Y.Z"
   git push origin vX.Y.Z
   ```

   The tag is `v` and the version, three numbers without leading zeros and
   without a suffix.
2. **Approve** the build: the release workflow (Actions → Release) checks
   the tag and runs CI first; then its job "Release Flatpak" waits for the
   environment `release`. Open the run, "Review deployments", tick
   `release`, "Approve and deploy" (within a week: the files the job
   takes from the earlier jobs are kept that long).
3. **Check the draft** the workflow creates (Releases): title
   "Kontofux X.Y.Z", the CHANGELOG section as notes, and three files:
   `io.github.kontofux.Kontofux-X.Y.Z-x86_64.flatpak`,
   `kontofux-X.Y.Z.tar.xz` and `SHA256SUMS`. To check the bundle as the
   publishing workflow will, download it and `SHA256SUMS`, then

   ```sh
   sha256sum --check --ignore-missing SHA256SUMS
   gh attestation verify io.github.kontofux.Kontofux-X.Y.Z-x86_64.flatpak \
     --repo kontofux/kontofux \
     --cert-identity https://github.com/kontofux/kontofux/.github/workflows/release.yml@refs/tags/vX.Y.Z \
     --source-ref refs/tags/vX.Y.Z --deny-self-hosted-runners
   ```

   Edit the notes if needed, then **publish** the release (not as a
   pre-release: the publishing workflow takes only published releases).
4. **Publish the Flatpak repository**: in kontofux/kontofux.github.io,
   Actions → Publish → Run workflow, and approve its job `build`
   (environment `flatpak-signing`). It verifies the checksum, the
   attestation and the contract of the newest releases, signs them into the
   repository and deploys the site; GNOME Software and `flatpak update`
   then offer the new version.

If a job fails for a reason outside the tree (an approval that timed out,
the secret, the network), re-run the failed jobs (after deleting a draft
that was already created). If the tree needs a
change, delete the draft and release the next patch version: never move or
re-use a tag that was pushed. The version left out keeps its CHANGELOG
section and its release in the metainfo (GNOME Software shows users every
release since the version they have); say in both CHANGELOG sections that it
was not published and is part of the next one.

## What the workflow does

| Job | What it does |
|---|---|
| Version and public key | `build-aux/release.py check --tag` (the tag is `v` + `Cargo.toml`'s version, which `meson.build`, the metainfo's newest release and a non-empty CHANGELOG section state too); `build-aux/flatpak/kontofux.gpg` is there, one public key without secret material, and byte-identical to kontofux.github.io's `flatpak/kontofux.gpg` |
| Checks | all of CI ([`ci.yml`](../.github/workflows/ci.yml)), with the RustSec advisories |
| Source tarball | `meson dist` |
| Release Flatpak | environment `release`: writes the FinTS product registration, builds the release bundle (`build-aux/flatpak/build.sh --release X.Y.Z`) in CI's GNOME container, removes the registration and the build |
| Draft release | `SHA256SUMS` over the bundle and the tarball, build-provenance attestations of all three files (`actions/attest`), the draft release with the CHANGELOG section as notes (`gh release create --draft`, with the workflow's `GITHUB_TOKEN` only) |

Each job has only the permissions it needs; only "Draft release" may write
(the release, and the attestations with an OIDC token), and it runs no
build and has no secret.

### The release bundle

`build-aux/flatpak/build.sh --release X.Y.Z` builds the bundle the
contract describes and refuses to start unless the tree is version X.Y.Z,
the machine is x86_64, and `build-aux/flatpak/kontofux.gpg` and
`fints-product-id` exist:

- flatpak-builder with `--default-branch=stable`, so the app's ref is
  `app/io.github.kontofux.Kontofux/x86_64/stable`, into a repository
  without collection ID and unsigned (the publishing repository signs);
- the built metainfo's newest release must be X.Y.Z;
- `flatpak build-bundle` with
  `--runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo`,
  `--repo-url=https://kontofux.github.io/flatpak/repo/` (the OSTree
  repository the installed app updates from) and
  `--gpg-keys=build-aux/flatpak/kontofux.gpg`, written to
  `_flatpak/io.github.kontofux.Kontofux-X.Y.Z-x86_64.flatpak`.

It installs nothing. The bundle itself is unsigned: its integrity comes
from `SHA256SUMS` and the attestation.

### The registration in a release

The number reaches the release bundle and nothing else:

- It lives only in the environment `release`, which only the job "Release
  Flatpak" uses, after the maintainer's approval and only for tags `v*`.
- That job fails before building unless the secret is 1 to 25 ASCII
  letters and digits. It writes `fints-product-id` with the shell's
  builtin `printf` (so the number is on no command line) under `umask 077`
  (mode 0600), never echoes or traces it, and deletes the file and
  flatpak-builder's build and state directories when it ends, also after a
  failure. GitHub masks the secret in logs as well.
- The job neither restores nor saves a cache: flatpak-builder's cache would
  hold the build with the number, and a saved cache can be restored by
  other runs; a restored cache would in turn be an input the
  release didn't build itself. The release bundle is built from scratch
  (the downloads are checked against `Cargo.lock`'s checksums and the
  pinned commits).
- The only artifact it uploads is the release bundle (kept for a day, for
  the next job), which is published anyway. In the bundle the number is
  built into the bank helper obfuscated, not encrypted
  ([building](building.md#the-fints-product-registration)).
- CI's own Flatpak build, also in the tag's run, has no access to the
  secret and builds without the number.

## Screenshots

GNOME Software shows the screenshots of the metainfo, from the Flatpak
repository's appstream data. If you add them:

- take them from the Flatpak started with `--dev`, so they show demo data
  and never your real accounts:
  `flatpak run io.github.kontofux.Kontofux --dev`;
- window only, default Adwaita style, no personal desktop content, the
  default window size; PNG;
- commit them, e.g. `apps/gnome/data/screenshots/accounts.png` (not
  installed by Meson), and reference them by a URL fixed to the release
  tag, with a caption each:

  ```xml
  <screenshots>
    <screenshot type="default">
      <image>https://raw.githubusercontent.com/kontofux/kontofux/vX.Y.Z/apps/gnome/data/screenshots/accounts.png</image>
      <caption>All accounts and their balances at a glance</caption>
    </screenshot>
  </screenshots>
  ```

## Why not Flathub

Flathub builds every app itself, from public sources only. Kontofux's FinTS
product registration number isn't public
([building](building.md#the-fints-product-registration)), so a build on
Flathub couldn't contain it, and without it Kontofux can't connect to any
bank. Kontofux therefore builds its releases in this repository's release
workflow and publishes them in its own repository; only the GNOME runtime
comes from Flathub. `build-aux/flatpak/build.sh --lint` still runs
Flathub's linter as a check of the manifest and the metadata.
