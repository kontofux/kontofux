# A Kontofux plugin to start from

Reads the "Example Bank API", which is made up: copy this directory, rename
the crate and the manifest's `id`, and replace the API with the real
service. The tests (`tests/replay.rs`) replay made-up exchanges
(`tests/fixtures`) with the test kit's fake host.

```sh
cargo test                                         # natively, with the test kit
cargo build --release --target wasm32-wasip2       # the component
```

Outside this repository, take the kit as a git dependency on a tagged
release (see `Cargo.toml`). The whole story, from the manifest to signing:
[docs/plugins.md](../../docs/plugins.md).
