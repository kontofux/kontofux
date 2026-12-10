# Changelog

All notable changes to Kontofux are documented in this file. The format is
based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and
Kontofux adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
A release's section is also its release notes on GitHub.

## [Unreleased]

### Added

- Securities accounts: a new account type, "Securities Account", for a
  depot. Its value comes from the holdings recorded for it, not from
  transactions, so price changes never count as income or spending; money
  paid into it counts as saved. Its purchases, sales, transfers and splits
  give the cost of what is held (first in, first out, fees included) and
  the gains before taxes, realised per year and unrealised; where the
  bank reports holdings and movements, they are merged with the entries
  made by hand without duplicates. Every security has a kind (share, ETF,
  fund, bond and others) for reports.
- Every account can have a reference account, where its money moves to and
  from by default (for a securities account its clearing account).
- Online banking for securities accounts (FinTS): a depot the bank lists
  is set up as a securities account, with the connection's only checking
  account as its reference account; synchronizing fetches its holdings
  with their prices and values, and its purchases, sales and transfers
  (the last 90 days at first, older ones on request). A depot whose bank
  asks for a TAN every time is left out of "Synchronize" and synchronized
  on its own. An account linked before that has no transactions and that
  the bank reports as a depot becomes a securities account; the
  synchronization summary says so.
- Views of a securities account: its Overview shows its value with the day
  of its prices (and a warning when they are stale), its gains and how its
  value is spread over security types; its Holdings page lists its
  positions (sorted by value, name or gain, filtered by type, closed ones
  apart) and its purchases and sales, and each position's detail shows
  where its cost comes from, its value over time, a quantity that differs
  from the bank's, what it realised and its dividends. The sidebar names
  the day of old prices; a group of securities accounts has no Reports. A
  depot is added to the group "Investments" and can be linked only to a
  securities account or an account without transactions; the
  synchronization summary says when one was left out for a TAN.
- Editing securities accounts: add and edit purchases, sales, transfers
  and splits (from the Holdings page or a position's detail), with
  quantities and prices read exactly in the user's number format and the
  amount paid or received computed from them unless entered; entries from
  the bank keep what the bank reported and can be left uncounted, the
  user's own can be deleted; a split that isn't exact is refused. A
  position's detail offers what may explain a quantity that differs from
  the bank's (a purchase, a sale, a split with its ratio and day, or an
  estimate at the bank's average price), points out an entry that may
  duplicate one from the bank, and sets the security's type. "Add
  Security…", "Update Prices…" for securities accounts without prices
  from the bank, and "Get Older Movements From Bank…" for linked ones.
- Account settings: an account without transactions can become a
  securities account by hand, and a securities account another type while
  it holds nothing; a valued securities account's balance can't be typed;
  a reference account can be chosen for securities and savings accounts;
  deleting a securities account names its entries and recorded holdings.

### Changed

- The database format is now version 2. A database of Kontofux 0.0.1 is
  converted when it is opened, without losing anything; before it is first
  saved in the new format, the original file is kept next to it as
  `database.kfxdb.v1.bak` (until the password or the remembered PINs
  change). Kontofux 0.0.1 can't open a database once a newer version has
  saved it.

### Fixed

- The online banking progress dialog no longer opens on top of a question
  of the bank operation (such as the PIN, when it is not stored), where it
  blocked the question and the operation could not go on.

## [0.0.1] - 2026-12-09

The first release.

### Added

- Encrypted database (XChaCha20-Poly1305, key derived from the password with
  Argon2id) with accounts in groups, transactions, categories, rules and
  comments.
- Overview, reports by salary-to-salary period, budgets, recurring payments
  and a forecast to the end of the period.
- Online banking with FinTS PIN/TAN through the kontofux-fints library, in a
  separate, sandboxed bank helper process: account setup, synchronisation,
  TAN procedures, electronic statements, SEPA transfers, instant and
  scheduled transfers, standing orders.
- Bank lookup by bank code in the FinTS institute list of the German banking
  industry; Kontofux's FinTS product registration is built in.
- Import of CAMT (camt.052, camt.053, camt.054), MT940 and MT942 statement
  files.
- English and German user interface.

[Unreleased]: https://github.com/kontofux/kontofux/compare/v0.0.1...HEAD
[0.0.1]: https://github.com/kontofux/kontofux/releases/tag/v0.0.1
