//! Collection definitions and the immutable schema snapshot.

use std::{collections::BTreeMap, sync::Arc};

use arc_swap::ArcSwap;
use ochna_core::{Error, Result};
use serde::{Serialize, Serializer, ser::SerializeStruct};
use uuid::Uuid;

use crate::{field::FieldDef, ident};

/// Upper bound on fields per collection (Postgres allows 1600 columns; we stay
/// far below to keep rows and registry sane).
pub const MAX_FIELDS: usize = 256;

/// A user-defined collection (data model).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CollectionDef {
    pub id: Uuid,
    pub name: String,
    pub fields: Vec<FieldDef>,
}

impl CollectionDef {
    pub fn new(name: impl Into<String>, fields: Vec<FieldDef>) -> Self {
        CollectionDef {
            id: Uuid::nil(),
            name: name.into(),
            fields,
        }
    }

    /// Physical table name (`c_<name>`).
    pub fn table_name(&self) -> String {
        ident::table_name(&self.name)
    }

    pub fn field(&self, name: &str) -> Option<&FieldDef> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// Validate the whole definition: names, defaults, duplicates.
    pub fn validate(&self) -> Result<()> {
        ident::validate_collection_name(&self.name)?;
        if self.fields.len() > MAX_FIELDS {
            return Err(Error::validation(format!(
                "a collection can have at most {MAX_FIELDS} fields"
            )));
        }
        let mut seen = std::collections::HashSet::new();
        for f in &self.fields {
            f.validate()?;
            if !seen.insert(f.name.as_str()) {
                return Err(Error::validation(format!(
                    "duplicate field name '{}'",
                    f.name
                )));
            }
        }
        Ok(())
    }

    /// Give every identity-less collection/field a fresh stable id.
    pub fn assign_ids(&mut self) {
        if self.id.is_nil() {
            self.id = Uuid::new_v4();
        }
        for f in &mut self.fields {
            if f.id.is_nil() {
                f.id = Uuid::new_v4();
            }
        }
    }
}

/// An immutable, versioned view of the whole schema. Readers get an
/// `Arc<SchemaSnapshot>` and are never blocked by (or see a half-applied)
/// schema change: a new snapshot is built off to the side and swapped in
/// atomically.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SchemaSnapshot {
    pub version: i64,
    pub collections: BTreeMap<String, CollectionDef>,
}

impl SchemaSnapshot {
    pub fn new(version: i64, collections: impl IntoIterator<Item = CollectionDef>) -> Self {
        SchemaSnapshot {
            version,
            collections: collections
                .into_iter()
                .map(|c| (c.name.clone(), c))
                .collect(),
        }
    }

    pub fn collection(&self, name: &str) -> Option<&CollectionDef> {
        self.collections.get(name)
    }
}

// Serialised with collections as a name-sorted array (the public contract).
impl Serialize for SchemaSnapshot {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut st = s.serialize_struct("SchemaSnapshot", 2)?;
        st.serialize_field("version", &self.version)?;
        let list: Vec<&CollectionDef> = self.collections.values().collect();
        st.serialize_field("collections", &list)?;
        st.end()
    }
}

/// Lock-free shared handle to the current snapshot of this node.
#[derive(Clone)]
pub struct SchemaHandle(Arc<ArcSwap<SchemaSnapshot>>);

impl SchemaHandle {
    pub fn new(initial: SchemaSnapshot) -> Self {
        SchemaHandle(Arc::new(ArcSwap::from_pointee(initial)))
    }

    /// Current snapshot (cheap: an atomic pointer load + refcount bump).
    pub fn load(&self) -> Arc<SchemaSnapshot> {
        self.0.load_full()
    }

    pub fn version(&self) -> i64 {
        self.0.load().version
    }

    /// Install `next` only if it is newer than what is currently live, so a
    /// slow background reload can never move the node backwards. Returns true
    /// if the snapshot was replaced.
    pub fn swap_if_newer(&self, next: SchemaSnapshot) -> bool {
        let next = Arc::new(next);
        let mut replaced = false;
        self.0.rcu(|cur| {
            if next.version > cur.version {
                replaced = true;
                Arc::clone(&next)
            } else {
                replaced = false;
                Arc::clone(cur)
            }
        });
        replaced
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::FieldType;

    #[test]
    fn validate_catches_duplicates_and_bad_names() {
        let ok = CollectionDef::new(
            "post",
            vec![
                FieldDef::new("title", FieldType::String),
                FieldDef::new("body", FieldType::Text),
            ],
        );
        ok.validate().unwrap();

        let dup = CollectionDef::new(
            "post",
            vec![
                FieldDef::new("a", FieldType::String),
                FieldDef::new("a", FieldType::Text),
            ],
        );
        assert!(dup.validate().is_err());
        assert!(CollectionDef::new("Post", vec![]).validate().is_err());
        assert!(
            CollectionDef::new("post", vec![FieldDef::new("drop table", FieldType::Text)])
                .validate()
                .is_err()
        );
    }

    #[test]
    fn snapshot_serialises_collections_as_array() {
        let mut c = CollectionDef::new("post", vec![FieldDef::new("title", FieldType::String)]);
        c.assign_ids();
        let snap = SchemaSnapshot::new(3, [c]);
        let v = serde_json::to_value(&snap).unwrap();
        assert_eq!(v["version"], 3);
        assert_eq!(v["collections"][0]["name"], "post");
        assert_eq!(v["collections"][0]["fields"][0]["type"], "string");
        assert_eq!(v["collections"][0]["fields"][0]["nullable"], true);
        assert!(v["collections"][0]["fields"][0]["default"].is_null());
    }

    #[test]
    fn swap_only_moves_forward() {
        let h = SchemaHandle::new(SchemaSnapshot::new(5, []));
        assert!(!h.swap_if_newer(SchemaSnapshot::new(4, [])));
        assert!(!h.swap_if_newer(SchemaSnapshot::new(5, [])));
        assert!(h.swap_if_newer(SchemaSnapshot::new(6, [])));
        assert_eq!(h.version(), 6);
    }

    #[test]
    fn old_snapshot_stays_valid_after_swap() {
        let h = SchemaHandle::new(SchemaSnapshot::new(1, []));
        let held = h.load();
        h.swap_if_newer(SchemaSnapshot::new(2, []));
        assert_eq!(held.version, 1);
        assert_eq!(h.load().version, 2);
    }
}
