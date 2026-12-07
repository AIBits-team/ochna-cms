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

use std::collections::{BTreeMap, HashSet};

use ochna_schema::{FieldType, SchemaSnapshot};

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
        // GraphQL field names already used on each type: real fields, the
        // system columns and relations derived so far. A relation whose name
        // is taken is skipped, so the generated schema is always valid.
        let mut used: BTreeMap<&str, HashSet<String>> = snapshot
            .collections
            .values()
            .map(|c| {
                let mut names: HashSet<String> = c.fields.iter().map(|f| f.name.clone()).collect();
                names.extend(
                    ochna_schema::ident::SYSTEM_COLUMNS
                        .iter()
                        .map(|s| s.to_string()),
                );
                (c.name.as_str(), names)
            })
            .collect();
        for source in snapshot.collections.values() {
            for f in &source.fields {
                if f.field_type != FieldType::Uuid {
                    continue;
                }
                let Some(target_name) = f.name.strip_suffix("_id").filter(|t| !t.is_empty()) else {
                    continue;
                };
                let Some(target) = snapshot.collection(target_name) else {
                    continue;
                };
                let reverse = format!("{}_by_{}", source.name, f.name);
                // A real field (or an earlier relation) of that name wins.
                if used[source.name.as_str()].contains(target_name)
                    || used[target.name.as_str()].contains(&reverse)
                {
                    continue;
                }
                used.get_mut(source.name.as_str())
                    .expect("source")
                    .insert(target_name.to_string());
                used.get_mut(target.name.as_str())
                    .expect("target")
                    .insert(reverse.clone());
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

#[cfg(test)]
mod tests {
    use ochna_schema::{CollectionDef, FieldDef};

    use super::*;

    fn coll(name: &str, fields: &[(&str, FieldType)]) -> CollectionDef {
        CollectionDef::new(
            name,
            fields.iter().map(|(n, t)| FieldDef::new(*n, *t)).collect(),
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
                        ("editor_id", FieldType::Uuid), // no `editor` collection
                        ("category_id", FieldType::String), // not a uuid
                        ("owner", FieldType::Uuid),     // not `_id`
                    ],
                ),
            ],
        );
        let r = Relations::derive(&snap);
        let m2o = r.m2o_of("article");
        assert_eq!(m2o.len(), 1);
        assert_eq!(
            (m2o[0].name.as_str(), m2o[0].fk.as_str()),
            ("author", "author_id")
        );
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
                    &[
                        ("author_id", FieldType::Uuid),
                        ("author", FieldType::String),
                    ],
                ),
            ],
        );
        assert!(Relations::derive(&snap).m2o_of("article").is_empty());
    }

    #[test]
    fn a_taken_name_skips_the_relation() {
        // `id` collides with the system column, and `author` (the m2o name)
        // with a collection called `post_by_author_id` having a field `author`... keep it simple:
        // a collection named like the derived reverse field's owner field.
        let snap = SchemaSnapshot::new(
            1,
            [
                coll("id", &[]),
                coll("thing", &[("id_id", FieldType::Uuid)]),
                coll("author", &[("post_by_author_id", FieldType::String)]),
                coll("post", &[("author_id", FieldType::Uuid)]),
            ],
        );
        let r = Relations::derive(&snap);
        assert!(r.m2o_of("thing").is_empty(), "`id` is a system column");
        assert!(r.o2m_of("author").is_empty(), "taken by a real field");
        assert!(r.m2o_of("post").is_empty());
    }

    #[test]
    fn self_reference_by_convention() {
        let snap = SchemaSnapshot::new(1, [coll("node", &[("node_id", FieldType::Uuid)])]);
        let r = Relations::derive(&snap);
        assert_eq!(r.m2o_of("node")[0].name, "node");
        assert_eq!(r.o2m_of("node")[0].name, "node_by_node_id");
    }
}
