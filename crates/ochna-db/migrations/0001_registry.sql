-- Ochna registry tables (Phase 0).
--
-- The registry is the source of truth for user-defined models. Every schema
-- change writes registry rows, journal rows and the DDL itself in ONE
-- transaction, so the registry can never disagree with the physical tables.

-- Single global version counter. Exactly one row, enforced by the check.
-- Readers poll this cheaply; writers bump it under the DDL advisory lock.
CREATE TABLE ochna_schema_counter (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    version   bigint  NOT NULL
);
INSERT INTO ochna_schema_counter (singleton, version) VALUES (true, 0);

-- One row per applied schema change (version 1, 2, 3 ...), with a JSON diff.
CREATE TABLE ochna_schema_versions (
    version    bigint      PRIMARY KEY,
    diff       jsonb       NOT NULL,
    node_id    text        NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

-- A user-defined collection. Its physical table is `table_name` (always `c_<name>`).
CREATE TABLE ochna_collections (
    id           uuid        PRIMARY KEY,
    name         text        NOT NULL UNIQUE,
    table_name   text        NOT NULL UNIQUE,
    created_version bigint   NOT NULL,
    updated_version bigint   NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now()
);

-- Fields of a collection. `id` is a stable identity that survives renames,
-- which is what lets the planner tell a rename from a drop + add.
CREATE TABLE ochna_fields (
    id            uuid     PRIMARY KEY,
    collection_id uuid     NOT NULL REFERENCES ochna_collections (id) ON DELETE CASCADE,
    name          text     NOT NULL,
    position      integer  NOT NULL,
    field_type    text     NOT NULL,
    nullable      boolean  NOT NULL DEFAULT true,
    is_unique     boolean  NOT NULL DEFAULT false,
    default_value jsonb,                 -- NULL = no default
    UNIQUE (collection_id, name)
);

-- Reserved for the relations milestone; created now so the registry shape is
-- stable, unused in Phase 0.
CREATE TABLE ochna_relations (
    id                   uuid        PRIMARY KEY,
    name                 text        NOT NULL,
    source_collection_id uuid        NOT NULL REFERENCES ochna_collections (id) ON DELETE CASCADE,
    target_collection_id uuid        NOT NULL REFERENCES ochna_collections (id) ON DELETE CASCADE,
    kind                 text        NOT NULL,
    config               jsonb       NOT NULL DEFAULT '{}'::jsonb,
    created_at           timestamptz NOT NULL DEFAULT now(),
    UNIQUE (source_collection_id, name)
);

-- Journal of every DDL statement group applied, with its SQL text and class
-- (instant | rewrite | destructive). Append-only audit trail.
CREATE TABLE ochna_migrations (
    id         bigserial   PRIMARY KEY,
    version    bigint      NOT NULL REFERENCES ochna_schema_versions (version),
    seq        integer     NOT NULL,
    operation  text        NOT NULL,
    class      text        NOT NULL CHECK (class IN ('instant', 'rewrite', 'destructive')),
    sql_text   text        NOT NULL,
    node_id    text        NOT NULL,
    applied_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (version, seq)
);
