//! Collection definitions and the immutable schema snapshot.

use std::{collections::BTreeMap, sync::Arc};

use arc_swap::ArcSwap;
use ochna_core::{Error, Result};
use serde::{Deserialize, Serialize, Serializer, ser::SerializeStruct};
use uuid::Uuid;

use crate::{field::FieldDef, ident};

/// Upper bound on fields per collection (Postgres allows 1600 columns; we stay
/// far below to keep rows and registry sane).
pub const MAX_FIELDS: usize = 256;

/// Upper bound a flex collection's `max_attributes` can be set to.
pub const FLEX_MAX_ATTRIBUTES_LIMIT: u32 = 1000;

/// Attributes a flex collection may have unless `max_attributes` says otherwise
/// (declared and inferred ones together; same as [`MAX_FIELDS`] for typed).
pub const DEFAULT_FLEX_MAX_ATTRIBUTES: u32 = 256;

/// How a collection stores its items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CollectionMode {
    /// One physical table `c_<name>` per collection (ADR-001).
    #[default]
    Typed,
    /// Schema-flexible: entity-attribute-value rows in the flex database
    /// (ADR-008). No DDL; fields are mirrored as flex attributes.
    Flex,
}

impl CollectionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            CollectionMode::Typed => "typed",
            CollectionMode::Flex => "flex",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "typed" => Ok(CollectionMode::Typed),
            "flex" => Ok(CollectionMode::Flex),
            other => Err(Error::validation(format!(
                "unknown collection mode '{other}' (expected 'typed' or 'flex')"
            ))),
        }
    }
}

impl std::fmt::Display for CollectionMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The content workflow of a collection (ADR-013). `None` keeps the collection
/// as it always was; `DraftPublish` gives its items a `status` (`draft`,
/// `published`, `archived`) and the publish / unpublish / schedule operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowMode {
    #[default]
    None,
    DraftPublish,
}

impl WorkflowMode {
    pub fn as_str(self) -> &'static str {
        match self {
            WorkflowMode::None => "none",
            WorkflowMode::DraftPublish => "draft_publish",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "none" => Ok(WorkflowMode::None),
            "draft_publish" => Ok(WorkflowMode::DraftPublish),
            other => Err(Error::validation(format!(
                "unknown workflow '{other}' (expected 'none' or 'draft_publish')"
            ))),
        }
    }
}

impl std::fmt::Display for WorkflowMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Settings that only exist on flex collections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlexSettings {
    /// A write that names an unknown attribute defines it from the value
    /// (otherwise unknown fields are rejected like in a typed collection).
    pub infer_attributes: bool,
    /// Most attributes (declared + inferred) the collection may have.
    pub max_attributes: u32,
}

impl Default for FlexSettings {
    fn default() -> Self {
        FlexSettings {
            infer_attributes: false,
            max_attributes: DEFAULT_FLEX_MAX_ATTRIBUTES,
        }
    }
}

/// A user-defined collection (data model).
///
/// Serialised as `{id, name, [description], [agent_hint], mode, fields}`; a
/// flex collection also carries `infer_attributes` and `max_attributes`. The
/// annotations appear only when set.
#[derive(Debug, Clone, PartialEq)]
pub struct CollectionDef {
    pub id: Uuid,
    pub name: String,
    /// What the collection holds, for people and agents (optional).
    pub description: Option<String>,
    /// Guidance written for AI agents (optional). Data, never instructions
    /// to the server.
    pub agent_hint: Option<String>,
    pub mode: CollectionMode,
    /// Only meaningful (and only serialised) when `mode` is `Flex`.
    pub flex: FlexSettings,
    /// The content workflow (ADR-013). With `DraftPublish` the collection's
    /// `fields` include the four server-managed workflow fields
    /// ([`crate::workflow::FIELDS`]); they are added and removed together with
    /// the setting, never by hand.
    pub workflow: WorkflowMode,
    pub fields: Vec<FieldDef>,
}

impl Serialize for CollectionDef {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let flex = self.mode == CollectionMode::Flex;
        let workflow = self.workflow != WorkflowMode::None;
        let len = if flex { 6 } else { 4 }
            + usize::from(self.description.is_some())
            + usize::from(self.agent_hint.is_some())
            + usize::from(workflow);
        let mut st = s.serialize_struct("CollectionDef", len)?;
        st.serialize_field("id", &self.id)?;
        st.serialize_field("name", &self.name)?;
        if let Some(d) = &self.description {
            st.serialize_field("description", d)?;
        }
        if let Some(h) = &self.agent_hint {
            st.serialize_field("agent_hint", h)?;
        }
        st.serialize_field("mode", &self.mode)?;
        if flex {
            st.serialize_field("infer_attributes", &self.flex.infer_attributes)?;
            st.serialize_field("max_attributes", &self.flex.max_attributes)?;
        }
        if workflow {
            st.serialize_field("workflow", &self.workflow)?;
        }
        st.serialize_field("fields", &self.fields)?;
        st.end()
    }
}

impl CollectionDef {
    pub fn new(name: impl Into<String>, fields: Vec<FieldDef>) -> Self {
        CollectionDef {
            id: Uuid::nil(),
            name: name.into(),
            description: None,
            agent_hint: None,
            mode: CollectionMode::Typed,
            flex: FlexSettings::default(),
            workflow: WorkflowMode::None,
            fields,
        }
    }

    /// Opt the collection into `draft_publish`, adding the workflow fields
    /// (the fields must not exist yet; [`validate`](Self::validate) checks).
    pub fn with_workflow(mut self) -> Self {
        self.workflow = WorkflowMode::DraftPublish;
        self.fields.extend(crate::workflow::fields());
        self
    }

    /// The collection has a draft / publish workflow.
    pub fn has_workflow(&self) -> bool {
        self.workflow == WorkflowMode::DraftPublish
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn with_agent_hint(mut self, hint: impl Into<String>) -> Self {
        self.agent_hint = Some(hint.into());
        self
    }

    /// Trim every annotation of the collection and its fields; empty ones
    /// become `None`.
    pub fn normalize_annotations(&mut self) {
        crate::annotation::normalize(&mut self.description);
        crate::annotation::normalize(&mut self.agent_hint);
        for f in &mut self.fields {
            f.normalize_annotations();
        }
    }

    /// A flex collection (no table; stored in the EAV engine, ADR-008).
    pub fn new_flex(name: impl Into<String>, fields: Vec<FieldDef>, flex: FlexSettings) -> Self {
        CollectionDef {
            mode: CollectionMode::Flex,
            flex,
            ..CollectionDef::new(name, fields)
        }
    }

    pub fn is_flex(&self) -> bool {
        self.mode == CollectionMode::Flex
    }

    /// Most fields (attributes) this collection may have.
    pub fn max_fields(&self) -> usize {
        match self.mode {
            CollectionMode::Typed => MAX_FIELDS,
            CollectionMode::Flex => self.flex.max_attributes as usize,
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
        let what = format!("collection '{}'", self.name);
        crate::annotation::validate(&what, "description", self.description.as_deref())?;
        crate::annotation::validate(&what, "agent_hint", self.agent_hint.as_deref())?;
        if self.mode == CollectionMode::Flex {
            if self.flex.max_attributes == 0 || self.flex.max_attributes > FLEX_MAX_ATTRIBUTES_LIMIT
            {
                return Err(Error::validation(format!(
                    "max_attributes must be between 1 and {FLEX_MAX_ATTRIBUTES_LIMIT}"
                )));
            }
            if let Some(f) = self.fields.iter().find(|f| f.unique) {
                return Err(Error::validation(format!(
                    "field '{}': flex collections do not support unique fields",
                    f.name
                )));
            }
        }
        if self.fields.len() > self.max_fields() {
            return Err(Error::validation(match self.mode {
                CollectionMode::Typed => {
                    format!("a collection can have at most {MAX_FIELDS} fields")
                }
                CollectionMode::Flex => format!(
                    "a flex collection with max_attributes {} cannot declare {} fields",
                    self.flex.max_attributes,
                    self.fields.len()
                ),
            }));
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
        crate::workflow::validate(self)?;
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
    fn annotations_serialise_only_when_set() {
        let mut c = CollectionDef::new(
            "post",
            vec![
                FieldDef::new("title", FieldType::String).with_agent_hint("short"),
                FieldDef::new("body", FieldType::Text),
            ],
        )
        .with_description("Posts");
        c.assign_ids();
        let v = serde_json::to_value(SchemaSnapshot::new(1, [c])).unwrap();
        let post = &v["collections"][0];
        assert_eq!(post["description"], "Posts");
        assert!(post.get("agent_hint").is_none());
        assert_eq!(post["fields"][0]["agent_hint"], "short");
        assert!(post["fields"][1].get("description").is_none());
        // and the field form round-trips
        let f: FieldDef = serde_json::from_value(post["fields"][0].clone()).unwrap();
        assert_eq!(f.agent_hint.as_deref(), Some("short"));
    }

    #[test]
    fn normalize_and_validate_annotations() {
        let mut c = CollectionDef::new(
            "post",
            vec![FieldDef::new("title", FieldType::String).with_description("  ")],
        )
        .with_agent_hint("  keep  ");
        c.normalize_annotations();
        assert_eq!(c.agent_hint.as_deref(), Some("keep"));
        assert_eq!(c.fields[0].description, None);
        c.description = Some("x".repeat(crate::annotation::MAX_DESCRIPTION_CHARS + 1));
        assert!(c.validate().is_err());
    }

    #[test]
    fn flex_definitions_are_validated_and_serialised_with_their_settings() {
        let mut f = CollectionDef::new_flex(
            "note",
            vec![FieldDef::new("title", FieldType::String)],
            FlexSettings::default(),
        );
        f.validate().unwrap();
        assert!(f.is_flex() && !f.flex.infer_attributes);
        assert_eq!(f.flex.max_attributes, DEFAULT_FLEX_MAX_ATTRIBUTES);
        f.assign_ids();
        let v = serde_json::to_value(&f).unwrap();
        assert_eq!(v["mode"], "flex");
        assert_eq!(v["infer_attributes"], false);
        assert_eq!(v["max_attributes"], 256);
        // typed collections say their mode and nothing about flex
        let t = serde_json::to_value(CollectionDef::new("post", vec![])).unwrap();
        assert_eq!(t["mode"], "typed");
        assert!(t.get("infer_attributes").is_none() && t.get("max_attributes").is_none());

        // the cap: bounds, and the declared fields must fit
        for bad in [0, FLEX_MAX_ATTRIBUTES_LIMIT + 1] {
            f.flex.max_attributes = bad;
            assert!(f.validate().is_err(), "{bad}");
        }
        f.flex.max_attributes = 1;
        f.fields.push(FieldDef::new("body", FieldType::Text));
        assert!(f.validate().is_err(), "two fields over a cap of one");
        f.flex.max_attributes = 2;
        f.validate().unwrap();
        // typed collections keep the typed limit regardless of the flex settings
        assert_eq!(CollectionDef::new("p", vec![]).max_fields(), MAX_FIELDS);
        // unique needs an index: not on flex
        f.fields[0].unique = true;
        assert!(f.validate().is_err());
    }

    #[test]
    fn modes_parse_and_print() {
        assert_eq!(CollectionMode::parse("flex").unwrap(), CollectionMode::Flex);
        assert_eq!(CollectionMode::parse("typed").unwrap().to_string(), "typed");
        assert!(CollectionMode::parse("hybrid").is_err());
        assert_eq!(CollectionMode::default(), CollectionMode::Typed);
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
