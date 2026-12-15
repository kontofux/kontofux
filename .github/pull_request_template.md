## Summary

<!-- What changes and why. Link the issue it addresses. -->

## Tests

<!-- What you ran and tested: the checks from CONTRIBUTING.md, new or changed tests, and for UI changes a run with `--dev`. -->

## AI assistance

<!-- One line: the tools you used and for what, or "none". See CONTRIBUTING.md, "Use of AI tools". -->

## Checklist

- [ ] The checks from CONTRIBUTING.md pass locally (fmt, clippy, tests with `KONTOFUX_TEST_REQUIRE_SANDBOX=1`, rustdoc, Meson build, `cargo deny check`, `reuse lint`).
- [ ] New behaviour has tests; no test was weakened, skipped or removed to make it pass.
- [ ] Logic, validation and texts are in `crates/kontofux-app` with tests; `apps/gnome` adds no rule, validation or database change.
- [ ] No test or tool reads or writes a real data directory or talks to a real bank.
- [ ] Documentation (`docs/`, `CHANGELOG.md`) is updated where the change affects it.
- [ ] I read the whole diff, can explain every part of the change, and named any AI assistance above.
- [ ] Bank protocol behaviour, if any, is backed by the specification or documented bank behaviour.
