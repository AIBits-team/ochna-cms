//! Turning what a protocol returned into something comparable.
//!
//! Protocol idioms that are *not* differences are removed here, once and for
//! every scenario, and they are listed in [`NORMALISATIONS`] (and in the
//! report) so that nothing is normalised silently:
//!
//! * ids become labels (`$row:key`, `$user:name`, `$new:N` for rows created
//!   during the run), so random ids never differ between runs;
//! * `created_at` / `updated_at` become `<ts>` (they are the server's clock);
//! * `bigint` is compared as a decimal string (REST and GraphQL write a JSON
//!   number, XML text is a string), `integer` as a number, `timestamp` as an
//!   instant in UTC with microseconds (`Z` and `+00:00` are the same instant);
//! * an unordered list (no `sort`), and the rows of a bulk write, are compared
//!   as sets: the order of PostgreSQL's answer is not part of the contract.

use std::collections::BTreeMap;

use chrono::{DateTime, SecondsFormat, Utc};
use ochna_schema::{CollectionDef, FieldType, SchemaSnapshot};
use serde_json::{Map, Value as Json};

/// What [`Normaliser`] does, for the report.
pub const NORMALISATIONS: &[(&str, &str)] = &[
    (
        "ids",
        "ids are replaced by labels (`$row:key`, `$user:name`, `$new:N` for rows created in the run)",
    ),
    (
        "system timestamps",
        "`created_at`, `updated_at` and (content workflow) `published_at` are the server's clock and compare as `<ts>`; `publish_at` and `unpublish_at` are set by the caller and compare as instants; in the description of a pending draft version (ADR-017) the `version` token and the actors (`created_by`, `updated_by`) compare as `<v>` and `<actor>`",
    ),
    (
        "bigint, integer",
        "compared as numbers (a `bigint` may be a JSON number or XML text)",
    ),
    (
        "timestamp",
        "compared as the same instant in UTC (`Z` or an offset)",
    ),
    (
        "json fields",
        "SOAP carries a `json` value as JSON text (docs/soap.md, known limits); the SOAP helper parses it and the value is compared as JSON. The `write.types.json_shapes` scenario pins every JSON shape, `null` included",
    ),
    (
        "decimal",
        "a decimal is a string in REST and GraphQL and XML text in SOAP; a JSON number is rendered as its string",
    ),
    (
        "row order",
        "a list without `sort` and the rows of a bulk write compare as sets; a sorted list compares in order",
    ),
    (
        "`get` of a missing row",
        "REST 404 `not_found`, GraphQL `null` and SOAP fault `not_found` are all `null` (as in the parity helpers)",
    ),
    (
        "deletes",
        "REST 204, GraphQL the row or a count, SOAP a count: all compare as `null`; the effect is compared by the post-state",
    ),
    (
        "write responses",
        "projected onto the fields the operation asked for (GraphQL must name its fields)",
    ),
];

/// Maps ids to labels for one run.
pub struct Normaliser {
    labels: BTreeMap<String, String>,
    next_new: usize,
}

impl Normaliser {
    pub fn new(rows: &BTreeMap<String, String>, users: &BTreeMap<String, String>) -> Self {
        let mut labels = BTreeMap::new();
        for (k, id) in rows {
            labels.insert(id.clone(), format!("$row:{k}"));
        }
        for (k, id) in users {
            labels.insert(id.clone(), format!("$user:{k}"));
        }
        Normaliser {
            labels,
            next_new: 1,
        }
    }

    /// Normalise `data`: `null`, one row or an array of rows of `collection`.
    /// `ordered`: the order of the rows is part of the result.
    pub fn data(
        &mut self,
        snapshot: &SchemaSnapshot,
        collection: &str,
        data: &Json,
        ordered: bool,
    ) -> Json {
        let def = snapshot.collection(collection);
        match data {
            Json::Array(rows) => Json::Array(self.rows(def, rows, ordered)),
            Json::Object(_) => self
                .rows(def, std::slice::from_ref(data), true)
                .pop()
                .unwrap_or(Json::Null),
            other => other.clone(),
        }
    }

    fn rows(&mut self, def: Option<&CollectionDef>, rows: &[Json], ordered: bool) -> Vec<Json> {
        // First pass: everything but the ids of rows we have not seen.
        let mut masked: Vec<(Json, Option<String>)> =
            rows.iter().map(|r| self.row(def, r)).collect();
        if !ordered {
            masked.sort_by_key(|(r, _)| r.to_string());
        }
        masked
            .into_iter()
            .map(|(mut row, fresh)| {
                if let Some(real) = fresh {
                    let label = self.fresh_label(&real);
                    if let Some(o) = row.as_object_mut() {
                        o.insert("id".into(), Json::String(label));
                    }
                }
                row
            })
            .collect()
    }

    fn fresh_label(&mut self, real: &str) -> String {
        if let Some(l) = self.labels.get(real) {
            return l.clone();
        }
        let label = format!("$new:{}", self.next_new);
        self.next_new += 1;
        self.labels.insert(real.to_string(), label.clone());
        label
    }

    /// One row; the second value is the real id when it has no label yet.
    fn row(&self, def: Option<&CollectionDef>, row: &Json) -> (Json, Option<String>) {
        let Some(obj) = row.as_object() else {
            return (self.relabel(row), None);
        };
        let mut out = Map::new();
        let mut fresh = None;
        for (k, v) in obj {
            let nv = match k.as_str() {
                "id" => match v.as_str() {
                    Some(s) if self.labels.contains_key(s) => Json::String(self.labels[s].clone()),
                    Some(s) => {
                        fresh = Some(s.to_string());
                        Json::String("$new".into())
                    }
                    None => v.clone(),
                },
                "created_at" | "updated_at" | "published_at" if !v.is_null() => {
                    Json::String("<ts>".into())
                }
                // what is pending on an item (ADR-017): the version token comes
                // from a sequence and the actors are real ids
                "version" if obj.contains_key("changed_fields") => Json::String("<v>".into()),
                "created_by" | "updated_by"
                    if obj.contains_key("changed_fields") && !v.is_null() =>
                {
                    Json::String("<actor>".into())
                }
                _ => {
                    let ty = def
                        .and_then(|d| d.fields.iter().find(|f| &f.name == k))
                        .map(|f| f.field_type);
                    self.relabel(&typed(ty, v))
                }
            };
            out.insert(k.clone(), nv);
        }
        (Json::Object(out), fresh)
    }

    /// Replace known ids anywhere inside a value.
    fn relabel(&self, v: &Json) -> Json {
        match v {
            Json::String(s) => self
                .labels
                .get(s)
                .map(|l| Json::String(l.clone()))
                .unwrap_or_else(|| v.clone()),
            Json::Array(a) => Json::Array(a.iter().map(|x| self.relabel(x)).collect()),
            Json::Object(o) => Json::Object(
                o.iter()
                    .map(|(k, x)| (k.clone(), self.relabel(x)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

/// Canonical form of one value of a typed field.
fn typed(ty: Option<FieldType>, v: &Json) -> Json {
    match (ty, v) {
        (_, Json::Null) => Json::Null,
        (Some(FieldType::Bigint), Json::Number(n)) => Json::String(n.to_string()),
        (Some(FieldType::Bigint), Json::String(s)) => s
            .trim()
            .parse::<i64>()
            .map(|n| Json::String(n.to_string()))
            .unwrap_or_else(|_| v.clone()),
        (Some(FieldType::Integer), Json::String(s)) => s
            .trim()
            .parse::<i64>()
            .map(Json::from)
            .unwrap_or_else(|_| v.clone()),
        (Some(FieldType::Decimal), Json::Number(n)) => Json::String(n.to_string()),
        (Some(FieldType::Timestamp), Json::String(s)) => DateTime::parse_from_rfc3339(s.trim())
            .map(|t| {
                Json::String(
                    t.with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::Micros, true),
                )
            })
            .unwrap_or_else(|_| v.clone()),
        _ => v.clone(),
    }
}

#[cfg(test)]
mod tests {
    use ochna_schema::FieldDef;
    use serde_json::json;

    use super::*;

    fn snapshot() -> SchemaSnapshot {
        SchemaSnapshot::new(
            1,
            [CollectionDef::new(
                "thing",
                vec![
                    FieldDef::new("big", FieldType::Bigint),
                    FieldDef::new("at", FieldType::Timestamp),
                    FieldDef::new("price", FieldType::Decimal),
                ],
            )],
        )
    }

    fn norm() -> Normaliser {
        let rows = BTreeMap::from([("a".to_string(), "id-a".to_string())]);
        Normaliser::new(&rows, &BTreeMap::new())
    }

    #[test]
    fn ids_become_labels_and_new_rows_are_numbered() {
        let mut n = norm();
        let out = n.data(
            &snapshot(),
            "thing",
            &json!([{"id": "id-a"}, {"id": "zzz", "big": 1}]),
            true,
        );
        assert_eq!(out, json!([{"id": "$row:a"}, {"id": "$new:1", "big": "1"}]));
        // the same new id keeps its label later
        let again = n.data(&snapshot(), "thing", &json!({"id": "zzz"}), true);
        assert_eq!(again, json!({"id": "$new:1"}));
    }

    #[test]
    fn types_are_canonical_and_timestamps_are_instants() {
        let mut n = norm();
        let a = n.data(
            &snapshot(),
            "thing",
            &json!({"id": "id-a", "big": "9007199254740993", "at": "2026-01-01T01:00:00+01:00", "price": 12.5, "created_at": "x"}),
            true,
        );
        let b = n.data(
            &snapshot(),
            "thing",
            &json!({"id": "id-a", "big": 9007199254740993_i64, "at": "2026-01-01T00:00:00Z", "price": "12.5", "created_at": "y"}),
            true,
        );
        assert_eq!(a, b);
    }

    #[test]
    fn unordered_rows_compare_as_sets_ordered_rows_do_not() {
        let rows = json!([{"big": 2}, {"big": 1}]);
        let mut n = norm();
        let unordered = n.data(&snapshot(), "thing", &rows, false);
        assert_eq!(unordered, json!([{"big": "1"}, {"big": "2"}]));
        let ordered = n.data(&snapshot(), "thing", &rows, true);
        assert_eq!(ordered, json!([{"big": "2"}, {"big": "1"}]));
    }
}
