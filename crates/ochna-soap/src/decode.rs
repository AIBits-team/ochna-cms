//! Requests: the operation element of an envelope to a [`Call`].
//!
//! Decoding is typed by the live schema (the operation names a collection,
//! the field elements name its fields) and checks only what XML adds on top
//! of the IR: element names, namespaces, duplicates, and the text form of
//! values. Everything semantic (unknown field in a *value*, allowed fields,
//! ranges, filters against the permission) is left to `ochna-query` and the
//! enforcement point, so SOAP and REST produce the same errors.

use ochna_query::{
    Condition, Filter, MAX_FILTER_DEPTH, Op, SortSpec, Target,
    ir::{MAX_SORT_KEYS, Record},
};
use ochna_schema::{CollectionDef, SchemaSnapshot};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    call::{Call, ListArgs},
    fault::{Fault, is_nil},
    names::{TNS, Verb},
    types::{OperandShape, Scalar, field_info, operand_shape, text_to_json},
    xml::Element,
};

/// Turn the operation element into a call. `verb` and `collection` come from
/// the element's name ([`parse_operation`](crate::names::parse_operation)).
pub fn decode(
    snapshot: &SchemaSnapshot,
    verb: Verb,
    collection: &str,
    op: &Element,
) -> Result<Call, Fault> {
    let c = snapshot.collection(collection).ok_or_else(|| {
        Fault::new(
            404,
            "unknown_collection",
            format!("unknown collection '{collection}'"),
        )
    })?;
    if op.ns.as_deref() != Some(TNS) {
        return Err(Fault::invalid_request(format!(
            "the operation element must be in the namespace {TNS}"
        )));
    }
    let name = op.local.as_str();
    let collection = collection.to_string();
    match verb {
        Verb::List => {
            check_children(
                op,
                name,
                &["fields", "filter", "sort", "limit", "offset", "totalCount"],
                &["sort"],
            )?;
            let mut args = ListArgs {
                fields: fields_list(op)?,
                filter: op.child(TNS, "filter").map(|f| filter(c, f)).transpose()?,
                ..ListArgs::default()
            };
            for s in op.children.iter().filter(|e| e.local == "sort") {
                args.sort.push(sort_key(s)?);
            }
            if args.sort.len() > MAX_SORT_KEYS {
                return Err(Fault::new(
                    400,
                    "limit_exceeded",
                    format!("at most {MAX_SORT_KEYS} sort keys are allowed"),
                ));
            }
            if let Some(e) = op.child(TNS, "limit") {
                args.limit = Some(number::<u32>(e, "limit")?);
            }
            if let Some(e) = op.child(TNS, "offset") {
                args.offset = number::<u64>(e, "offset")?;
            }
            if let Some(e) = op.child(TNS, "totalCount") {
                args.total_count = boolean(e, "totalCount")?;
            }
            Ok(Call::List { collection, args })
        }
        Verb::Get => {
            check_children(op, name, &["id", "fields"], &[])?;
            Ok(Call::Get {
                collection,
                id: item_id(op, name)?,
                fields: fields_list(op)?,
            })
        }
        Verb::Create => {
            check_children(op, name, &["item"], &["item"])?;
            let items = op
                .children
                .iter()
                .map(|i| record(c, i))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Call::Create { collection, items })
        }
        Verb::Update => {
            check_children(op, name, &["id", "data"], &[])?;
            Ok(Call::Update {
                collection,
                id: item_id(op, name)?,
                patch: record(c, required(op, name, "data")?)?,
            })
        }
        Verb::Delete => {
            check_children(op, name, &["id"], &[])?;
            Ok(Call::Delete {
                collection,
                id: item_id(op, name)?,
            })
        }
        Verb::BulkUpdate => {
            check_children(op, name, &["keys", "filter", "data"], &[])?;
            Ok(Call::BulkUpdate {
                target: bulk_target(c, op)?,
                patch: record(c, required(op, name, "data")?)?,
                collection,
            })
        }
        Verb::BulkDelete => {
            check_children(op, name, &["keys", "filter"], &[])?;
            Ok(Call::BulkDelete {
                target: bulk_target(c, op)?,
                collection,
            })
        }
    }
}

/// Element-only content: every child is in the target namespace, one of
/// `allowed`, and appears at most once unless listed in `repeatable`.
fn check_children(
    el: &Element,
    what: &str,
    allowed: &[&str],
    repeatable: &[&str],
) -> Result<(), Fault> {
    if el.has_text() {
        return Err(Fault::invalid_request(format!(
            "'{what}' holds elements, not text"
        )));
    }
    let mut seen: Vec<&str> = Vec::new();
    for child in &el.children {
        if child.ns.as_deref() != Some(TNS) {
            return Err(Fault::invalid_request(format!(
                "element '{}' inside '{what}' must be in the namespace {TNS}",
                child.local
            )));
        }
        let n = child.local.as_str();
        if !allowed.contains(&n) {
            return Err(Fault::invalid_request(format!(
                "unexpected element '{n}' inside '{what}' (expected: {})",
                allowed.join(", ")
            )));
        }
        if !repeatable.contains(&n) {
            if seen.contains(&n) {
                return Err(Fault::invalid_request(format!(
                    "element '{n}' appears more than once inside '{what}'"
                )));
            }
            seen.push(n);
        }
    }
    Ok(())
}

fn required<'a>(el: &'a Element, what: &str, name: &str) -> Result<&'a Element, Fault> {
    el.child(TNS, name)
        .ok_or_else(|| Fault::invalid_request(format!("'{what}' needs an element '{name}'")))
}

fn item_id(op: &Element, what: &str) -> Result<Uuid, Fault> {
    let e = required(op, what, "id")?;
    Uuid::parse_str(e.trimmed()).map_err(|_| Fault::invalid_value("id", "item id must be a UUID"))
}

fn number<T: std::str::FromStr>(e: &Element, name: &str) -> Result<T, Fault> {
    e.trimmed()
        .parse::<T>()
        .map_err(|_| Fault::invalid_request(format!("'{name}' must be a non-negative integer")))
}

fn boolean(e: &Element, name: &str) -> Result<bool, Fault> {
    match e.trimmed() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(Fault::invalid_request(format!(
            "'{name}' must be true or false"
        ))),
    }
}

/// `<fields><field>a</field>...</fields>`; absent means every readable field.
fn fields_list(op: &Element) -> Result<Option<Vec<String>>, Fault> {
    let Some(f) = op.child(TNS, "fields") else {
        return Ok(None);
    };
    check_children(f, "fields", &["field"], &["field"])?;
    Ok(Some(
        f.children.iter().map(|e| e.trimmed().to_string()).collect(),
    ))
}

fn sort_key(s: &Element) -> Result<SortSpec, Fault> {
    check_children(s, "sort", &["field", "desc"], &[])?;
    let field = required(s, "sort", "field")?.trimmed().to_string();
    let desc = match s.child(TNS, "desc") {
        Some(d) => boolean(d, "desc")?,
        None => false,
    };
    Ok(SortSpec { field, desc })
}

/// `keys` xor `filter`. `None`: an empty key list (nothing to do, but the
/// permission is still checked).
fn bulk_target(c: &CollectionDef, op: &Element) -> Result<Option<Target>, Fault> {
    match (op.child(TNS, "keys"), op.child(TNS, "filter")) {
        (Some(_), Some(_)) | (None, None) => Err(Fault::new(
            400,
            "invalid_operation",
            "invalid operation: exactly one of 'keys' or 'filter' is required",
        )),
        (Some(keys), None) => {
            check_children(keys, "keys", &["key"], &["key"])?;
            let ids = keys
                .children
                .iter()
                .map(|k| {
                    Uuid::parse_str(k.trimmed())
                        .map_err(|_| Fault::invalid_value("keys", "every key must be a UUID"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok((!ids.is_empty()).then_some(Target::Ids(ids)))
        }
        (None, Some(f)) => Ok(Some(Target::Filter(filter(c, f)?))),
    }
}

// ------------------------------------------------------------- records

/// An item or a patch: one element per field.
fn record(c: &CollectionDef, el: &Element) -> Result<Record, Fault> {
    if el.has_text() {
        return Err(Fault::invalid_request(format!(
            "'{}' holds field elements, not text",
            el.local
        )));
    }
    let mut out = Record::new();
    for child in &el.children {
        if child.ns.as_deref() != Some(TNS) {
            return Err(Fault::invalid_request(format!(
                "field element '{}' must be in the namespace {TNS}",
                child.local
            )));
        }
        let name = child.local.as_str();
        // System columns are accepted here only so that the enforcement
        // point refuses them exactly like REST does.
        let info = field_info(c, name).ok_or_else(|| unknown_field(c, name))?;
        if out.contains_key(name) {
            return Err(Fault::invalid_request(format!(
                "field '{name}' appears more than once"
            )));
        }
        out.insert(name.to_string(), scalar_value(child, info.ty, name)?);
    }
    Ok(out)
}

fn scalar_value(e: &Element, ty: ochna_schema::FieldType, field: &str) -> Result<Value, Fault> {
    if !e.children.is_empty() {
        return Err(Fault::invalid_request(format!(
            "'{field}' holds a value, not elements"
        )));
    }
    if is_nil(e) {
        return Ok(Value::Null);
    }
    text_to_json(ty, field, &e.text)
}

fn unknown_field(c: &CollectionDef, field: &str) -> Fault {
    Fault::new(
        422,
        "unknown_field",
        format!("unknown field '{field}' in collection '{}'", c.name),
    )
}

// ------------------------------------------------------------- filters

/// The filter language: see [`crate::wsdl`] for the shape. The result goes
/// through the canonical JSON form, which applies the depth and size limits
/// of the filter parser.
pub fn filter(c: &CollectionDef, el: &Element) -> Result<Filter, Fault> {
    let f = filter_node(c, el, 1)?;
    Filter::from_json(&f.to_json()).map_err(|e| Fault::new(400, e.code(), e.to_string()))
}

fn filter_node(c: &CollectionDef, el: &Element, depth: usize) -> Result<Filter, Fault> {
    if depth > MAX_FILTER_DEPTH {
        return Err(Fault::new(
            400,
            "filter_too_deep",
            format!("filter is nested too deeply (max depth {MAX_FILTER_DEPTH})"),
        ));
    }
    if el.has_text() {
        return Err(Fault::invalid_request(format!(
            "'{}' holds filter elements, not text",
            el.local
        )));
    }
    let mut parts = Vec::new();
    for child in &el.children {
        if child.ns.as_deref() != Some(TNS) {
            return Err(Fault::invalid_request(format!(
                "filter element '{}' must be in the namespace {TNS}",
                child.local
            )));
        }
        match child.local.as_str() {
            n @ ("_and" | "_or") => {
                check_children(child, n, &["filter"], &["filter"])?;
                let list = child
                    .children
                    .iter()
                    .map(|f| filter_node(c, f, depth + 1))
                    .collect::<Result<Vec<_>, _>>()?;
                parts.push(if n == "_and" {
                    Filter::And(list)
                } else {
                    Filter::Or(list)
                });
            }
            "_not" => parts.push(Filter::Not(Box::new(filter_node(c, child, depth + 1)?))),
            name if name.starts_with('_') => {
                return Err(Fault::new(
                    400,
                    "invalid_operator",
                    format!(
                        "invalid operator: unknown logical operator '{name}' (expected _and, _or or _not)"
                    ),
                ));
            }
            name => {
                let info = field_info(c, name).ok_or_else(|| unknown_field(c, name))?;
                conditions(name, Scalar::of(info.ty), info.ty, child, &mut parts)?;
            }
        }
    }
    Ok(match parts.len() {
        1 => parts.pop().expect("one part"),
        _ => Filter::And(parts),
    })
}

fn conditions(
    field: &str,
    scalar: Scalar,
    ty: ochna_schema::FieldType,
    el: &Element,
    out: &mut Vec<Filter>,
) -> Result<(), Fault> {
    if el.has_text() || el.children.is_empty() {
        return Err(Fault::new(
            400,
            "invalid_filter",
            format!("invalid filter: field '{field}' needs at least one operator element"),
        ));
    }
    for opel in &el.children {
        if opel.ns.as_deref() != Some(TNS) {
            return Err(Fault::invalid_request(format!(
                "operator element '{}' must be in the namespace {TNS}",
                opel.local
            )));
        }
        let name = opel.local.as_str();
        if !scalar.operators().contains(&name) {
            let known = Scalar::ALL.iter().any(|s| s.operators().contains(&name));
            return Err(Fault::new(
                400,
                "invalid_operator",
                if known {
                    format!(
                        "invalid operator: operator {name} is not supported for field '{field}' of type {ty}"
                    )
                } else {
                    format!("invalid operator: unknown operator '{name}' on field '{field}'")
                },
            ));
        }
        let vt = scalar.field_type();
        let op = match operand_shape(name) {
            OperandShape::Value { nillable } => {
                if is_nil(opel) {
                    match (nillable, name) {
                        (true, "_eq") => Op::IsNull,
                        (true, _) => Op::NotNull,
                        (false, _) => {
                            return Err(Fault::invalid_value(
                                field,
                                format!(
                                    "invalid value for field '{field}': {name} cannot compare with null"
                                ),
                            ));
                        }
                    }
                } else {
                    if !opel.children.is_empty() {
                        return Err(Fault::invalid_request(format!(
                            "'{name}' holds a value, not elements"
                        )));
                    }
                    let v = text_to_json(vt, field, &opel.text)?;
                    match name {
                        "_eq" => Op::Eq(v),
                        "_neq" => Op::Neq(v),
                        "_lt" => Op::Lt(v),
                        "_lte" => Op::Lte(v),
                        "_gt" => Op::Gt(v),
                        "_gte" => Op::Gte(v),
                        "_contains" => Op::Contains(v),
                        "_icontains" => Op::IContains(v),
                        "_starts_with" => Op::StartsWith(v),
                        "_istarts_with" => Op::IStartsWith(v),
                        _ => Op::EndsWith(v),
                    }
                }
            }
            OperandShape::List => {
                check_children(opel, name, &["value"], &["value"])?;
                let list = opel
                    .children
                    .iter()
                    .map(|v| text_to_json(vt, field, &v.text))
                    .collect::<Result<Vec<_>, _>>()?;
                if list.len() > crate::types::MAX_IN_VALUES {
                    return Err(Fault::new(
                        400,
                        "limit_exceeded",
                        format!(
                            "field '{field}': {name} accepts at most {} values",
                            crate::types::MAX_IN_VALUES
                        ),
                    ));
                }
                if name == "_in" {
                    Op::In(list)
                } else {
                    Op::Nin(list)
                }
            }
            OperandShape::Range => {
                check_children(opel, name, &["from", "to"], &[])?;
                let from = text_to_json(vt, field, &required(opel, name, "from")?.text)?;
                let to = text_to_json(vt, field, &required(opel, name, "to")?.text)?;
                Op::Between(from, to)
            }
            OperandShape::Flag => {
                let b = boolean(opel, name)?;
                match name {
                    "_null" if b => Op::IsNull,
                    "_null" => Op::NotNull,
                    "_nnull" if b => Op::NotNull,
                    "_nnull" => Op::IsNull,
                    _ => Op::Empty(b),
                }
            }
        };
        out.push(Filter::Cond(Condition {
            field: field.to_string(),
            op,
        }));
    }
    Ok(())
}
