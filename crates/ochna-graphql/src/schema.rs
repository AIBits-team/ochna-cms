//! The dynamic GraphQL schema, generated from a [`SchemaSnapshot`].
//!
//! For every collection `article` the schema has
//!
//! | kind | name |
//! | ---- | ---- |
//! | object | `Article` (system columns, one field per field, relation fields) |
//! | object | `ArticlePage` (`items`, `total_count`) |
//! | inputs | `ArticleFilter`, `ArticleSort`, `ArticleCreateInput`, `ArticleUpdateInput` |
//! | enum | `ArticleSortField` |
//! | queries | `article(id)`, `article_list(filter, sort, limit, offset)` |
//! | mutations | `create_article`, `create_article_many`, `update_article`, `update_article_many`, `delete_article`, `delete_article_many` |
//!
//! plus the shared scalars (`UUID`, `DateTime`, `BigInt`, `Decimal`, `JSON`),
//! the per-type operator inputs (`StringFilter`, ...) and `SortDirection`.
//!
//! Field types are nullable except the system columns: the caller's role may
//! hide any other field (the failure is then a per-field error), and a write
//! that succeeded must not turn into a null payload because the role may not
//! read a field back. Create inputs have no required fields for the same
//! reason (a permission preset may supply them); `missing_field` is reported
//! by the shared validation, as in REST.

use std::{collections::BTreeSet, sync::Arc};

use async_graphql::{
    Error, Name, SelectionField, Value,
    dataloader::DataLoader,
    dynamic::{
        Enum, EnumItem, Field, FieldFuture, FieldValue, InputObject, InputValue, Object,
        ResolverContext, Scalar, Schema, SchemaBuilder, TypeRef,
    },
};
use ochna_auth::Action;
use ochna_query::{Record, Target, WorkflowOp};
use ochna_schema::{CollectionDef, FieldType, SchemaSnapshot};
use serde_json::Value as Json;

use crate::{
    backend::{GqlError, ReadParams},
    input::{
        self, filter_arg, filter_json_arg, item_from, opt_i64_arg, page_args, sort_arg, uuid_arg,
        version_arg,
    },
    loader::{ListShape, Page, RelKey, RelLoader, RelValue},
    names::{CollectionNames, Names},
    options::{GraphqlOptions, Introspection},
    relations::{ManyToOne, OneToMany, Relations},
    service::RequestCtx,
};

const SYSTEM: [(&str, FieldType); 3] = [
    ("id", FieldType::Uuid),
    ("created_at", FieldType::Timestamp),
    ("updated_at", FieldType::Timestamp),
];

/// What the resolvers need to know about the snapshot; shared (immutably) by
/// every resolver closure of one generated schema.
pub(crate) struct Plan {
    pub snapshot: Arc<SchemaSnapshot>,
    pub names: Names,
    pub relations: Relations,
}

impl Plan {
    fn coll(&self, name: &str) -> Result<&CollectionDef, GqlError> {
        self.snapshot.collection(name).ok_or_else(|| {
            GqlError::new(
                404,
                "unknown_collection",
                format!("unknown collection '{name}'"),
            )
        })
    }
}

/// Build the schema for `snapshot`.
pub fn build(
    snapshot: Arc<SchemaSnapshot>,
    options: &GraphqlOptions,
) -> Result<Schema, async_graphql::dynamic::SchemaError> {
    let relations = if options.infer_relations {
        Relations::derive(&snapshot)
    } else {
        Relations::default()
    };
    let plan = Arc::new(Plan {
        names: Names::for_snapshot(&snapshot),
        relations,
        snapshot,
    });
    let has_collections = !plan.snapshot.collections.is_empty();
    let mut b = Schema::build("Query", has_collections.then_some("Mutation"), None);
    for s in scalars() {
        b = b.register(s);
    }
    b = register_filters(b);
    b = b.register(
        Enum::new("ItemVersion")
            .description("Which version of an item a read returns: PUBLISHED (default), or DRAFT: the item with its pending draft version applied, for callers who may update or publish it.")
            .item(EnumItem::new("PUBLISHED"))
            .item(EnumItem::new("DRAFT")),
    );
    b = b.register(
        Enum::new("SortDirection")
            .description("Sort direction; the default is ASC.")
            .item(EnumItem::new("ASC"))
            .item(EnumItem::new("DESC")),
    );

    let mut query = Object::new("Query").field(
        Field::new("_schema_version", TypeRef::named_nn(TypeRef::INT), {
            let v = plan.snapshot.version;
            move |_| FieldFuture::from_value(Some(Value::from(v)))
        })
        .description("Version of the Ochna schema this GraphQL schema was generated from."),
    );
    let mut mutation = Object::new("Mutation");

    for coll in plan.snapshot.collections.values() {
        let names = plan
            .names
            .get(&coll.name)
            .expect("names for every collection")
            .clone();
        b = register_collection(b, &plan, coll, &names);
        query = query
            .field(get_field(&plan, coll, &names))
            .field(list_field(&plan, coll, &names));
        if let Some(w) = &names.workflow {
            query = query.field(draft_field(coll, w));
        }
        mutation = add_mutations(mutation, &plan, coll, &names);
    }
    b = b.register(query);
    if has_collections {
        b = b.register(mutation);
    }
    b = b.extension(crate::error::FieldErrors);
    if options.introspection == Introspection::Off {
        b = b.disable_introspection();
    }
    b.finish()
}

// ----------------------------------------------------------------- scalars

fn scalars() -> Vec<Scalar> {
    vec![
        Scalar::new("UUID")
            .description("A UUID in its canonical text form.")
            .validator(|v| matches!(v, Value::String(_))),
        Scalar::new("DateTime")
            .description("An RFC 3339 timestamp, for example 2026-12-07T10:00:00Z.")
            .validator(|v| matches!(v, Value::String(_))),
        Scalar::new("BigInt")
            .description(
                "A 64-bit integer. Returned as a JSON number (like REST); accepted as a number or a numeric string.",
            )
            .validator(|v| matches!(v, Value::Number(_) | Value::String(_))),
        Scalar::new("Decimal")
            .description("An exact decimal number. Returned as a string; accepted as a string or a number.")
            .validator(|v| matches!(v, Value::Number(_) | Value::String(_))),
        Scalar::new("JSON").description("Any JSON value."),
    ]
}

/// The GraphQL type of a field's value.
fn scalar_name(t: FieldType) -> &'static str {
    match t {
        FieldType::String | FieldType::Text => TypeRef::STRING,
        FieldType::Integer => TypeRef::INT,
        FieldType::Bigint => "BigInt",
        FieldType::Boolean => TypeRef::BOOLEAN,
        FieldType::Decimal => "Decimal",
        FieldType::Timestamp => "DateTime",
        FieldType::Uuid => "UUID",
        FieldType::Json => "JSON",
    }
}

fn filter_name(t: FieldType) -> &'static str {
    match t {
        FieldType::String | FieldType::Text => "StringFilter",
        FieldType::Integer => "IntFilter",
        FieldType::Bigint => "BigIntFilter",
        FieldType::Boolean => "BooleanFilter",
        FieldType::Decimal => "DecimalFilter",
        FieldType::Timestamp => "DateTimeFilter",
        FieldType::Uuid => "UUIDFilter",
        FieldType::Json => "JSONFilter",
    }
}

/// The operator inputs (`StringFilter`, ...): exactly the operators the filter
/// language accepts for that type (`ochna-query` rejects the others).
fn register_filters(mut b: SchemaBuilder) -> SchemaBuilder {
    let kinds = [
        FieldType::String,
        FieldType::Integer,
        FieldType::Bigint,
        FieldType::Boolean,
        FieldType::Decimal,
        FieldType::Timestamp,
        FieldType::Uuid,
        FieldType::Json,
    ];
    for t in kinds {
        let sc = scalar_name(t);
        let ordered = matches!(
            t,
            FieldType::String
                | FieldType::Integer
                | FieldType::Bigint
                | FieldType::Decimal
                | FieldType::Timestamp
        );
        let texty = t == FieldType::String;
        let mut f = InputObject::new(filter_name(t))
            .description(format!(
                "Operators for {sc} fields. All given operators must match."
            ))
            .field(op(
                "_eq",
                TypeRef::named(sc),
                "Equal (`null` matches NULL).",
            ))
            .field(op(
                "_neq",
                TypeRef::named(sc),
                "Not equal (NULL counts as different).",
            ))
            .field(op(
                "_null",
                TypeRef::named(TypeRef::BOOLEAN),
                "`true`: is NULL; `false`: is not NULL.",
            ))
            .field(op(
                "_nnull",
                TypeRef::named(TypeRef::BOOLEAN),
                "`true`: is not NULL; `false`: is NULL.",
            ));
        if t != FieldType::Json {
            f = f
                .field(op(
                    "_in",
                    TypeRef::named_nn_list(sc),
                    "Equal to one of (at most 1000 values).",
                ))
                .field(op(
                    "_nin",
                    TypeRef::named_nn_list(sc),
                    "Equal to none of (at most 1000 values).",
                ));
        }
        if ordered {
            f = f
                .field(op("_lt", TypeRef::named(sc), "Less than."))
                .field(op("_lte", TypeRef::named(sc), "Less than or equal."))
                .field(op("_gt", TypeRef::named(sc), "Greater than."))
                .field(op("_gte", TypeRef::named(sc), "Greater than or equal."))
                .field(op(
                    "_between",
                    TypeRef::named_nn_list(sc),
                    "Between two values, bounds included: `[from, to]`.",
                ));
        }
        if texty {
            f = f
                .field(op(
                    "_contains",
                    TypeRef::named(sc),
                    "Contains the text (case sensitive).",
                ))
                .field(op(
                    "_icontains",
                    TypeRef::named(sc),
                    "Contains the text (case insensitive).",
                ))
                .field(op(
                    "_starts_with",
                    TypeRef::named(sc),
                    "Starts with (case sensitive).",
                ))
                .field(op(
                    "_istarts_with",
                    TypeRef::named(sc),
                    "Starts with (case insensitive).",
                ))
                .field(op(
                    "_ends_with",
                    TypeRef::named(sc),
                    "Ends with (case sensitive).",
                ))
                .field(op(
                    "_empty",
                    TypeRef::named(TypeRef::BOOLEAN),
                    "`true`: NULL or empty string; `false`: neither.",
                ));
        }
        if t == FieldType::Json {
            f = f.field(op(
                "_contains",
                TypeRef::named(sc),
                "Contains the JSON value (`@>`).",
            ));
        }
        b = b.register(f);
    }
    b
}

fn op(name: &str, ty: TypeRef, doc: &str) -> InputValue {
    InputValue::new(name, ty).description(doc)
}

// ------------------------------------------------------------- collection

fn register_collection(
    mut b: SchemaBuilder,
    plan: &Arc<Plan>,
    coll: &CollectionDef,
    n: &CollectionNames,
) -> SchemaBuilder {
    // Output object.
    let mut obj =
        Object::new(&n.object).description(format!("An item of the `{}` collection.", coll.name));
    for (name, t) in SYSTEM {
        obj = obj.field(scalar_field(name, scalar_name(t), true));
    }
    for f in &coll.fields {
        obj = obj.field(scalar_field(&f.name, scalar_name(f.field_type), false));
    }
    for rel in plan.relations.m2o_of(&coll.name) {
        let target = plan.names.get(&rel.target).expect("target names");
        obj = obj.field(m2o_field(plan, rel, &target.object));
    }
    for rel in plan.relations.o2m_of(&coll.name) {
        let source = plan.names.get(&rel.source).expect("source names");
        obj = obj.field(o2m_field(plan, rel, source));
    }
    b = b.register(obj);
    if let Some(w) = &n.workflow {
        b = b.register(draft_type(coll, w));
    }

    // Page.
    b = b.register(
        Object::new(&n.page)
            .description(format!("A page of `{}` items.", coll.name))
            .field(Field::new(
                "items",
                TypeRef::named_nn_list_nn(&n.object),
                |ctx| {
                    FieldFuture::new(async move {
                        let page = ctx.parent_value.try_downcast_ref::<Arc<Page>>()?;
                        Ok(Some(FieldValue::list(
                            page.rows.iter().cloned().map(FieldValue::owned_any),
                        )))
                    })
                },
            ))
            .field(
                Field::new("total_count", TypeRef::named_nn(TypeRef::INT), |ctx| {
                    FieldFuture::new(async move {
                        let page = ctx.parent_value.try_downcast_ref::<Arc<Page>>()?;
                        let total = page
                            .total
                            .ok_or_else(|| Error::from(GqlError::internal("total_count was not requested")))?;
                        let total = i32::try_from(total)
                            .map_err(|_| Error::from(GqlError::internal("total_count exceeds Int")))?;
                        Ok(Some(FieldValue::value(Value::from(total))))
                    })
                })
                .description(
                    "Rows matching the filter and the caller's permission, ignoring limit and offset.",
                ),
            ),
    );

    // Filter.
    let mut filter = InputObject::new(&n.filter)
        .description(format!(
            "Filter on `{}`: the Ochna filter language as a typed input. Several fields are ANDed.",
            coll.name
        ))
        .field(op(
            "_and",
            TypeRef::named_nn_list(&n.filter),
            "All must match.",
        ))
        .field(op(
            "_or",
            TypeRef::named_nn_list(&n.filter),
            "At least one must match.",
        ))
        .field(op("_not", TypeRef::named(&n.filter), "Must not match."));
    for (name, t) in SYSTEM {
        filter = filter.field(InputValue::new(name, TypeRef::named(filter_name(t))));
    }
    for f in &coll.fields {
        filter = filter.field(InputValue::new(
            &f.name,
            TypeRef::named(filter_name(f.field_type)),
        ));
    }
    b = b.register(filter);

    // Sort.
    let mut sort_field = Enum::new(&n.sort_field);
    for (name, _) in SYSTEM {
        sort_field = sort_field.item(EnumItem::new(name));
    }
    for f in &coll.fields {
        sort_field = sort_field.item(EnumItem::new(&f.name));
    }
    b = b.register(sort_field);
    b = b.register(
        InputObject::new(&n.sort)
            .field(InputValue::new("field", TypeRef::named_nn(&n.sort_field)))
            .field(
                InputValue::new("direction", TypeRef::named("SortDirection"))
                    .default_value(Value::Enum(Name::new("ASC"))),
            ),
    );

    // Write inputs (omitted when a collection has no fields of its own; the
    // managed workflow fields are not writable through them).
    if coll.fields.iter().any(|f| !managed(coll, &f.name)) {
        for (name, doc) in [
            (&n.create_input, "Data of a new item."),
            (
                &n.update_input,
                "A partial patch: only the given fields change.",
            ),
        ] {
            let mut input = InputObject::new(name).description(doc);
            for f in coll.fields.iter().filter(|f| !managed(coll, &f.name)) {
                input = input.field(InputValue::new(
                    &f.name,
                    TypeRef::named(scalar_name(f.field_type)),
                ));
            }
            b = b.register(input);
        }
    }
    b
}

/// A managed workflow field: readable and filterable, but only the workflow
/// mutations change it.
fn managed(coll: &CollectionDef, field: &str) -> bool {
    coll.has_workflow() && ochna_schema::workflow::is_managed(field)
}

fn scalar_field(name: &str, ty: &'static str, non_null: bool) -> Field {
    let key: Arc<str> = name.into();
    let ty = if non_null {
        TypeRef::named_nn(ty)
    } else {
        TypeRef::named(ty)
    };
    Field::new(name, ty, move |ctx| {
        let key = key.clone();
        FieldFuture::new(async move {
            let rec = ctx.parent_value.try_downcast_ref::<Arc<Record>>()?;
            match rec.get(&*key) {
                None => Err(not_readable(&key)),
                Some(Json::Null) => Ok(None),
                Some(v) => Ok(Some(FieldValue::value(to_value(v)?))),
            }
        })
    })
}

fn to_value(v: &Json) -> Result<Value, Error> {
    Value::from_json(v.clone()).map_err(|e| Error::from(GqlError::internal(e.to_string())))
}

/// A field that is part of the selection but absent from the row: the
/// caller's role may not read it (reads fail earlier with the same code; this
/// is the write-result case, where the item is returned with what is readable).
fn not_readable(field: &str) -> Error {
    GqlError::new(
        403,
        "field_not_allowed",
        format!("field '{field}' is not allowed (not readable by your role)"),
    )
    .with_details(serde_json::json!({ "field": field }))
    .into()
}

// ---------------------------------------------------------- selection sets

/// The fields to read for a selection: every selected scalar, the foreign key
/// of every selected many-to-one relation, `id` for one-to-many relations
/// (and always `id`).
fn fields_for<'a>(
    plan: &Plan,
    collection: &str,
    children: impl Iterator<Item = SelectionField<'a>>,
) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::from(["id".to_string()]);
    for child in children {
        let n = child.name();
        if n.starts_with("__") {
            continue;
        }
        if let Some(m) = plan
            .relations
            .m2o_of(collection)
            .iter()
            .find(|m| m.name == n)
        {
            out.insert(m.fk.clone());
        } else if plan
            .relations
            .o2m_of(collection)
            .iter()
            .any(|o| o.name == n)
        {
            // `id` is already there
        } else {
            out.insert(n.to_string());
        }
    }
    out.into_iter().collect()
}

/// The children of every `items` node of a page field, plus whether
/// `total_count` was selected.
fn page_selection<'a>(field: SelectionField<'a>) -> (Vec<SelectionField<'a>>, bool) {
    let mut children = Vec::new();
    let mut total = false;
    for c in field.selection_set() {
        match c.name() {
            "items" => children.extend(c.selection_set()),
            "total_count" => total = true,
            _ => {}
        }
    }
    (children, total)
}

// ------------------------------------------------------------------ queries

fn list_args(f: Field, n: &CollectionNames) -> Field {
    f.argument(InputValue::new("filter", TypeRef::named(&n.filter)))
        .argument(InputValue::new("sort", TypeRef::named_nn_list(&n.sort)))
        .argument(
            InputValue::new("limit", TypeRef::named(TypeRef::INT))
                .description("Items per page: 0 to 1000, default 100."),
        )
        .argument(
            InputValue::new("offset", TypeRef::named(TypeRef::INT))
                .description("Items to skip, default 0."),
        )
}

fn get_field(plan: &Arc<Plan>, coll: &CollectionDef, n: &CollectionNames) -> Field {
    let plan = plan.clone();
    let cname = coll.name.clone();
    let f = Field::new(&n.get, TypeRef::named(&n.object), move |ctx| {
        let plan = plan.clone();
        let cname = cname.clone();
        FieldFuture::new(async move {
            let rc = ctx.data::<RequestCtx>()?;
            let id = uuid_arg(&ctx.args, "id")?;
            let fields = fields_for(&plan, &cname, ctx.field().selection_set());
            let filter =
                ochna_query::Filter::from_json(&serde_json::json!({ "id": id.to_string() }))
                    .map_err(GqlError::from)?;
            let out = rc
                .backend
                .read(
                    &rc.who,
                    &cname,
                    ReadParams {
                        fields: Some(fields),
                        filter: Some(filter),
                        limit: Some(1),
                        version: version_arg(&ctx.args)?,
                        ..Default::default()
                    },
                )
                .await?;
            // Missing and invisible rows are indistinguishable (as in REST's 404).
            Ok(out
                .rows
                .into_iter()
                .next()
                .map(|r| FieldValue::owned_any(Arc::new(r))))
        })
    })
    .description(format!(
        "One `{}` by id, or null when it does not exist or is not visible to the caller.",
        coll.name
    ))
    .argument(InputValue::new("id", TypeRef::named_nn("UUID")));
    if coll.has_workflow() {
        f.argument(version_input())
    } else {
        f
    }
}

fn version_input() -> InputValue {
    InputValue::new("version", TypeRef::named("ItemVersion")).description(
        "PUBLISHED (default) or DRAFT: the item with its pending draft version applied (needs the update or publish permission).",
    )
}

fn list_field(plan: &Arc<Plan>, coll: &CollectionDef, n: &CollectionNames) -> Field {
    let plan = plan.clone();
    let cname = coll.name.clone();
    let f = Field::new(&n.list, TypeRef::named(&n.page), move |ctx| {
        let plan = plan.clone();
        let cname = cname.clone();
        FieldFuture::new(async move {
            let rc = ctx.data::<RequestCtx>()?;
            let (children, total_count) = page_selection(ctx.field());
            let fields = fields_for(&plan, &cname, children.into_iter());
            let (limit, offset) = page_args(&ctx.args)?;
            let out = rc
                .backend
                .read(
                    &rc.who,
                    &cname,
                    ReadParams {
                        fields: Some(fields),
                        filter: filter_arg(&ctx.args)?,
                        sort: sort_arg(&ctx.args)?,
                        limit,
                        offset,
                        total_count,
                        version: version_arg(&ctx.args)?,
                    },
                )
                .await?;
            Ok(Some(FieldValue::owned_any(Arc::new(Page {
                rows: out.rows.into_iter().map(Arc::new).collect(),
                total: out.total_count,
            }))))
        })
    })
    .description(format!(
        "A page of `{}` items matching `filter`, ordered by `sort` (ties by id).",
        coll.name
    ));
    let f = list_args(f, n);
    if coll.has_workflow() {
        f.argument(version_input())
    } else {
        f
    }
}

// --------------------------------------------------------------- relations

fn m2o_field(plan: &Arc<Plan>, rel: &ManyToOne, target_object: &str) -> Field {
    let plan = plan.clone();
    let (name, doc) = (
        rel.name.clone(),
        format!(
            "The `{}` referenced by `{}` (null when unset or not visible to the caller).",
            rel.target, rel.fk
        ),
    );
    let rel = rel.clone();
    Field::new(name, TypeRef::named(target_object), move |ctx| {
        let plan = plan.clone();
        let rel = rel.clone();
        FieldFuture::new(async move {
            let rec = ctx.parent_value.try_downcast_ref::<Arc<Record>>()?;
            let id = match rec.get(&rel.fk) {
                None => return Err(not_readable(&rel.fk)),
                Some(Json::Null) => return Ok(None),
                Some(Json::String(s)) => input::parse_uuid(s, &rel.fk)?,
                Some(_) => return Err(GqlError::internal("foreign key is not a string").into()),
            };
            let rc = ctx.data::<RequestCtx>()?;
            let fields = fields_for(&plan, &rel.target, ctx.field().selection_set());
            let key = RelKey::One {
                collection: rel.target.clone(),
                fields: Arc::new(fields),
                id,
            };
            match rc.loader.load_one(key).await {
                Ok(Some(Ok(RelValue::One(Some(r))))) => Ok(Some(FieldValue::owned_any(r))),
                Ok(Some(Ok(RelValue::One(None)))) | Ok(None) => Ok(None),
                Ok(Some(Ok(RelValue::Many(_)))) => {
                    Err(GqlError::internal("loader returned a page").into())
                }
                Ok(Some(Err(e))) | Err(e) => Err(Error::from((*e).clone())),
            }
        })
    })
    .description(doc)
}

fn o2m_field(plan: &Arc<Plan>, rel: &OneToMany, source: &CollectionNames) -> Field {
    let plan = plan.clone();
    let rel = rel.clone();
    let f = Field::new(rel.name.clone(), TypeRef::named(&source.page), {
        let rel = rel.clone();
        move |ctx| {
            let plan = plan.clone();
            let rel = rel.clone();
            FieldFuture::new(async move {
                let rec = ctx.parent_value.try_downcast_ref::<Arc<Record>>()?;
                let parent = match rec.get("id") {
                    Some(Json::String(s)) => input::parse_uuid(s, "id")?,
                    _ => return Err(GqlError::internal("row without id").into()),
                };
                let rc = ctx.data::<RequestCtx>()?;
                let (limit, offset) = page_args(&ctx.args)?;
                let limit = limit.unwrap_or(ochna_query::DEFAULT_LIMIT);
                if limit > ochna_query::MAX_LIMIT {
                    return Err(GqlError::limit_exceeded(format!(
                        "limit must be at most {}",
                        ochna_query::MAX_LIMIT
                    ))
                    .into());
                }
                let filter = filter_json_arg(&ctx.args)?;
                // Validate now, so a bad filter fails this field, not the batch.
                if let Some(f) = &filter {
                    ochna_query::Filter::from_json(f).map_err(GqlError::from)?;
                }
                let sort = sort_arg(&ctx.args)?;
                let (children, _) = page_selection(ctx.field());
                let mut fields = fields_for(&plan, &rel.source, children.into_iter());
                if !fields.contains(&rel.fk) {
                    fields.push(rel.fk.clone());
                    fields.sort();
                }
                let shape = ListShape {
                    filter: filter.map(|f| f.to_string()),
                    sort: sort.into_iter().map(|s| (s.field, s.desc)).collect(),
                    fields,
                };
                let key = RelKey::Many {
                    collection: rel.source.clone(),
                    fk: rel.fk.clone(),
                    shape: Arc::new(shape),
                    limit,
                    offset,
                    parent,
                };
                match rc.loader.load_one(key).await {
                    Ok(Some(Ok(RelValue::Many(p)))) => Ok(Some(FieldValue::owned_any(p))),
                    Ok(Some(Ok(RelValue::One(_)))) | Ok(None) => {
                        Err(GqlError::internal("loader returned no page").into())
                    }
                    Ok(Some(Err(e))) | Err(e) => Err(Error::from((*e).clone())),
                }
            })
        }
    })
    .description(format!(
        "The `{}` items whose `{}` is this item (reverse of the relation).",
        rel.source, rel.fk
    ));
    list_args(f, source)
}

// --------------------------------------------------------------- mutations

fn add_mutations(
    mut m: Object,
    plan: &Arc<Plan>,
    coll: &CollectionDef,
    n: &CollectionNames,
) -> Object {
    let object = n.object.as_str();
    let has_data = coll.fields.iter().any(|f| !managed(coll, &f.name));

    // create
    {
        let cname = coll.name.clone();
        let plan = plan.clone();
        let mut f = Field::new(&n.create, TypeRef::named(object), move |ctx| {
            let (cname, plan) = (cname.clone(), plan.clone());
            FieldFuture::new(async move {
                let rc = ctx.data::<RequestCtx>()?;
                let item = data_arg(&plan, &cname, &ctx)?;
                let rows = rc.backend.create(&rc.who, &cname, vec![item]).await?;
                one_row(rows)
            })
        })
        .description(format!("Create a `{}`.", coll.name));
        if has_data {
            f = f.argument(InputValue::new("data", TypeRef::named_nn(&n.create_input)));
        }
        m = m.field(f);
    }
    // create many
    if has_data {
        let cname = coll.name.clone();
        let plan = plan.clone();
        m = m.field(
            Field::new(&n.create_many, TypeRef::named_nn_list(object), move |ctx| {
                let (cname, plan) = (cname.clone(), plan.clone());
                FieldFuture::new(async move {
                    let rc = ctx.data::<RequestCtx>()?;
                    let coll = plan.coll(&cname)?;
                    let list = ctx.args.try_get("data")?.list()?;
                    let items = list
                        .iter()
                        .map(|v| item_from(coll, v))
                        .collect::<Result<Vec<_>, _>>()?;
                    let rows = rc.backend.create(&rc.who, &cname, items).await?;
                    Ok(Some(FieldValue::list(
                        rows.into_iter().map(|r| FieldValue::owned_any(Arc::new(r))),
                    )))
                })
            })
            .description(format!(
                "Create 1 to 1000 `{}` items, all or none.",
                coll.name
            ))
            .argument(InputValue::new(
                "data",
                TypeRef::named_nn_list_nn(&n.create_input),
            )),
        );
    }
    // update
    if has_data {
        let cname = coll.name.clone();
        let plan = plan.clone();
        let f = 
            Field::new(&n.update, TypeRef::named(object), move |ctx| {
                let (cname, plan) = (cname.clone(), plan.clone());
                FieldFuture::new(async move {
                    let rc = ctx.data::<RequestCtx>()?;
                    let id = uuid_arg(&ctx.args, "id")?;
                    let patch = data_arg(&plan, &cname, &ctx)?;
                    let expected = opt_i64_arg(&ctx.args, "expected_draft_version")?;
                    let rows = rc
                        .backend
                        .update_with(&rc.who, &cname, Target::Id(id), patch, expected)
                        .await?;
                    if rows.is_empty() {
                        return Err(GqlError::not_found("item not found").into());
                    }
                    one_row(rows)
                })
            })
            .description(format!(
                "Update a `{}`. Fails with `not_found` when it does not exist or is not updatable by the caller.{}",
                coll.name,
                if coll.has_workflow() {
                    " On a published item the change is saved as its pending draft version (the published item is unchanged until it is published); `expected_draft_version` makes that save fail with `version_conflict` if someone saved, published or discarded a draft since (0: expects no draft)."
                } else {
                    ""
                }
            ))
            .argument(InputValue::new("id", TypeRef::named_nn("UUID")))
            .argument(InputValue::new("data", TypeRef::named_nn(&n.update_input)));
        m = m.field(if coll.has_workflow() {
            f.argument(InputValue::new(
                "expected_draft_version",
                TypeRef::named("BigInt"),
            ))
        } else {
            f
        });
    }
    // update many
    if has_data {
        let cname = coll.name.clone();
        let plan = plan.clone();
        m = m.field(
            Field::new(&n.update_many, TypeRef::named_nn_list(object), move |ctx| {
                let (cname, plan) = (cname.clone(), plan.clone());
                FieldFuture::new(async move {
                    let rc = ctx.data::<RequestCtx>()?;
                    let patch = data_arg(&plan, &cname, &ctx)?;
                    let Some(target) = bulk_target(&ctx)? else {
                        rc.backend.authorize(&rc.who, &cname, Action::Update).await?;
                        return Ok(Some(FieldValue::list(Vec::<FieldValue>::new())));
                    };
                    let rows = rc.backend.update(&rc.who, &cname, target, patch).await?;
                    Ok(Some(FieldValue::list(
                        rows.into_iter().map(|r| FieldValue::owned_any(Arc::new(r))),
                    )))
                })
            })
            .description(format!(
                "Update many `{}` items, selected by `keys` or by `filter` (exactly one of the two).",
                coll.name
            ))
            .argument(InputValue::new("keys", TypeRef::named_nn_list("UUID")))
            .argument(InputValue::new("filter", TypeRef::named(&n.filter)))
            .argument(InputValue::new("data", TypeRef::named_nn(&n.update_input))),
        );
    }
    // delete
    {
        let cname = coll.name.clone();
        m = m.field(
            Field::new(&n.delete, TypeRef::named(object), move |ctx| {
                let cname = cname.clone();
                FieldFuture::new(async move {
                    let rc = ctx.data::<RequestCtx>()?;
                    let id = uuid_arg(&ctx.args, "id")?;
                    let rows = rc.backend.delete(&rc.who, &cname, Target::Id(id)).await?;
                    if rows.is_empty() {
                        return Err(GqlError::not_found("item not found").into());
                    }
                    one_row(rows)
                })
            })
            .description(format!(
                "Delete a `{}` and return it. Fails with `not_found` when it does not exist or is not deletable by the caller.",
                coll.name
            ))
            .argument(InputValue::new("id", TypeRef::named_nn("UUID"))),
        );
    }
    // delete many
    {
        let cname = coll.name.clone();
        m = m.field(
            Field::new(&n.delete_many, TypeRef::named(TypeRef::INT), move |ctx| {
                let cname = cname.clone();
                FieldFuture::new(async move {
                    let rc = ctx.data::<RequestCtx>()?;
                    let Some(target) = bulk_target(&ctx)? else {
                        rc.backend.authorize(&rc.who, &cname, Action::Delete).await?;
                        return Ok(Some(FieldValue::value(Value::from(0))));
                    };
                    let rows = rc.backend.delete(&rc.who, &cname, target).await?;
                    let n = i32::try_from(rows.len()).unwrap_or(i32::MAX);
                    Ok(Some(FieldValue::value(Value::from(n))))
                })
            })
            .description(format!(
                "Delete many `{}` items selected by `keys` or by `filter` (exactly one of the two); returns how many were deleted.",
                coll.name
            ))
            .argument(InputValue::new("keys", TypeRef::named_nn_list("UUID")))
            .argument(InputValue::new("filter", TypeRef::named(&n.filter))),
        );
    }
    if let Some(w) = &n.workflow {
        m = add_workflow_mutations(m, coll, n, w);
    }
    m
}

/// `publish_x`, `unpublish_x`, `schedule_x` and the bulk variants of a
/// collection with a content workflow. Same rules as the REST routes: the
/// `publish` permission, the same errors.
fn add_workflow_mutations(
    mut m: Object,
    coll: &CollectionDef,
    n: &CollectionNames,
    w: &crate::names::WorkflowNames,
) -> Object {
    let object = n.object.as_str();
    let one =
        |name: &str, doc: String, op: fn(&ResolverContext<'_>) -> Result<WorkflowOp, GqlError>| {
            let cname = coll.name.clone();
            Field::new(name, TypeRef::named(object), move |ctx| {
                let cname = cname.clone();
                FieldFuture::new(async move {
                    let rc = ctx.data::<RequestCtx>()?;
                    let id = uuid_arg(&ctx.args, "id")?;
                    let rows = rc
                        .backend
                        .workflow(&rc.who, &cname, Target::Id(id), op(&ctx)?)
                        .await?;
                    if rows.is_empty() {
                        return Err(GqlError::not_found("item not found").into());
                    }
                    one_row(rows)
                })
            })
            .description(doc)
            .argument(InputValue::new("id", TypeRef::named_nn("UUID")))
        };
    let many =
        |name: &str, doc: String, op: fn(&ResolverContext<'_>) -> Result<WorkflowOp, GqlError>| {
            let cname = coll.name.clone();
            Field::new(name, TypeRef::named_nn_list(object), move |ctx| {
                let cname = cname.clone();
                FieldFuture::new(async move {
                    let rc = ctx.data::<RequestCtx>()?;
                    let op = op(&ctx)?;
                    let Some(target) = bulk_target(&ctx)? else {
                        rc.backend
                            .authorize(&rc.who, &cname, Action::Publish)
                            .await?;
                        return Ok(Some(FieldValue::list(Vec::<FieldValue>::new())));
                    };
                    let rows = rc.backend.workflow(&rc.who, &cname, target, op).await?;
                    Ok(Some(FieldValue::list(
                        rows.into_iter().map(|r| FieldValue::owned_any(Arc::new(r))),
                    )))
                })
            })
            .description(doc)
            .argument(InputValue::new("keys", TypeRef::named_nn_list("UUID")))
            .argument(InputValue::new("filter", TypeRef::named(&n.filter)))
        };
    let publish: fn(&ResolverContext<'_>) -> Result<WorkflowOp, GqlError> = |ctx| {
        Ok(WorkflowOp::Publish {
            expected_draft_version: opt_i64_arg(&ctx.args, "expected_draft_version")?,
        })
    };
    let unpublish: fn(&ResolverContext<'_>) -> Result<WorkflowOp, GqlError> = |ctx| {
        let archive = match ctx.args.get("archive") {
            None => false,
            Some(v) if v.is_null() => false,
            Some(v) => v
                .boolean()
                .map_err(|e| GqlError::invalid_request(e.message))?,
        };
        Ok(WorkflowOp::Unpublish { archive })
    };
    let c = &coll.name;
    m = m
        .field(
            one(
                &w.publish,
                format!("Publish a `{c}` (needs the `publish` permission). Publishing an item that is already published returns it unchanged, unless it has a pending draft version: that becomes the published content. With `expected_draft_version` the publish fails with `version_conflict` unless the pending version is exactly that (0: none)."),
                publish,
            )
            .argument(InputValue::new("expected_draft_version", TypeRef::named("BigInt"))),
        )
        .field(discard_field(coll, n, w))
        .field(many(
            &w.publish_many,
            format!("Publish many `{c}` items selected by `keys` or by `filter` (exactly one of the two); returns the items that changed."),
            publish,
        ))
        .field(
            one(
                &w.unpublish,
                format!("Take a published `{c}` back to draft, or to archived with `archive: true`."),
                unpublish,
            )
            .argument(InputValue::new("archive", TypeRef::named(TypeRef::BOOLEAN))),
        )
        .field(
            many(
                &w.unpublish_many,
                format!("Unpublish many `{c}` items selected by `keys` or by `filter`; returns the items that changed."),
                unpublish,
            )
            .argument(InputValue::new("archive", TypeRef::named(TypeRef::BOOLEAN))),
        );
    // schedule: an absent argument leaves the date alone, `null` clears it
    let cname = coll.name.clone();
    m.field(
        Field::new(&w.schedule, TypeRef::named(object), move |ctx| {
            let cname = cname.clone();
            FieldFuture::new(async move {
                let rc = ctx.data::<RequestCtx>()?;
                let id = uuid_arg(&ctx.args, "id")?;
                let date = |name: &str| -> Result<Option<Option<String>>, GqlError> {
                    match ctx.args.get(name) {
                        None => Ok(None),
                        Some(v) if v.is_null() => Ok(Some(None)),
                        Some(v) => Ok(Some(Some(
                            v.string()
                                .map_err(|e| GqlError::invalid_request(e.message))?
                                .to_string(),
                        ))),
                    }
                };
                let op = WorkflowOp::Schedule {
                    publish_at: date("publish_at")?,
                    unpublish_at: date("unpublish_at")?,
                };
                let rows = rc.backend.workflow(&rc.who, &cname, Target::Id(id), op).await?;
                if rows.is_empty() {
                    return Err(GqlError::not_found("item not found").into());
                }
                one_row(rows)
            })
        })
        .description(format!(
            "Schedule publication and/or unpublication of a `{c}` (needs the `publish` permission). A date that is left out stays as it is; `null` clears it. Dates must be in the future."
        ))
        .argument(InputValue::new("id", TypeRef::named_nn("UUID")))
        .argument(InputValue::new("publish_at", TypeRef::named("DateTime")))
        .argument(InputValue::new("unpublish_at", TypeRef::named("DateTime"))),
    )
}

/// `article_draft(id)`: what is pending on an item (ADR-017).
fn draft_field(coll: &CollectionDef, w: &crate::names::WorkflowNames) -> Field {
    let cname = coll.name.clone();
    Field::new(&w.draft, TypeRef::named(&w.draft_type), move |ctx| {
        let cname = cname.clone();
        FieldFuture::new(async move {
            let rc = ctx.data::<RequestCtx>()?;
            let id = uuid_arg(&ctx.args, "id")?;
            let info = rc.backend.draft_info(&rc.who, &cname, id).await?;
            Ok(Some(FieldValue::owned_any(Arc::new(info))))
        })
    })
    .description(format!(
        "What is pending on a `{}`: the version token of its draft, who saved it and when, and the fields it changes. Needs the update or publish permission; `not_found` when the item has no pending draft version.",
        coll.name
    ))
    .argument(InputValue::new("id", TypeRef::named_nn("UUID")))
}

/// `discard_draft_article(id, expected_draft_version)`.
fn discard_field(
    coll: &CollectionDef,
    n: &CollectionNames,
    w: &crate::names::WorkflowNames,
) -> Field {
    let cname = coll.name.clone();
    Field::new(&w.discard, TypeRef::named(&n.object), move |ctx| {
        let cname = cname.clone();
        FieldFuture::new(async move {
            let rc = ctx.data::<RequestCtx>()?;
            let id = uuid_arg(&ctx.args, "id")?;
            let expected = opt_i64_arg(&ctx.args, "expected_draft_version")?;
            let row = rc.backend.discard_draft(&rc.who, &cname, id, expected).await?;
            Ok(Some(FieldValue::owned_any(Arc::new(row))))
        })
    })
    .description(format!(
        "Discard the pending draft version of a `{}`; the published item stays as it is and is returned. Needs the update or publish permission. Idempotent; with `expected_draft_version` it fails with `version_conflict` unless the pending version is exactly that (0: none).",
        coll.name
    ))
    .argument(InputValue::new("id", TypeRef::named_nn("UUID")))
    .argument(InputValue::new("expected_draft_version", TypeRef::named("BigInt")))
}

/// The `ArticleDraft` object: what is pending on an item.
fn draft_type(coll: &CollectionDef, w: &crate::names::WorkflowNames) -> Object {
    let list = |name: &'static str| {
        Field::new(
            name,
            TypeRef::named_nn_list_nn(TypeRef::STRING),
            move |ctx| {
                FieldFuture::new(async move {
                    let rec = ctx.parent_value.try_downcast_ref::<Arc<Record>>()?;
                    let items = match rec.get(name) {
                        Some(Json::Array(a)) => a.clone(),
                        _ => Vec::new(),
                    };
                    Ok(Some(FieldValue::list(
                        items.iter().map(|v| {
                            FieldValue::value(Value::String(v.as_str().unwrap_or("").to_string()))
                        }),
                    )))
                })
            },
        )
    };
    Object::new(&w.draft_type)
        .description(format!(
            "The pending draft version of a `{}`: saved edits of a published item that readers do not see until it is published.",
            coll.name
        ))
        .field(scalar_field("id", "UUID", true))
        .field(scalar_field("version", "BigInt", true).description(
            "The version token of this draft: opaque, changes on every save. Pass it as `expected_draft_version` to save, publish or discard only if nobody else changed it.",
        ))
        .field(scalar_field("created_at", "DateTime", true))
        .field(scalar_field("updated_at", "DateTime", true))
        .field(scalar_field("created_by", "UUID", true))
        .field(scalar_field("updated_by", "UUID", true))
        .field(list("changed_fields").description("The fields the draft changes (those the caller may read)."))
}

fn data_arg(plan: &Plan, collection: &str, ctx: &ResolverContext<'_>) -> Result<Record, GqlError> {
    let coll = plan.coll(collection)?;
    match ctx.args.get("data") {
        Some(v) => item_from(coll, v),
        // A collection without fields: creating an item needs no data.
        None => Ok(Record::new()),
    }
}

fn one_row<'a>(mut rows: Vec<Record>) -> Result<Option<FieldValue<'a>>, Error> {
    match rows.pop() {
        Some(r) => Ok(Some(FieldValue::owned_any(Arc::new(r)))),
        None => Err(GqlError::internal("write returned no row").into()),
    }
}

/// `keys` xor `filter` (the same rule as REST's bulk routes); `None` is an
/// empty key list: nothing to do, but the permission still has to exist.
fn bulk_target(ctx: &ResolverContext<'_>) -> Result<Option<Target>, GqlError> {
    let keys = ctx.args.get("keys").filter(|v| !v.is_null());
    let filter = filter_arg(&ctx.args)?;
    match (keys, filter) {
        (Some(_), Some(_)) | (None, None) => Err(GqlError::invalid_operation(
            "exactly one of 'keys' or 'filter' is required",
        )),
        (Some(keys), None) => {
            let list = keys
                .list()
                .map_err(|e| GqlError::invalid_request(e.message))?;
            if list.is_empty() {
                return Ok(None);
            }
            let ids = list
                .iter()
                .map(|k| {
                    k.string()
                        .map_err(|e| GqlError::invalid_request(e.message))
                        .and_then(|s| input::parse_uuid(s, "keys"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Some(Target::Ids(ids)))
        }
        (None, Some(f)) => Ok(Some(Target::Filter(f))),
    }
}

/// Used by the service to create the per-request loader.
pub(crate) fn new_loader(loader: RelLoader) -> DataLoader<RelLoader> {
    DataLoader::new(loader, tokio::spawn).delay(std::time::Duration::from_millis(1))
}
