//! Value-table plumbing: which table stores which type, how a typed [`Bind`]
//! becomes a column of an `UNNEST` batch insert, and how a stored value is
//! rendered back to its canonical JSON form.
//!
//! Every SQL fragment here is a constant or derived from [`FieldType`]; user
//! data only ever travels as bind parameters.

use ochna_query::Bind;
use ochna_schema::FieldType;
use serde_json::Value as Json;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::Result;

/// The value table of a type. A closed set of constants, never user input.
pub fn table(ty: FieldType) -> &'static str {
    match ty {
        FieldType::String => "flex_v_string",
        FieldType::Text => "flex_v_text",
        FieldType::Integer => "flex_v_integer",
        FieldType::Bigint => "flex_v_bigint",
        FieldType::Boolean => "flex_v_boolean",
        FieldType::Decimal => "flex_v_decimal",
        FieldType::Timestamp => "flex_v_timestamp",
        FieldType::Uuid => "flex_v_uuid",
        FieldType::Json => "flex_v_json",
    }
}

/// SQL expression that renders column `col` of a value table as the canonical
/// JSON value (decimals as exact strings, timestamps as RFC 3339 UTC with
/// microseconds, uuids as text), identical to the typed-table output.
pub fn render_expr(ty: FieldType, col: &str) -> String {
    match ty {
        FieldType::Uuid => format!("to_jsonb({col}::text)"),
        FieldType::Decimal => format!("to_jsonb({col}::text)"),
        FieldType::Timestamp => format!(
            "to_jsonb(to_char({col} AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'))"
        ),
        _ => format!("to_jsonb({col})"),
    }
}

/// Canonical JSON form of a coerced value (what [`render_expr`] produces for
/// the stored value), used to build the projection without a round trip.
pub fn bind_to_json(b: &Bind) -> Json {
    match b {
        Bind::Text(s) | Bind::Numeric(s) | Bind::Timestamp(s) => Json::String(s.clone()),
        Bind::I64(i) => Json::from(*i),
        Bind::Bool(v) => Json::Bool(*v),
        Bind::Uuid(u) => Json::String(u.to_string()),
        Bind::Json(j) => j.clone(),
        Bind::UuidArray(_) | Bind::Null(_) => Json::Null,
    }
}

/// The type a JSON value is inferred to have when an undeclared attribute is
/// written. Deliberately conservative: only what the JSON syntax itself tells
/// us. A string is never guessed to be a uuid or a timestamp (declare those),
/// integers are `bigint` (so a later larger value does not force a retype) and
/// other numbers are `decimal`. `null` says nothing.
pub fn infer_type(v: &Json) -> Option<FieldType> {
    match v {
        Json::Null => None,
        Json::Bool(_) => Some(FieldType::Boolean),
        Json::Number(n) if n.is_i64() => Some(FieldType::Bigint),
        Json::Number(_) => Some(FieldType::Decimal),
        Json::String(s) if s.chars().count() <= ochna_schema::field::STRING_MAX_CHARS => {
            Some(FieldType::String)
        }
        Json::String(_) => Some(FieldType::Text),
        Json::Array(_) | Json::Object(_) => Some(FieldType::Json),
    }
}

/// One column of values for a batch insert.
enum Column {
    Text(Vec<String>),
    I32(Vec<i32>),
    I64(Vec<i64>),
    Bool(Vec<bool>),
    Uuid(Vec<Uuid>),
}

struct Batch {
    ty: FieldType,
    entity_ids: Vec<Uuid>,
    attr_ids: Vec<i32>,
    values: Column,
}

/// Rows to write into the value tables, grouped by table, written with one
/// `INSERT ... SELECT FROM UNNEST(...)` statement per table.
#[derive(Default)]
pub struct ValueBatches {
    batches: Vec<Batch>,
}

impl ValueBatches {
    pub fn is_empty(&self) -> bool {
        self.batches.is_empty()
    }

    /// Queue `value` for `(entity, attribute)`. `value` must already be coerced
    /// to `ty` in write mode (range checks done).
    pub fn push(&mut self, ty: FieldType, entity_id: Uuid, attr_id: i32, value: &Bind) {
        let idx = match self.batches.iter().position(|b| b.ty == ty) {
            Some(i) => i,
            None => {
                self.batches.push(Batch {
                    ty,
                    entity_ids: Vec::new(),
                    attr_ids: Vec::new(),
                    values: match ty {
                        FieldType::Integer => Column::I32(Vec::new()),
                        FieldType::Bigint => Column::I64(Vec::new()),
                        FieldType::Boolean => Column::Bool(Vec::new()),
                        FieldType::Uuid => Column::Uuid(Vec::new()),
                        _ => Column::Text(Vec::new()),
                    },
                });
                self.batches.len() - 1
            }
        };
        let b = &mut self.batches[idx];
        b.entity_ids.push(entity_id);
        b.attr_ids.push(attr_id);
        match (&mut b.values, value) {
            (Column::Text(v), Bind::Text(s) | Bind::Numeric(s) | Bind::Timestamp(s)) => {
                v.push(s.clone())
            }
            (Column::Text(v), Bind::Json(j)) => v.push(j.to_string()),
            (Column::I32(v), Bind::I64(i)) => v.push(i32::try_from(*i).unwrap_or_default()),
            (Column::I64(v), Bind::I64(i)) => v.push(*i),
            (Column::Bool(v), Bind::Bool(x)) => v.push(*x),
            (Column::Uuid(v), Bind::Uuid(u)) => v.push(*u),
            // coerce() always yields the matching bind for the field type.
            _ => unreachable!("bind does not match the column type of {ty}"),
        }
    }

    /// Write everything. With `upsert`, an existing `(entity, attribute)` value
    /// is replaced.
    pub async fn write(&self, conn: &mut PgConnection, upsert: bool) -> Result<()> {
        for b in &self.batches {
            let sql = insert_sql(b.ty, upsert);
            let q = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(&b.entity_ids)
                .bind(&b.attr_ids);
            let q = match &b.values {
                Column::Text(v) => q.bind(v),
                Column::I32(v) => q.bind(v),
                Column::I64(v) => q.bind(v),
                Column::Bool(v) => q.bind(v),
                Column::Uuid(v) => q.bind(v),
            };
            q.execute(&mut *conn).await?;
        }
        Ok(())
    }
}

fn insert_sql(ty: FieldType, upsert: bool) -> String {
    let (array_ty, select) = match ty {
        FieldType::String | FieldType::Text => ("text[]", "c"),
        FieldType::Integer => ("int4[]", "c"),
        FieldType::Bigint => ("int8[]", "c"),
        FieldType::Boolean => ("bool[]", "c"),
        FieldType::Uuid => ("uuid[]", "c"),
        FieldType::Decimal => ("text[]", "c::numeric"),
        FieldType::Timestamp => ("text[]", "c::timestamptz"),
        FieldType::Json => ("text[]", "c::jsonb"),
    };
    let on_conflict = if upsert {
        " ON CONFLICT (entity_id, attr_id) DO UPDATE SET value = EXCLUDED.value"
    } else {
        ""
    };
    format!(
        "INSERT INTO {} (entity_id, attr_id, value) \
         SELECT a, b, {select} FROM UNNEST($1::uuid[], $2::int4[], $3::{array_ty}) AS t(a, b, c){on_conflict}",
        table(ty)
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn inference_is_conservative() {
        assert_eq!(infer_type(&json!(true)), Some(FieldType::Boolean));
        assert_eq!(infer_type(&json!(5)), Some(FieldType::Bigint));
        assert_eq!(infer_type(&json!(5.5)), Some(FieldType::Decimal));
        assert_eq!(infer_type(&json!("x")), Some(FieldType::String));
        assert_eq!(infer_type(&json!("x".repeat(256))), Some(FieldType::Text));
        // never guessed from content
        assert_eq!(
            infer_type(&json!("2026-01-01T00:00:00Z")),
            Some(FieldType::String)
        );
        assert_eq!(
            infer_type(&json!("0b9ad1f5-6a8f-4e3b-9d0e-1f3c7a1b2c3d")),
            Some(FieldType::String)
        );
        assert_eq!(infer_type(&json!([1])), Some(FieldType::Json));
        assert_eq!(infer_type(&json!({"a": 1})), Some(FieldType::Json));
        assert_eq!(infer_type(&json!(null)), None);
        assert_eq!(infer_type(&json!(u64::MAX)), Some(FieldType::Decimal));
    }

    #[test]
    fn every_type_has_a_table_and_insert() {
        for ty in FieldType::ALL {
            assert!(table(ty).starts_with("flex_v_"));
            assert!(insert_sql(ty, true).contains("ON CONFLICT"));
            assert!(!insert_sql(ty, false).contains("ON CONFLICT"));
        }
    }
}
