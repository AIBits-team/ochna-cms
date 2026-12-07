-- Attribute cap per collection (ADR-008: "no cap yet on attributes per collection").
-- Counts live attributes, declared and inferred together; enforced when an
-- attribute is defined.
ALTER TABLE flex_collections
    ADD COLUMN max_attributes integer NOT NULL DEFAULT 256 CHECK (max_attributes BETWEEN 1 AND 1000);
