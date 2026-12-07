//! Relations between collections, derived from the snapshot.
//!
//! The schema model has no relation concept yet (`ochna-schema` knows nine
//! scalar field types and `FieldSelector::Nested` is `not_supported` in the
//! IR). Until it does, the GraphQL adapter derives relations by convention
//! and nothing else: a `uuid` field called `<collection>_id`, where
//! `<collection>` is an existing collection, is a many-to-one reference to
//! that collection's `id`. For it the adapter generates
//!
//! * a many-to-one field `<collection>` on the source type, and
//! * a one-to-many field `<source>_by_<fk field>` on the target type.
//!
//! This is the only place that decides what a relation is. When the schema
//! gains first-class relations, replace [`Relations::derive`] and nothing else
//! in this crate changes. See ADR-006.

use std::collections::BTreeMap;

use ochna_schema::{CollectionDef, FieldType, SchemaSnapshot};

/// Many-to-one: `source.fk` references `target.id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManyToOne {
    /// GraphQL field name on the source type (the target collection's name).
    pub name: String,
    pub source: String,
    pub fk: String,
    pub target: String,
}

/// One-to-many: the reverse of a [`ManyToOne`], on the target type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OneToMany {
    /// GraphQL field name on the target type, `<source>_by_<fk>`.
    pub name: String,
    /// The collection that holds the foreign key.
    pub source: String,
    pub fk: String,
    /// The collection the field is on.
    pub target: String,
}

#[derive(Debug, Clone, Default)]
pub struct Relations {
    /// By source collection.
    pub many_to_one: BTreeMap<String, Vec<ManyToOne>>,
    /// By target collection (the type the field is added to).
    pub one_to_many: BTreeMap<String, Vec<OneToMany>>,
}

impl Relations {
    pub fn derive(snapshot: &SchemaSnapshot) -> Relations {
        let mut rel = Relations::default();
        for source in snapshot.collections.values() {
            for f in &source.fields {
                if f.field_type != FieldType::Uuid {
                    continue;
                }
                let Some(target_name) = f.name.strip_suffix("_id").filter(|t| !t.is_empty())
                else {
                    continue;
                };
                let Some(target) = snapshot.collection(target_name) else {
                    continue;
                };
                // A real field of that name wins over a derived one.
                if source.field(target_name).is_some() {
                    continue;
                }
                let reverse = format!("{}_by_{}", source.name, f.name);
                if target.field(&reverse).is_some() {
                    continue;
                }
                rel.many_to_one
                    .entry(source.name.clone())
                    .or_default()
                    .push(ManyToOne {
                        name: target_name.to_string(),
                        source: source.name.clone(),
                        fk: f.name.clone(),
                        target: target_name.to_string(),
                    });
                rel.one_to_many
                    .entry(target.name.clone())
                    .or_default()
                    .push(OneToMany {
                        name: reverse,
                        source: source.name.clone(),
                        fk: f.name.clone(),
                        target: target.name.clone(),
                    });
            }
        }
        rel
    }

    pub fn m2o_of(&self, collection: &str) -> &[ManyToOne] {
        self.many_to_one.get(collection).map_or(&[], Vec::as_slice)
    }

    pub fn o2m_of(&self, collection: &str) -> &[OneToMany] {
        self.one_to_many.get(collection).map_or(&[], Vec::as_slice)
    }
}

/// Convenience for tests and the parity helper.
pub fn has_field(c: &CollectionDef, name: &str) -> bool {
    c.field(name).is_some() || ochna_schema::ident::SYSTEM_COLUMNS.contains(&name)
}

#[cfg(test)]
mod tests {
    use ochna_schema::FieldDef;

    use super::*;

    fn coll(name: &str, fields: &[(&str, FieldType)]) -> CollectionDef {
        CollectionDef::new(
            name,
            fields
                .iter()
                .map(|(n, t)| FieldDef::new(*n, *t))
                .collect(),
        )
    }

    #[test]
    fn derives_from_the_naming_convention_only() {
        let snap = SchemaSnapshot::new(
            1,
            [
                coll("author", &[("name", FieldType::String)]),
                coll(
                    "article",
                    &[
                        ("author_id", FieldType::Uuid),
                        ("editor_id", FieldType::Uuid),       // no `editor` collection
                        ("category_id", FieldType::String),   // not a uuid
                        ("owner", FieldType::Uuid),           // not `_id`
                    ],
                ),
            ],
        );
        let r = Relations::derive(&snap);
        let m2o = r.m2o_of("article");
        assert_eq!(m2o.len(), 1);
        assert_eq!((m2o[0].name.as_str(), m2o[0].fk.as_str()), ("author", "author_id"));
        let o2m = r.o2m_of("author");
        assert_eq!(o2m.len(), 1);
        assert_eq!(o2m[0].name, "article_by_author_id");
        assert!(r.o2m_of("article").is_empty() && r.m2o_of("author").is_empty());
    }

    #[test]
    fn a_real_field_wins_over_a_derived_one() {
        let snap = SchemaSnapshot::new(
            1,
            [
                coll("author", &[]),
                coll(
                    "article",
                    &[("author_id", FieldType::Uuid), ("author", FieldType::String)],
                ),
            ],
        );
        assert!(Relations::derive(&snap).m2o_of("article").is_empty());
    }

    #[test]
    fn self_reference_by_convention() {
        let snap = SchemaSnapshot::new(1, [coll("node", &[("node_id", FieldType::Uuid)])]);
        let r = Relations::derive(&snap);
        assert_eq!(r.m2o_of("node")[0].name, "node");
        assert_eq!(r.o2m_of("node")[0].name, "node_by_node_id");
    }
}
