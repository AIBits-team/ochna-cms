//! The content workflow of a collection (ADR-013).
//!
//! A collection with [`WorkflowMode::DraftPublish`](crate::WorkflowMode) has
//! four **managed fields** next to its own:
//!
//! | field | type | meaning |
//! | ----- | ---- | ------- |
//! | `status` | `string`, not null, default `draft` | `draft`, `published` or `archived` |
//! | `published_at` | `timestamp`, null | when the item last became published |
//! | `publish_at` | `timestamp`, null | scheduled publication (consumed when it happens) |
//! | `unpublish_at` | `timestamp`, null | scheduled unpublication (consumed when it happens) |
//!
//! They are ordinary fields of the registry and of the physical table, so
//! reading, filtering, sorting, `total_count`, GraphQL types, WSDL and OpenAPI
//! need no special case. What makes them special is that the enforcement
//! point refuses to let a client write them through `create` / `update`
//! (only the publish / unpublish / schedule operations, which need the
//! `publish` permission, change them) and that the schema service neither
//! lets them be altered or dropped one by one.

use ochna_core::{Error, Result, Value};

use crate::{
    field::{FieldDef, FieldType},
    model::{CollectionDef, WorkflowMode},
};

pub const STATUS: &str = "status";
pub const PUBLISHED_AT: &str = "published_at";
pub const PUBLISH_AT: &str = "publish_at";
pub const UNPUBLISH_AT: &str = "unpublish_at";

/// The names of the managed fields, in the order they are added.
pub const FIELDS: [&str; 4] = [STATUS, PUBLISHED_AT, PUBLISH_AT, UNPUBLISH_AT];

pub const DRAFT: &str = "draft";
pub const PUBLISHED: &str = "published";
pub const ARCHIVED: &str = "archived";

/// The values of `status`.
pub const STATUSES: [&str; 3] = [DRAFT, PUBLISHED, ARCHIVED];

/// Is `name` one of the managed workflow fields?
pub fn is_managed(name: &str) -> bool {
    FIELDS.contains(&name)
}

/// The managed fields as registry fields (ids are assigned by the service).
pub fn fields() -> Vec<FieldDef> {
    vec![
        FieldDef::new(STATUS, FieldType::String)
            .not_null()
            .with_default(Value::String(DRAFT.into()))
            .with_description("Workflow status: draft, published or archived. Changed only by publish, unpublish and the scheduler.")
            .with_agent_hint("Read-only. New items are drafts; only items with status 'published' are visible to the public."),
        FieldDef::new(PUBLISHED_AT, FieldType::Timestamp)
            .with_description("When the item last became published (null if it never was, or was published before the workflow was enabled)."),
        FieldDef::new(PUBLISH_AT, FieldType::Timestamp)
            .with_description("When the item is scheduled to be published; cleared once it happens."),
        FieldDef::new(UNPUBLISH_AT, FieldType::Timestamp)
            .with_description("When the item is scheduled to be unpublished; cleared once it happens."),
    ]
}

/// A workflow collection must carry exactly the managed fields with their
/// types; a collection without workflow must not use their names for
/// something else... except that it may (they are plain names then), which is
/// why enabling the workflow checks for a clash first (see the service).
pub fn validate(c: &CollectionDef) -> Result<()> {
    if c.workflow == WorkflowMode::None {
        return Ok(());
    }
    for want in fields() {
        match c.field(&want.name) {
            Some(f) if f.field_type == want.field_type => {}
            Some(f) => {
                return Err(Error::validation(format!(
                    "collection '{}' has a workflow, so field '{}' must be of type {} (it is {})",
                    c.name, f.name, want.field_type, f.field_type
                )));
            }
            None => {
                return Err(Error::validation(format!(
                    "collection '{}' has a workflow but no field '{}'",
                    c.name, want.name
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_fields_are_consistent() {
        let names: Vec<String> = fields().into_iter().map(|f| f.name).collect();
        assert_eq!(names, FIELDS);
        for f in fields() {
            f.validate().unwrap();
        }
        assert!(is_managed("status") && !is_managed("title"));
    }

    #[test]
    fn workflow_collections_need_their_fields() {
        let ok = CollectionDef::new("post", vec![FieldDef::new("title", FieldType::String)])
            .with_workflow();
        ok.validate().unwrap();
        assert_eq!(ok.fields.len(), 5);

        let mut missing = ok.clone();
        missing.fields.retain(|f| f.name != PUBLISH_AT);
        assert!(missing.validate().is_err());

        let mut wrong = ok.clone();
        wrong
            .fields
            .iter_mut()
            .find(|f| f.name == STATUS)
            .unwrap()
            .field_type = FieldType::Text;
        assert!(wrong.validate().is_err());

        // a clash with a user's own field of the same name fails as a duplicate
        let clash = CollectionDef::new("post", vec![FieldDef::new("status", FieldType::String)])
            .with_workflow();
        assert!(clash.validate().is_err());
    }
}
