//! Size limits on tool results: long string values are cut, and a list of
//! items is cut at the item boundary once the serialised result would exceed
//! the byte budget. Every cut is reported in the result, so an agent knows it
//! is not seeing everything and how to ask for less.

use serde_json::Value;

/// Cut every string longer than `max_chars` characters (recursively), adding
/// a visible marker. Returns how many values were cut.
pub fn clip_strings(v: &mut Value, max_chars: usize) -> usize {
    match v {
        Value::String(s) => {
            let total = s.chars().count();
            if total <= max_chars {
                return 0;
            }
            let kept: String = s.chars().take(max_chars).collect();
            *s = format!(
                "{kept}... [truncated by the server: {} more characters]",
                total - max_chars
            );
            1
        }
        Value::Array(list) => list.iter_mut().map(|x| clip_strings(x, max_chars)).sum(),
        Value::Object(map) => map.values_mut().map(|x| clip_strings(x, max_chars)).sum(),
        _ => 0,
    }
}

/// Keep the longest prefix of `items` whose serialised size fits in `budget`
/// bytes. Returns the kept items and whether any were dropped.
pub fn fit_items(items: Vec<Value>, budget: usize) -> (Vec<Value>, bool) {
    let mut used = 2; // "[]"
    let mut kept = Vec::with_capacity(items.len());
    let total = items.len();
    for item in items {
        let size = serde_json::to_vec(&item).map(|b| b.len()).unwrap_or(0) + 1;
        if used + size > budget {
            break;
        }
        used += size;
        kept.push(item);
    }
    let dropped = kept.len() < total;
    (kept, dropped)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn long_strings_are_cut_with_a_marker() {
        let mut v = json!({"a": "x".repeat(10), "b": ["short", "y".repeat(12)], "n": 5});
        assert_eq!(clip_strings(&mut v, 8), 2);
        assert!(
            v["a"]
                .as_str()
                .unwrap()
                .starts_with("xxxxxxxx... [truncated")
        );
        assert!(v["a"].as_str().unwrap().contains("2 more characters"));
        assert_eq!(v["b"][0], "short");
        assert_eq!(v["n"], 5);
        // multi-byte characters are counted, not bytes
        let mut s = json!("ééé");
        assert_eq!(clip_strings(&mut s, 3), 0);
    }

    #[test]
    fn items_are_cut_at_the_budget() {
        let items: Vec<Value> = (0..10)
            .map(|i| json!({"i": i, "pad": "p".repeat(20)}))
            .collect();
        let one = serde_json::to_vec(&items[0]).unwrap().len() + 1;
        let (kept, dropped) = fit_items(items.clone(), 2 + one * 3);
        assert_eq!(kept.len(), 3);
        assert!(dropped);
        let (kept, dropped) = fit_items(items, 1 << 20);
        assert_eq!(kept.len(), 10);
        assert!(!dropped);
    }
}
