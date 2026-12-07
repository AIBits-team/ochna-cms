-- Permissions. role_id NULL = the built-in Public pseudo role (unauthenticated).

CREATE TABLE IF NOT EXISTS ochna_permissions (
    id         uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    role_id    uuid        REFERENCES ochna_roles (id) ON DELETE CASCADE,
    collection text        NOT NULL,
    action     text        NOT NULL,
    -- NULL = all fields.
    fields     text[],
    -- Row filter in the Ochna filter language. Opaque to this crate.
    filter     jsonb,
    validation jsonb,
    presets    jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT ochna_permissions_action_valid
        CHECK (action IN ('create', 'read', 'update', 'delete')),
    CONSTRAINT ochna_permissions_collection_not_blank CHECK (btrim(collection) <> ''),
    CONSTRAINT ochna_permissions_filter_object
        CHECK (filter IS NULL OR jsonb_typeof(filter) = 'object')
);

-- One permission per (role, collection, action). NULLS NOT DISTINCT makes the
-- rule hold for the Public role (role_id NULL) as well.
CREATE UNIQUE INDEX IF NOT EXISTS ochna_permissions_unique
    ON ochna_permissions (role_id, collection, action) NULLS NOT DISTINCT;
CREATE INDEX IF NOT EXISTS ochna_permissions_collection_idx
    ON ochna_permissions (collection);

-- Any change to permissions (including direct SQL and cascades from role
-- deletion) tells every node to reload its PolicyEngine.
CREATE OR REPLACE FUNCTION ochna_auth_notify() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_notify('ochna_auth', 'permissions');
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS ochna_permissions_notify ON ochna_permissions;
CREATE TRIGGER ochna_permissions_notify
    AFTER INSERT OR UPDATE OR DELETE OR TRUNCATE ON ochna_permissions
    FOR EACH STATEMENT EXECUTE FUNCTION ochna_auth_notify();
