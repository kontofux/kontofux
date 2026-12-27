# Kontofux documentation

For users:

- [User guide](user-guide.md) — setting up bank connections, which banks
  work, plugins, synchronizing, TAN procedures, statements, imports (table
  files, profiles, possible duplicates, Import History), transfers, where
  your data is.
- [Building](building.md) — native build with Meson, the kontofux-fints
  library checkout, building and installing the Flatpak.
- [Releasing](releasing.md) — how a release is made and published in
  Kontofux's own Flatpak repository, and why Kontofux is not on Flathub.

For contributors:

- [Development](development.md) — project layout, dev mode, checks,
  robustness tests, translations, logging.
- [Architecture](architecture.md) — crates, data model, encrypted database
  format and versioning, the bank helper and its protocol, TAN handling,
  sync and duplicate detection, payments, how to replace the banking
  backend.
- [Import profiles](import-profiles.md) — the built-in profiles of banks'
  table files, how to add one with a made-up sample file.
- [Plugins](plugins.md) — writing, testing, signing and publishing a
  plugin: the plugin interface, the SDK, the test kit, the runner, fixtures,
  the demo plugins.
- [Threat model](threat-model.md) — assets, attackers, trust boundaries,
  mitigations, the helper's sandbox, residual risks.
- [Contributing](../CONTRIBUTING.md) and [security policy](../SECURITY.md).
- [Build helpers](../build-aux/README.md) — what the files in `build-aux/` do.
