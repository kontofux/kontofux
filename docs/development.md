# Developing Kontofux

How to work on Kontofux: dev mode, the checks every change must pass,
translations and logging. Build instructions are in
[building.md](building.md), the design in [architecture.md](architecture.md),
contribution rules in [CONTRIBUTING.md](../CONTRIBUTING.md).

## Project layout

`crates/` holds the shared Rust crates, none of which uses a UI toolkit;
`apps/<platform>/` holds an app and everything only it needs (today
`apps/gnome`). The `kontofux-` crates are named like their directories, the
app's crate is `kontofux-gnome`.

| Path | Contents |
|---|---|
| `crates/kontofux-model` | value types both processes share: money, dates, bank connection settings, SEPA and FinTS rules (no cryptography, no files, no database) |
| `crates/kontofux-core` | data model, encrypted database, statement parsing, duplicate detection (no GTK, no C libraries) |
| `crates/kontofux-app` | the application without a toolkit: texts and their translation, view models, validation, rules, the decisions of bank operations (what every app shows, checks and decides; [architecture](architecture.md), "Crate layout") |
| `crates/kontofux-platform` | what the app needs from the operating system beyond `std`, per system: the local date and time, private copies of opened documents, starting the bank helper |
| `crates/kontofux-banking` | backend-neutral online banking: backend trait, protocol, helper service loop, app-side client session, payment-outcome rules (no database: the helper links it) |
| `crates/kontofux-banking-app` | the app's online banking on the database: sync, payments, statements, file import, remembered PINs |
| `crates/kontofux-banking-fints` | the kontofux-fints backend (the only crate that knows the library) |
| `crates/kontofux-banking-demo` | dev mode's offline demo backend: answers like a bank, sends nothing (see [Dev mode](#dev-mode)) |
| `crates/kontofux-bank-helper` | the bank helper executable (runs the backend in its own sandboxed process) |
| `crates/kontofux-plugin-host` | the plugin host executable and library: runs one plugin, a WebAssembly component, in its own sandboxed process ([plugins](plugins.md)) |
| `crates/kontofux-login-window` | the sign-in window of website plugins (`kontofux-login-window`): WebKitGTK in a process of its own, started inside bubblewrap, with its checking proxy ([architecture](architecture.md), "The sign-in window") |
| `crates/kontofux-plugin-dev` | the plugin developer's runner (`kontofux-plugin-dev`): runs a plugin live, against a test server or replayed, records scrubbed fixtures, packs bundles; never installed with the app |
| `crates/kontofux-sandbox` | Linux process hardening (Landlock, seccomp) |
| `crates/kontofux-fuzz` | mutation-test harness for the parsers (tests only) |
| `apps/gnome` | the GNOME app (crate `kontofux-gnome`, the `kontofux` binary): GTK4/libadwaita sources, UI files and action icons, its `meson.build`, and in `data/` the desktop file, AppStream metadata, GSettings schema, D-Bus service and app icons |
| `plugin-api/wit` | the plugin interface: one folder per released world, `1.0/` = `kontofux:plugin@1.0.0`, frozen once released ([Changing the plugin interface](#changing-the-plugin-interface); MIT OR Apache-2.0) |
| `plugins/` | a cargo workspace of its own (MIT OR Apache-2.0): the plugin SDK, the test kit, the template and the demo plugins ([plugins](plugins.md)) |
| `assets/fonts` | the IBAN font and its licence ([The IBAN font](#the-iban-font)) |
| `po/` | translations ([Translations](#translations); the paths in `POTFILES.in` are relative to the repository root) |
| `meson.build` | the meson project: checks the version and the C compiler, enters `apps/gnome` and `po` |
| `docs/` | design, threat model, guides |
| `build-aux/` | Flatpak build and CI helper scripts ([build-aux/README.md](../build-aux/README.md)) |

The kontofux-fints library itself is a separate repository, checked out
next to this one (`../kontofux-fints`, see [building.md](building.md#the-kontofux-fints-library)).

The workspace's `default-members` (`Cargo.toml`) are the portable crates:
`kontofux-model`, `kontofux-core`, `kontofux-app`, `kontofux-platform`,
`kontofux-banking`, `kontofux-banking-app`, `kontofux-banking-demo` and
`kontofux-fuzz`. A cargo
command without `--workspace` or `-p` builds only these, on any system (see
[Portability](#portability)). On Linux always pass `--workspace` (as the
checks below, CI and Meson do): otherwise the app, the bank helper, the
sandbox and the kontofux-fints backend are neither built nor tested.

## Dev mode

Run the app with `--dev` to use an isolated development environment instead
of your real data:

```sh
./_install/bin/kontofux --dev
```

In `--dev` mode:

- App data (the encrypted database, statements and settings) lives in a
  separate `kontofux_dev` directory instead of `kontofux`, so it can never
  touch a real user's data. Both sit in the XDG data directory:
  `~/.local/share/` natively, `~/.var/app/io.github.kontofux.Kontofux/data/`
  in the Flatpak.
- Online banking keeps its data (bank logins, bank parameters, the order
  record) inside the dev database, and talks only to the local demo bank:
  set `KONTOFUX_DEMOBANK_CA` to the absolute path of its certificate
  authority (`kontofux-demobank/var/tls/ca.der`) and start the demo bank;
  the helper then trusts only that certificate and connects only to
  loopback servers. Without it, bank operations that name a server are
  refused in dev mode (fail closed).
- A freshly created dev database also has the bank connection "Demo Bank
  (offline)", linked to the demo checking and savings accounts. It runs in
  the bank helper's offline demo backend (`--demo-offline`, no network at
  all), which answers like a bank and sends nothing: any PIN; Verification
  of Payee from a built-in table (the demo contacts and accounts match, a
  slightly different name such as "Erika Musterman" is a close match,
  another name no match, an unknown IBAN can't be checked); any six-digit
  TAN, `000000` refused; from 1,000.00 € on an approval that arrives by
  itself after three seconds; the main account holds one standing order.
  So New Transfer, "Transfer To", the recipient picker and the standing
  order views can be tried without the demo bank. The connection works
  only in dev mode; outside it, it is refused before anything starts.
  A dev database created before this connection existed doesn't get it:
  delete `~/.local/share/kontofux_dev` once (see below) to get a new one.
- Plugins: unsigned bundles are read, the demo plugins run (`demo-website`,
  `demo-aggregator`; install them with `-Dplugins=demo-website,demo-aggregator`),
  and the plugin host reaches only the loopback test server dev mode names, or
  nothing ([plugins](plugins.md#dev-mode)). A freshly created dev database has
  "Allow Plugins" on, the installed demo plugins approved and the connection
  "Demo Card (plugin)"; a real one starts with plugins off.
- A freshly created database is filled with demo accounts and about 14
  months of transactions ending on the day it is created (salary, rent,
  fixed costs, groceries, card spending, transfers between the demo
  accounts) and a payment order with its booking, which has no IBAN: the
  transaction's details take it from the order. The last complete month has one
  of each kind a bank says more about (`demo_data/bank_details.rs`): a hotel
  paid in US dollars, a direct debit by a payment service, a returned one, a
  transfer with an account number instead of an IBAN and a batch. **Edit
  Account** of the main account and the Visa card has a group "From the Bank".
  A normal database starts empty, apart from the default
  category list.
- The window title starts with "DEMO", so it's never ambiguous which mode a
  running window is in.
- It runs under a separate application id (`io.github.kontofux.Kontofux.Devel`),
  so a `--dev` instance and a real instance can run at the same time without
  one D-Bus-activating the other.

**`cargo test` always behaves as if `--dev` were passed** — enforced in code
(`dev_mode::is_dev_mode()` in `kontofux-app` is `true` under `cfg(test)`, and
under its feature `test-support`, which the GNOME app enables for its tests).
Never add a test, script or other tooling that reads or writes the real
`kontofux` data directory; use dev mode or a temporary directory. Tests never
talk to a bank or use the network: they use fake backends, scripted prompts,
fixtures and the library's mock bank (`kontofux-fints-testkit`).

VS Code's "Run Kontofux" launch configuration (`.vscode/launch.json`) passes
`--dev`. The separate "Run Kontofux (REAL DATA)" configuration opens your real
database; use it only deliberately.

Dev databases go through the same migrations as real ones (docs/architecture.md
§6). To start over with fresh demo data, delete `~/.local/share/kontofux_dev`
and let `--dev` create a new one.

## Checks

CI (`.github/workflows/ci.yml`) runs these on Debian 13, with the library
checked out next to the repository, and builds the Flatpak; it also runs
clippy and the tests on arm64 Linux and the portable crates' on Windows and
macOS ([Portability](#portability)). Its job `CI OK`, the one status a pull
request needs, succeeds only if every job of `ci.yml` succeeded; the macOS
tests (`macos.yml`) are informational. CodeQL (`codeql.yml`) scans the
production code; a new test module in a file of its own that isn't called
`tests.rs` needs an entry in `.github/codeql/codeql-config.yml`. Run the
checks before submitting a change:

```sh
cargo fmt --check         # the workspace only: --all would also format the sibling library
cargo clippy --workspace --all-targets --locked -- -D warnings
KONTOFUX_TEST_REQUIRE_SANDBOX=1 KONTOFUX_TEST_REQUIRE_LOGIN_WINDOW=1 cargo test --workspace --locked   # see below
CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
  cargo test --release --workspace --locked   # the shipped profile: no debug assertions, overflow checks on
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
ninja -C _build install
meson test -C _build --suite metadata   # validates desktop file, AppStream metadata, GSettings schema
                                        # (without --suite it also runs cargo test once more)
cargo deny check          # dependencies (deny.toml)
reuse lint                # licensing information of every file (REUSE.toml)
```

The plugin kit (`plugins/`, a workspace of its own; CI job `plugins`):

```sh
(cd plugins && cargo fmt --check)   # --manifest-path finds no targets here
cargo clippy --manifest-path plugins/Cargo.toml --workspace --all-targets --locked -- -D warnings
cargo clippy --manifest-path plugins/Cargo.toml --workspace --target wasm32-wasip2 --locked -- -D warnings
cargo test --manifest-path plugins/Cargo.toml --workspace --locked
cargo build --manifest-path plugins/Cargo.toml --workspace --release --target wasm32-wasip2 --locked
cargo deny --manifest-path plugins/Cargo.toml check   # plugins/deny.toml: permissive licences only
```

The sandbox tests (Landlock, seccomp, the bank helper's containment: nothing
outside its read allow list readable, nothing writable, `localhost`
resolving, the trust store loading, no socket for offline requests) skip
with a note where the kernel can't enforce them.
`KONTOFUX_TEST_REQUIRE_SANDBOX=1` makes them fail instead; CI sets it, and
set it locally too (where the kernel has Landlock and seccomp) to be sure
they actually ran. It covers only these two; what needs bubblewrap or user
namespaces, which CI's containers don't allow, has a flag of its own (below).

The plugin host's tests (`crates/kontofux-plugin-host/tests`) build a test
plugin from `tests/guest` for `wasm32-wasip2` (`rustup target add
wasm32-wasip2`; the build goes to cargo's temporary directory below
`target/`) and run it in the host's runtime and through the host binary:
endless loops, memory blow-ups, undeclared hosts, private addresses,
oversize responses, too many prompts, secrets in the log. Their HTTPS goes
only to a loopback server with certificates made up for each run; nothing
reaches the network. They also build the demo plugins from `plugins/` and
run them in the host binary (refused without `--demo`). `tests/worlds.rs`
pins every file of every released world of the plugin interface and runs
each world's kept compatibility plugin against the current host
([Changing the plugin interface](#changing-the-plugin-interface)). The runner's tests
(`crates/kontofux-plugin-dev/tests`) build the template and replay its
fixtures, record from a loopback server of its made-up API (scrubbed,
reviewed, replayed again), all in throwaway directories with a made-up
home.

The sign-in window's tests (`crates/kontofux-login-window`): its policies
(navigation, content filter, fill page, success address), the fill
function's arguments, the proxy (CONNECT parsing, declared hosts on 443,
public addresses only, with a loopback echo server) and the demo page are
unit tests without a display. `tests/window.rs` runs the real window,
started inside bubblewrap as the app starts it, against a loopback test
server with a certificate authority made for each run: the test pages
submit the form by themselves once the window filled it (no input is
simulated, nothing is looked at, the window isn't shown), and the test
checks the window's answer and what the server received: values filled in
literally, only the declared host's cookies, a missing field reported, a
page that can't leave the declared hosts, a certificate error ending the
sign-in, the demo page, the window ending with the app. They need a
display and unprivileged bubblewrap and skip with a note without them (as
in CI's containers, and in release builds, whose window refuses to run
unshown); `KONTOFUX_TEST_REQUIRE_LOGIN_WINDOW=1` makes them fail instead.
`tests/isolation.rs` needs no display: the window program's probe (debug
builds only) isolates itself as the window does in each mode (the
Flatpak's, natively without and inside bubblewrap) and tries to read its
parent's memory, reach TCP, UDP, an abstract socket and a file in the home
directory. The native modes need unprivileged user namespaces, bubblewrap
and, for the accessibility channel, xdg-dbus-proxy, and so do the tests of
the real accessibility proxy in `crates/kontofux-sandbox`; without them they
skip too unless the same flag is set, and the Flatpak's mode still runs. Run
them locally with it. They start one window at a time
(WebKit's processes take a few hundred MB).

A few tests of `kontofux-gnome` build real widgets (`display_test.rs`), for
what depends on how GTK and libadwaita behave; they show no window, simulate
no input and skip with a note where there is no display, as in CI. Those that
check what fits a narrow window with large text use the font DejaVu Sans, not
the desktop's, so that they give the same result on every machine that has it.
Tests that only lay out text (the IBAN font) need no display and run
everywhere. Keep decisions in functions that need no GTK, and test those.

`cargo deny check` (configuration in `deny.toml`) checks the dependencies
against the RustSec advisories, allows only licenses compatible with
GPL-3.0-or-later and only crates from crates.io (the library is a path
dependency), bans a second TLS stack or crypto provider (OpenSSL,
native-tls, ring), and reports duplicates. CI checks the advisories weekly
and before a release rather than on every pull request, since a new
advisory can appear without any change here; `build-aux/ci/install-cargo-deny.sh`
installs the version CI uses. `reuse lint` comes from
[REUSE](https://reuse.software) (`pipx install reuse`): every file needs a
licence, from its own SPDX header or from `REUSE.toml`.

### Robustness tests

The parsers of untrusted input (statement files, protocol frames, flicker
codes, TAN images, `settings.xml`, attachment blobs, bank texts, the
database encoding) have mutation tests (`robustness` tests,
harness in `crates/kontofux-fuzz`) that run with `cargo test` in a few
seconds; a weekly scheduled CI job runs them with a new seed and 30,000
inputs per campaign. For a longer run, e.g. before a release:

```sh
KONTOFUX_FUZZ_ITERATIONS=200000 KONTOFUX_FUZZ_SEED=$(date +%s) cargo test --workspace --locked
```

A failure names the seed that reproduces it.

### Portability

Kontofux ships for Linux, but the crates a macOS or Windows app would share
(the portable set: `default-members` in `Cargo.toml`, see
[Project layout](#project-layout)) are kept building and passing their tests
there too ([architecture](architecture.md), "Portability"). CI's jobs:

| Job | Runs on | What |
|---|---|---|
| `portable` | Windows x64; macOS arm64 | `cargo clippy --all-targets --locked -- -D warnings` and `cargo test --locked --features kontofux-banking/decode` for the portable set |
| `portable-banking` | Windows x64; macOS arm64 | `cargo test --locked -p kontofux-banking-fints`: the kontofux-fints backend against the library's mock bank, so the library, rustls and aws-lc build there (on Windows with aws-lc's prebuilt NASM objects: `AWS_LC_SYS_PREBUILT_NASM=1`) |
| `macos-check` | Ubuntu | the portable set's clippy for `aarch64-apple-darwin`, cross-checked (not the backend: aws-lc compiles C, which needs Apple's toolchain) |
| `linux-arm64` | Debian 13 on arm64 | clippy and the tests of the whole workspace in both profiles, with `KONTOFUX_TEST_REQUIRE_SANDBOX=1`: the arm64 seccomp filter and Landlock policy |

The Windows jobs, `macos-check` and `linux-arm64` are in `ci.yml` and
required by `CI OK`. The two jobs on macOS arm64 itself are in `macos.yml`,
which runs on every pull request and weekly for `main` (`scheduled.yml`),
and are informational: GitHub's hosted macOS arm64 runners are at times not
available for hours, and that must not block merges or releases. Check
their result before merging anyway. They become required (moved into
`ci.yml`) when a macOS app ships. No job `CI OK` needs may be a matrix:
GitHub gives a matrix job one result for all its legs, and has reported
`success` for one whose macOS leg never ran.

The app, the bank helper and `kontofux-sandbox` are Linux only and aren't
built on macOS or Windows.

`crates/kontofux-core/tests/portability.rs` keeps the portable set free of
system-specific code (`libc`, `std::os`, `cfg(unix)`, `cfg(windows)`,
`cfg(target_os)`, …) and of GTK, GLib and gettext; its allow list names the
few files that may contain such code and why. A change that needs the
operating system belongs to an app or to the bank helper's crates; where
`std` offers a portable way (file locks, pipes, `IsTerminal`), use it.

Without a Mac or Windows machine, a type check of the portable set for
those targets catches most of it (`rustup target add aarch64-apple-darwin
x86_64-pc-windows-msvc` once):

```sh
CARGO_TARGET_DIR=target/xcheck cargo clippy --all-targets --locked \
  --target x86_64-pc-windows-msvc -- -D warnings   # likewise aarch64-apple-darwin
rm -rf target/xcheck
```

## Changing the plugin interface

Plugins are built and released by others, independently of Kontofux, and
every new Kontofux must keep running them ([plugins](plugins.md#compatibility)).
So from Kontofux 0.0.8 on, the plugin interface changes only by additions:

- **A released world never changes.** `plugin-api/wit/1.0/` is
  `kontofux:plugin@1.0.0` as Kontofux 0.0.8 released it; not even a
  comment in it changes (`tests/worlds.rs` pins each file's SHA-256).
- **A new feature is a new minor world.** Copy the newest folder to
  `plugin-api/wit/1.<n+1>/`, set its `package` to `kontofux:plugin@1.<n+1>.0`
  and only add to it: a new interface, a new function in an interface the
  host provides (`host`, `http`, `prompts`: a plugin of an earlier world
  just doesn't import it), a new type. Never change or remove a function,
  a parameter, a record's fields, a variant's or enum's cases, or a flag,
  and never add a case or a field to an existing type (the component model
  checks types exactly, so that breaks every older plugin); a changed type
  is a new type under a new name. What a plugin exports never gains a
  function (a plugin of an earlier world lacks it, and wouldn't load): a
  new export is a new interface, and it is **optional**: add it to the
  world's `optional_exports` in `crates/kontofux-plugin-host/src/world.rs`,
  and call it only where `PluginRuntime::world().offers(…)` says the plugin
  has it; a plugin of an earlier world never has it. In the WIT the main
  world stays as it is and the optional export goes into a world of its
  own that includes it (`world plugin-documents { include plugin; export
  documents; }`), which plugins that implement it build for; the host binds
  that interface separately (its own `bindgen!` with `with:` for the
  shared types) and looks it up in the component only where it is offered.
- **Data a record has no field for** goes into the `extras` of
  `account`, `account-data` and `transaction` first (docs/plugins.md,
  "Extras"): a new key in `crates/kontofux-plugin-host/src/extras.rs`
  (`KNOWN`), the SDK's `extras::keys` and the table in docs/plugins.md, with
  the Kontofux version that reads it first. That needs no new world, and
  plugins of 1.0 can already send it. A key is never changed or removed.
- **The host serves every released world.** Append the new world to
  `WORLDS`, raise `PLUGIN_API` (`kontofux-banking::plugin`) to it and point
  the host's bindings (`src/bindings.rs`), the SDK's (`plugins/sdk`, its
  `API`) and the test guest's at the new folder. The newest bindings serve
  the earlier worlds (wasmtime matches their `@1.m.0` imports to the
  newest `@1.n.0` by name), so an earlier world needs no code of its own
  as long as the rules above hold; where one can't be served that way, it
  gets its own bindings and an adapter in the host, never a change of its
  world. The manifest's `api` stays `major.minor`; a manifest of an
  earlier world keeps its `api`. `world::fit` compares the interfaces'
  names only, and wasmtime's name matching accepts a component's
  `@1.0.0` for the host's `@1.1.0` (and back) whatever items each side
  has: when the second world lands, give `fit` a per-world list of each
  interface's functions and check a component imports only those of its
  world, so a plugin can't use a 1.1 function while claiming 1.0.
- **Each released world keeps its compatibility plugin.** Add
  `crates/kontofux-plugin-host/tests/worlds/1.<n+1>/` (a copy of the newest
  one, calling what the new world adds), build it once with its
  `build.sh`, commit the `plugin.wasm`, and add the world's files to
  `RELEASED` in `tests/worlds.rs` ([tests/worlds/README.md](../crates/kontofux-plugin-host/tests/worlds/README.md)).
  Never rebuild or edit an earlier one: when a change makes one fail, the
  change breaks plugins in users' hands; fix the change.
- **The WASI the host provides** (`crates/kontofux-plugin-host/wit`, the
  versions `wasi::is_provided` accepts) is part of the interface too:
  never drop an interface or a version a released plugin imports (each
  world's compatibility plugin imports every one, which `tests/worlds.rs`
  checks).
- **Limits and checks** of a released world and of the manifest (sizes,
  counts, prompts, time, what a value may be) are only relaxed within 1.x,
  never tightened.
- **Security fixes are the exception**: a release may close a hole in a
  check or a limit even if plugins relied on it, and a signer's key that
  is compromised or withdrawn stops being trusted; the CHANGELOG of that
  release announces it, with what plugin authors need to change.
- **The manifest and the bundle format** change the same way: a new
  manifest key is optional, documented with the Kontofux version that
  added it (and the world, if it came with one), and never changes what an
  older manifest means; keys a Kontofux doesn't know stay refused, so a
  plugin that uses a new key sets `about.min_kontofux` (or `api`) to the
  version that added it, and an older Kontofux says "needs a newer
  Kontofux" instead of refusing the manifest. A new bundle format gets a
  new format byte, and the reader keeps reading the earlier ones.
- **A breaking change** needs a new major world (`2.0`), which only a new
  major version of Kontofux brings, announced with it; that Kontofux keeps
  running 1.x plugins through adapters where it can.

Until Kontofux 0.0.8 is released, `1.0` may still change: then update its
pins in `tests/worlds.rs` and build its compatibility plugin again (move
the old `plugin.wasm` away first).

## Disk space

A debug build with all tests, clippy and the meson build takes about 8 GB in
`target/` and `_build/`. Two things keep it from growing far beyond that:

- `Cargo.toml` gives only Kontofux's own crates full debug information
  (`[profile.dev.package."*"]`): breakpoints and variables work in them, a
  backtrace names the functions of the dependencies and also the lines of the
  kontofux-fints library. To step through another dependency, give it
  `debug = true` in a section of its own for the time being.
- Cargo never removes what it built for earlier dependencies, features,
  compilers or settings. `build-aux/trim-build-dirs.py` removes what no build
  has used for three days (`--days`), and old sessions of the incremental
  compilation:

  ```sh
  python3 build-aux/trim-build-dirs.py            # --dry-run only lists it
  ```

  It takes about a second, removes nothing while cargo or the compiler runs, and
  never touches `target/ci-tools`. VS Code's "build" task (also before
  "Run Kontofux") ends with it; without VS Code, run it now and then, e.g. after
  the checks above. What it removes by mistake is only built again.

`cargo clean` removes `target/` altogether, `target/ci-tools` included;
`rm -rf target/debug target/release` keeps that.

## Pinned build inputs

A build or CI run must not change because something upstream moved. Each
input is pinned in one place, raised on purpose (the comment next to each
pin says how to find the current value):

| Input | Pinned by | Where |
|---|---|---|
| Rust crates | versions and checksums | `Cargo.lock` (`--locked` everywhere) |
| kontofux-fints library | commit | `io.github.kontofux.Kontofux.json` |
| GitHub Actions | commit SHA | `.github/workflows/*.yml` (Dependabot raises them) |
| Debian container (`debian:trixie`) | image digest | `.github/workflows/*.yml` |
| GNOME runtime container (Flatpak job) and the GNOME SDK in it | image digest | `.github/workflows/ci.yml` |
| REUSE (`fsfe/reuse:6`) | image digest | `.github/workflows/ci.yml` |
| Rust toolchain of the CI jobs | version | `RUST_TOOLCHAIN` in the workflows |
| rustup-init of the Debian jobs (x86_64 and arm64) | version and SHA-256 | `build-aux/ci/install-rust.sh` |
| Rust SDK extension of the Flatpak (`rust-stable//25.08`) | OSTree commit | `build-aux/flatpak/build.sh` |
| flatpak-builder-tools (cargo-sources.json) | commit | `build-aux/flatpak/build.sh` |
| cargo-deny | version and SHA-256 | `build-aux/ci/install-cargo-deny.sh` |
| adwaita-fonts release the IBAN font is made from | version and SHA-256 | `build-aux/iban-font/build.py` |
| fontTools, which makes it | version and SHA-256 | `build-aux/iban-font/requirements.txt` |

Not pinned, on purpose: the Debian and Ubuntu packages the jobs install
with `apt-get` (Debian stable only gets security fixes, and superseded
package versions disappear from the mirrors, so a pin would break the
build instead of protecting it; the image digest fixes the base), and the
hosted runner images (`ubuntu-latest`, `ubuntu-24.04-arm`, `macos-latest`,
`windows-latest`, updated by GitHub every week; the Linux builds run in the
pinned containers or with pinned tools, the macOS and Windows jobs use the
image's rustup to install the pinned toolchain and the image's C compiler).

## The IBAN font

IBANs are shown in a small font of Kontofux's own, "Kontofux IBAN"
(`assets/fonts/`): the capital letters and digits of
Adwaita Mono, and of each a wide form with a gap on its right (why and how it
is used: [architecture.md](architecture.md), "Payments"). The font is
committed, so building Kontofux needs no font tools. To change it (the gap
is `GAP`) or to take a newer adwaita-fonts release, edit
`build-aux/iban-font/build.py` and run it in a virtual environment:

```sh
python3 -m venv target/ci-tools/font-venv
target/ci-tools/font-venv/bin/pip install --require-hashes -r build-aux/iban-font/requirements.txt
target/ci-tools/font-venv/bin/python build-aux/iban-font/build.py           # downloads the release, writes the font
target/ci-tools/font-venv/bin/python build-aux/iban-font/build.py --check   # compares with the committed font
```

The same script, release and fontTools give the same bytes. The tests of
`iban_font.rs` check the font as Pango lays it out; update the widths there
with it.

Adwaita Mono is under the SIL Open Font License 1.1, which applies to
derived fonts too: the font stays under it, has a name of its own, keeps the
upstream copyright notices in its name table, and its licence text
(`KontofuxIBAN-LICENSE.txt`, written by the script) is installed next to it.

## Translations

User-visible strings are translated with gettext (`gettext("…")` in Rust,
`translatable="yes"` in `.ui` files). They are in two places, with one
catalog: `crates/kontofux-app` (the texts every app shows; it calls
`kontofux_app::i18n`'s `gettext`, `ngettext`, `pgettext`, `npgettext`, which
have gettext's names, so `xgettext` finds them, and which the GNOME app
answers through gettext) and `apps/gnome` (its own widgets and `.ui`
files, through gettext directly). Files with translatable strings, from
both directories, are listed in `po/POTFILES.in` (a test checks this).
After changing strings:

```sh
ninja -C _build kontofux-pot          # regenerates po/kontofux.pot (not committed)
ninja -C _build kontofux-update-po    # merges it into po/*.po
msgfmt -c --statistics -o /dev/null po/de.po
```

Write whole sentences rather than composing them from pieces (word order and
case differ between languages), and use `ngettext` for counts. Dates in texts
come from `kontofux_app::dates` (`format_date` in numbers, in the user's date
format; `format_long_date` with the month's name, also for everything a screen
reader gets), and a field for a date is the GNOME app's `date_row::DateRow`;
a test finds dates made by hand. To add a
language, add its code to `po/LINGUAS` and create `po/<code>.po` from the
template (e.g. with `msginit`).

## Logging

Kontofux logs through GLib, so messages end up in the systemd journal (or on
stderr when started from a terminal). Errors and warnings are always shown;
info and debug messages only for the domains listed in `G_MESSAGES_DEBUG`
(e.g. `G_MESSAGES_DEBUG=all`). Domains are the Rust log targets, e.g.
`kontofux_app::saver` or `kontofux_banking::service`.

Which messages are passed to GLib at all is set with `KONTOFUX_LOG`, a
comma-separated list of `level` or `target=level` (levels: `off`, `error`,
`warn`, `info`, `debug`, `trace`). By default Kontofux's own code (targets
`kontofux` and `kontofux_*`) logs at `info` and everything else at `warn`.
A bare level changes only Kontofux's own code:

```sh
KONTOFUX_LOG=debug G_MESSAGES_DEBUG=all ./_install/bin/kontofux --dev
```

Other libraries' messages stay at `warn` unless named explicitly, because
at lower levels they can contain account data — don't paste such logs
publicly. Their errors are logged as GLib warnings (GLib's CRITICAL is meant
for programming errors in the app). The bank dialogue itself is off unless
named: with `bank_trace=debug` the backend forwards the library's redacted
trace (no PINs, TANs or account data; the library's `unredacted-trace`
feature is never enabled), under the target `bank_trace`, which a bare level
doesn't switch on:

```sh
KONTOFUX_LOG=bank_trace=debug ./_install/bin/kontofux --dev
```

The bank helper inherits `KONTOFUX_LOG`, filters its messages the same way
and hands them to the app, which logs them under their original targets
(e.g. `kontofux_banking::service`, `bank_trace`).

When a bank's own app shows pending transactions that Kontofux doesn't,
two lines per account and synchronization say what the bank sent (`info`,
`kontofux_banking_fints::read`; how a user switches it on is in the
[user guide](user-guide.md#pending-transactions-are-missing)):

```text
account 1 of the synchronization: orders of the bank: HKVMK without a TAN;
HKCUB not offered; HKCUM with a TAN, but not for this account; HKPOF not offered
account 1 of the synchronization: read 41 booked and 3 pending transactions
(0 entries for information only, 0 left out), format camt.052.001.08;
document of pending transactions: none sent, or empty; the bank's own list of
them (HKVMK): listed 3 (codes 0010 0020)
```

They hold numbers, format names, segment names and the bank's return codes, no
names, amounts, account numbers or words of the bank, so they can be posted in
an issue; keep it that way. "None sent" means the bank left the
document out of its answer (it may, FinTS makes it optional), "sent, but
empty" that it has none to announce; where the bank's own list came, the line
doesn't tell the two apart. Entries "for information only" are ones the bank
marked as that. The bank trace can't tell these cases apart: it hides the
document whether there is one or not.

What the line says of the bank's own list, which is asked for where the
document names none:

| Text | Meaning |
|---|---|
| `listed 3` | the bank gave it; `, incomplete`: some items couldn't be read or are missing, and Kontofux stores none of them |
| `not asked for, the bank named them with the booked ones` | nothing else to ask |
| `not given, the empty document counts` | the bank says "none" and keeps the list back (a TAN, no permission, or a refusal, then with its codes) |
| `not offered`, `not permitted for this account` | by the bank's or the user's parameters |
| `needs a TAN, left out` | by the bank's parameters, or because it said so before |
| `failed`, `failed, dialog ended`, `failed, connection lost` | refused, unreadable or lost; the codes are the bank's |
| `not asked for after one that ended the dialog` | an earlier account's list failed that way in this synchronization |
| `not asked for, the bank refused it or ended the dialog over it lately` | an earlier synchronization's: it is asked for again a day after a refusal or a lost connection, 7 days after the bank ended the dialog or refused the login |

The orders are HKVMK (this list), HKCUB and HKCUM (internal transfers: the
accounts they may go to, and the transfer) and HKPOF (the bank's mailbox);
Kontofux uses the first one only. "With a TAN" is what the bank's parameters
say; the bank may waive it.

The line counts what the bank sent, not what Kontofux stored: if the
statement itself has gaps (the synchronization then says "The bank did not send
all transactions"), it can say `listed 4` while no pending transaction is
added or removed. Only booked ones are taken from such an answer, as the
booking of a listed item may be what is missing.
