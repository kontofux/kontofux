# open-banking-io 3.0.0, in part

`envelope.rs`, `error.rs` and `models.rs` are the files of the same names of
the crate [`open-banking-io`](https://crates.io/crates/open-banking-io)
version 3.0.0 (source: github.com/open-banking-io/clients, `rust/`, commit
`ecf87b3fc4651387138e9daa5e19ea89dfde0bd5`), copied unchanged; `LICENSE` is
its licence (MIT, Copyright (c) 2026 open-banking.io), which applies to
them.

Why a copy: the crate's HTTP client (`client.rs`) does its own TLS and
doesn't build for `wasm32-wasip2`, and a plugin does no TLS (the plugin
host does HTTPS). These three files decrypt the service's envelopes and
hold its data models; `../wire.rs` ports the client's wire-to-model
mapping (MIT, with the same notice), `../api.rs` does its requests through
the host.

`tests/upstream.rs` checks the copies' SHA-256 against the published crate's
files and runs upstream's own interop vectors. To update: replace the three
files with a new release's, review the diff like any dependency update,
update the hashes and this note, and the dependencies in `Cargo.toml` to
the new release's.
