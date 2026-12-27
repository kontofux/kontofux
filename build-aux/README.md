# Build helpers

## `flatpak/build.sh`

Builds the Flatpak from this source tree and installs it into the user's
Flatpak installation: checks that the manifest names the kontofux-fints
library's repository and a full commit id (`flatpak/kontofux-fints-source.py`)
and warns if the sibling checkout
`../kontofux-fints` is at another commit, regenerates `cargo-sources.json`
from `Cargo.lock` with flatpak-builder-tools' `flatpak-cargo-generator.py`
at the commit pinned in the script (`FLATPAK_BUILDER_TOOLS_COMMIT`), checks
that the runtime, SDK and SDK extension named in the manifest are installed,
then runs `flatpak-builder --user --sandbox --install --force-clean` with
its build directory, cache (`--state-dir`) and a local repository (`--repo`)
in `_flatpak/`; optionally writes a bundle and runs Flathub's linter. CI's
Flatpak job uses the same script, and so does the release workflow, with
`--release VERSION`: the release bundle as the Flatpak repository's release
contract requires it ([docs/releasing.md](../docs/releasing.md#the-release-bundle)).
Prerequisites and usage:
[docs/building.md, "Flatpak"](../docs/building.md#flatpak).

How the manifest builds Kontofux offline: the app module unpacks this
repository into `kontofux/` and the library's git source (at the pinned
commit) into `kontofux-fints/` next to it, and builds in `kontofux/`
(`subdir`), so `../kontofux-fints` in `Cargo.toml` resolves as in a local
checkout. Every crate from `Cargo.lock` (Kontofux's and the library's
crates.io dependencies; the library's own crates are path dependencies and
need none) is downloaded by flatpak-builder beforehand (checksums from the
lockfile, list in `cargo-sources.json`) and vendored into
`/run/build/kontofux/cargo`. The generator names the cargo config that
points crates.io at the vendored copies `cargo/config`, which cargo
deprecates, so a `shell` source renames it to `cargo/config.toml`. The
module's build environment sets `CARGO_HOME` there and
`CARGO_NET_OFFLINE=true`, and Meson passes an existing `CARGO_HOME` through
to cargo and builds with `--locked`. aws-lc-sys (the TLS cryptography)
compiles its C sources with the SDK's C compiler (no CMake, Go or bindgen on
x86_64 and aarch64). The bank helper lands in `/app/libexec` (Meson's
default libexecdir), where the app expects it.

## `build-plugin.sh`

Builds one in-tree plugin for the Meson option `plugins`
(`plugins/meson.build`): the plugin (`plugins/<name>`) for `wasm32-wasip2`
in the plugin kit's workspace (`<build>/plugins`), and the plugin
developer's runner as the app is built, which packs it unsigned with its
manifest into the bundle Meson installs to `<libdir>/kontofux/plugins`
(replacing the one of an earlier build). Unsigned plugins run only in dev
mode ([docs/plugins.md](../docs/plugins.md#dev-mode)).

## `fetch-kontofux-fints.sh`

Checks out the kontofux-fints library next to this repository
(`../kontofux-fints`) at the URL and commit the Flatpak manifest names, for
CI, which starts from a clean checkout, also on macOS and Windows (there
under Git's bash, with `PYTHON` naming a Python 3.11 or newer); the
checkout converts no line endings. Never replaces an existing
`../kontofux-fints`.

## `trim-build-dirs.py`

Removes build output that no build has used for three days from `target/` and
`_build/`, never `target/ci-tools`; refuses while cargo or the compiler runs.
VS Code's "build" task ends with it. See
[docs/development.md](../docs/development.md#disk-space).

## `iban-font/build.py`

Makes the font IBANs are shown in (`assets/fonts/`)
from a pinned adwaita-fonts release, with the fontTools version in
`iban-font/requirements.txt`; `--check` compares the committed font with what
the script makes. Not part of the build. See
[docs/development.md](../docs/development.md#the-iban-font).

## `release.py`

The release version: `check [--release] [--tag vX.Y.Z]` checks that
`Cargo.toml`, `meson.build`, the metainfo's newest release and a non-empty
CHANGELOG.md section state the same version (and the tag, in the release
workflow; with `--release`, which the release workflow and `build.sh
--release` pass, also that the project's plugin key is built in:
`PROJECT_PUBLIC_KEY` not `None`, a minisign public key),
`notes X.Y.Z` prints the CHANGELOG section as release notes, and
`metainfo-version FILE` the newest release of a metainfo file (`build.sh
--release` checks the built one). See [docs/releasing.md](../docs/releasing.md).

## `flatpak/kontofux.gpg`

The public key of Kontofux's Flatpak repository, a byte-identical copy of
kontofux.github.io's `flatpak/kontofux.gpg`; release bundles carry it
(`flatpak build-bundle --gpg-keys`), see [docs/releasing.md](../docs/releasing.md#once-setting-up).

## `ci/check-public-key.sh`

Checks that `flatpak/kontofux.gpg` is exactly one binary OpenPGP public key,
not expired or revoked, without secret key material, using an empty
temporary GnuPG home. CI runs it on every change (a missing file is fine
there); the release workflow requires the file (`--required`).

## `ci/install-rust.sh`

Installs Rust with rustup in CI's Debian containers (x86_64 and arm64): the
rustup-init version and SHA-256 pinned in the script for the machine's
architecture, then the toolchain the workflow names. The macOS and Windows
jobs use the runner image's rustup instead.

## `ci/install-cargo-deny.sh`

Installs the cargo-deny release binary CI uses for the supply-chain checks
(`deny.toml`) into a given directory, after checking its SHA-256 against
the one pinned in the script. The version is raised by hand there.
