-- Content workflow (Phase 3, ADR-013): a collection opts into the draft /
-- publish workflow with `workflow = 'draft_publish'`. The four managed fields
-- (status, published_at, publish_at, unpublish_at) are ordinary rows of
-- ochna_fields and ordinary columns of the collection table; this column only
-- records that they are managed.
--
-- Idempotent (IF NOT EXISTS); never edit this file once released, append a new
-- migration.

ALTER TABLE ochna_collections
    ADD COLUMN IF NOT EXISTS workflow text NOT NULL DEFAULT 'none';

ALTER TABLE ochna_collections
    DROP CONSTRAINT IF EXISTS ochna_collections_workflow_valid;
ALTER TABLE ochna_collections
    ADD CONSTRAINT ochna_collections_workflow_valid
    CHECK (workflow IN ('none', 'draft_publish'));
