# ochna-omni

Omnichannel publishing engine of Ochna CMS ([ADR-014](../../docs/adr/014-omni-publishing.md), usage in
[docs/omni.md](../../docs/omni.md), manual run with real accounts in [docs/omni-runbook.md](../../docs/omni-runbook.md)).

- `Omni` (`service.rs`): channels, posts, approvals, deliveries; every change writes the activity log in the same transaction.
- `worker.rs`: claim (`FOR UPDATE SKIP LOCKED`), publish, record, retry/back-off, lease recovery, `LISTEN/NOTIFY` wake-up.
- `adapters/`: `Channel` implementations for Telegram, Facebook Page (Graph API) and Mastodon.
- `vault.rs`: ChaCha20-Poly1305 envelope for credentials, key from `OCHNA_OMNI_SECRET_KEY`, rotation.
- `migrations/`: tables `ochna_omni_*`, applied by `ochna_omni::migrate` (idempotent, advisory lock).
- `testing/` (feature `test-support`): axum mocks of the three platforms with fault injection. Try them by hand with
  `cargo run -p ochna-omni --features test-support --example mock_platforms`.

The crate does not depend on `ochna-server`. Tests need PostgreSQL (`TEST_DATABASE_URL`): `cargo test -p ochna-omni`.
