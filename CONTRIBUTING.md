# Contributing to Kontofux

Thanks for your interest in Kontofux! Bug reports, translations, testing with
your bank and code contributions are all welcome.

Kontofux handles people's money and bank credentials, so changes are held to
a high bar for correctness and security. This document explains what that
means in practice. Everyone taking part follows the
[code of conduct](CODE_OF_CONDUCT.md).

## Reporting bugs and ideas

- Open an issue on [GitHub](https://github.com/kontofux/kontofux/issues)
  with one of the forms (bug report, feature request, bank compatibility
  report). Describe what you did, what you expected and what happened, and
  include your Kontofux version (About dialog), how you installed it
  (Flatpak or native, distribution) and the troubleshooting information
  (About Kontofux → Troubleshooting → Debugging Information; it names the
  banking library's version once Kontofux has talked to the bank helper).
- **Never post PINs, TANs, passwords, account numbers, IBANs, bank logins or
  unredacted logs.** Debug logs of the banking library can contain account
  data (see [development](docs/development.md#logging)); remove anything
  personal before sharing them.
- **Security problems** are not reported in public issues: see
  [SECURITY.md](SECURITY.md).
- Reports about how a specific bank behaves are especially valuable: online
  banking has not yet been tested against many real banks. Name the bank
  and the TAN procedure, never your login.

## Workflow

1. For anything bigger than a small fix, open an issue first to agree on
   the approach.
2. Fork the repository and create a branch for your change.
3. Set up the build: clone the
   [kontofux-fints](https://github.com/kontofux/kontofux-fints) library next
   to this repository and install the dependencies
   ([docs/building.md](docs/building.md)). Read
   [docs/development.md](docs/development.md) and the parts of
   [docs/architecture.md](docs/architecture.md) your change touches.
4. Make the change with tests, update the documentation it affects
   (architecture and threat model included) and `CHANGELOG.md` for
   user-visible changes, and run the checks below.
5. Open a pull request and fill in the template. CI must pass; the
   maintainers review every change before it is merged.

## Checks

Every change must pass what CI runs (details in
[docs/development.md](docs/development.md#checks)):

```sh
cargo fmt --check
cargo clippy --workspace --all-targets --locked -- -D warnings
KONTOFUX_TEST_REQUIRE_SANDBOX=1 cargo test --workspace --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
ninja -C _build install && meson test -C _build --suite metadata
cargo deny check            # dependencies, see deny.toml
reuse lint                  # licensing information, see REUSE.toml
```

Pass `--workspace` as above: without it cargo builds and tests only the
portable crates (the workspace's `default-members`). CI also runs clippy and
the tests on arm64 Linux, and those of the portable crates on macOS and
Windows; keep system-specific code out of them
([docs/development.md](docs/development.md#portability)).

## Tests: never real data, never a real bank

- Tests must never read or write a real Kontofux data directory
  (`~/.local/share/kontofux`, `~/.var/app/io.github.kontofux.Kontofux`). Use
  temporary directories and dev mode
  (`cargo test` always runs in dev mode). When you start the app to try a
  change, use `--dev`.
- Tests never talk to a bank or use the network: use the fake backends,
  scripted prompts, fixtures and the kontofux-fints library's mock bank
  (`MockBank`) the existing tests use. Dev mode banks only with the local
  demo bank.
- New parsers of untrusted input (files, bank data, protocol messages) get
  robustness tests with the `kontofux-fuzz` harness.
- Changes to the database format update the format guard fixture (see
  [architecture](docs/architecture.md), "Schema versioning and migration
  policy").
- Don't weaken, skip or delete a test to make it pass.

## Bank protocol behaviour

Online banking follows the FinTS specification and documented bank
behaviour. Don't copy code, text or test data from other FinTS
implementations: Kontofux and the kontofux-fints library are written from
the specification. Protocol details belong in the library
([kontofux-fints](https://github.com/kontofux/kontofux-fints)); Kontofux
only uses its public API.

## Code style

- Rust, formatted with `rustfmt` (`rustfmt.toml`: max width 120); clippy
  warnings are errors.
- Keep the layering: `kontofux-core` has no GTK, C or banking-backend
  dependencies; only `kontofux-banking-fints` knows the kontofux-fints
  library (and only the bank helper links it); the app
  depends only on the backend-neutral `kontofux-banking` and
  `kontofux-banking-app` ([architecture](docs/architecture.md), "How to
  replace the banking backend"); the bank helper links nothing that opens
  the database (`kontofux-core`, `kontofux-banking-app`), which
  `crates/kontofux-bank-helper/tests/dependencies.rs` checks.
- Secrets (passwords, PINs, TANs, keys) live in zeroizing types, are never
  logged and never appear in `Debug` output. Text from banks and files is
  untrusted: show it as plain text, never as markup.
- Logic and texts go to `crates/kontofux-app`, with tests: validation, rules,
  decisions, every sentence the user reads, and changes to the database. The
  GNOME app (`apps/gnome`) only shows them with its widgets; a change that
  adds a rule, a validation or a database change to it is sent back
  ([architecture](docs/architecture.md), "Crate layout").
- Never block the GTK main loop: file, database, crypto and bank work runs
  on worker threads or in the bank helper.
- Follow the GNOME Human Interface Guidelines and use libadwaita widgets;
  everything must be usable with the keyboard.
- New source files start with the license header used by the existing ones
  (<!-- REUSE-IgnoreStart -->`SPDX-License-Identifier: GPL-3.0-or-later`<!-- REUSE-IgnoreEnd -->);
  `REUSE.toml` covers files that can't carry one.
- New dependencies only when really needed: widely used, maintained, with a
  license compatible with GPL-3.0-or-later (`cargo deny check`).

## Translations

All user-visible strings are translatable. Add new strings with `gettext`
(or `translatable="yes"` in `.ui` files), list new files in
`po/POTFILES.in` (sources from `apps/gnome` and from `crates/kontofux-app`,
whose `i18n` module has the same `gettext` functions), and update the
translations — at least German, the
language of Kontofux's main audience:

```sh
ninja -C _build kontofux-pot && ninja -C _build kontofux-update-po
```

Translators: edit `po/<language>.po` (e.g. with Poedit or GNOME
Translation Editor) and check it with `msgfmt -c --statistics -o /dev/null
po/<language>.po`. A new language is added to `po/LINGUAS`.

## Commit messages and pull requests

- A short summary line in the imperative, about 50–72 characters, e.g.
  "Add standing order changes" or "Fix duplicate detection for MT942".
- A blank line, then a body explaining what changed and why where that
  isn't obvious.
- One logical change per commit, one concern per pull request; no
  unrelated reformatting or rewrites.
- The pull request says what you tested and how (the checks above; for UI
  changes also a run with `--dev`).
- Every commit on `main` is signed. Pull requests are squash-merged, and
  GitHub signs the resulting commit; please sign your own commits too
  ([SSH or GPG signing](https://docs.github.com/en/authentication/managing-commit-signature-verification/signing-commits)).

## Use of AI tools

AI tools are welcome, also as the main author of a change. What we judge is
the result and the evidence of care, not who or what typed it:

1. **You are the author.** You submit the change under your name and are
   responsible for its correctness, its licensing and follow-up fixes.
2. **Understand the change.** You can explain what it does, why it is
   designed this way, its risks and how you verified it, and you answer
   review questions in your own words, not with pasted tool output.
3. **Verify it.** New behaviour has tests, the checks above pass locally,
   the pull request says what you ran (for UI changes a run with `--dev`),
   and you have read the whole diff before opening it.
4. **Follow the project**: one concern per pull request, the architecture
   and conventions in `docs/`, no generated filler (comments, docs) that
   adds nothing.
5. **Disclose it**: name the tools you used and for what, in one line in
   the pull request.
6. **Higher bar in critical areas** (payments and orders, the bank
   protocol, cryptography and storage, the sandbox): behaviour is backed by
   the specification or documented bank behaviour, never by a tool's guess;
   it is tested against the mock bank or fakes; the pull request states the
   risks.
7. **Humans only in the conversation**: no autonomous agents opening
   issues or pull requests or writing comments (Dependabot excepted).

Pull requests that show no sign of this verification may be closed without
a detailed review. The policy applies to everyone, maintainers included.

## License

Kontofux is licensed under the [GNU General Public License v3.0 or
later](COPYING). By contributing, you agree that your contributions are
licensed under the same terms; no separate agreement or sign-off is needed.
