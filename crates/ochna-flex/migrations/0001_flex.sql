-- Ochna Flex: EAV storage (ADR-008). Lives in its OWN database; every table is
-- prefixed `flex_`.
--
-- * flex_collections       one row per flex collection; `schema_version` is bumped
--                          by every registry change (cache validation + write fence).
-- * flex_attributes        attribute registry; the value tables reference the stable
--                          integer `id`, never the name, so renames are metadata only.
-- * flex_attribute_versions  append-only history of every definition change.
-- * flex_entities          one row per entity; `doc` is the optional JSONB projection.
-- * flex_v_<type>          one value table per value type; single-valued, so
--                          (entity_id, attr_id) is the primary key. NULL = no row.

CREATE TABLE flex_collections (
    name             text        PRIMARY KEY,
    schema_version   bigint      NOT NULL DEFAULT 1,
    -- Unknown attributes in a write: define them from the JSON value (true) or reject (false).
    infer_attributes boolean     NOT NULL DEFAULT true,
    -- Maintain the JSONB projection `flex_entities.doc`.
    projection       boolean     NOT NULL DEFAULT true,
    created_at       timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE flex_attributes (
    id            integer     GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    collection    text        NOT NULL REFERENCES flex_collections (name) ON DELETE CASCADE,
    name          text        NOT NULL,
    value_type    text        NOT NULL CHECK (value_type IN
                      ('string','text','integer','bigint','boolean','decimal','timestamp','uuid','json')),
    required      boolean     NOT NULL DEFAULT false,
    default_value jsonb,
    -- Bumped by every change of this attribute (type, name, required, default, retire).
    version       integer     NOT NULL DEFAULT 1,
    -- Defined automatically from a written value rather than declared.
    inferred      boolean     NOT NULL DEFAULT false,
    retired_at    timestamptz,
    created_at    timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now()
);
-- A name is unique among the live attributes of a collection; a retired name can be reused.
CREATE UNIQUE INDEX flex_attributes_live_name
    ON flex_attributes (collection, name) WHERE retired_at IS NULL;

CREATE TABLE flex_attribute_versions (
    attribute_id  integer     NOT NULL REFERENCES flex_attributes (id) ON DELETE CASCADE,
    version       integer     NOT NULL,
    name          text        NOT NULL,
    value_type    text        NOT NULL,
    required      boolean     NOT NULL,
    default_value jsonb,
    change        text        NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (attribute_id, version)
);

CREATE TABLE flex_entities (
    id          uuid        PRIMARY KEY,
    collection  text        NOT NULL REFERENCES flex_collections (name) ON DELETE CASCADE,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now(),
    -- Incremented by every update; basis for optimistic concurrency later.
    version     bigint      NOT NULL DEFAULT 1,
    -- JSONB projection {attribute name: canonical JSON value}; NULL when the
    -- collection has projection = false.
    doc         jsonb
);
CREATE INDEX flex_entities_collection_id ON flex_entities (collection, id);
CREATE INDEX flex_entities_collection_created ON flex_entities (collection, created_at, id);

CREATE TABLE flex_v_string (
    entity_id uuid    NOT NULL REFERENCES flex_entities (id) ON DELETE CASCADE,
    attr_id   integer NOT NULL REFERENCES flex_attributes (id) ON DELETE CASCADE,
    value     varchar(255) NOT NULL,
    PRIMARY KEY (entity_id, attr_id)
);
CREATE INDEX flex_v_string_av ON flex_v_string (attr_id, value, entity_id);

CREATE TABLE flex_v_text (
    entity_id uuid    NOT NULL REFERENCES flex_entities (id) ON DELETE CASCADE,
    attr_id   integer NOT NULL REFERENCES flex_attributes (id) ON DELETE CASCADE,
    value     text NOT NULL,
    PRIMARY KEY (entity_id, attr_id)
);
-- btree entries are limited to about 2.7 kB, so long texts are indexed by their prefix;
-- the query compiler always pairs an equality with the same `left(value, 200)` condition.
CREATE INDEX flex_v_text_av ON flex_v_text (attr_id, left(value, 200), entity_id);

CREATE TABLE flex_v_integer (
    entity_id uuid    NOT NULL REFERENCES flex_entities (id) ON DELETE CASCADE,
    attr_id   integer NOT NULL REFERENCES flex_attributes (id) ON DELETE CASCADE,
    value     integer NOT NULL,
    PRIMARY KEY (entity_id, attr_id)
);
CREATE INDEX flex_v_integer_av ON flex_v_integer (attr_id, value, entity_id);

CREATE TABLE flex_v_bigint (
    entity_id uuid    NOT NULL REFERENCES flex_entities (id) ON DELETE CASCADE,
    attr_id   integer NOT NULL REFERENCES flex_attributes (id) ON DELETE CASCADE,
    value     bigint NOT NULL,
    PRIMARY KEY (entity_id, attr_id)
);
CREATE INDEX flex_v_bigint_av ON flex_v_bigint (attr_id, value, entity_id);

CREATE TABLE flex_v_boolean (
    entity_id uuid    NOT NULL REFERENCES flex_entities (id) ON DELETE CASCADE,
    attr_id   integer NOT NULL REFERENCES flex_attributes (id) ON DELETE CASCADE,
    value     boolean NOT NULL,
    PRIMARY KEY (entity_id, attr_id)
);
CREATE INDEX flex_v_boolean_av ON flex_v_boolean (attr_id, value, entity_id);

CREATE TABLE flex_v_decimal (
    entity_id uuid    NOT NULL REFERENCES flex_entities (id) ON DELETE CASCADE,
    attr_id   integer NOT NULL REFERENCES flex_attributes (id) ON DELETE CASCADE,
    value     numeric NOT NULL,
    PRIMARY KEY (entity_id, attr_id)
);
CREATE INDEX flex_v_decimal_av ON flex_v_decimal (attr_id, value, entity_id);

CREATE TABLE flex_v_timestamp (
    entity_id uuid    NOT NULL REFERENCES flex_entities (id) ON DELETE CASCADE,
    attr_id   integer NOT NULL REFERENCES flex_attributes (id) ON DELETE CASCADE,
    value     timestamptz NOT NULL,
    PRIMARY KEY (entity_id, attr_id)
);
CREATE INDEX flex_v_timestamp_av ON flex_v_timestamp (attr_id, value, entity_id);

CREATE TABLE flex_v_uuid (
    entity_id uuid    NOT NULL REFERENCES flex_entities (id) ON DELETE CASCADE,
    attr_id   integer NOT NULL REFERENCES flex_attributes (id) ON DELETE CASCADE,
    value     uuid NOT NULL,
    PRIMARY KEY (entity_id, attr_id)
);
CREATE INDEX flex_v_uuid_av ON flex_v_uuid (attr_id, value, entity_id);

CREATE TABLE flex_v_json (
    entity_id uuid    NOT NULL REFERENCES flex_entities (id) ON DELETE CASCADE,
    attr_id   integer NOT NULL REFERENCES flex_attributes (id) ON DELETE CASCADE,
    value     jsonb NOT NULL,
    PRIMARY KEY (entity_id, attr_id)
);
CREATE INDEX flex_v_json_a ON flex_v_json (attr_id, entity_id);
CREATE INDEX flex_v_json_gin ON flex_v_json USING gin (value jsonb_path_ops);

