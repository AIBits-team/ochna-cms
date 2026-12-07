-- Storage mode of a collection (ADR-008 follow-up).
--
-- `typed`: a physical table `c_<name>` (as before). `flex`: schema-flexible,
-- entity-attribute-value storage in the separate flex database; there is no
-- table, the fields are mirrored as flex attributes. Existing rows are typed.
ALTER TABLE ochna_collections
    ADD COLUMN mode text NOT NULL DEFAULT 'typed' CHECK (mode IN ('typed', 'flex')),
    -- Flex only: unknown fields in a write define an attribute (default off).
    ADD COLUMN infer_attributes boolean NOT NULL DEFAULT false,
    -- Flex only: most attributes (declared + inferred) the collection may have.
    ADD COLUMN max_attributes integer NOT NULL DEFAULT 256 CHECK (max_attributes BETWEEN 1 AND 1000);
