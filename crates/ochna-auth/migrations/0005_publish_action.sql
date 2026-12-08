-- The `publish` permission action (Phase 3, ADR-013): publish, unpublish and
-- schedule items of collections with a content workflow.

ALTER TABLE ochna_permissions DROP CONSTRAINT IF EXISTS ochna_permissions_action_valid;
ALTER TABLE ochna_permissions
    ADD CONSTRAINT ochna_permissions_action_valid
    CHECK (action IN ('create', 'read', 'update', 'delete', 'publish'));
