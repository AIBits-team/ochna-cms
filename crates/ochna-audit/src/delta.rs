//! Field-level differences between two item snapshots.

use serde_json::{Map, Value};

/// Fields of `next` whose value differs from `prev` (a field missing from
/// `next` but present in `prev` appears as `null`). Fields in `ignore` (system
/// columns such as `updated_at`) are skipped. With no `prev` every field of
/// `next` is new.
pub fn delta(
    prev: Option<&Map<String, Value>>,
    next: &Map<String, Value>,
    ignore: &[&str],
) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in next {
        if ignore.contains(&k.as_str()) {
            continue;
        }
        if prev.and_then(|p| p.get(k)) != Some(v) {
            out.insert(k.clone(), v.clone());
        }
    }
    if let Some(p) = prev {
        for k in p.keys() {
            if !next.contains_key(k) && !ignore.contains(&k.as_str()) {
                out.insert(k.clone(), Value::Null);
            }
        }
    }
    out
}

/// `next` limited to `keys` (used when there is no previous revision to diff
/// against: the fields the write touched).
pub fn pick(next: &Map<String, Value>, keys: &[String]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|k| next.get(k).map(|v| (k.clone(), v.clone())))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn changed_added_and_removed_fields() {
        let prev = obj(json!({"a": 1, "b": "x", "gone": true, "updated_at": "t1"}));
        let next = obj(json!({"a": 1, "b": "y", "new": null, "updated_at": "t2"}));
        assert_eq!(
            Value::Object(delta(Some(&prev), &next, &["updated_at"])),
            json!({"b": "y", "new": null, "gone": null})
        );
    }

    #[test]
    fn without_previous_everything_is_new() {
        let next = obj(json!({"id": "1", "a": 1}));
        assert_eq!(Value::Object(delta(None, &next, &["id"])), json!({"a": 1}));
    }

    #[test]
    fn pick_keeps_known_keys() {
        let next = obj(json!({"a": 1, "b": 2}));
        assert_eq!(
            Value::Object(pick(&next, &["b".into(), "zz".into()])),
            json!({"b": 2})
        );
    }
}
