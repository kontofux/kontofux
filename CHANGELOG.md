# Changelog

All notable changes to Kontofux are documented in this file. The format is
based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and
Kontofux adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
A release's section is also its release notes on GitHub.

## [Unreleased]

Kontofux has not been released yet. The first release will contain:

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
- Import of CAMT (camt.052, camt.053, camt.054), MT940 and MT942 statement
  files.
- English and German user interface.

[Unreleased]: https://github.com/kontofux/kontofux/commits/main
