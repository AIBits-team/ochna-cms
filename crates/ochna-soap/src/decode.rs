//! Requests: the operation element of an envelope to a [`Call`].
//!
//! Decoding is typed by the live schema (the operation names a collection,
//! the field elements name its fields) and checks only what XML adds on top
//! of the IR: element names, namespaces, duplicates, and the text form of
//! values. Everything semantic (unknown field in a *value*, allowed fields,
//! ranges, filters against the permission) is left to `ochna-query` and the
//! enforcement point, so SOAP and REST produce the same errors.

use ochna_query::{
    Condition, Filter, ItemVersion, MAX_FILTER_DEPTH, Op, SortSpec, Target, WorkflowOp,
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
                &[
                    "fields",
                    "filter",
                    "sort",
                    "limit",
                    "offset",
                    "totalCount",
                    "version",
                ],
                &["sort"],
            )?;
            let mut args = ListArgs {
                version: item_version(op)?,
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
            check_children(op, name, &["id", "fields", "version"], &[])?;
            Ok(Call::Get {
                collection,
                id: item_id(op, name)?,
                fields: fields_list(op)?,
                version: item_version(op)?,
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
            check_children(op, name, &["id", "data", "expectedDraftVersion"], &[])?;
            Ok(Call::Update {
                collection,
                id: item_id(op, name)?,
                patch: record(c, required(op, name, "data")?)?,
                expected_draft_version: expected_version(op)?,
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
        Verb::Publish | Verb::Unpublish | Verb::Schedule | Verb::Draft | Verb::Discard => {
            if !c.has_workflow() {
                return Err(Fault::new(
                    422,
                    "workflow_not_enabled",
                    format!(
                        "'{}' has no content workflow: turn it on with \"workflow\": \"draft_publish\" on the collection",
                        c.name
                    ),
                ));
            }
            let op_kind = match verb {
                Verb::Draft => {
                    check_children(op, name, &["id"], &[])?;
                    return Ok(Call::Draft {
                        collection,
                        id: item_id(op, name)?,
                    });
                }
                Verb::Discard => {
                    check_children(op, name, &["id", "expectedDraftVersion"], &[])?;
                    return Ok(Call::Discard {
                        collection,
                        id: item_id(op, name)?,
                        expected_draft_version: expected_version(op)?,
                    });
                }
                Verb::Publish => {
                    check_children(op, name, &["id", "expectedDraftVersion"], &[])?;
                    WorkflowOp::Publish {
                        expected_draft_version: expected_version(op)?,
                    }
                }
                Verb::Unpublish => {
                    check_children(op, name, &["id", "archive"], &[])?;
                    let archive = match op.child(TNS, "archive") {
                        Some(e) => boolean(e, "archive")?,
                        None => false,
                    };
                    WorkflowOp::Unpublish { archive }
                }
                _ => {
                    check_children(op, name, &["id", "publishAt", "unpublishAt"], &[])?;
                    // absent: leave alone; xsi:nil: clear; text: set
                    let date = |tag: &str| -> Option<Option<String>> {
                        op.child(TNS, tag).map(|e| {
                            if is_nil(e) {
                                None
                            } else {
                                Some(e.trimmed().to_string())
                            }
                        })
                    };
                    WorkflowOp::Schedule {
                        publish_at: date("publishAt"),
                        unpublish_at: date("unpublishAt"),
                    }
                }
            };
            Ok(Call::Workflow {
                collection,
                id: item_id(op, name)?,
                op: op_kind,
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

/// The optional `version` element: `published` (default) or `draft`.
fn item_version(op: &Element) -> Result<ItemVersion, Fault> {
    match op.child(TNS, "version") {
        None => Ok(ItemVersion::Published),
        Some(e) => ItemVersion::parse(e.trimmed()).ok_or_else(|| {
            Fault::invalid_value("version", "version must be 'published' or 'draft'")
        }),
    }
}

/// The optional `expectedDraftVersion` element.
fn expected_version(op: &Element) -> Result<Option<i64>, Fault> {
    op.child(TNS, "expectedDraftVersion")
        .map(|e| {
            e.trimmed().parse::<i64>().map_err(|_| {
                Fault::invalid_value(
                    "expectedDraftVersion",
                    "expectedDraftVersion must be an integer",
                )
            })
        })
        .transpose()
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

/// One value of an `_in` / `_nin` list or one bound of `_between`. REST refuses
/// `null` there (`invalid_value`); an `xsi:nil` element must not be read as the
/// empty string.
fn list_operand(
    vt: ochna_schema::FieldType,
    field: &str,
    op: &str,
    e: &Element,
) -> Result<Value, Fault> {
    if is_nil(e) {
        return Err(Fault::invalid_value(
            field,
            format!("invalid value for field '{field}': {op} cannot contain null"),
        ));
    }
    text_to_json(vt, field, &e.text)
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
                    .map(|v| list_operand(vt, field, name, v))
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
                let from = list_operand(vt, field, name, required(opel, name, "from")?)?;
                let to = list_operand(vt, field, name, required(opel, name, "to")?)?;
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

#[cfg(test)]
mod tests {
    use ochna_schema::{FieldDef, FieldType};
    use serde_json::json;

    use super::*;
    use crate::{config::Limits, xml};

    fn snapshot() -> SchemaSnapshot {
        SchemaSnapshot::new(
            1,
            [CollectionDef::new(
                "post",
                vec![
                    FieldDef::new("title", FieldType::String),
                    FieldDef::new("views", FieldType::Integer),
                    FieldDef::new("meta", FieldType::Json),
                ],
            )],
        )
    }

    fn go(verb: Verb, xml_body: &str) -> Result<Call, Fault> {
        let op = xml::parse(xml_body.as_bytes(), &Limits::default()).unwrap();
        decode(&snapshot(), verb, "post", &op)
    }

    fn codes(verb: Verb, body: &str) -> (u16, String) {
        let f = go(verb, body).unwrap_err();
        (f.status, f.code)
    }

    const NS: &str = "xmlns=\"urn:ochna:soap:v1\"";

    #[test]
    fn a_list_request_decodes_every_part() {
        let c = go(
            Verb::List,
            &format!(
                "<list_post {NS}><fields><field>title</field></fields>\
                 <filter><views><_gt>1</_gt><_lt>9</_lt></views><title><_eq xmlns:i=\"http://www.w3.org/2001/XMLSchema-instance\" i:nil=\"true\"/></title></filter>\
                 <sort><field>views</field><desc>1</desc></sort><limit>5</limit><offset>2</offset><totalCount>true</totalCount></list_post>"
            ),
        )
        .unwrap();
        let Call::List { collection, args } = c else {
            panic!()
        };
        assert_eq!(collection, "post");
        assert_eq!(args.fields, Some(vec!["title".to_string()]));
        assert_eq!(args.sort, vec![SortSpec::desc("views")]);
        assert_eq!(
            (args.limit, args.offset, args.total_count),
            (Some(5), 2, true)
        );
        assert_eq!(
            args.filter.unwrap().to_json(),
            json!({"_and": [{"views": {"_gt": 1}}, {"views": {"_lt": 9}}, {"title": {"_null": true}}]})
        );
    }

    #[test]
    fn structure_errors_use_the_rest_codes() {
        assert_eq!(
            codes(Verb::List, "<list_post xmlns=\"urn:other\"/>"),
            (400, "invalid_request".into())
        );
        assert_eq!(
            codes(Verb::List, &format!("<list_post {NS}>text</list_post>")),
            (400, "invalid_request".into())
        );
        assert_eq!(
            codes(
                Verb::List,
                &format!("<list_post {NS}><limit>x</limit></list_post>")
            ),
            (400, "invalid_request".into())
        );
        assert_eq!(
            codes(
                Verb::List,
                &format!("<list_post {NS}><limit>1</limit><limit>2</limit></list_post>")
            ),
            (400, "invalid_request".into())
        );
        assert_eq!(
            codes(
                Verb::Get,
                &format!("<get_post {NS}><id>zzz</id></get_post>")
            ),
            (400, "invalid_value".into())
        );
        assert_eq!(
            codes(Verb::BulkDelete, &format!("<bulkDelete_post {NS}/>")),
            (400, "invalid_operation".into())
        );
        assert_eq!(
            codes(
                Verb::BulkDelete,
                &format!("<bulkDelete_post {NS}><keys/><filter/></bulkDelete_post>")
            ),
            (400, "invalid_operation".into())
        );
        assert_eq!(
            codes(
                Verb::Update,
                &format!("<update_post {NS}><id>{}</id></update_post>", Uuid::nil())
            ),
            (400, "invalid_request".into())
        );
        // unknown collection
        let op = xml::parse(format!("<list_x {NS}/>").as_bytes(), &Limits::default()).unwrap();
        let f = decode(&snapshot(), Verb::List, "x", &op).unwrap_err();
        assert_eq!((f.status, f.code.as_str()), (404, "unknown_collection"));
    }

    #[test]
    fn filter_errors_match_the_query_layer() {
        let f = |inner: &str| {
            codes(
                Verb::List,
                &format!("<list_post {NS}><filter>{inner}</filter></list_post>"),
            )
        };
        assert_eq!(
            f("<nope><_eq>1</_eq></nope>"),
            (422, "unknown_field".into())
        );
        assert_eq!(
            f("<views><_icontains>1</_icontains></views>"),
            (400, "invalid_operator".into())
        );
        assert_eq!(
            f("<views><_bogus>1</_bogus></views>"),
            (400, "invalid_operator".into())
        );
        assert_eq!(f("<_wat/>"), (400, "invalid_operator".into()));
        assert_eq!(f("<views/>"), (400, "invalid_filter".into()));
        assert_eq!(
            f("<views><_gt>x</_gt></views>"),
            (400, "invalid_value".into())
        );
        assert_eq!(
            f(
                "<views><_gt xmlns:i=\"http://www.w3.org/2001/XMLSchema-instance\" i:nil=\"true\"/></views>"
            ),
            (400, "invalid_value".into())
        );
        assert_eq!(
            f("<views><_between><from>1</from></_between></views>"),
            (400, "invalid_request".into())
        );
        assert_eq!(
            f("<meta><_in><value>1</value></_in></meta>"),
            (400, "invalid_operator".into())
        );
        // a nil list value or bound is a null: refused as REST does, never read as ""
        let nil = "<value xmlns:i=\"http://www.w3.org/2001/XMLSchema-instance\" i:nil=\"true\"/>";
        assert_eq!(
            f(&format!("<title><_in>{nil}<value>a</value></_in></title>")),
            (400, "invalid_value".into())
        );
        assert_eq!(
            f(&format!(
                "<title><_nin><value>a</value>{nil}</_nin></title>"
            )),
            (400, "invalid_value".into())
        );
        assert_eq!(
            f(
                "<views><_between><from xmlns:i=\"http://www.w3.org/2001/XMLSchema-instance\" i:nil=\"true\"/><to>3</to></_between></views>"
            ),
            (400, "invalid_value".into())
        );
        let deep = format!("{}{}", "<_not>".repeat(20), "</_not>".repeat(20));
        assert_eq!(f(&deep), (400, "filter_too_deep".into()));
        let many = "<value>1</value>".repeat(1001);
        assert_eq!(
            f(&format!("<views><_in>{many}</_in></views>")),
            (400, "limit_exceeded".into())
        );
    }

    #[test]
    fn records_are_typed_by_the_schema() {
        let c = go(
            Verb::Create,
            &format!(
                "<create_post {NS}><item><title> padded </title><views> 5 </views><meta>{{\"a\":[1]}}</meta></item><item/></create_post>"
            ),
        )
        .unwrap();
        let Call::Create { items, .. } = c else {
            panic!()
        };
        assert_eq!(items[0]["title"], json!(" padded "), "text is not trimmed");
        assert_eq!(items[0]["views"], json!(5));
        assert_eq!(items[0]["meta"], json!({"a": [1]}));
        assert!(items[1].is_empty());
        // system columns reach the enforcement point, which refuses them like REST
        let c = go(
            Verb::Update,
            &format!(
                "<update_post {NS}><id>{0}</id><data><id>{0}</id></data></update_post>",
                Uuid::nil()
            ),
        )
        .unwrap();
        assert!(matches!(c, Call::Update { patch, .. } if patch.contains_key("id")));
        assert_eq!(
            codes(
                Verb::Create,
                &format!("<create_post {NS}><item><zzz>1</zzz></item></create_post>")
            ),
            (422, "unknown_field".into())
        );
        assert_eq!(
            codes(
                Verb::Create,
                &format!("<create_post {NS}><item><views>x</views></item></create_post>")
            ),
            (400, "invalid_value".into())
        );
        assert_eq!(
            codes(
                Verb::Create,
                &format!("<create_post {NS}><item><title><b/></title></item></create_post>")
            ),
            (400, "invalid_request".into())
        );
    }
}
