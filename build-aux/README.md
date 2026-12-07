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
Flatpak job uses the same script. Prerequisites and usage:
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

## `fetch-kontofux-fints.sh`

Checks out the kontofux-fints library next to this repository
(`../kontofux-fints`) at the URL and commit the Flatpak manifest names, for
CI, which starts from a clean checkout. Never replaces an existing
`../kontofux-fints`.

## `ci/install-cargo-deny.sh`

Installs the cargo-deny release binary CI uses for the supply-chain checks
(`deny.toml`) into a given directory, after checking its SHA-256 against
the one pinned in the script. The version is raised by hand there.
