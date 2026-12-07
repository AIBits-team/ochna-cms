-- ochna-audit: the append-only activity log and item revisions (ADR-009).

CREATE TABLE IF NOT EXISTS ochna_activity (
    id            bigserial   PRIMARY KEY,
    at            timestamptz NOT NULL DEFAULT now(),
    actor_kind    text        NOT NULL
                  CHECK (actor_kind IN ('user', 'agent', 'token', 'anonymous', 'system')),
    actor_id      uuid        NOT NULL,
    on_behalf_of  uuid,
    action        text        NOT NULL CHECK (action ~ '^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$'),
    collection    text,
    item_key      text,
    change_set_id uuid,
    ip            text,
    summary       jsonb       NOT NULL DEFAULT '{}'::jsonb
);

CREATE INDEX IF NOT EXISTS ochna_activity_at_idx ON ochna_activity (at DESC, id DESC);
CREATE INDEX IF NOT EXISTS ochna_activity_item_idx ON ochna_activity (collection, item_key, id DESC);
CREATE INDEX IF NOT EXISTS ochna_activity_actor_idx ON ochna_activity (actor_id, id DESC);
CREATE INDEX IF NOT EXISTS ochna_activity_action_idx ON ochna_activity (action, id DESC);
CREATE INDEX IF NOT EXISTS ochna_activity_change_set_idx ON ochna_activity (change_set_id)
    WHERE change_set_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS ochna_revisions (
    id          bigserial PRIMARY KEY,
    activity_id bigint    NOT NULL REFERENCES ochna_activity (id),
    collection  text      NOT NULL,
    item_key    text      NOT NULL,
    version     integer   NOT NULL CHECK (version > 0),
    data        jsonb,
    delta       jsonb,
    UNIQUE (collection, item_key, version)
);

CREATE INDEX IF NOT EXISTS ochna_revisions_activity_idx ON ochna_revisions (activity_id);

-- Append-only: the application role usually owns these tables, so REVOKE
-- UPDATE/DELETE would not bind it. A trigger refuses both (and TRUNCATE) for
-- every role; only a table owner who disables the trigger on purpose
-- (ALTER TABLE ... DISABLE TRIGGER) can rewrite history.
CREATE OR REPLACE FUNCTION ochna_audit_append_only() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '% is append-only: % is not allowed', TG_TABLE_NAME, TG_OP
        USING ERRCODE = 'insufficient_privilege';
END
$$;

CREATE OR REPLACE TRIGGER ochna_activity_append_only
    BEFORE UPDATE OR DELETE ON ochna_activity
    FOR EACH ROW EXECUTE FUNCTION ochna_audit_append_only();
CREATE OR REPLACE TRIGGER ochna_activity_no_truncate
    BEFORE TRUNCATE ON ochna_activity
    FOR EACH STATEMENT EXECUTE FUNCTION ochna_audit_append_only();
CREATE OR REPLACE TRIGGER ochna_revisions_append_only
    BEFORE UPDATE OR DELETE ON ochna_revisions
    FOR EACH ROW EXECUTE FUNCTION ochna_audit_append_only();
CREATE OR REPLACE TRIGGER ochna_revisions_no_truncate
    BEFORE TRUNCATE ON ochna_revisions
    FOR EACH STATEMENT EXECUTE FUNCTION ochna_audit_append_only();
