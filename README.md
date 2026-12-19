<img src="apps/gnome/data/icons/hicolor/scalable/apps/io.github.kontofux.Kontofux.svg" alt="" width="96" height="96" align="right">

# Kontofux

**Keep track of your bank accounts — encrypted on your computer, connected
directly to your German banks.**

[![CI](https://github.com/kontofux/kontofux/actions/workflows/ci.yml/badge.svg)](https://github.com/kontofux/kontofux/actions/workflows/ci.yml)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg)](COPYING)
[![REUSE status](https://api.reuse.software/badge/github.com/kontofux/kontofux)](https://api.reuse.software/info/github.com/kontofux/kontofux)

Kontofux is a personal finance app for the GNOME desktop. It brings the
accounts of all your banks together in one place, fetches balances and
transactions directly from your banks via FinTS, and keeps everything in an
encrypted database on your own computer — there is no cloud service in
between that sees your data.

- **Private by design** — one encrypted file on your disk; no account, no
  server, no telemetry.
- **Direct bank access** — FinTS (HBCI) with PIN/TAN, the protocol German
  banks offer for finance software, through Kontofux's own FinTS library,
  [kontofux-fints](https://github.com/kontofux/kontofux-fints) (Rust).
- **Careful with your money** — transfers are checked before you confirm
  them, payee verification warnings are shown clearly, and an order whose
  outcome is unknown is never sent twice.
- **Native GNOME app** — GTK 4 and libadwaita, keyboard accessible, in
  English and German.

## Status

Kontofux is in early development; **0.0.7** is its current release. Everything below
works against the library's mock bank and a local demo bank, but **online
banking has never talked to a real bank**, and the open-banking.io plugin
never to the live service: the first runs against real banks are still
ahead, and bank-specific behaviour, TAN devices and error handling will
need fixes. Don't rely on it for your real banking yet. Reports about
how your bank behaves are welcome (see
[Contributing](CONTRIBUTING.md#reporting-bugs-and-ideas)).

## Features

**Your data**
- Encrypted database (XChaCha20-Poly1305, key derived from your password
  with Argon2id); the password can be changed.
- Accounts in groups you arrange by dragging (with totals per group if you
  like), transactions with categories and comments, exact money amounts.
- Overview with your balance and how it changed since your salary (money
  moved, income, spending, what your securities gained), the latest
  transactions, what is still due, and a chart of your balance by day,
  week, month, quarter or year.
- Automatic categorisation with built-in and your own rules; reports from
  salary to salary (or by calendar month) with spending by category,
  trends, budgets, recurring payments and a forecast to the end of the
  period.

**Online banking (FinTS PIN/TAN)**
- Guided setup of a bank connection from the bank code or an IBAN: the
  bank's name and FinTS server address come from the FinTS institute list
  of the German banking industry; choose which accounts to add or link to
  existing ones.
- Synchronize balances and transactions of all accounts with one click,
  including older history on request; already known transactions are
  recognised and never duplicated.
- TAN procedures: TAN by text message or app, pushTAN/decoupled approval in
  the banking app, photoTAN and QR-TAN, chipTAN flicker codes (adjustable
  size and speed) and manual chipTAN.
- Electronic statements (PDF): download by hand or with each
  synchronization on a schedule you choose per account (never asking for
  a TAN), store encrypted, view and save.
- SEPA transfers, instant transfers where the bank offers them, transfers on
  a chosen date, and standing orders (create, change, suspend, delete), with
  Verification of Payee and a review of exactly what is sent (including
  characters the bank's character set can't carry); payments whose outcome
  is unknown are tracked until you have checked them and never repeated
  automatically.
- Optional "Remember PIN" per connection, stored only inside the encrypted
  database and only after the bank accepted it; a rejected PIN is deleted,
  never retried. TANs are never stored.

**Statement and table files**
- Import CAMT (XML: camt.052, camt.053, camt.054), MT940, MT942, OFX and
  QIF files, and CSV tables: format and account are recognised, new
  entries previewed, duplicates — also of synchronized transactions —
  skipped, and entries that only look like a booking from another source
  are shown side by side for you to decide.
- The CSV files of nine banks and services are recognised by 13 built-in
  profiles (Sparkasse, ING, DKB, N26, Deutsche Bank, Consorsbank, Revolut,
  Wise, PayPal); any other table is mapped once, column by column, and
  saved as a profile of your own, which you can export and share (it holds
  how the file is read, never values from it).
- An import history: every import can be removed again, keeping what you
  changed since.

**Plugins (optional)**
- Accounts Kontofux has no built-in support for, through signed plugins
  you install and approve: each runs in a sandboxed WebAssembly host per
  operation, reaches only the hosts you approved, and only reads balances
  and transactions. Off by default.
- An optional plugin for [open-banking.io](https://open-banking.io), an
  account service (PSD2) for many European banks, with your own account
  there (published separately).
- Website plugins sign in through a locked-down sign-in window, where you
  sign in yourself (second step and CAPTCHA included); the plugin gets the
  session, never your password.
- An account reachable through two connections is kept up to date by one
  of them at a time, and can switch between them.

See the [user guide](docs/user-guide.md) for how to use them.

## Limitations

Be aware of what Kontofux does *not* do (yet):

- **Online banking needs a registered build.** Banks only admit finance
  software registered with the German banking industry. The builds the
  Kontofux project publishes have its registration built in; a build from
  source without it can't connect to banks and says so (everything else
  works). See
  [FinTS product registration](docs/user-guide.md#fints-product-registration).
- **Banks directly only via FinTS PIN/TAN.** No EBICS, no HBCI with chip
  card or key file, and no PSD2/XS2A interfaces of banks: PSD2 accounts are
  reachable only through an account service's plugin, such as the optional
  open-banking.io plugin, which needs your own (paid) account there. Plugin
  connections only read: no transfers, standing orders or statements
  through them. Online banking itself is focused on German banks; other
  accounts (PayPal, Amex, cards without FinTS) can be imported from their
  CSV, OFX or QIF exports. See
  [Which banks work](docs/user-guide.md#which-banks-work).
- **No spreadsheets or PDF statements** for import (XLSX, ODS, PDF): export
  CSV instead.
- **No chipTAN USB** (TAN generators connected by cable).
- **Not yet tested against real banks** (see [Status](#status)).
- No data export and no currency conversion yet; one user per database.

## Security

Kontofux treats your data and your bank access as the most important thing
it handles:

- The database and stored statements are encrypted and authenticated; the
  key is derived from your password with Argon2id and kept in memory only
  while the database is unlocked.
- Online banking runs in a separate bank helper process, sandboxed with
  Landlock and seccomp where the kernel supports them: it can read only
  system libraries and trusted certificates, write nothing, reach only your
  bank, and start no programs. The app itself never loads the banking
  library.
- Text from banks and files is treated as untrusted and shown as plain text.
  Kontofux's parsers of untrusted input are covered by mutation tests, and
  the bank's data and statement files are parsed only inside the sandboxed
  helper.
- Plugins are WebAssembly components that run in a sandboxed host process
  of their own for each operation: signed by a developer you trust and
  approved by you for exactly the hosts they list, given only their own
  connection's data, never your database. A website's sign-in window runs
  WebKit in a process of its own, locked down to the plugin's hosts, with
  no Kontofux data.
- Secrets are wiped from memory after use and never logged.

The [threat model](docs/threat-model.md) explains what Kontofux protects
against, how, and which risks remain. To report a vulnerability, see
[SECURITY.md](SECURITY.md) — please don't open a public issue.

## Installation

Kontofux is published as a Flatpak in its own signed repository,
[kontofux.github.io/flatpak](https://kontofux.github.io/flatpak/), and as
the `.flatpak` file of each
[release](https://github.com/kontofux/kontofux/releases); not on Flathub or
in distributions ([why](docs/releasing.md#why-not-flathub)). The
repository's page has the install commands; GNOME Software and
`flatpak update` then keep it up to date, also when it was installed from a
release's file.

To build the Flatpak yourself instead (it needs the library at the commit
the manifest pins, which the build fetches):

```sh
build-aux/flatpak/build.sh
flatpak run io.github.kontofux.Kontofux
```

[docs/building.md](docs/building.md#flatpak) lists what to install once
(flatpak-builder, the GNOME 50 SDK with the Rust extension, git and two
Python modules for the cargo sources generator) and explains each step.
A build of your own has no FinTS product registration unless you add one,
and can't connect to banks without it
([details](docs/building.md#the-fints-product-registration)).

## Building from source

Natively, with Meson (needs Rust, GTK ≥ 4.16, libadwaita ≥ 1.7, a C
compiler, and the kontofux-fints library checked out next to this
repository as `../kontofux-fints`):

```sh
git clone https://github.com/kontofux/kontofux-fints.git ../kontofux-fints
meson setup _build --prefix="$PWD/_install"
ninja -C _build install
./_install/bin/kontofux --dev       # try it with demo data
```

Package lists for Debian/Ubuntu, Fedora, Arch and openSUSE, the library
checkout and the Flatpak build are in [docs/building.md](docs/building.md).

## Documentation

- [User guide](docs/user-guide.md) — bank connections, synchronising, TAN
  procedures, statements, imports, transfers, where your data is.
- [Building](docs/building.md), [development](docs/development.md) (dev
  mode, checks, translations, logging),
  [architecture](docs/architecture.md), [threat model](docs/threat-model.md);
  the full list is in [docs/](docs/README.md).

## Contributing

Contributions are welcome — bug reports, reports about your bank,
translations and code. Please read [CONTRIBUTING.md](CONTRIBUTING.md) first;
above all, tests must never use real data or talk to a real bank. AI tools
may be used, under the conditions in
[Use of AI tools](CONTRIBUTING.md#use-of-ai-tools). Everyone taking part
follows the [code of conduct](CODE_OF_CONDUCT.md). Changes are listed in the
[changelog](CHANGELOG.md).

## License

Kontofux is free software: you can redistribute it and/or modify it under
the terms of the [GNU General Public License](COPYING), version 3 or (at
your option) any later version. Licensing information for every file is in
[`REUSE.toml`](REUSE.toml) and [`LICENSES/`](LICENSES/).

The font IBANs are shown in, "Kontofux IBAN", is derived from Adwaita Mono
([adwaita-fonts](https://gitlab.gnome.org/GNOME/adwaita-fonts), itself based
on [Iosevka](https://typeof.net/Iosevka/)) and is under the
[SIL Open Font License 1.1](assets/fonts/KontofuxIBAN-LICENSE.txt)
like it.

## Acknowledgements

The [GNOME](https://www.gnome.org) project and the
[gtk-rs](https://gtk-rs.org) developers for the platform and its Rust
bindings.
