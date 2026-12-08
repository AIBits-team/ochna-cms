//! Writing messages: responses (server side) and requests (client side, used
//! by tests and the parity helper). Both walk the same typed element layout
//! that [`crate::wsdl`] declares and [`crate::decode`] reads.

use ochna_query::{Filter, ItemVersion, Op, Target, WorkflowOp, ir::Record};
use ochna_schema::{CollectionDef, FieldType, SchemaSnapshot};
use serde_json::Value;

use crate::{
    call::{Call, Reply},
    names::{NS_XSI, SoapVersion, TNS, Verb, operation_name, response_name},
    types::{Scalar, field_info, fields_of, json_to_text},
    writer::Writer,
};

/// An envelope whose body is written by `body`.
fn envelope(version: SoapVersion, body: impl FnOnce(&mut Writer)) -> String {
    let mut w = Writer::compact();
    w.raw("<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
    w.open(
        "s:Envelope",
        &[("xmlns:s", version.envelope_ns()), ("xmlns:xsi", NS_XSI)],
    );
    w.open("s:Body", &[]);
    body(&mut w);
    w.finish()
}

/// One scalar element: text, or `xsi:nil` for NULL.
fn scalar(w: &mut Writer, name: &str, ty: FieldType, v: &Value) {
    match json_to_text(ty, v) {
        Some(text) => w.leaf(name, &[], &text),
        None => w.empty(name, &[("xsi:nil", "true")]),
    };
}

/// `<name>` holding the fields of `rec` in schema order (then any keys the
/// collection does not know, as text, so that a client can send them and see
/// the server refuse them).
fn write_record(w: &mut Writer, c: &CollectionDef, name: &str, rec: &Record) {
    w.open(name, &[]);
    for f in fields_of(c) {
        if let Some(v) = rec.get(f.name) {
            scalar(w, f.name, f.ty, v);
        }
    }
    for (k, v) in rec {
        if field_info(c, k).is_none() {
            scalar(w, k, FieldType::Text, v);
        }
    }
    w.close();
}

// ------------------------------------------------------------ responses

/// The success envelope answering `verb` on `collection`.
pub fn response_envelope(
    snapshot: &SchemaSnapshot,
    verb: Verb,
    collection: &str,
    reply: &Reply,
    version: SoapVersion,
) -> String {
    let c = snapshot.collection(collection);
    envelope(version, |w| {
        w.open(&response_name(verb, collection), &[("xmlns", TNS)]);
        match reply {
            Reply::Rows { rows, total_count } => {
                for row in rows {
                    match c {
                        Some(c) => write_record(w, c, "item", row),
                        None => {
                            w.empty("item", &[]);
                        }
                    }
                }
                if let Some(n) = total_count {
                    w.leaf("totalCount", &[], &n.to_string());
                }
            }
            Reply::Deleted(n) => {
                w.leaf("deleted", &[], &n.to_string());
            }
            Reply::Draft(info) => write_draft_info(w, info),
        }
    })
}

/// What is pending on an item: the same keys as the REST body, as elements.
fn write_draft_info(w: &mut Writer, info: &Record) {
    for (key, tag) in [
        ("id", "id"),
        ("version", "version"),
        ("created_at", "createdAt"),
        ("updated_at", "updatedAt"),
        ("created_by", "createdBy"),
        ("updated_by", "updatedBy"),
    ] {
        match info.get(key) {
            Some(Value::String(s)) => w.leaf(tag, &[], s),
            Some(Value::Number(n)) => w.leaf(tag, &[], &n.to_string()),
            _ => w.empty(tag, &[("xsi:nil", "true")]),
        };
    }
    if let Some(Value::Array(fields)) = info.get("changed_fields") {
        for f in fields.iter().filter_map(Value::as_str) {
            w.leaf("changedField", &[], f);
        }
    }
}

// ------------------------------------------------------------- requests

/// The request envelope for `call` (what a client generated from the WSDL
/// sends).
pub fn request_envelope(snapshot: &SchemaSnapshot, call: &Call, version: SoapVersion) -> String {
    let empty = CollectionDef::new(call.collection(), vec![]);
    let c = snapshot.collection(call.collection()).unwrap_or(&empty);
    envelope(version, |w| {
        write_operation(w, c, call);
    })
}

/// The operation element alone, with its namespace declared: the document an
/// XSD validator checks against the generated schema.
pub fn operation_document(snapshot: &SchemaSnapshot, call: &Call) -> String {
    let empty = CollectionDef::new(call.collection(), vec![]);
    let c = snapshot.collection(call.collection()).unwrap_or(&empty);
    let mut w = Writer::compact();
    w.raw("<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
    write_operation(&mut w, c, call);
    w.finish()
}

fn write_operation(w: &mut Writer, c: &CollectionDef, call: &Call) {
    let attrs: &[(&str, &str)] = &[("xmlns", TNS), ("xmlns:xsi", NS_XSI)];
    w.open(&operation_name(call.verb(), &c.name), attrs);
    match call {
        Call::List { args, .. } => {
            write_fields(w, args.fields.as_deref());
            if let Some(f) = &args.filter {
                w.open("filter", &[]);
                write_filter_content(w, c, f);
                w.close();
            }
            for s in &args.sort {
                w.open("sort", &[]);
                w.leaf("field", &[], &s.field);
                if s.desc {
                    w.leaf("desc", &[], "true");
                }
                w.close();
            }
            if let Some(l) = args.limit {
                w.leaf("limit", &[], &l.to_string());
            }
            if args.offset > 0 {
                w.leaf("offset", &[], &args.offset.to_string());
            }
            if args.total_count {
                w.leaf("totalCount", &[], "true");
            }
            write_version(w, args.version);
        }
        Call::Get {
            id,
            fields,
            version,
            ..
        } => {
            w.leaf("id", &[], &id.to_string());
            write_fields(w, fields.as_deref());
            write_version(w, *version);
        }
        Call::Create { items, .. } => {
            for i in items {
                write_record(w, c, "item", i);
            }
        }
        Call::Update {
            id,
            patch,
            expected_draft_version,
            ..
        } => {
            w.leaf("id", &[], &id.to_string());
            write_record(w, c, "data", patch);
            write_expected(w, *expected_draft_version);
        }
        Call::Draft { id, .. } => {
            w.leaf("id", &[], &id.to_string());
        }
        Call::Discard {
            id,
            expected_draft_version,
            ..
        } => {
            w.leaf("id", &[], &id.to_string());
            write_expected(w, *expected_draft_version);
        }
        Call::Delete { id, .. } => {
            w.leaf("id", &[], &id.to_string());
        }
        Call::BulkUpdate { target, patch, .. } => {
            write_target(w, c, target.as_ref());
            write_record(w, c, "data", patch);
        }
        Call::BulkDelete { target, .. } => write_target(w, c, target.as_ref()),
        Call::Workflow { id, op, .. } => {
            w.leaf("id", &[], &id.to_string());
            match op {
                WorkflowOp::Publish {
                    expected_draft_version,
                } => write_expected(w, *expected_draft_version),
                WorkflowOp::Unpublish { archive } => {
                    if *archive {
                        w.leaf("archive", &[], "true");
                    }
                }
                WorkflowOp::Schedule {
                    publish_at,
                    unpublish_at,
                } => {
                    for (tag, v) in [("publishAt", publish_at), ("unpublishAt", unpublish_at)] {
                        match v {
                            None => {}
                            Some(None) => {
                                w.empty(tag, &[("xsi:nil", "true")]);
                            }
                            Some(Some(t)) => {
                                w.leaf(tag, &[], t);
                            }
                        }
                    }
                }
            }
        }
    }
    w.close();
}

fn write_version(w: &mut Writer, version: ItemVersion) {
    if version == ItemVersion::Draft {
        w.leaf("version", &[], "draft");
    }
}

fn write_expected(w: &mut Writer, expected: Option<i64>) {
    if let Some(n) = expected {
        w.leaf("expectedDraftVersion", &[], &n.to_string());
    }
}

fn write_fields(w: &mut Writer, fields: Option<&[String]>) {
    if let Some(list) = fields {
        w.open("fields", &[]);
        for f in list {
            w.leaf("field", &[], f);
        }
        w.close();
    }
}

fn write_target(w: &mut Writer, c: &CollectionDef, target: Option<&Target>) {
    match target {
        // an empty key list
        None => {
            w.empty("keys", &[]);
        }
        Some(Target::Ids(ids)) => {
            w.open("keys", &[]);
            for id in ids {
                w.leaf("key", &[], &id.to_string());
            }
            w.close();
        }
        Some(Target::Id(id)) => {
            w.open("keys", &[]);
            w.leaf("key", &[], &id.to_string());
            w.close();
        }
        Some(Target::Filter(f)) => {
            w.open("filter", &[]);
            write_filter_content(w, c, f);
            w.close();
        }
    }
}

/// Conditions on one field, in the order first seen.
struct FieldGroup<'a> {
    field: &'a str,
    ops: Vec<&'a Op>,
}

/// The children of a `filter` / `_not` / `_and` entry for `f`. The schema
/// mirrors a JSON object (each key at most once), so a conjunction is
/// flattened and its conditions are grouped per field; a second `_or`, a
/// second `_not` or a repeated operator on a field goes into an `_and` list,
/// which means the same.
fn write_filter_content(w: &mut Writer, c: &CollectionDef, f: &Filter) {
    let mut parts: Vec<&Filter> = Vec::new();
    flatten(f, &mut parts);
    let mut groups: Vec<FieldGroup<'_>> = Vec::new();
    let mut or: Option<&Filter> = None;
    let mut not: Option<&Filter> = None;
    let mut extra: Vec<&Filter> = Vec::new();
    for p in parts {
        match p {
            Filter::Cond(cond) => {
                let at = groups.iter().position(|g| g.field == cond.field);
                match at {
                    Some(i) if groups[i].ops.iter().any(|o| o.name() == cond.op.name()) => {
                        extra.push(p)
                    }
                    Some(i) => groups[i].ops.push(&cond.op),
                    None => groups.push(FieldGroup {
                        field: &cond.field,
                        ops: vec![&cond.op],
                    }),
                }
            }
            Filter::Or(_) if or.is_none() => or = Some(p),
            Filter::Not(_) if not.is_none() => not = Some(p),
            other => extra.push(other),
        }
    }
    for g in groups {
        let ty = field_info(c, g.field)
            .map(|i| i.ty)
            .unwrap_or(FieldType::Text);
        w.open(g.field, &[]);
        for op in g.ops {
            write_op(w, Scalar::of(ty).field_type(), op);
        }
        w.close();
    }
    if let Some(Filter::Or(list)) = or {
        w.open("_or", &[]);
        for p in list {
            w.open("filter", &[]);
            write_filter_content(w, c, p);
            w.close();
        }
        w.close();
    }
    if let Some(Filter::Not(inner)) = not {
        w.open("_not", &[]);
        write_filter_content(w, c, inner);
        w.close();
    }
    if !extra.is_empty() {
        w.open("_and", &[]);
        for p in extra {
            w.open("filter", &[]);
            write_filter_content(w, c, p);
            w.close();
        }
        w.close();
    }
}

/// `And` nodes are transparent: their children are siblings.
fn flatten<'a>(f: &'a Filter, out: &mut Vec<&'a Filter>) {
    match f {
        Filter::And(parts) => parts.iter().for_each(|p| flatten(p, out)),
        other => out.push(other),
    }
}

fn write_op(w: &mut Writer, vt: FieldType, op: &Op) {
    let name = op.name();
    match op {
        Op::Eq(v)
        | Op::Neq(v)
        | Op::Lt(v)
        | Op::Lte(v)
        | Op::Gt(v)
        | Op::Gte(v)
        | Op::Contains(v)
        | Op::IContains(v)
        | Op::StartsWith(v)
        | Op::IStartsWith(v)
        | Op::EndsWith(v) => scalar(w, name, vt, v),
        Op::In(list) | Op::Nin(list) => {
            w.open(name, &[]);
            for v in list {
                scalar(w, "value", vt, v);
            }
            w.close();
        }
        Op::Between(a, b) => {
            w.open(name, &[]);
            scalar(w, "from", vt, a);
            scalar(w, "to", vt, b);
            w.close();
        }
        Op::IsNull | Op::NotNull => {
            w.leaf(name, &[], "true");
        }
        Op::Empty(b) => {
            w.leaf(name, &[], if *b { "true" } else { "false" });
        }
    }
}

#[cfg(test)]
mod tests {
    use ochna_schema::FieldDef;
    use serde_json::json;
    use uuid::Uuid;

    use super::*;
    use crate::{
        call::ListArgs, config::Limits, decode::decode, envelope::parse_envelope,
        names::parse_operation,
    };

    fn snapshot() -> SchemaSnapshot {
        SchemaSnapshot::new(
            1,
            [CollectionDef::new(
                "article",
                vec![
                    FieldDef::new("title", FieldType::String).not_null(),
                    FieldDef::new("body", FieldType::Text),
                    FieldDef::new("views", FieldType::Integer),
                    FieldDef::new("price", FieldType::Decimal),
                    FieldDef::new("meta", FieldType::Json),
                    FieldDef::new("live", FieldType::Boolean),
                ],
            )],
        )
    }

    fn rec(v: Value) -> Record {
        v.as_object().cloned().unwrap()
    }

    /// Encode a call as a client would, decode it as the server does.
    fn round_trip(call: Call) {
        let snap = snapshot();
        for v in [SoapVersion::V11, SoapVersion::V12] {
            let xml = request_envelope(&snap, &call, v);
            let env = parse_envelope(xml.as_bytes(), &Limits::default()).unwrap();
            let (verb, coll) = parse_operation(&env.operation.local).unwrap();
            let decoded = decode(&snap, verb, coll, &env.operation).unwrap();
            assert_eq!(canon(&decoded), canon(&call), "{xml}");
        }
    }

    /// The call with every filter in a canonical form: conjunctions are
    /// flattened and their parts sorted (the encoder groups conditions by
    /// field, which keeps the meaning but not the order).
    fn canon(call: &Call) -> Call {
        fn f(x: &Filter) -> Filter {
            let mut parts = Vec::new();
            flatten(x, &mut parts);
            let mut parts: Vec<Filter> = parts
                .into_iter()
                .map(|p| match p {
                    Filter::Or(l) => Filter::Or(l.iter().map(f).collect()),
                    Filter::Not(i) => Filter::Not(Box::new(f(i))),
                    other => other.clone(),
                })
                .collect();
            parts.sort_by_key(|p| p.to_json().to_string());
            Filter::And(parts)
        }
        let mut c = call.clone();
        match &mut c {
            Call::List { args, .. } => args.filter = args.filter.as_ref().map(f),
            Call::BulkUpdate { target, .. } | Call::BulkDelete { target, .. } => {
                if let Some(Target::Filter(x)) = target {
                    *x = f(x);
                }
            }
            _ => {}
        }
        c
    }

    fn filter(v: Value) -> Filter {
        Filter::from_json(&v).unwrap()
    }

    #[test]
    fn every_call_survives_encode_and_decode() {
        let id = Uuid::new_v4();
        let col = || "article".to_string();
        round_trip(Call::Get {
            collection: col(),
            id,
            fields: Some(vec!["title".into()]),
            version: ItemVersion::Published,
        });
        round_trip(Call::Get {
            collection: col(),
            id,
            fields: None,
            version: ItemVersion::Draft,
        });
        round_trip(Call::Delete {
            collection: col(),
            id,
        });
        round_trip(Call::Create {
            collection: col(),
            items: vec![
                rec(
                    json!({"title": "a <&> \"q\"", "views": 3, "price": "12.50", "live": true, "meta": {"k": [1, null]}}),
                ),
                rec(json!({"title": "b", "body": null})),
            ],
        });
        round_trip(Call::Update {
            collection: col(),
            id,
            patch: rec(json!({"body": null, "views": -4})),
            expected_draft_version: Some(12),
        });
        round_trip(Call::Update {
            collection: col(),
            id,
            patch: rec(json!({"views": 1})),
            expected_draft_version: None,
        });
        round_trip(Call::BulkUpdate {
            collection: col(),
            target: Some(Target::Ids(vec![id, Uuid::new_v4()])),
            patch: rec(json!({"live": false})),
        });
        round_trip(Call::BulkUpdate {
            collection: col(),
            target: None,
            patch: rec(json!({"live": false})),
        });
        round_trip(Call::BulkDelete {
            collection: col(),
            target: Some(Target::Filter(filter(json!({"views": {"_lt": 5}})))),
        });
        round_trip(Call::BulkDelete {
            collection: col(),
            target: None,
        });
        round_trip(Call::List {
            collection: col(),
            args: ListArgs::default(),
        });
        round_trip(Call::List {
            collection: col(),
            args: ListArgs {
                fields: Some(vec!["title".into(), "id".into()]),
                filter: Some(filter(json!({
                    "_or": [
                        {"title": {"_icontains": "x"}, "views": {"_between": [1, 9]}},
                        {"_not": {"live": true}},
                        {"body": null},
                        {"meta": {"_contains": {"k": 1}}},
                    ],
                    "id": {"_nin": [Uuid::new_v4().to_string()]},
                    "price": {"_gte": "1.5", "_neq": null},
                    "created_at": {"_gt": "2026-01-01T00:00:00Z"},
                    "title": {"_empty": false, "_in": ["a", "b"]},
                }))),
                sort: vec![
                    ochna_query::SortSpec::desc("created_at"),
                    ochna_query::SortSpec::asc("title"),
                ],
                limit: Some(25),
                offset: 50,
                total_count: true,
                version: ItemVersion::Draft,
            },
        });
    }

    #[test]
    fn responses_are_typed_and_in_schema_order() {
        let snap = snapshot();
        let reply = Reply::Rows {
            rows: vec![rec(json!({
                "views": 3, "title": "x<y", "id": "00000000-0000-0000-0000-000000000001",
                "body": null, "meta": {"a": 1}
            }))],
            total_count: Some(9),
        };
        let xml = response_envelope(&snap, Verb::List, "article", &reply, SoapVersion::V11);
        let env = parse_envelope(xml.as_bytes(), &Limits::default()).unwrap();
        let op = &env.operation;
        assert!(op.is(TNS, "list_articleResponse"));
        let item = &op.children[0];
        let names: Vec<&str> = item.children.iter().map(|c| c.local.as_str()).collect();
        assert_eq!(names, ["id", "title", "body", "views", "meta"]);
        assert_eq!(item.children[1].text, "x<y");
        assert!(crate::fault::is_nil(&item.children[2]));
        assert_eq!(item.children[4].text, r#"{"a":1}"#);
        assert_eq!(op.children[1].text, "9");
        let del = response_envelope(
            &snap,
            Verb::Delete,
            "article",
            &Reply::Deleted(2),
            SoapVersion::V12,
        );
        assert!(del.contains("<deleted>2</deleted>"));
    }
}
