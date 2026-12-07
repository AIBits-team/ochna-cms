-- Annotations (Phase 2.5): optional plain-text descriptions and hints for AI
-- agents on collections and fields. Metadata only: they never appear in DDL,
-- so changing them is an `instant` schema change without SQL on c_* tables.
--
-- Idempotent (IF NOT EXISTS) so it is safe on databases where the columns were
-- added by hand; never edit this file once released, append a new migration.

ALTER TABLE ochna_collections
    ADD COLUMN IF NOT EXISTS description text,
    ADD COLUMN IF NOT EXISTS agent_hint  text;

ALTER TABLE ochna_fields
    ADD COLUMN IF NOT EXISTS description text,
    ADD COLUMN IF NOT EXISTS agent_hint  text;
