-- Change sets: proposed writes (schema, items, permissions, publishing) that
-- are planned, decided, applied in one transaction and can be undone.
-- Owned by ochna-changeset (see src/migrate.rs). Never edit after release.

CREATE TABLE IF NOT EXISTS ochna_change_sets (
    id                  uuid        PRIMARY KEY,
    title               text        NOT NULL DEFAULT '',
    reason              text        NOT NULL DEFAULT '',
    status              text        NOT NULL
        CHECK (status IN ('proposed', 'approved', 'applied', 'rejected', 'failed', 'undone', 'superseded')),
    -- the most dangerous planner class of all operations
    risk                text        NOT NULL CHECK (risk IN ('instant', 'rewrite', 'destructive')),
    author_kind         text        NOT NULL CHECK (author_kind IN ('user', 'api_token', 'agent')),
    -- no foreign key: the history outlives deleted users
    author_id           uuid        NOT NULL,
    on_behalf_of        uuid        NULL,
    autonomy            text        NULL CHECK (autonomy IN ('suggest', 'draft', 'edit', 'publish')),
    base_schema_version bigint      NOT NULL,
    -- the last plan report and decision (JSON documents, see docs/change-sets.md)
    plan                jsonb       NOT NULL DEFAULT '{}'::jsonb,
    decision            jsonb       NULL,
    created_at          timestamptz NOT NULL DEFAULT now(),
    decided_by          uuid        NULL,
    decided_at          timestamptz NULL,
    applied_at          timestamptz NULL,
    undo_of             uuid        NULL REFERENCES ochna_change_sets (id),
    error               text        NULL
);

CREATE INDEX IF NOT EXISTS ochna_change_sets_status_idx
    ON ochna_change_sets (status, created_at DESC);
CREATE INDEX IF NOT EXISTS ochna_change_sets_author_idx
    ON ochna_change_sets (author_id, created_at DESC);
CREATE INDEX IF NOT EXISTS ochna_change_sets_undo_of_idx
    ON ochna_change_sets (undo_of) WHERE undo_of IS NOT NULL;

CREATE TABLE IF NOT EXISTS ochna_change_ops (
    change_set_id uuid    NOT NULL REFERENCES ochna_change_sets (id) ON DELETE CASCADE,
    seq           integer NOT NULL CHECK (seq >= 0),
    kind          text    NOT NULL
        CHECK (kind IN ('schema', 'item_create', 'item_update', 'item_delete', 'item_restore', 'permission', 'publish')),
    payload       jsonb   NOT NULL,
    -- operations that undo this one, filled at apply time from the real before-state
    inverse       jsonb   NULL,
    class         text    NOT NULL CHECK (class IN ('instant', 'rewrite', 'destructive')),
    PRIMARY KEY (change_set_id, seq)
);
