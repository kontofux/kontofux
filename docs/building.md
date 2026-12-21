# Building Kontofux

Kontofux can be built natively with Meson against your distribution's GTK
and libadwaita, or as a Flatpak. The Flatpak is the recommended way to *use*
Kontofux; the native build is what you want for development. Online banking
comes from the kontofux-fints library (FinTS, Rust), which both builds
compile from source.

- [Native build](#native-build)
- [The kontofux-fints library](#the-kontofux-fints-library)
- [Flatpak](#flatpak)
- [Troubleshooting](#troubleshooting)

## Native build

### Requirements

| Component | Version |
|---|---|
| Rust (cargo, rustc) | ≥ 1.89 (`rust-version` in `Cargo.toml`; via [rustup](https://rustup.rs) where the distribution's is older); ≥ 1.95 for the plugin host (`crates/kontofux-plugin-host`) |
| The `wasm32-wasip2` target | for the plugin host's and the plugin runner's tests (`cargo test --workspace`, and `meson test` without `--suite`), which build a test plugin, the template and the demo plugins (`rustup target add wasm32-wasip2`), and for `-Dplugins=…`; their builds fetch the plugin kit's crates (`wit-bindgen`) the first time |
| Meson, Ninja | Meson ≥ 1.0 |
| GTK | ≥ 4.16 |
| libadwaita | ≥ 1.7 (GNOME 48) |
| Pango | ≥ 1.56 (GNOME 48; comes with GTK) |
| WebKitGTK 6.0 | ≥ 2.42, development files (`webkitgtk-6.0`), for the sign-in window of website plugins (`-Dlogin_window=disabled` builds without it) |
| bubblewrap | `/usr/bin/bwrap`, at run time: the app starts the sign-in window inside it (WebKitGTK needs it anyway); the window also needs Linux 6.7 or later (Landlock network rules) and unprivileged user namespaces, else website plugins can't sign in (Ubuntu 24.04 and later refuse those to programs without an AppArmor profile allowing `userns`: a package for such a system needs one for `kontofux-login-window`; none is shipped) |
| xdg-dbus-proxy | optional, at run time (`PATH` or `/usr/libexec`): screen readers reach the native sign-in window only through it (Flatpak's publish-only filter, see the threat model §6); without it the window opens without them. WebKitGTK's own sandbox uses it too, so distributions usually install it with WebKitGTK |
| A C compiler (gcc or clang) | any recent version (aws-lc, the TLS cryptography, compiles C sources) |
| kontofux-fints | checked out next to this repository, see [below](#the-kontofux-fints-library) |
| gettext, desktop-file-utils, AppStream | for translations and the metadata checks |

These versions are met by Debian 13, Ubuntu 25.04 and newer, Fedora 42 and
newer, Arch Linux and openSUSE Tumbleweed. Older releases (Debian 12,
Ubuntu 24.04, openSUSE Leap 15) have a too old libadwaita; use the Flatpak
there.

### Installing the dependencies

Debian 13 / Ubuntu (tested in CI on Debian 13):

```sh
sudo apt install build-essential pkg-config meson ninja-build gettext \
    desktop-file-utils appstream libglib2.0-dev libglib2.0-bin \
    libgtk-4-dev libadwaita-1-dev libwebkitgtk-6.0-dev bubblewrap
# Debian's Rust is older than some dependencies need: use rustup
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Arch Linux (not tested in CI):

```sh
sudo pacman -S --needed base-devel rust pkgconf meson ninja gettext \
    desktop-file-utils appstream gtk4 libadwaita webkitgtk-6.0 bubblewrap
```

Fedora (not tested in CI):

```sh
sudo dnf install gcc rust cargo pkgconf meson ninja-build gettext \
    desktop-file-utils appstream gtk4-devel libadwaita-devel webkitgtk6.0-devel bubblewrap
```

openSUSE Tumbleweed (not tested in CI):

```sh
sudo zypper install gcc rust cargo pkg-config meson ninja \
    gettext-tools desktop-file-utils AppStream gtk4-devel libadwaita-devel webkit2gtk4-devel bubblewrap
```

`meson setup` checks for the C compiler and, for the sign-in window, the
WebKitGTK 6.0 development files; missing GTK or libadwaita development
files show up when cargo builds (pkg-config names them). Plain `cargo build
--workspace` builds the sign-in window too, so it needs WebKitGTK's
development files as well (or `--exclude kontofux-login-window`).

### Building and running

```sh
meson setup _build --prefix="$PWD/_install"   # first time only
ninja -C _build install
./_install/bin/kontofux --dev                 # demo data, see docs/development.md
```

Leave out `--dev` to use your real data. For a system-wide installation use
the default prefix (`meson setup _build`, then `sudo ninja -C _build install`).

Meson's default build type, `debug`, builds cargo's unoptimised debug
profile for development. Every other build type — `release`,
`debugoptimized`, and `plain`, which distribution packaging passes — builds
the optimised release profile of `Cargo.toml` (overflow checks stay on,
debug information is line tables only). Packagers need nothing special.

Meson installs four programs: the app, `bin/kontofux`, the bank helper,
`libexec/kontofux-bank-helper`, the plugin host,
`libexec/kontofux-plugin-host`, and the sign-in window,
`libexec/kontofux-login-window`. The app starts the helper for every online
banking operation; the banking library runs only there, never in the app
(see [architecture](architecture.md), "Bank helper process"). It starts the
plugin host for every operation of a connection through a plugin, which
runs only there, and the sign-in window (inside bubblewrap) whenever a
website plugin signs in; WebKit runs only there. None is meant to be run
by hand.

The plugin host can be left out: `meson setup _build -Dplugin_host=disabled`
builds Kontofux without it (cargo then skips `kontofux-plugin-host` and its
WebAssembly runtime). Such a build runs no plugin; connections through one
keep their accounts and transactions but don't sync. `-Dlogin_window=disabled`
(also implied by `-Dplugin_host=disabled`) builds without the sign-in
window and WebKitGTK: website plugins then can't sign in. The plugin kit and the
in-tree plugins (`plugins/`, a cargo workspace of its own) are never part
of the app's build, and neither is the plugin developer's runner
(`kontofux-plugin-dev`, which Meson leaves out).

`-Dplugins=demo-website,demo-aggregator` (directories of `plugins/`; none by
default) builds those plugins for `wasm32-wasip2`, packs them unsigned with
the runner and installs them to `<libdir>/kontofux/plugins`, where the app
looks for the build's own plugins. Unsigned plugins run only in dev mode
(`kontofux --dev`); this is for trying the demo plugins
([plugins](plugins.md#dev-mode)). It needs the plugin host.

`-Dplugin_extensions_dir=/app/plugins` (an absolute directory; empty by
default) makes Kontofux also read the bundles in each subdirectory of it:
the Flatpak's extension point for plugins ([Plugins in the
Flatpak](#plugins-in-the-flatpak)). Other builds don't need it.

`cargo build --workspace` / `cargo test --workspace` is enough for
day-to-day work (without `--workspace`, cargo builds only the portable
crates, the workspace's `default-members`; see
[development.md](development.md#project-layout)), but the binary it produces
only runs from a Meson install: it loads its resources, translations and the
bank helper from the install prefix, which Meson passes to the build
(`apps/gnome/src/config.rs`).

## The kontofux-fints library

Kontofux takes the library from the sibling directory `../kontofux-fints`
(path dependencies in `Cargo.toml`, `[workspace.dependencies]`), so clone it
next to this repository:

```sh
cd ..                               # the directory that contains Kontofux
git clone https://github.com/kontofux/kontofux-fints.git
git -C kontofux-fints checkout <commit>   # the commit the manifest pins, see below
```

`Cargo.lock` is resolved against that checkout, and every build uses
`--locked`. The commit Kontofux builds against is pinned in one place: the
`commit` of the source with `"dest" : "kontofux-fints"` in the Flatpak
manifest
[`io.github.kontofux.Kontofux.json`](../io.github.kontofux.Kontofux.json).
`build-aux/fetch-kontofux-fints.sh` checks out exactly that commit next to
the repository (CI does that, and the release workflow); the Flatpak build
fetches the same. To move to a newer library, check it out in
`../kontofux-fints`, run `cargo update -p kontofux-fints-banking` (or a
plain `cargo build --workspace`) once, and commit the changed lockfile together with the
new commit id in the manifest.

The library uses no C library of the system: its TLS is rustls with aws-lc,
whose C sources `aws-lc-sys` compiles with the C compiler (no CMake, Go,
Perl or bindgen on x86_64 and aarch64 Linux). Only the bank helper links it
(`crates/kontofux-bank-helper/tests/dependencies.rs` checks that).

**Switching to the library's git repository** (or later crates.io) is a
change in one place: the four `kontofux-fints-*` lines of
`[workspace.dependencies]` in `Cargo.toml`, whose comment shows the git and
crates.io forms (same crate names and features). The build scripts follow
it: `build-aux/fetch-kontofux-fints.sh` (and with it CI) checks nothing out
while Cargo.toml has no path dependency into `../kontofux-fints`
(`build-aux/flatpak/kontofux-fints-source.py --sibling`), and
`build-aux/flatpak/build.sh` regenerates `cargo-sources.json`, which then
vendors the library like any crate, and builds from the manifest without
its `kontofux-fints` source (written to `_flatpak/`). What follows from the
switch, besides:

- refresh `Cargo.lock` (`cargo update -p kontofux-fints-banking`);
- git: allow the repository in `deny.toml` (`allow-git`, commented there);
- crates.io: the library first has to publish its crates at real versions
  (`kontofux-fints`, `-types`, `-banks`, `-formats`, `-http`, `-banking`,
  `-testkit`; today they are `publish = false` at 0.0.0).

## The FinTS product registration

Banks only admit finance software registered with the German banking
industry (Die Deutsche Kreditwirtschaft), and every connection sends the
program's registration number. Kontofux's number isn't in the repository: a
build takes it from the file `fints-product-id` in the repository's root,
one line with the number (up to 25 ASCII letters and digits). The file is
git-ignored; never commit it.

- **Without the file** the build succeeds and has no number. Such a build
  doesn't connect to banks: the bank helper refuses before any contact and
  the app says that the build has no FinTS registration. Everything else
  works, and so does dev mode (`--dev`), which sends the demo bank's own
  demo registration and never the number.
- **With the file** the number is built into the bank helper only
  (`crates/kontofux-banking-fints/build.rs`): the app's own process never
  holds it, nothing shows or logs it, and texts in which a bank quotes it
  are scrubbed before they are shown or logged. It is embedded obfuscated,
  so `strings` doesn't find it in the binary. That is obfuscation, not
  secrecy: whoever has the binary can recover the number.
- A file that isn't one line of up to 25 letters and digits fails the build
  with a message that says what is wrong, never the value. An empty file
  fails too, so a release whose secret isn't set can't be built without
  the number by mistake.
- Cargo rebuilds when the file changes or is removed. It can't notice a
  file that is *added* to an existing build directory: after adding it, run
  `touch crates/kontofux-banking-fints/build.rs` before building.
- The Flatpak manifest copies the source tree with the file (its `dir`
  source skips only the entries listed there), so a local Flatpak build
  includes the number if the file exists.
- The release workflow writes the file from the secret `FINTS_PRODUCT_ID`
  of the environment `release`, right before building the release bundle,
  and fails before building if the secret is empty or malformed
  (`build-aux/flatpak/build.sh --release` refuses to start without the file
  too); see [Releasing](releasing.md#the-registration-in-a-release). CI's
  checks build without it: no test needs the number.

## Flatpak

The manifest [`io.github.kontofux.Kontofux.json`](../io.github.kontofux.Kontofux.json)
builds Kontofux on the GNOME 50 runtime from this source tree and the
kontofux-fints library from its git repository at a pinned commit, without
network access during the build, as Flathub requires: every crate from
`Cargo.lock` is downloaded by flatpak-builder beforehand (with the
lockfile's checksums), listed in `cargo-sources.json`. The app module
unpacks Kontofux into `kontofux/` and the library into `kontofux-fints/`
and builds in `kontofux/`, so `../kontofux-fints` resolves as in a local
checkout (details in [build-aux/README.md](../build-aux/README.md)).

The library's commit is the one pinned in the manifest (see
[above](#the-kontofux-fints-library)); the build script refuses anything
but a full 40-character commit id there and warns when `../kontofux-fints`
is at another commit than the manifest.

Releases are published in Kontofux's own Flatpak repository
([Releasing](releasing.md)); to build and install the Flatpak yourself,
follow the steps below.

### What you need once

1. **flatpak-builder** — Debian/Ubuntu: `sudo apt install flatpak-builder`
   (Fedora: `flatpak-builder`, Arch: `flatpak-builder`). Alternatively the
   Flatpak `org.flatpak.Builder` from Flathub, which also contains Flathub's
   linter; the build script uses it if `flatpak-builder` isn't installed.
2. **Flathub** as a Flatpak remote (most distributions set it up with
   Flatpak; check with `flatpak remotes`):
   ```sh
   flatpak remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
   ```
3. **The GNOME 50 SDK and the Rust SDK extension.** The extension belongs
   to the freedesktop SDK the GNOME runtime is based on (GNOME 50:
   freedesktop SDK 25.08); the SDK's own C compiler builds aws-lc:
   ```sh
   flatpak install flathub org.gnome.Platform//50 org.gnome.Sdk//50 \
       org.freedesktop.Sdk.Extension.rust-stable//25.08
   ```
   (or let the build script install them: `--install-missing-from flathub`).
4. **git, and the Python modules `aiohttp` and `tomlkit`** for
   flatpak-builder-tools' `flatpak-cargo-generator.py`, which generates
   `cargo-sources.json` from `Cargo.lock` (Debian/Ubuntu:
   `sudo apt install git python3-aiohttp python3-tomlkit`). The script
   fetches the generator itself, at the flatpak-builder-tools commit pinned
   in `build-aux/flatpak/build.sh` (`FLATPAK_BUILDER_TOOLS_COMMIT`). Set
   `PYTHON` to use another interpreter, e.g. one from a virtual environment
   with these modules.

The pin makes the same `Cargo.lock` always give the same
`cargo-sources.json`, locally and in CI. Raise it on purpose: review the
[changes since the pinned commit](https://github.com/flatpak/flatpak-builder-tools/commits/master/cargo),
take the full commit id, e.g. from
`git ls-remote https://github.com/flatpak/flatpak-builder-tools.git refs/heads/master`,
and enter it in `build.sh`. `--generator PATH/TO/flatpak-cargo-generator.py`
(or `FLATPAK_CARGO_GENERATOR`) uses a checkout of your own instead, e.g. to
try a newer generator before raising the pin.

### Building and installing

```sh
build-aux/flatpak/build.sh
```

The script never starts Kontofux and doesn't touch its data. It

0. checks the manifest's kontofux-fints source (see above),
1. regenerates `cargo-sources.json` from `Cargo.lock` with the pinned
   generator (fetched once into `_flatpak/flatpak-builder-tools`),
2. checks that flatpak-builder and the runtime, SDK and extensions named in
   the manifest are installed, and prints the install command for missing
   ones (`--install-missing-from flathub` installs just these, without
   updating installed ones, and the Rust SDK extension at the commit the
   script pins, `RUST_EXTENSION_COMMIT`, with the command that finds the
   current one next to it; if Flathub no longer has that commit, the script
   stops before downloading and says so. An extension installed earlier
   stays as it is; the script notes when it isn't the pinned commit.
   `--install-deps-from flathub` lets
   flatpak-builder install them and also update installed ones; either way
   the remote must exist in the installation used,
   `flatpak remote-add --user …`),
3. builds the app with `flatpak-builder --user --sandbox --force-clean`,
   exports it to a local repository and installs it from there into your
   user installation.

Options: `--no-install` (only build), `--bundle` (also write the single-file
bundle `_flatpak/io.github.kontofux.Kontofux.flatpak`, which installs on
another computer with `flatpak install --user <file>`), `--lint` (also run
Flathub's linter, a useful check of the manifest and the metadata),
`--sources-only` (only regenerate `cargo-sources.json`),
`--disable-rofiles-fuse` (for building in a container, see below),
`--release VERSION` (the release bundle, as the release workflow builds it,
see [Releasing](releasing.md#the-release-bundle)), `--help` (lists all
options).

flatpak-builder normally mounts the build's files through rofiles-fuse, so
that a build can't change the files hard-linked into its cache. A container
usually can't mount FUSE file systems, and the build then stops with
`Failure spawning rofiles-fuse`: `--disable-rofiles-fuse` passes
flatpak-builder's option of the same name, which copies the files instead.

The first build downloads the sources (crates, the library) and takes a
while; later builds reuse the downloads from flatpak-builder's cache. Then:

```sh
flatpak run io.github.kontofux.Kontofux --dev    # separate demo data
flatpak run io.github.kontofux.Kontofux          # your data in ~/.var/app/io.github.kontofux.Kontofux
flatpak uninstall --user io.github.kontofux.Kontofux
```

Everything the script creates is in `_flatpak/` — `build/` (the app as
built), `state/` (flatpak-builder's downloads and cache), `repo/` (the local
repository the app is installed from), the generator and the bundle — plus
`cargo-sources.json` in the repository root. None of it is committed;
`rm -rf _flatpak` starts from scratch. (Older versions of the script used
`.flatpak-builder/` in the repository root for the cache: delete it.)
`cargo-sources.json` is regenerated on every run, so it always matches
`Cargo.lock`: regenerate it by hand with `build-aux/flatpak/build.sh
--sources-only` (it contains the library's crates.io dependencies too; its
own crates are path dependencies and need no entry). CI runs the same
script: one job generates `cargo-sources.json`, the Flatpak job builds in
the GNOME runtime container (`--system --install-missing-from flathub
--disable-rofiles-fuse --no-install --bundle --keep-sources`) and keeps the
bundle of every build as an artifact for two weeks. The container image is
pinned by digest, and so is the GNOME SDK in it: CI installs only the Rust
SDK extension, at its pinned commit, and doesn't update the SDK (in the
container's file system, an update in place fails), so a newer SDK or Rust
build on Flathub doesn't change or break the CI build. To build with a
newer SDK, update the image digest in `.github/workflows/ci.yml` (and,
when its freedesktop version changes, the extension's branch and commit in
`build-aux/flatpak/build.sh`).

### Permissions

The Flatpak asks only for what it needs:

| Permission | Why |
|---|---|
| `--share=network` | online banking (FinTS over HTTPS) |
| `--socket=wayland`, `--socket=fallback-x11`, `--share=ipc` | showing windows (X11 only where Wayland is unavailable; `ipc` for X11 shared memory) |
| `--device=dri` | hardware-accelerated rendering |
| `--system-talk-name=org.freedesktop.login1` | locking the database before the computer suspends (logind's `PrepareForSleep` signal) |

Plugins, their host and the sign-in window add no permission: plugins
reach their hosts through the network permission above, and the sign-in
window's web process uses the portal that every Flatpak app may talk to.

There is no filesystem permission: the app's data lives in its own
`~/.var/app/io.github.kontofux.Kontofux/`, statement files to import and
statements to save are chosen through the file chooser portal (the document
portal grants access to exactly that file), and statements are opened in the
user's PDF viewer through the OpenURI portal, which passes the viewer the
temporary decrypted copy. The bank helper runs inside the same sandbox,
installed as `/app/libexec/kontofux-bank-helper`, and writes no files; so
do the plugin host (`/app/libexec/kontofux-plugin-host`) and the sign-in
window of website plugins (`/app/libexec/kontofux-login-window`, with
WebKitGTK from the GNOME runtime, whose web process runs in Flatpak's own
sub-sandbox through the portal). Plugins need no permission of their own.

### Plugins in the Flatpak

The Flatpak contains no plugin: the Rust SDK extension has no
`wasm32-wasip2` target, so no plugin is compiled in a Flatpak build
(`-Dplugins=[]`), and `cargo-sources.json` covers only `Cargo.lock` (the
plugin host's and the sign-in window's crates; `plugins/` has a lockfile of
its own and isn't built). Plugins come as signed bundles:

- installed by the user with Preferences → Plugins → **Install from File…**
  (into `~/.var/app/io.github.kontofux.Kontofux/data/kontofux/plugins/`), or
- as Flatpak extensions of the extension point
  `io.github.kontofux.Kontofux.Plugin`, mounted at `/app/plugins/<name>/`
  (the manifest's `add-extensions`; `-Dplugin_extensions_dir=/app/plugins`
  tells Kontofux to read there). An extension only installs a signed
  bundle ([plugins](plugins.md#flatpak-extensions)).

To try the plugin parts of a Flatpak build without a real service, build
the demo plugins natively (`meson setup _build -Dplugins=demo-website,demo-aggregator`,
`ninja -C _build install`; the unsigned bundles land in
`_install/lib/<arch>/kontofux/plugins/`), start the Flatpak in dev mode
(`flatpak run io.github.kontofux.Kontofux --dev`), allow plugins and install
a demo bundle from that folder with **Install from File…** (unsigned
bundles are accepted only in dev mode), approve it and add a connection
with it. The sign-in window then shows the demo login page it serves
itself; `KONTOFUX_LOG=kontofux::sign_in_window=debug,kontofux_login_window=debug`
in the environment (`flatpak run --env=…`) logs what the window was denied,
if it fails.

### Updating the runtime

The Rust extension must belong to the freedesktop SDK the GNOME runtime is
based on. When moving to a newer GNOME runtime, update `runtime-version` in
the manifest; the build script derives the extension's branch from the
installed SDK.

## Troubleshooting

**The helper's sandbox.** The bank helper sandboxes itself before it reads
its first request (Landlock and seccomp where the kernel has them; see the
[threat model](threat-model.md)): it can read only the system's libraries,
resolver configuration and trust stores, write nothing, connect only to the
bank's server (and DNS), open no socket at all for requests that never talk
to the bank, and start no programs or processes. About Kontofux →
Troubleshooting shows what the sandbox enforced on the last bank operation;
on a system where neither Landlock nor seccomp works, online banking refuses
to run. If the helper fails on an unusual system (e.g. libraries or trusted
certificates outside the usual places), starting Kontofux with
`KONTOFUX_BANK_HELPER_SANDBOX=off` in its environment turns Landlock and
seccomp off for troubleshooting. The helper gets only a few of the app's
environment variables (locale, time zone, `KONTOFUX_LOG` and that switch);
it trusts only the system's certificates and refuses to run with
`SSL_CERT_FILE` or `SSL_CERT_DIR` set.

**Logs.** See [development](development.md#logging) for how to get more
detailed log messages.
