# The plugin interface's compatibility plugins

Every released world of the plugin interface (`plugin-api/wit/<version>/`)
has a plugin here, built for exactly that world and kept as it was built:
`<version>/plugin.wasm`, from the source next to it. `tests/worlds.rs` runs
each of them against the current plugin host on every change (CI's test
job), so a change that would break plugins built for a released world
fails there. It also pins every file of every released world.

| Folder | World | Built with | Contents |
|--------|-------|------------|----------|
| `1.0` | `kontofux:plugin@1.0.0`, released with Kontofux 0.0.8 | rustc 1.95.0 (59807616e 2026-04-14), target `wasm32-wasip2`, wit-bindgen 0.61.1 (`Cargo.lock`) | Calls every function of its world (host, http, prompts) and every WASI interface the host provides (what the standard library imports, and through `wasi-wit/` the clocks and random numbers it doesn't); answers every export with every field set and with extras (known, unknown, a field's name); `setup` does what the login's setting `scenario` says. SHA-256 pinned in `tests/worlds.rs` (`PLUGINS`). |

A released world's plugin is never rebuilt, edited or replaced once its
world is released, not even with the same toolchain: it stands for the
plugins its authors built for that world, with the tools of the time, and
`tests/worlds.rs` pins its SHA-256. `build.sh` builds one only where `plugin.wasm` doesn't exist (with
the paths of the checkout and the home directory replaced). Until Kontofux
0.0.8 is released, `1.0` may still change: move its `plugin.wasm` away and
run `1.0/build.sh` again.

A new world (a new minor version, docs/development.md, "Changing the plugin
interface") gets a folder of its own here: copy the newest one, point its
`wit_bindgen::generate!` at the new world, call what the new world adds,
build it once with its `build.sh` and add the folder to the table above
(with the exact toolchain, `rustc --version`), its world's files to
`RELEASED` and its plugin's SHA-256 to `PLUGINS` in `tests/worlds.rs`.
