# Publishing on Flathub

Kontofux is not on Flathub yet. This page is the plan for when you decide to
submit it: what is still open, how the submission works, and what
maintaining the app there means. Flathub's process changes now and then;
statements marked *(check)* could not be verified while writing this —
compare them with the current
[Flathub documentation](https://docs.flathub.org/docs/for-app-authors/submission)
(also its "Requirements" and "Quality guidelines" pages) before submitting.

## Pre-submission checklist

Already in place: application id `io.github.kontofux.Kontofux` matching the
GitHub organisation and repository (`https://github.com/kontofux/kontofux`),
desktop file, AppStream
metainfo (summary, description, developer with id, launchable, OARS rating,
release with date, homepage/bugtracker/vcs-browser/help/contribute URLs,
branding colours, translations, display length), a build without network
access (vendored crates, the kontofux-fints library at a pinned commit), no
filesystem permission.

Still to do:

- [ ] **Current flatpak-builder-tools**: `FLATPAK_BUILDER_TOOLS_COMMIT` in
      `build-aux/flatpak/build.sh` pins the generator of
      `cargo-sources.json`; raise it if Flathub's generator has changed since
      (see [building](building.md#flatpak)).
- [ ] **Screenshots** in the metainfo, see [below](#screenshots). Flathub
      rejects apps without them, and `--lint` reports them missing until
      then.
- [x] **A stable release**: `0.0.1` is the metainfo's first release, of
      type `stable`. See [releases](#releases).
- [ ] **Lint clean**: `build-aux/flatpak/build.sh --lint` (needs the
      `org.flatpak.Builder` Flatpak). Fix every finding except those caused
      by the local manifest's `dir` source.
- [ ] **Justify the permissions** in the submission, especially
      `--system-talk-name=org.freedesktop.login1` (locking the database
      before suspend; no portal offers `PrepareForSleep`). The table in
      [building](building.md#permissions) can be copied. If the linter
      flags it, Flathub grants exceptions on request *(check)*.
- [ ] **Architectures**: Flathub builds for x86_64 and aarch64 *(check)*.
      The bank helper's seccomp filter supports both, but CI only tests
      x86_64. Either test once on an aarch64 machine, or add a
      `flathub.json` with `{"only-arches": ["x86_64"]}` to the submission.
- [ ] **Runtime**: GNOME 50 must still be supported when you submit; move to
      the current GNOME runtime otherwise (see
      [updating the runtime](building.md#updating-the-runtime)).
- [ ] **OARS rating**: all categories are "none" (no in-app purchases, no
      sharing with third parties). Re-check it with the
      [OARS generator](https://hughsie.github.io/oars/) if features change.
- [ ] **Try the Flatpak by hand** (installed with `build.sh`): online banking
      with a real bank (helper sandbox, TAN images, transfers with payee
      verification), importing and saving files through the file chooser,
      opening statements, locking on suspend.

## Screenshots

- Take them from the Flatpak started with `--dev`, so they show demo data
  and never your real accounts:
  `flatpak run io.github.kontofux.Kontofux --dev`.
- Window only, default Adwaita style, no personal desktop content, a
  reasonable window size (e.g. the default one); PNG. Flathub's quality
  guidelines have the details *(check)*.
- Commit them to the repository, e.g. `data/screenshots/accounts.png`
  (not installed by Meson), and reference them by a URL that is fixed to the
  release tag, with a caption each:

  ```xml
  <screenshots>
    <screenshot type="default">
      <image>https://raw.githubusercontent.com/kontofux/kontofux/v0.0.1/data/screenshots/accounts.png</image>
      <caption>All accounts and their balances at a glance</caption>
    </screenshot>
  </screenshots>
  ```

- Flathub copies the screenshots at build time (flatpak-builder's
  `--mirror-screenshots-url`), so later changes to the repository don't
  change the published ones *(check)*.

## Releases

1. Set the version in `Cargo.toml` (`[workspace.package] version`, the one
   source every crate, the app and the bank helper take it from) and repeat
   it in `meson.build` (`project(… version:)`; meson can't read Cargo.toml,
   `meson setup` refuses a different one). Add a release at the top of
   `<releases>` in `data/io.github.kontofux.Kontofux.metainfo.xml.in`:
   `<release version="X.Y.Z" date="YYYY-MM-DD" type="stable">` with a short
   description (Flathub shows it as the release notes), and turn
   `CHANGELOG.md`'s "Unreleased" section into `## [X.Y.Z] - YYYY-MM-DD`
   (with its link at the end, and a new empty "Unreleased" section above).
   A test (`every_statement_of_the_version_agrees` in
   `crates/kontofux-gnome/src/config.rs`) fails until all of them agree.
2. Commit, tag `vX.Y.Z`, push the tag. The release workflow
   (`.github/workflows/release.yml`) checks that tag, `meson.build`,
   metainfo and changelog agree, runs the checks, and creates a draft
   GitHub release with the source tarball and the Flatpak bundle; review
   and publish it by hand.

## The Flathub manifest

The manifest in this repository builds the source tree it lives in (a `dir`
source), which Flathub doesn't accept. The submitted manifest is the same
file with the `kontofux` module's first source pointing at the release tag
(keeping its `"dest" : "kontofux"`):

```json
"sources" : [
    {
        "type" : "git",
        "url" : "https://github.com/kontofux/kontofux.git",
        "tag" : "v0.0.1",
        "commit" : "<full commit id the tag points to>",
        "dest" : "kontofux"
    },
    { "type" : "git", "url" : "…kontofux-fints…", "commit" : "…", "dest" : "kontofux-fints" },
    "cargo-sources.json",
    …
]
```

The kontofux-fints source stays as in this repository's manifest (the commit
the tag's `Cargo.lock` was resolved against); once Kontofux takes the
library from git or crates.io in `Cargo.toml`, it and the module's `subdir`
go ([building](building.md#the-kontofux-fints-library)).
`cargo-sources.json` comes from the tag's `Cargo.lock`: in a checkout of the
tag, `build-aux/flatpak/build.sh --sources-only`. Everything else (runtime,
finish-args) stays as it is.

## Submitting

1. Fork [flathub/flathub](https://github.com/flathub/flathub) with all
   branches (the submission branch is `new-pr`, not the default one)
   *(check)*.
2. `git clone --branch=new-pr git@github.com:<your account>/flathub.git`,
   then create a branch, e.g. `git switch -c kontofux`.
3. Add `io.github.kontofux.Kontofux.json` (the Flathub manifest above),
   `cargo-sources.json` and, if needed, `flathub.json`. Commit and push.
4. Open a pull request against `flathub/flathub`'s `new-pr` branch titled
   "Add io.github.kontofux.Kontofux", fill in the template, and explain the
   permissions and that the kontofux-fints library is Kontofux's own FinTS
   implementation, built from its repository at a pinned commit.
5. Reviewers comment; the comment `bot, build` starts a test build whose
   result includes a command to install it *(check)*.
6. After approval Flathub creates the repository
   `flathub/io.github.kontofux.Kontofux` and invites you as maintainer
   (GitHub two-factor authentication required *(check)*). The first build
   from it is published.

**Verification**: once published, log in to flathub.org with a GitHub
account that administers the `kontofux` organisation and verify the app in
the developer settings; for `io.github.*` ids the GitHub organisation proves
ownership, and the app gets the "verified" badge *(check)*.

Before installing from Flathub on your own computer, remove the locally
built copy (`flatpak uninstall --user io.github.kontofux.Kontofux`; the data
in `~/.var/app/io.github.kontofux.Kontofux` stays, both use the same
directory).

## Maintenance

- **New Kontofux release**: [release](#releases) here, then a pull request
  to `flathub/io.github.kontofux.Kontofux` with the new tag and commit and
  the regenerated `cargo-sources.json`. Its test build must pass; merging
  publishes. The app module has no `x-checker-data` on purpose: the checker
  would bump the tag but can't regenerate `cargo-sources.json`.
- **kontofux-fints**: a new library version goes in with a Kontofux change
  (updated `Cargo.lock` and the manifest's library commit), released like
  any other change.
- **Runtime**: Flathub announces when a GNOME runtime reaches its end of
  life; update `runtime-version` in both manifests.
- Keep both manifests identical apart from the `kontofux` module's sources.
