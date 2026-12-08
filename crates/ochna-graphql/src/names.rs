//! Names of the generated GraphQL types and root fields.
//!
//! Collection names are `[a-z][a-z0-9_]*`, so deriving GraphQL names is a
//! matter of casing. The only hazard is a clash (two collections that map to
//! the same PascalCase name, a collection called `string_filter`, ...); every
//! generated name therefore goes through [`Unique`], which appends `_` until
//! the name is free. The result is deterministic for a given snapshot, so the
//! parity helper and the schema builder agree on it.

use std::collections::{BTreeMap, HashSet};

use ochna_schema::SchemaSnapshot;

/// Names that exist in every generated schema.
pub(crate) const FIXED_TYPES: [&str; 22] = [
    "Query",
    "Mutation",
    "ID",
    "String",
    "Int",
    "Float",
    "Boolean",
    "BigInt",
    "Decimal",
    "DateTime",
    "UUID",
    "JSON",
    "SortDirection",
    "ItemVersion",
    "StringFilter",
    "IntFilter",
    "BigIntFilter",
    "DecimalFilter",
    "DateTimeFilter",
    "BooleanFilter",
    "UUIDFilter",
    "JSONFilter",
];

/// A set of taken names; [`Unique::claim`] returns a free variant.
#[derive(Debug, Default)]
pub(crate) struct Unique(HashSet<String>);

impl Unique {
    pub(crate) fn with(names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Unique(names.into_iter().map(Into::into).collect())
    }

    pub(crate) fn claim(&mut self, wanted: impl Into<String>) -> String {
        let mut name = wanted.into();
        while !self.0.insert(name.clone()) {
            name.push('_');
        }
        name
    }
}

/// `blog_post` -> `BlogPost`.
pub(crate) fn pascal(name: &str) -> String {
    name.split('_')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut c = p.chars();
            c.next()
                .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                .unwrap_or_default()
        })
        .collect()
}

/// Every generated name of one collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionNames {
    pub collection: String,
    /// Output object type, `Article`.
    pub object: String,
    /// `ArticleFilter` input.
    pub filter: String,
    /// `ArticleCreateInput` input.
    pub create_input: String,
    /// `ArticleUpdateInput` input (a partial patch).
    pub update_input: String,
    /// `ArticlePage` output (`items` and `total_count`).
    pub page: String,
    /// `ArticleSort` input.
    pub sort: String,
    /// `ArticleSortField` enum.
    pub sort_field: String,
    /// Query: `article(id: ID!)`.
    pub get: String,
    /// Query: `article_list(filter, sort, limit, offset)`.
    pub list: String,
    pub create: String,
    pub create_many: String,
    pub update: String,
    pub update_many: String,
    pub delete: String,
    pub delete_many: String,
    /// Content workflow mutations; only collections with a workflow have them.
    pub workflow: Option<WorkflowNames>,
}

/// Root fields of the content workflow (ADR-013).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowNames {
    /// `publish_article(id)`.
    pub publish: String,
    /// `publish_article_many(keys | filter)`.
    pub publish_many: String,
    /// `unpublish_article(id, archive)`.
    pub unpublish: String,
    /// `unpublish_article_many(keys | filter, archive)`.
    pub unpublish_many: String,
    /// `schedule_article(id, publish_at, unpublish_at)`.
    pub schedule: String,
    /// Query `article_draft(id)`: what is pending on an item (ADR-017).
    pub draft: String,
    /// Mutation `discard_draft_article(id, expected_draft_version)`.
    pub discard: String,
    /// The `ArticleDraft` output type of `article_draft`.
    pub draft_type: String,
}

/// Names for the whole snapshot.
#[derive(Debug, Clone, Default)]
pub struct Names {
    pub collections: BTreeMap<String, CollectionNames>,
}

impl Names {
    pub fn for_snapshot(snapshot: &SchemaSnapshot) -> Names {
        let mut types = Unique::with(FIXED_TYPES);
        let mut roots = Unique::default();
        let mut collections = BTreeMap::new();
        for (name, def) in &snapshot.collections {
            let p = pascal(name);
            let object = types.claim(p.clone());
            let filter = types.claim(format!("{p}Filter"));
            let create_input = types.claim(format!("{p}CreateInput"));
            let update_input = types.claim(format!("{p}UpdateInput"));
            let page = types.claim(format!("{p}Page"));
            let sort = types.claim(format!("{p}Sort"));
            let sort_field = types.claim(format!("{p}SortField"));
            collections.insert(
                name.clone(),
                CollectionNames {
                    collection: name.clone(),
                    object,
                    filter,
                    create_input,
                    update_input,
                    page,
                    sort,
                    sort_field,
                    get: roots.claim(name.clone()),
                    list: roots.claim(format!("{name}_list")),
                    create: roots.claim(format!("create_{name}")),
                    create_many: roots.claim(format!("create_{name}_many")),
                    update: roots.claim(format!("update_{name}")),
                    update_many: roots.claim(format!("update_{name}_many")),
                    delete: roots.claim(format!("delete_{name}")),
                    delete_many: roots.claim(format!("delete_{name}_many")),
                    workflow: def.has_workflow().then(|| WorkflowNames {
                        publish: roots.claim(format!("publish_{name}")),
                        publish_many: roots.claim(format!("publish_{name}_many")),
                        unpublish: roots.claim(format!("unpublish_{name}")),
                        unpublish_many: roots.claim(format!("unpublish_{name}_many")),
                        schedule: roots.claim(format!("schedule_{name}")),
                        draft: roots.claim(format!("{name}_draft")),
                        discard: roots.claim(format!("discard_draft_{name}")),
                        draft_type: types.claim(format!("{p}Draft")),
                    }),
                },
            );
        }
        Names { collections }
    }

    pub fn get(&self, collection: &str) -> Option<&CollectionNames> {
        self.collections.get(collection)
    }
}

#[cfg(test)]
mod tests {
    use ochna_schema::{CollectionDef, FieldDef, FieldType};

    use super::*;

    fn snap(names: &[&str]) -> SchemaSnapshot {
        SchemaSnapshot::new(
            1,
            names
                .iter()
                .map(|n| CollectionDef::new(*n, vec![FieldDef::new("title", FieldType::String)])),
        )
    }

    #[test]
    fn pascal_case() {
        assert_eq!(pascal("article"), "Article");
        assert_eq!(pascal("blog_post"), "BlogPost");
        assert_eq!(pascal("a__b2"), "AB2");
    }

    #[test]
    fn names_of_a_collection() {
        let n = Names::for_snapshot(&snap(&["blog_post"]));
        let c = n.get("blog_post").unwrap();
        assert_eq!(c.object, "BlogPost");
        assert_eq!(c.filter, "BlogPostFilter");
        assert_eq!(c.list, "blog_post_list");
        assert_eq!(c.update_many, "update_blog_post_many");
    }

    #[test]
    fn clashes_are_resolved_deterministically() {
        // `string` would be `String`; `a_b` and `a__b` are both `AB`;
        // `a` + `a_list` clash on the root fields `a_list`.
        let n = Names::for_snapshot(&snap(&["string", "a_b", "a__b", "a", "a_list"]));
        let objects: Vec<_> = n.collections.values().map(|c| c.object.clone()).collect();
        let unique: HashSet<_> = objects.iter().collect();
        assert_eq!(unique.len(), objects.len(), "{objects:?}");
        assert_ne!(n.get("string").unwrap().object, "String");
        let roots: Vec<_> = n
            .collections
            .values()
            .flat_map(|c| {
                [
                    &c.get,
                    &c.list,
                    &c.create,
                    &c.create_many,
                    &c.update,
                    &c.update_many,
                    &c.delete,
                    &c.delete_many,
                ]
                .into_iter()
                .cloned()
            })
            .collect();
        let unique: HashSet<_> = roots.iter().collect();
        assert_eq!(unique.len(), roots.len());
        // stable across calls
        let again = Names::for_snapshot(&snap(&["string", "a_b", "a__b", "a", "a_list"]));
        assert_eq!(n.collections, again.collections);
    }
}
