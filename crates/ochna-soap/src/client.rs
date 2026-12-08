//! The client side of a conversation: reading responses. Used by tests and by
//! the [`parity`](crate::parity) helper; a real client would be generated
//! from the WSDL instead.

use ochna_query::ir::Record;
use ochna_schema::{CollectionDef, FieldType, SchemaSnapshot};
use serde_json::Value;

use crate::{
    call::Reply,
    config::Limits,
    fault::{Fault, is_nil},
    names::{NS_ENV11, NS_ENV12, TNS},
    types::{field_info, text_to_json},
    xml::{self, Element},
};

/// Parse a response body: the reply, or the fault it carries.
pub fn parse_response(
    snapshot: &SchemaSnapshot,
    collection: &str,
    body: &[u8],
) -> Result<Reply, Fault> {
    let limits = Limits {
        max_body_bytes: usize::MAX,
        max_elements: usize::MAX,
        ..Limits::default()
    };
    let env = xml::parse(body, &limits)?;
    let ns = env.ns.as_deref().unwrap_or_default();
    if env.local != "Envelope" || (ns != NS_ENV11 && ns != NS_ENV12) {
        return Err(Fault::new(
            500,
            "internal_error",
            "the response is not a SOAP envelope",
        ));
    }
    let content = env
        .children
        .iter()
        .find(|c| c.local == "Body")
        .and_then(|b| b.children.first())
        .ok_or_else(|| Fault::new(500, "internal_error", "the response has no body"))?;
    if content.local == "Fault" && content.ns.as_deref() == Some(ns) {
        return Err(Fault::from_element(content));
    }
    if content.local.starts_with("draft_") {
        return Ok(Reply::Draft(read_draft_info(content)));
    }
    let empty = CollectionDef::new(collection, vec![]);
    let c = snapshot.collection(collection).unwrap_or(&empty);
    let mut rows = Vec::new();
    let mut total_count = None;
    let mut deleted = None;
    for child in &content.children {
        match child.local.as_str() {
            "item" => rows.push(read_record(c, child)?),
            "totalCount" => total_count = child.trimmed().parse().ok(),
            "deleted" => deleted = child.trimmed().parse().ok(),
            _ => {}
        }
    }
    Ok(match deleted {
        Some(n) => Reply::Deleted(n),
        None => Reply::Rows { rows, total_count },
    })
}

/// The `draft_<collection>` response as the REST body's record.
fn read_draft_info(el: &Element) -> Record {
    let mut rec = Record::new();
    let mut changed = Vec::new();
    for f in &el.children {
        let key = match f.local.as_str() {
            "createdAt" => "created_at",
            "updatedAt" => "updated_at",
            "createdBy" => "created_by",
            "updatedBy" => "updated_by",
            "changedField" => {
                changed.push(Value::String(f.trimmed().to_string()));
                continue;
            }
            other => other,
        };
        let v = if is_nil(f) {
            Value::Null
        } else if key == "version" {
            f.trimmed().parse::<i64>().map_or(Value::Null, Value::from)
        } else {
            Value::String(f.trimmed().to_string())
        };
        rec.insert(key.to_string(), v);
    }
    rec.insert("changed_fields".into(), Value::Array(changed));
    rec
}

fn read_record(c: &CollectionDef, el: &Element) -> Result<Record, Fault> {
    let mut rec = Record::new();
    for f in &el.children {
        if f.ns.as_deref() != Some(TNS) {
            continue;
        }
        let ty = field_info(c, &f.local).map_or(FieldType::Text, |i| i.ty);
        let v = if is_nil(f) {
            Value::Null
        } else {
            text_to_json(ty, &f.local, &f.text)?
        };
        rec.insert(f.local.clone(), v);
    }
    Ok(rec)
}
