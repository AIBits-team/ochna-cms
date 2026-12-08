//! Migration planner: diffs an old collection definition against a new one
//! and produces typed [`Operation`]s, each classified by how dangerous it is.
//!
//! The planner is pure (no I/O). It cannot know whether a table is populated,
//! so classification is deliberately conservative: anything that *may* rewrite
//! the table or fail on existing data is `Rewrite`.

use std::collections::HashSet;

use ochna_core::{Error, Result, Value};
use serde::{Deserialize, Serialize};

use crate::{
    ddl,
    field::{FieldDef, FieldType},
    model::{CollectionDef, CollectionMode},
    workflow,
};

/// How disruptive a migration step is. Ordered: `Instant < Rewrite < Destructive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OpClass {
    /// Metadata-only on PostgreSQL 11+: create table, add nullable column,
    /// add column with constant default, rename. Executed without confirmation.
    Instant,
    /// May rewrite or fully scan the table, take long locks, or fail on
    /// existing data: type change, set NOT NULL, index on existing data.
    Rewrite,
    /// Loses data: drop column / drop table.
    Destructive,
}

impl OpClass {
    pub fn as_str(self) -> &'static str {
        match self {
            OpClass::Instant => "instant",
            OpClass::Rewrite => "rewrite",
            OpClass::Destructive => "destructive",
        }
    }
}

/// A single schema operation on one physical table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Operation {
    CreateTable {
        table: String,
        columns: Vec<FieldDef>,
    },
    AddColumn {
        table: String,
        field: FieldDef,
    },
    RenameColumn {
        table: String,
        from: String,
        to: String,
        /// The column has a unique index whose name is derived from the column
        /// name and must be renamed with it.
        unique: bool,
    },
    AlterColumnType {
        table: String,
        column: String,
        from: FieldType,
        to: FieldType,
        /// The old column had a default (dropped before the type change,
        /// because it may not be castable).
        had_default: bool,
        /// Default to install after the type change.
        new_default: Option<Value>,
    },
    SetNotNull {
        table: String,
        column: String,
    },
    DropNotNull {
        table: String,
        column: String,
    },
    SetDefault {
        table: String,
        column: String,
        field_type: FieldType,
        /// `None` drops the default.
        default: Option<Value>,
    },
    AddIndex {
        table: String,
        column: String,
        unique: bool,
    },
    DropIndex {
        table: String,
        column: String,
        unique: bool,
    },
    DropColumn {
        table: String,
        column: String,
    },
    DropTable {
        table: String,
    },
    /// Change the `description` / `agent_hint` of the collection (`field`
    /// absent) or of one field. Registry metadata only: compiles to no SQL.
    SetAnnotations {
        table: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        field: Option<String>,
        description: Option<String>,
        agent_hint: Option<String>,
    },
    /// Change the settings of a flex collection (registry only, never DDL).
    SetFlexOptions {
        collection: String,
        infer_attributes: bool,
        max_attributes: u32,
    },
    /// Move a flex collection into a typed table (ADR-018). Always followed by
    /// the typed operations that create the table and its indexes; the copy of
    /// the items runs after them, inside the same registry transaction, by the
    /// flex hook. The removal of the flex data happens after the commit.
    PromoteCollection {
        collection: String,
    },
}

impl Operation {
    pub fn kind(&self) -> &'static str {
        match self {
            Operation::CreateTable { .. } => "create_table",
            Operation::AddColumn { .. } => "add_column",
            Operation::RenameColumn { .. } => "rename_column",
            Operation::AlterColumnType { .. } => "alter_column_type",
            Operation::SetNotNull { .. } => "set_not_null",
            Operation::DropNotNull { .. } => "drop_not_null",
            Operation::SetDefault { .. } => "set_default",
            Operation::AddIndex { .. } => "add_index",
            Operation::DropIndex { .. } => "drop_index",
            Operation::DropColumn { .. } => "drop_column",
            Operation::DropTable { .. } => "drop_table",
            Operation::SetAnnotations { .. } => "set_annotations",
            Operation::SetFlexOptions { .. } => "set_flex_options",
            Operation::PromoteCollection { .. } => "promote_collection",
        }
    }

    /// Human readable one-liner for UIs and logs.
    pub fn description(&self) -> String {
        match self {
            Operation::CreateTable { table, columns } => {
                format!("create table {table} with {} field(s)", columns.len())
            }
            Operation::AddColumn { table, field } => {
                format!("add column {}.{} ({})", table, field.name, field.field_type)
            }
            Operation::RenameColumn {
                table, from, to, ..
            } => {
                format!("rename column {table}.{from} to {to}")
            }
            Operation::AlterColumnType {
                table,
                column,
                from,
                to,
                ..
            } => {
                format!("change type of {table}.{column} from {from} to {to}")
            }
            Operation::SetNotNull { table, column } => format!("set {table}.{column} NOT NULL"),
            Operation::DropNotNull { table, column } => format!("allow NULL in {table}.{column}"),
            Operation::SetDefault {
                table,
                column,
                default,
                ..
            } => match default {
                Some(_) => format!("set default of {table}.{column}"),
                None => format!("drop default of {table}.{column}"),
            },
            Operation::AddIndex {
                table,
                column,
                unique,
            } => format!(
                "add {}index on {table}.{column}",
                if *unique { "unique " } else { "" }
            ),
            Operation::DropIndex {
                table,
                column,
                unique,
            } => format!(
                "drop {}index on {table}.{column}",
                if *unique { "unique " } else { "" }
            ),
            Operation::DropColumn { table, column } => format!("drop column {table}.{column}"),
            Operation::DropTable { table } => format!("drop table {table}"),
            Operation::SetAnnotations {
                table,
                field: Some(f),
                ..
            } => format!("update annotations of {table}.{f} (metadata only)"),
            Operation::SetAnnotations { table, .. } => {
                format!("update annotations of {table} (metadata only)")
            }
            Operation::SetFlexOptions {
                collection,
                infer_attributes,
                max_attributes,
            } => format!(
                "set flex options of {collection}: infer_attributes={infer_attributes}, \
                 max_attributes={max_attributes}"
            ),
            Operation::PromoteCollection { collection } => format!(
                "promote flex collection {collection} to typed: create table c_{collection}, copy \
                 every item with its id and timestamps in the same transaction, then remove the \
                 flex data after the commit"
            ),
        }
    }
}

/// An operation together with its classification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedOp {
    #[serde(flatten)]
    pub operation: Operation,
    pub class: OpClass,
    /// The operation changes a flex collection: it only edits the registry and
    /// the flex attributes, there is no SQL for it in the main database.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub flex: bool,
}

/// An ordered list of operations produced by one diff.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub operations: Vec<PlannedOp>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.operations.is_empty()
    }

    /// The most dangerous class in the plan (`Instant` for an empty plan).
    pub fn class(&self) -> OpClass {
        self.operations
            .iter()
            .map(|o| o.class)
            .max()
            .unwrap_or(OpClass::Instant)
    }

    /// Instant plans run without confirmation; anything else needs `confirm`.
    pub fn requires_confirmation(&self) -> bool {
        self.class() > OpClass::Instant
    }

    /// Compile to SQL, one [`CompiledOp`] per operation.
    pub fn compile(&self) -> Result<Vec<CompiledOp>> {
        self.operations
            .iter()
            .map(|p| {
                let (description, sql) =
                    if p.flex && !matches!(p.operation, Operation::PromoteCollection { .. }) {
                        (
                            format!("flex, no DDL: {}", p.operation.description()),
                            Vec::new(),
                        )
                    } else {
                        (p.operation.description(), ddl::compile(&p.operation)?)
                    };
                Ok(CompiledOp {
                    kind: p.operation.kind().to_string(),
                    class: p.class,
                    description,
                    sql,
                })
            })
            .collect()
    }

    pub fn push(&mut self, operation: Operation, class: OpClass) {
        self.operations.push(PlannedOp {
            operation,
            class,
            flex: false,
        });
    }

    /// Mark every operation as flex (registry only, no DDL).
    fn into_flex(mut self) -> Plan {
        for op in &mut self.operations {
            op.flex = true;
        }
        self
    }
}

/// An operation rendered to SQL: the unit that is journaled and shown in
/// dry-run responses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledOp {
    pub kind: String,
    pub class: OpClass,
    pub description: String,
    pub sql: Vec<String>,
}

/// Diff `old` against `new` (either may be absent: creation / removal).
///
/// Fields are matched by their stable `id`; a field without an id (nil) is
/// matched by name. A matched field whose name differs is a rename, not a
/// drop + add — that is what keeps the data.
pub fn diff(old: Option<&CollectionDef>, new: Option<&CollectionDef>) -> Result<Plan> {
    if let (Some(o), Some(n)) = (old, new)
        && o.mode != n.mode
    {
        return promotion_plan(o, n);
    }
    let flex = new.or(old).is_some_and(CollectionDef::is_flex);
    let mut plan = diff_typed(old, new)?;
    if flex {
        plan = plan.into_flex();
        if let (Some(o), Some(n)) = (old, new)
            && o.flex != n.flex
        {
            plan.operations.push(PlannedOp {
                operation: Operation::SetFlexOptions {
                    collection: n.name.clone(),
                    infer_attributes: n.flex.infer_attributes,
                    max_attributes: n.flex.max_attributes,
                },
                class: OpClass::Instant,
                flex: true,
            });
        }
    }
    Ok(plan)
}

/// Flex to typed: the table is created like a new collection's, and the items
/// are copied by the flex hook. Everything else (the other direction, or a
/// promotion combined with other changes) is refused.
fn promotion_plan(old: &CollectionDef, new: &CollectionDef) -> Result<Plan> {
    if old.mode != CollectionMode::Flex || new.mode != CollectionMode::Typed {
        return Err(Error::validation(format!(
            "cannot change the mode of '{}' from {} to {}: only a flex collection can be promoted to typed",
            old.name, old.mode, new.mode
        )));
    }
    if old.name != new.name || old.fields != new.fields || old.workflow != new.workflow {
        return Err(Error::validation(
            "promoting a collection to typed cannot be combined with other changes",
        ));
    }
    let mut plan = Plan::default();
    plan.operations.push(PlannedOp {
        operation: Operation::PromoteCollection {
            collection: new.name.clone(),
        },
        class: OpClass::Rewrite,
        flex: true,
    });
    plan.operations
        .extend(diff_typed(None, Some(new))?.operations);
    Ok(plan)
}

fn diff_typed(old: Option<&CollectionDef>, new: Option<&CollectionDef>) -> Result<Plan> {
    let mut plan = Plan::default();
    match (old, new) {
        (None, None) => {}
        (None, Some(new)) => {
            let table = new.table_name();
            plan.push(
                Operation::CreateTable {
                    table: table.clone(),
                    columns: new.fields.clone(),
                },
                OpClass::Instant,
            );
            // The table is brand new and empty: building the indexes is instant.
            for f in new.fields.iter().filter(|f| f.unique) {
                plan.push(
                    Operation::AddIndex {
                        table: table.clone(),
                        column: f.name.clone(),
                        unique: true,
                    },
                    OpClass::Instant,
                );
            }
            if new.has_workflow() {
                plan.push(status_index(&table), OpClass::Instant);
            }
        }
        (Some(old), None) => plan.push(
            Operation::DropTable {
                table: old.table_name(),
            },
            OpClass::Destructive,
        ),
        (Some(old), Some(new)) => {
            if old.name != new.name {
                return Err(Error::validation(
                    "renaming a collection is not supported yet",
                ));
            }
            diff_fields(&mut plan, old, new)?;
            if !old.has_workflow() && new.has_workflow() {
                enable_workflow(&mut plan, &new.table_name());
            }
            if old.description != new.description || old.agent_hint != new.agent_hint {
                plan.push(
                    Operation::SetAnnotations {
                        table: new.table_name(),
                        field: None,
                        description: new.description.clone(),
                        agent_hint: new.agent_hint.clone(),
                    },
                    OpClass::Instant,
                );
            }
        }
    }
    Ok(plan)
}

/// The index that serves "only published items" reads.
fn status_index(table: &str) -> Operation {
    Operation::AddIndex {
        table: table.to_string(),
        column: workflow::STATUS.to_string(),
        unique: false,
    }
}

/// Turning the workflow on for an existing collection: the items that are
/// already there stay visible, so the `status` column is added with the
/// default `published` and only afterwards switched to the default `draft`
/// that new items get. Every step is metadata-only (a constant default is not
/// a table rewrite on PostgreSQL 11+); the index on an existing table is a
/// `rewrite` step because it scans the rows.
fn enable_workflow(plan: &mut Plan, table: &str) {
    for op in &mut plan.operations {
        if let Operation::AddColumn { field, .. } = &mut op.operation
            && field.name == workflow::STATUS
        {
            field.default = Some(Value::String(workflow::PUBLISHED.into()));
        }
    }
    plan.push(
        Operation::SetDefault {
            table: table.to_string(),
            column: workflow::STATUS.to_string(),
            field_type: FieldType::String,
            default: Some(Value::String(workflow::DRAFT.into())),
        },
        OpClass::Instant,
    );
    plan.push(status_index(table), OpClass::Rewrite);
}

fn diff_fields(plan: &mut Plan, old: &CollectionDef, new: &CollectionDef) -> Result<()> {
    let table = new.table_name();

    // Match new fields to old ones.
    let mut matched: Vec<(&FieldDef, &FieldDef)> = Vec::new(); // (old, new)
    let mut added: Vec<&FieldDef> = Vec::new();
    for nf in &new.fields {
        let found = old.fields.iter().find(|of| {
            if nf.id.is_nil() {
                of.name == nf.name
            } else {
                of.id == nf.id
            }
        });
        match found {
            Some(of) => matched.push((of, nf)),
            None => added.push(nf),
        }
    }
    let matched_old: HashSet<&str> = matched.iter().map(|(o, _)| o.name.as_str()).collect();

    // 1. Drops first, so a dropped name can be re-used in the same change.
    for of in old
        .fields
        .iter()
        .filter(|o| !matched_old.contains(o.name.as_str()))
    {
        plan.push(
            Operation::DropColumn {
                table: table.clone(),
                column: of.name.clone(),
            },
            OpClass::Destructive,
        );
    }

    // 2. Renames. Sequential renames cannot express swaps or chains, so a
    //    rename onto the (old) name of another kept field is rejected.
    for (of, nf) in &matched {
        if of.name != nf.name {
            if matched_old.contains(nf.name.as_str()) {
                return Err(Error::conflict(format!(
                    "cannot rename '{}' to '{}': another field currently has that name",
                    of.name, nf.name
                )));
            }
            plan.push(
                Operation::RenameColumn {
                    table: table.clone(),
                    from: of.name.clone(),
                    to: nf.name.clone(),
                    unique: of.unique,
                },
                OpClass::Instant,
            );
        }
    }

    // 3. In-place changes, using the (possibly renamed) new column name.
    for (of, nf) in &matched {
        let col = nf.name.clone();
        let type_changed = of.field_type != nf.field_type;
        if type_changed {
            // Fail early if no sane conversion exists.
            ddl::using_expr(of.field_type, nf.field_type, &col)?;
            plan.push(
                Operation::AlterColumnType {
                    table: table.clone(),
                    column: col.clone(),
                    from: of.field_type,
                    to: nf.field_type,
                    had_default: of.default.is_some(),
                    new_default: nf.default.clone(),
                },
                OpClass::Rewrite,
            );
        }
        if of.nullable && !nf.nullable {
            plan.push(
                Operation::SetNotNull {
                    table: table.clone(),
                    column: col.clone(),
                },
                OpClass::Rewrite, // full scan to verify, fails if NULLs exist
            );
        } else if !of.nullable && nf.nullable {
            plan.push(
                Operation::DropNotNull {
                    table: table.clone(),
                    column: col.clone(),
                },
                OpClass::Instant,
            );
        }
        // A type change already re-installs the default.
        if !type_changed && of.default != nf.default {
            plan.push(
                Operation::SetDefault {
                    table: table.clone(),
                    column: col.clone(),
                    field_type: nf.field_type,
                    default: nf.default.clone(),
                },
                OpClass::Instant,
            );
        }
        if !of.unique && nf.unique {
            plan.push(
                Operation::AddIndex {
                    table: table.clone(),
                    column: col.clone(),
                    unique: true,
                },
                OpClass::Rewrite, // scans existing rows, fails on duplicates
            );
        } else if of.unique && !nf.unique {
            plan.push(
                Operation::DropIndex {
                    table: table.clone(),
                    column: col.clone(),
                    unique: true,
                },
                OpClass::Instant,
            );
        }
        if of.description != nf.description || of.agent_hint != nf.agent_hint {
            plan.push(
                Operation::SetAnnotations {
                    table: table.clone(),
                    field: Some(col.clone()),
                    description: nf.description.clone(),
                    agent_hint: nf.agent_hint.clone(),
                },
                OpClass::Instant,
            );
        }
    }

    // 4. New columns.
    for f in added {
        // A NOT NULL column without default cannot be added to a populated
        // table; whether it is populated is unknown here, so be conservative.
        let class = if !f.nullable && f.default.is_none() {
            OpClass::Rewrite
        } else {
            OpClass::Instant
        };
        plan.push(
            Operation::AddColumn {
                table: table.clone(),
                field: f.clone(),
            },
            class,
        );
        if f.unique {
            // All-NULL new column: the index cannot see duplicates. With a
            // constant default every existing row would collide.
            let class = if f.default.is_none() {
                OpClass::Instant
            } else {
                OpClass::Rewrite
            };
            plan.push(
                Operation::AddIndex {
                    table: table.clone(),
                    column: f.name.clone(),
                    unique: true,
                },
                class,
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FlexSettings;
    use uuid::Uuid;

    fn coll(fields: Vec<FieldDef>) -> CollectionDef {
        let mut c = CollectionDef::new("post", fields);
        c.assign_ids();
        c
    }

    fn classes(p: &Plan) -> Vec<(&'static str, OpClass)> {
        p.operations
            .iter()
            .map(|o| (o.operation.kind(), o.class))
            .collect()
    }

    #[test]
    fn create_collection_is_instant() {
        let new = coll(vec![
            FieldDef::new("title", FieldType::String).not_null(),
            FieldDef::new("slug", FieldType::String).unique(),
        ]);
        let plan = diff(None, Some(&new)).unwrap();
        assert_eq!(
            classes(&plan),
            vec![
                ("create_table", OpClass::Instant),
                ("add_index", OpClass::Instant)
            ]
        );
        assert_eq!(plan.class(), OpClass::Instant);
        assert!(!plan.requires_confirmation());
    }

    #[test]
    fn a_new_workflow_collection_is_instant_and_gets_a_status_index() {
        let new = coll(vec![FieldDef::new("title", FieldType::String)]).with_workflow();
        let plan = diff(None, Some(&new)).unwrap();
        assert_eq!(
            classes(&plan),
            vec![
                ("create_table", OpClass::Instant),
                ("add_index", OpClass::Instant)
            ]
        );
        assert!(!plan.requires_confirmation());
    }

    #[test]
    fn enabling_the_workflow_keeps_existing_items_published_and_indexes_by_rewrite() {
        let old = coll(vec![FieldDef::new("title", FieldType::String)]);
        let new = old.clone().with_workflow();
        let plan = diff(Some(&old), Some(&new)).unwrap();
        // four metadata-only columns, the default switch, and a scan for the index
        assert_eq!(
            classes(&plan),
            vec![
                ("add_column", OpClass::Instant),
                ("add_column", OpClass::Instant),
                ("add_column", OpClass::Instant),
                ("add_column", OpClass::Instant),
                ("set_default", OpClass::Instant),
                ("add_index", OpClass::Rewrite),
            ]
        );
        assert!(plan.requires_confirmation(), "the index scan is a rewrite");
        // the status column is added with the default `published` (so old
        // rows are published) and then switched to `draft` for new rows
        let added = plan.operations.iter().find_map(|o| match &o.operation {
            Operation::AddColumn { field, .. } if field.name == workflow::STATUS => {
                Some(field.default.clone())
            }
            _ => None,
        });
        assert_eq!(added, Some(Some(Value::String("published".into()))));
        let switched = plan.operations.iter().find_map(|o| match &o.operation {
            Operation::SetDefault { default, .. } => Some(default.clone()),
            _ => None,
        });
        assert_eq!(switched, Some(Some(Value::String("draft".into()))));
    }

    #[test]
    fn disabling_the_workflow_drops_its_columns_destructively() {
        let old = coll(vec![FieldDef::new("title", FieldType::String)]).with_workflow();
        let mut new = old.clone();
        new.workflow = crate::model::WorkflowMode::None;
        new.fields.retain(|f| !workflow::is_managed(&f.name));
        let plan = diff(Some(&old), Some(&new)).unwrap();
        assert!(
            plan.operations
                .iter()
                .all(|o| o.operation.kind() == "drop_column")
        );
        assert_eq!(plan.class(), OpClass::Destructive);
        assert!(plan.requires_confirmation());
    }

    #[test]
    fn drop_table_is_destructive() {
        let old = coll(vec![]);
        let plan = diff(Some(&old), None).unwrap();
        assert_eq!(classes(&plan), vec![("drop_table", OpClass::Destructive)]);
        assert!(plan.requires_confirmation());
    }

    #[test]
    fn add_nullable_column_and_default_column_are_instant() {
        let old = coll(vec![FieldDef::new("title", FieldType::String)]);
        let mut new = old.clone();
        new.fields.push(FieldDef::new("note", FieldType::Text));
        new.fields.push(
            FieldDef::new("views", FieldType::Integer)
                .not_null()
                .with_default(Value::Int(0)),
        );
        let plan = diff(Some(&old), Some(&new)).unwrap();
        assert_eq!(plan.class(), OpClass::Instant);
        assert_eq!(plan.operations.len(), 2);
    }

    #[test]
    fn add_not_null_without_default_is_rewrite() {
        let old = coll(vec![]);
        let mut new = old.clone();
        new.fields
            .push(FieldDef::new("title", FieldType::String).not_null());
        assert_eq!(
            diff(Some(&old), Some(&new)).unwrap().class(),
            OpClass::Rewrite
        );
    }

    #[test]
    fn add_unique_column_is_instant_but_unique_on_existing_is_rewrite() {
        let old = coll(vec![FieldDef::new("slug", FieldType::String)]);
        let mut new = old.clone();
        new.fields
            .push(FieldDef::new("code", FieldType::String).unique());
        let plan = diff(Some(&old), Some(&new)).unwrap();
        assert_eq!(plan.class(), OpClass::Instant);

        let mut new2 = old.clone();
        new2.fields[0].unique = true;
        let plan = diff(Some(&old), Some(&new2)).unwrap();
        assert_eq!(classes(&plan), vec![("add_index", OpClass::Rewrite)]);
    }

    #[test]
    fn rename_by_id_is_instant_and_keeps_data() {
        let old = coll(vec![FieldDef::new("title", FieldType::String).unique()]);
        let mut new = old.clone();
        new.fields[0].name = "headline".into();
        let plan = diff(Some(&old), Some(&new)).unwrap();
        assert_eq!(classes(&plan), vec![("rename_column", OpClass::Instant)]);
        assert!(matches!(
            &plan.operations[0].operation,
            Operation::RenameColumn { from, to, unique: true, .. } if from == "title" && to == "headline"
        ));
    }

    #[test]
    fn different_id_with_new_name_is_drop_plus_add() {
        let old = coll(vec![FieldDef::new("title", FieldType::String)]);
        let mut new = old.clone();
        new.fields[0].id = Uuid::new_v4();
        new.fields[0].name = "headline".into();
        let plan = diff(Some(&old), Some(&new)).unwrap();
        assert_eq!(
            classes(&plan),
            vec![
                ("drop_column", OpClass::Destructive),
                ("add_column", OpClass::Instant)
            ]
        );
    }

    #[test]
    fn nil_id_matches_by_name() {
        let old = coll(vec![FieldDef::new("title", FieldType::String)]);
        let new = CollectionDef::new("post", vec![FieldDef::new("title", FieldType::String)]);
        assert!(diff(Some(&old), Some(&new)).unwrap().is_empty());
    }

    #[test]
    fn type_change_is_rewrite_and_not_null_is_rewrite() {
        let old = coll(vec![FieldDef::new("n", FieldType::Integer)]);
        let mut new = old.clone();
        new.fields[0].field_type = FieldType::Bigint;
        new.fields[0].nullable = false;
        let plan = diff(Some(&old), Some(&new)).unwrap();
        assert_eq!(
            classes(&plan),
            vec![
                ("alter_column_type", OpClass::Rewrite),
                ("set_not_null", OpClass::Rewrite)
            ]
        );
        assert_eq!(plan.class(), OpClass::Rewrite);
    }

    #[test]
    fn unsupported_conversion_is_rejected() {
        let old = coll(vec![FieldDef::new("u", FieldType::Uuid)]);
        let mut new = old.clone();
        new.fields[0].field_type = FieldType::Timestamp;
        assert!(diff(Some(&old), Some(&new)).is_err());
    }

    #[test]
    fn drop_column_is_destructive_and_ordered_first() {
        let old = coll(vec![
            FieldDef::new("a", FieldType::String),
            FieldDef::new("b", FieldType::String),
        ]);
        let mut new = old.clone();
        new.fields.remove(0);
        new.fields.push(FieldDef::new("c", FieldType::String));
        let plan = diff(Some(&old), Some(&new)).unwrap();
        assert_eq!(plan.operations[0].operation.kind(), "drop_column");
        assert_eq!(plan.class(), OpClass::Destructive);
    }

    #[test]
    fn nullability_default_and_unique_toggles() {
        let old = coll(vec![
            FieldDef::new("a", FieldType::String)
                .not_null()
                .unique()
                .with_default(Value::String("x".into())),
        ]);
        let mut new = old.clone();
        new.fields[0].nullable = true;
        new.fields[0].unique = false;
        new.fields[0].default = None;
        let plan = diff(Some(&old), Some(&new)).unwrap();
        assert_eq!(
            classes(&plan),
            vec![
                ("drop_not_null", OpClass::Instant),
                ("set_default", OpClass::Instant),
                ("drop_index", OpClass::Instant)
            ]
        );
    }

    #[test]
    fn rename_collisions_are_rejected() {
        let old = coll(vec![
            FieldDef::new("a", FieldType::String),
            FieldDef::new("b", FieldType::String),
        ]);
        let mut new = old.clone();
        new.fields[0].name = "b".into();
        new.fields[1].name = "a".into(); // swap
        assert!(diff(Some(&old), Some(&new)).is_err());
    }

    #[test]
    fn identical_definitions_produce_empty_plan() {
        let c = coll(vec![FieldDef::new("a", FieldType::String)]);
        assert!(diff(Some(&c), Some(&c)).unwrap().is_empty());
        assert_eq!(Plan::default().class(), OpClass::Instant);
    }

    fn flex_coll(fields: Vec<FieldDef>) -> CollectionDef {
        let mut c = CollectionDef::new_flex("post", fields, FlexSettings::default());
        c.assign_ids();
        c
    }

    #[test]
    fn flex_collections_plan_registry_only_operations() {
        let new = flex_coll(vec![FieldDef::new("title", FieldType::String).not_null()]);
        let plan = diff(None, Some(&new)).unwrap();
        assert!(!plan.is_empty());
        assert!(plan.operations.iter().all(|o| o.flex));
        // compiled: described as flex, no SQL anywhere
        let compiled = plan.compile().unwrap();
        for op in &compiled {
            assert!(op.sql.is_empty(), "{op:?}");
            assert!(op.description.starts_with("flex, no DDL"), "{op:?}");
        }
        // typed plans are untouched
        let typed = diff(
            None,
            Some(&coll(vec![FieldDef::new("t", FieldType::String)])),
        )
        .unwrap();
        assert!(typed.operations.iter().all(|o| !o.flex));
        assert!(typed.compile().unwrap().iter().all(|o| !o.sql.is_empty()));
    }

    #[test]
    fn flex_field_changes_keep_their_classes() {
        let old = flex_coll(vec![FieldDef::new("n", FieldType::Integer)]);
        let mut new = old.clone();
        new.fields[0].field_type = FieldType::Bigint;
        let plan = diff(Some(&old), Some(&new)).unwrap();
        assert_eq!(
            plan.class(),
            OpClass::Rewrite,
            "a conversion needs confirmation"
        );
        let mut new = old.clone();
        new.fields.clear();
        let plan = diff(Some(&old), Some(&new)).unwrap();
        assert_eq!(plan.class(), OpClass::Destructive);
        assert!(plan.operations.iter().all(|o| o.flex));
    }

    #[test]
    fn flex_settings_are_a_registry_only_operation() {
        let old = flex_coll(vec![]);
        let mut new = old.clone();
        new.flex.infer_attributes = true;
        new.flex.max_attributes = 10;
        let plan = diff(Some(&old), Some(&new)).unwrap();
        assert_eq!(classes(&plan), vec![("set_flex_options", OpClass::Instant)]);
        assert!(plan.operations[0].flex);
        assert!(plan.compile().unwrap()[0].sql.is_empty());
        assert!(diff(Some(&old), Some(&old)).unwrap().is_empty());
    }

    #[test]
    fn a_typed_collection_cannot_become_flex() {
        let typed = coll(vec![FieldDef::new("a", FieldType::String)]);
        let mut flex = typed.clone();
        flex.mode = crate::model::CollectionMode::Flex;
        let e = diff(Some(&typed), Some(&flex)).unwrap_err();
        assert!(
            e.to_string()
                .contains("only a flex collection can be promoted")
        );
    }

    #[test]
    fn promoting_a_flex_collection_is_a_rewrite_that_creates_the_table() {
        let mut flex = coll(vec![
            FieldDef::new("a", FieldType::String).unique(),
            FieldDef::new("b", FieldType::Integer),
        ]);
        flex.mode = crate::model::CollectionMode::Flex;
        let mut typed = flex.clone();
        typed.mode = crate::model::CollectionMode::Typed;
        let plan = diff(Some(&flex), Some(&typed)).unwrap();
        assert_eq!(
            classes(&plan),
            vec![
                ("promote_collection", OpClass::Rewrite),
                ("create_table", OpClass::Instant),
                ("add_index", OpClass::Instant),
            ]
        );
        assert!(plan.requires_confirmation());
        assert!(plan.operations[0].flex && !plan.operations[1].flex);
        let compiled = plan.compile().unwrap();
        assert!(compiled[0].sql.is_empty());
        assert!(!compiled[0].description.starts_with("flex, no DDL"));
        assert!(compiled[1].sql[0].starts_with("CREATE TABLE"));
        // combined with another change: refused
        typed.fields.push(FieldDef::new("c", FieldType::Text));
        assert!(diff(Some(&flex), Some(&typed)).is_err());
    }

    #[test]
    fn annotation_changes_are_instant_and_compile_to_no_sql() {
        let old = coll(vec![FieldDef::new("title", FieldType::String)]);
        let mut new = old.clone();
        new.description = Some("Blog posts".into());
        new.fields[0].agent_hint = Some("Keep it under 60 characters".into());
        let plan = diff(Some(&old), Some(&new)).unwrap();
        assert_eq!(
            classes(&plan),
            vec![
                ("set_annotations", OpClass::Instant),
                ("set_annotations", OpClass::Instant)
            ]
        );
        assert_eq!(plan.class(), OpClass::Instant);
        assert!(!plan.requires_confirmation());
        let compiled = plan.compile().unwrap();
        assert!(compiled.iter().all(|c| c.sql.is_empty()), "{compiled:?}");
        // annotations on a brand-new collection travel with create_table
        let created = diff(None, Some(&new)).unwrap();
        assert_eq!(classes(&created), vec![("create_table", OpClass::Instant)]);
        // unchanged annotations produce nothing
        assert!(diff(Some(&new), Some(&new)).unwrap().is_empty());
    }

    #[test]
    fn annotations_do_not_hide_real_changes() {
        let old = coll(vec![FieldDef::new("n", FieldType::Integer)]);
        let mut new = old.clone();
        new.fields[0].description = Some("count".into());
        new.fields[0].field_type = FieldType::Bigint;
        let plan = diff(Some(&old), Some(&new)).unwrap();
        assert_eq!(plan.class(), OpClass::Rewrite);
    }

    #[test]
    fn class_ordering() {
        assert!(OpClass::Instant < OpClass::Rewrite && OpClass::Rewrite < OpClass::Destructive);
    }
}
