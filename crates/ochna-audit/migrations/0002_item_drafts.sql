-- ochna-audit: pending draft versions of published items (ADR-017).
--
-- One row per item of a `draft_publish` collection that has unpublished
-- changes on top of its published version. The published row of the
-- collection's own table is never touched until the draft is published, so
-- readers cannot see it. Unlike the activity log and revisions this table is
-- ordinary mutable state: a draft is replaced on every save and removed when
-- it is published or discarded (its history is in ochna_revisions).

CREATE SEQUENCE IF NOT EXISTS ochna_item_draft_version_seq;

CREATE TABLE IF NOT EXISTS ochna_item_drafts (
    collection    text        NOT NULL,
    item_key      uuid        NOT NULL,
    -- Opaque, strictly increasing token drawn from a sequence: it changes on
    -- every save and is never reused, so "expected version" checks cannot be
    -- fooled by a draft that was published and re-created in between.
    version       bigint      NOT NULL DEFAULT nextval('ochna_item_draft_version_seq'),
    -- The fields the draft changes, with their new values (sparse: fields not
    -- named here keep their published value).
    patch         jsonb       NOT NULL CHECK (jsonb_typeof(patch) = 'object'),
    created_at    timestamptz NOT NULL DEFAULT now(),
    updated_at    timestamptz NOT NULL DEFAULT now(),
    created_by    uuid        NOT NULL,
    created_kind  text        NOT NULL,
    updated_by    uuid        NOT NULL,
    updated_kind  text        NOT NULL,
    on_behalf_of  uuid,
    PRIMARY KEY (collection, item_key)
);
