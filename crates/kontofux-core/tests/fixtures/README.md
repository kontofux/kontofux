# Test fixtures

All database fixtures use the password `kontofux-fixture-password`.

| File | Used by | Contents |
|------|---------|----------|
| `db-v1-sample.kfxdb` | `storage::tests::current_format_fixture_decodes_to_the_sample` | The format guard: `schema::tests::sample_database()` (every persisted type and enum variant) in envelope version 1, schema version 1. |

## The format guard

`current_format_fixture_decodes_to_the_sample` opens the committed
`db-v<CURRENT>-sample.kfxdb` and compares it with `sample_database()`. It
fails as soon as the envelope layout or the encoding of any persisted type
changes — which is exactly the point: such a change must never happen by
accident.

When it fails because you changed the format on purpose: `db-v1-sample.kfxdb`
is the format of the first release, 0.0.1, so never regenerate or edit it:
it stands for the users' existing files. Bump the version, add the migration
and a new fixture as described in `docs/architecture.md`, "Schema versioning
and migration policy" (the generator,
`cargo test -p kontofux-core generate_current_format_fixture -- --ignored`,
writes the current version's fixture and never overwrites an existing file).
