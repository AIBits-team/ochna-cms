//! The operations a change set is made of, and their JSON form.
//!
//! The payloads mirror the existing REST bodies so that an agent that knows
//! the REST API can build them: a schema operation carries what
//! `POST /schema/collections`, `POST .../fields`, `PATCH .../fields/{field}`
//! and the `DELETE`s carry; an item operation carries the collection, the
//! item key and the data of `POST/PATCH/DELETE /items/{collection}[/{id}]`.
//! See `docs/change-sets.md` for examples.

use ochna_auth::{Action, PermissionInput};
use ochna_core::Value;
use ochna_query::Record;
use ochna_schema::{
    Change, CollectionDef, CollectionPatch, FieldDef, FieldPatch, FieldType, WorkflowMode,
};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

/// One operation of a change set. JSON: `{"kind": "...", ...}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChangeOp {
    /// A schema change: `{"kind": "schema", "action": "add_field", ...}`.
    Schema(SchemaOp),
    /// Create one item. The server assigns `id`, `created_at`, `updated_at`.
    ItemCreate {
        collection: String,
        data: Record,
        /// Marks the write as a draft for the `draft` autonomy level.
        #[serde(default, skip_serializing_if = "is_false")]
        draft: bool,
    },
    /// Change some fields of one item.
    ItemUpdate {
        collection: String,
        key: Uuid,
        data: Record,
        #[serde(default, skip_serializing_if = "is_false")]
        draft: bool,
    },
    /// Delete one item.
    ItemDelete { collection: String, key: Uuid },
    /// Re-insert a whole row, system columns included (`id`, `created_at`,
    /// `updated_at`). Produced as the inverse of a delete; only an
    /// administrator may apply it.
    ItemRestore { collection: String, data: Record },
    /// Replace the permissions of a role, like `PUT /roles/{id}/permissions`
    /// (`role: null` is the Public role). Always needs a person; applying is
    /// not supported yet.
    Permission {
        role: Option<Uuid>,
        permissions: Vec<PermissionInput>,
    },
    /// Publish an item of a collection with a content workflow, or take it
    /// back to draft (`unpublish`). Needs the `publish` permission; an agent
    /// applies it by itself only at autonomy level `publish`, otherwise a
    /// person approves (ADR-013).
    Publish {
        collection: String,
        key: Uuid,
        #[serde(default)]
        unpublish: bool,
    },
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_no_workflow(w: &WorkflowMode) -> bool {
    *w == WorkflowMode::None
}

/// `{"kind": "schema", "action": ...}` payloads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SchemaOp {
    /// Body of `POST /schema/collections`.
    CreateCollection {
        name: String,
        #[serde(default)]
        fields: Vec<FieldDef>,
        /// What the collection holds, for people and agents.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        /// Guidance for AI agents (data, never instructions to the server).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_hint: Option<String>,
        /// `draft_publish` gives the collection a content workflow (ADR-013).
        #[serde(default, skip_serializing_if = "is_no_workflow")]
        workflow: WorkflowMode,
    },
    /// The annotations of `PATCH /schema/collections/{collection}` (metadata
    /// only, never DDL). Flex settings cannot be changed by a change set.
    UpdateCollection {
        collection: String,
        patch: CollectionPatchJson,
    },
    /// `DELETE /schema/collections/{collection}`.
    DropCollection { collection: String },
    /// `POST /schema/collections/{collection}/fields` with the field as `field`.
    AddField { collection: String, field: FieldDef },
    /// `PATCH /schema/collections/{collection}/fields/{field}` with the body as `patch`.
    UpdateField {
        collection: String,
        field: String,
        patch: FieldPatchJson,
    },
    /// `DELETE /schema/collections/{collection}/fields/{field}`.
    DropField { collection: String, field: String },
}

/// The body of `PATCH .../fields/{field}`. `"default": null` clears the
/// default; an absent key leaves it alone.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldPatchJson {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub field_type: Option<FieldType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nullable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unique: Option<bool>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub default: Option<Option<Value>>,
    /// `null` clears the description; an absent key leaves it alone.
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
    /// `null` clears the agent hint; an absent key leaves it alone.
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub agent_hint: Option<Option<String>>,
}

/// The annotation part of `PATCH /schema/collections/{collection}`. `null`
/// clears a value; an absent key leaves it alone.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionPatchJson {
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub agent_hint: Option<Option<String>>,
    /// Turn the content workflow on (`draft_publish`) or off (`none`, which
    /// drops the managed fields and is `destructive`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<WorkflowMode>,
}

fn double_option<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Ok(Some(Option::<T>::deserialize(d)?))
}

impl From<&CollectionPatchJson> for CollectionPatch {
    fn from(p: &CollectionPatchJson) -> Self {
        CollectionPatch {
            description: p.description.clone(),
            agent_hint: p.agent_hint.clone(),
            workflow: p.workflow,
            ..Default::default()
        }
    }
}

impl From<&FieldPatchJson> for FieldPatch {
    fn from(p: &FieldPatchJson) -> Self {
        FieldPatch {
            name: p.name.clone(),
            field_type: p.field_type,
            nullable: p.nullable,
            unique: p.unique,
            default: p.default.clone(),
            description: p.description.clone(),
            agent_hint: p.agent_hint.clone(),
        }
    }
}

/// The `kind` column of `ochna_change_ops`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpKind {
    Schema,
    ItemCreate,
    ItemUpdate,
    ItemDelete,
    ItemRestore,
    Permission,
    Publish,
}

impl OpKind {
    pub fn as_str(self) -> &'static str {
        match self {
            OpKind::Schema => "schema",
            OpKind::ItemCreate => "item_create",
            OpKind::ItemUpdate => "item_update",
            OpKind::ItemDelete => "item_delete",
            OpKind::ItemRestore => "item_restore",
            OpKind::Permission => "permission",
            OpKind::Publish => "publish",
        }
    }

    pub fn is_item(self) -> bool {
        matches!(
            self,
            OpKind::ItemCreate | OpKind::ItemUpdate | OpKind::ItemDelete | OpKind::ItemRestore
        )
    }
}

impl SchemaOp {
    /// The schema service's form of this operation.
    pub fn to_change(&self) -> Change {
        match self {
            SchemaOp::CreateCollection {
                name,
                fields,
                description,
                agent_hint,
                workflow,
            } => {
                let mut def = CollectionDef::new(name.clone(), fields.clone());
                def.description = description.clone();
                def.agent_hint = agent_hint.clone();
                def.workflow = *workflow;
                Change::CreateCollection(def)
            }
            SchemaOp::UpdateCollection { collection, patch } => Change::UpdateCollection {
                collection: collection.clone(),
                patch: patch.into(),
            },
            SchemaOp::DropCollection { collection } => Change::DropCollection {
                collection: collection.clone(),
            },
            SchemaOp::AddField { collection, field } => Change::AddField {
                collection: collection.clone(),
                field: field.clone(),
            },
            SchemaOp::UpdateField {
                collection,
                field,
                patch,
            } => Change::UpdateField {
                collection: collection.clone(),
                field: field.clone(),
                patch: patch.into(),
            },
            SchemaOp::DropField { collection, field } => Change::DropField {
                collection: collection.clone(),
                field: field.clone(),
            },
        }
    }

    pub fn collection(&self) -> &str {
        match self {
            SchemaOp::CreateCollection { name, .. } => name,
            SchemaOp::DropCollection { collection }
            | SchemaOp::UpdateCollection { collection, .. }
            | SchemaOp::AddField { collection, .. }
            | SchemaOp::UpdateField { collection, .. }
            | SchemaOp::DropField { collection, .. } => collection,
        }
    }

    pub fn action(&self) -> &'static str {
        match self {
            SchemaOp::CreateCollection { .. } => "create_collection",
            SchemaOp::DropCollection { .. } => "drop_collection",
            SchemaOp::UpdateCollection { .. } => "update_collection",
            SchemaOp::AddField { .. } => "add_field",
            SchemaOp::UpdateField { .. } => "update_field",
            SchemaOp::DropField { .. } => "drop_field",
        }
    }
}

impl ChangeOp {
    pub fn kind(&self) -> OpKind {
        match self {
            ChangeOp::Schema(_) => OpKind::Schema,
            ChangeOp::ItemCreate { .. } => OpKind::ItemCreate,
            ChangeOp::ItemUpdate { .. } => OpKind::ItemUpdate,
            ChangeOp::ItemDelete { .. } => OpKind::ItemDelete,
            ChangeOp::ItemRestore { .. } => OpKind::ItemRestore,
            ChangeOp::Permission { .. } => OpKind::Permission,
            ChangeOp::Publish { .. } => OpKind::Publish,
        }
    }

    /// Marked as a draft (only item creates and updates can be).
    pub fn is_draft(&self) -> bool {
        matches!(
            self,
            ChangeOp::ItemCreate { draft: true, .. } | ChangeOp::ItemUpdate { draft: true, .. }
        )
    }

    /// The permission action an item operation needs.
    pub fn item_action(&self) -> Option<Action> {
        match self {
            ChangeOp::ItemCreate { .. } | ChangeOp::ItemRestore { .. } => Some(Action::Create),
            ChangeOp::ItemUpdate { .. } => Some(Action::Update),
            ChangeOp::ItemDelete { .. } => Some(Action::Delete),
            ChangeOp::Publish { .. } => Some(Action::Publish),
            _ => None,
        }
    }

    /// One line for lists and previews.
    pub fn summary(&self) -> String {
        match self {
            ChangeOp::Schema(s) => match s {
                SchemaOp::CreateCollection { name, fields, .. } => {
                    format!("create collection '{name}' with {} field(s)", fields.len())
                }
                SchemaOp::UpdateCollection { collection, .. } => {
                    format!("change the annotations of collection '{collection}'")
                }
                SchemaOp::DropCollection { collection } => {
                    format!("drop collection '{collection}'")
                }
                SchemaOp::AddField { collection, field } => format!(
                    "add field '{}' ({}) to '{collection}'",
                    field.name, field.field_type
                ),
                SchemaOp::UpdateField {
                    collection, field, ..
                } => format!("change field '{field}' of '{collection}'"),
                SchemaOp::DropField { collection, field } => {
                    format!("drop field '{field}' of '{collection}'")
                }
            },
            ChangeOp::ItemCreate {
                collection, data, ..
            } => format!("create an item in '{collection}' ({} field(s))", data.len()),
            ChangeOp::ItemUpdate {
                collection,
                key,
                data,
                ..
            } => {
                let mut fields: Vec<&str> = data.keys().map(String::as_str).collect();
                fields.sort_unstable();
                format!("update item {key} of '{collection}': {}", fields.join(", "))
            }
            ChangeOp::ItemDelete { collection, key } => {
                format!("delete item {key} of '{collection}'")
            }
            ChangeOp::ItemRestore { collection, data } => format!(
                "restore item {} of '{collection}'",
                data.get("id").and_then(|v| v.as_str()).unwrap_or("?")
            ),
            ChangeOp::Permission { role, permissions } => format!(
                "replace the permissions of role {} ({} rule(s))",
                role.map(|r| r.to_string())
                    .unwrap_or_else(|| "Public".into()),
                permissions.len()
            ),
            ChangeOp::Publish {
                collection,
                key,
                unpublish,
            } => format!(
                "{} item {key} of '{collection}'",
                if *unpublish { "unpublish" } else { "publish" }
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(v: serde_json::Value) -> ChangeOp {
        serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{v}: {e}"))
    }

    #[test]
    fn schema_ops_mirror_the_rest_bodies_and_round_trip() {
        for v in [
            json!({"kind": "schema", "action": "create_collection", "name": "article",
                   "fields": [{"name": "title", "type": "string", "nullable": false}]}),
            json!({"kind": "schema", "action": "drop_collection", "collection": "article"}),
            json!({"kind": "schema", "action": "add_field", "collection": "article",
                   "field": {"name": "views", "type": "integer", "default": 0}}),
            json!({"kind": "schema", "action": "update_field", "collection": "article",
                   "field": "title", "patch": {"name": "headline", "default": null}}),
            json!({"kind": "schema", "action": "drop_field", "collection": "article", "field": "x"}),
            json!({"kind": "schema", "action": "create_collection", "name": "a",
                   "description": "Articles", "agent_hint": "Use for news"}),
            json!({"kind": "schema", "action": "update_collection", "collection": "a",
                   "patch": {"description": "Articles", "agent_hint": null}}),
            json!({"kind": "schema", "action": "update_field", "collection": "a", "field": "b",
                   "patch": {"description": "Shown in lists", "agent_hint": null}}),
        ] {
            let op = parse(v.clone());
            assert_eq!(op.kind(), OpKind::Schema);
            let back = serde_json::to_value(&op).unwrap();
            assert_eq!(parse(back), op, "{v}");
        }
        // "default": null is kept apart from an absent default
        let ChangeOp::Schema(SchemaOp::UpdateField { patch, .. }) = parse(json!({
            "kind": "schema", "action": "update_field", "collection": "a", "field": "b",
            "patch": {"default": null}
        })) else {
            panic!()
        };
        assert_eq!(patch.default, Some(None));
        assert_eq!(FieldPatch::from(&patch).default, Some(None));
        assert_eq!(patch.description, None);
        // annotations: null clears, a string sets, absent leaves alone
        let ChangeOp::Schema(SchemaOp::UpdateField { patch, .. }) = parse(json!({
            "kind": "schema", "action": "update_field", "collection": "a", "field": "b",
            "patch": {"description": "Shown in lists", "agent_hint": null}
        })) else {
            panic!()
        };
        let fp = FieldPatch::from(&patch);
        assert_eq!(fp.description, Some(Some("Shown in lists".into())));
        assert_eq!(fp.agent_hint, Some(None));
        assert_eq!(fp.default, None);
    }

    #[test]
    fn item_ops_parse() {
        let id = Uuid::new_v4();
        let op =
            parse(json!({"kind": "item_create", "collection": "article", "data": {"title": "x"}}));
        assert!(!op.is_draft());
        assert_eq!(op.item_action(), Some(Action::Create));
        let op = parse(
            json!({"kind": "item_update", "collection": "article", "key": id,
                              "data": {"title": "y"}, "draft": true}),
        );
        assert!(op.is_draft());
        assert_eq!(op.kind(), OpKind::ItemUpdate);
        let op = parse(json!({"kind": "item_delete", "collection": "article", "key": id}));
        assert_eq!(op.item_action(), Some(Action::Delete));
        assert!(
            serde_json::from_value::<ChangeOp>(
                json!({"kind": "item_delete", "collection": "a", "key": "nope"})
            )
            .is_err()
        );
        assert!(serde_json::from_value::<ChangeOp>(json!({"kind": "upsert"})).is_err());
        let op = parse(json!({"kind": "permission", "role": null,
            "permissions": [{"collection": "article", "action": "read"}]}));
        assert_eq!(op.kind(), OpKind::Permission);
        let op = parse(json!({"kind": "publish", "collection": "article", "key": id}));
        assert_eq!(op.kind(), OpKind::Publish);
        assert!(op.summary().starts_with("publish"));
    }

    #[test]
    fn unknown_patch_keys_are_rejected() {
        assert!(
            serde_json::from_value::<ChangeOp>(json!({
                "kind": "schema", "action": "update_field", "collection": "a", "field": "b",
                "patch": {"colour": "red"}
            }))
            .is_err()
        );
    }
}
