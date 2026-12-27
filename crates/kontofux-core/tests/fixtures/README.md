# Test fixtures

All database fixtures use the password `kontofux-fixture-password`.

| File | Used by | Contents |
|------|---------|----------|
| `db-v1-sample.kfxdb` | `schema::tests` (`the_version_1_fixture_migrates_to_the_sample_without_what_later_versions_added` and others), `storage::tests::the_version_1_fixture_opens_and_its_first_save_keeps_it`, `robustness` | The format of Kontofux 0.0.1: its `sample_database()` (every persisted type and enum variant then) in envelope version 1, schema version 1. Released: never regenerate or edit it. It migrates to `schema::tests::sample_database_v1_migrated()`. |
| `db-v2-sample.kfxdb` | `schema::tests` (`the_version_2_fixture_migrates_to_the_sample_without_what_later_versions_added` and others), `storage::tests::the_version_2_fixture_opens_and_its_first_save_keeps_it`, `robustness` | The format of Kontofux 0.0.2 (securities accounts): its `sample_database()` in envelope version 1, schema version 2. Written by users' builds: never regenerate or edit it. It migrates to `schema::tests::sample_database_v2_migrated()`. |
| `db-v3-sample.kfxdb` | `schema::tests` (`the_version_3_fixture_migrates_to_the_sample_without_what_version_4_added` and others), `storage::tests::the_version_3_fixture_opens_and_its_first_save_keeps_it`, `robustness` | The format of Kontofux 0.0.4 to 0.0.6 (the address book and what banks say beyond the fields, `BankExtras`): their `sample_database()` in envelope version 1, schema version 3. Written by users' builds: never regenerate or edit it. It migrates to `schema::tests::sample_database_v3_migrated()`. |
| `db-v4-sample.kfxdb` | `schema::tests` (`the_version_4_fixture_migrates_to_the_sample_without_what_version_5_added` and others), `storage::tests::the_version_4_fixture_opens_and_its_first_save_keeps_it`, `robustness` | The format of Kontofux 0.0.7 (totals of groups, automatic statements): its `sample_database()` in envelope version 1, schema version 4. Written by users' builds: never regenerate or edit it. It migrates to `schema::tests::sample_database_v4_migrated()`. |
| `db-v5-sample.kfxdb` | `schema::tests` (`the_version_5_fixture_migrates_to_the_sample_without_what_version_6_added` and others), `storage::tests::the_version_5_fixture_opens_and_its_first_save_keeps_it`, `robustness` | The format of Kontofux 0.0.8 and 0.0.9 (imports of more formats, plugins): their `sample_database()` in envelope version 1, schema version 5. Written by users' builds: never regenerate or edit it. It migrates to `schema::tests::sample_database_v5_migrated()`. |
| `db-v6-sample.kfxdb` | `storage::tests::current_format_fixture_decodes_to_the_sample` | The format guard: `schema::tests::sample_database()` (every persisted type and enum variant, every shape of a `BankExtras` value and every type that has one included, a service and a kind of order this version doesn't know; the kinds of security and the weekdays it doesn't hold are covered by `schema::tests::security_kinds_keep_their_encoding` and `weekdays_keep_their_encoding`) in envelope version 1, schema version 6. Not released yet (`CURRENT_VERSION_RELEASED`). Once it is: never regenerate or edit it. |

## The format guard

`current_format_fixture_decodes_to_the_sample` opens the committed
`db-v<CURRENT>-sample.kfxdb` and compares it with `sample_database()`. It
fails as soon as the envelope layout or the encoding of any persisted type
changes — which is exactly the point: such a change must never happen by
accident.

When it fails because you changed the format on purpose: a released
version's fixture stands for the users' existing files, so never regenerate
or edit it (`db-v1-sample.kfxdb` is 0.0.1's, `db-v2-sample.kfxdb` 0.0.2's,
`db-v3-sample.kfxdb` 0.0.4's, `db-v4-sample.kfxdb` 0.0.7's,
`db-v5-sample.kfxdb` 0.0.8's). Bump the version, freeze the old types, add
the migration and a new fixture as described in `docs/architecture.md`,
"Schema versioning and migration policy" (the generator, `cargo test -p
kontofux-core generate_current_format_fixture -- --ignored`, writes the
current version's fixture and never overwrites an existing file). A fixture
of a version no release has written yet may be deleted and generated again
while that version is unreleased (`CURRENT_VERSION_RELEASED` in
`schema/mod.rs` is `false`).
