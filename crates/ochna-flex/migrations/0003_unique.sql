-- Unique attributes (ADR-018). `is_unique` says the attribute must have distinct
-- values within its collection; the guarantee itself is a partial unique index
-- on the attribute's value table, `flex_u_<attr id> ON flex_v_<type> (value)
-- WHERE attr_id = <attr id>`, created and dropped together with the flag by the
-- registry operations (PostgreSQL DDL is transactional, so flag and index
-- always change atomically). NULL is the absence of a row, so any number of
-- entities may lack the value, as in a typed unique column.
ALTER TABLE flex_attributes ADD COLUMN is_unique boolean NOT NULL DEFAULT false;
ALTER TABLE flex_attribute_versions ADD COLUMN is_unique boolean NOT NULL DEFAULT false;
