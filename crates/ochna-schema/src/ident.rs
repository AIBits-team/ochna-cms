//! Identifier validation: the SQL-injection firewall.
//!
//! Every identifier that ends up in generated DDL (table, column, index names)
//! is derived from user input. The rule is therefore strict and positive:
//! only `[a-z][a-z0-9_]{0,62}` is ever accepted, so no quoting character,
//! whitespace, dot, semicolon or unicode can reach SQL text. DDL is *also*
//! built with quoted identifiers, so this is defence in depth.

use ochna_core::{Error, Result};

/// Postgres' hard identifier limit is 63 bytes.
pub const MAX_IDENT_LEN: usize = 63;

/// Prefix of every physical collection table.
pub const TABLE_PREFIX: &str = "c_";

/// Longest accepted collection name: leaves room for the `c_` prefix within
/// Postgres' 63 byte limit (otherwise PG would silently truncate the name).
pub const MAX_COLLECTION_NAME_LEN: usize = MAX_IDENT_LEN - TABLE_PREFIX.len();

/// System columns that exist on every collection table and cannot be used as
/// field names.
pub const SYSTEM_COLUMNS: &[&str] = &["id", "created_at", "updated_at"];

/// PostgreSQL reserved keywords (plus a few the CMS wants to keep free).
/// Columns are always quoted, so this is hygiene rather than necessity: it
/// keeps hand-written SQL, future query builders and other tools unambiguous.
const RESERVED: &[&str] = &[
    "all",
    "analyse",
    "analyze",
    "and",
    "any",
    "array",
    "as",
    "asc",
    "asymmetric",
    "both",
    "case",
    "cast",
    "check",
    "collate",
    "column",
    "constraint",
    "create",
    "current_catalog",
    "current_date",
    "current_role",
    "current_time",
    "current_timestamp",
    "current_user",
    "default",
    "deferrable",
    "desc",
    "distinct",
    "do",
    "else",
    "end",
    "except",
    "false",
    "fetch",
    "for",
    "foreign",
    "from",
    "grant",
    "group",
    "having",
    "in",
    "initially",
    "intersect",
    "into",
    "lateral",
    "leading",
    "limit",
    "localtime",
    "localtimestamp",
    "not",
    "null",
    "offset",
    "on",
    "only",
    "or",
    "order",
    "placing",
    "primary",
    "references",
    "returning",
    "select",
    "session_user",
    "some",
    "symmetric",
    "system_user",
    "table",
    "then",
    "to",
    "trailing",
    "true",
    "union",
    "unique",
    "user",
    "using",
    "variadic",
    "when",
    "where",
    "window",
    "with",
    // type-ish / function-ish words that are special in practice
    "authorization",
    "binary",
    "collation",
    "concurrently",
    "cross",
    "current_schema",
    "freeze",
    "full",
    "ilike",
    "inner",
    "is",
    "isnull",
    "join",
    "left",
    "like",
    "natural",
    "notnull",
    "outer",
    "overlaps",
    "right",
    "similar",
    "tablesample",
    "verbose",
    // CMS-level words
    "ctid",
    "oid",
    "tableoid",
    "xmin",
    "xmax",
    "cmin",
    "cmax",
];

fn check_shape(kind: &str, s: &str, max_len: usize) -> Result<()> {
    let mut chars = s.chars();
    let ok_first = matches!(chars.next(), Some('a'..='z'));
    let ok_rest = chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_'));
    if s.is_empty() || !ok_first || !ok_rest {
        return Err(Error::validation(format!(
            "invalid {kind} name '{}': must match [a-z][a-z0-9_]{{0,{}}}",
            s.escape_debug(),
            max_len - 1
        )));
    }
    if s.len() > max_len {
        return Err(Error::validation(format!(
            "{kind} name '{s}' is too long ({} > {max_len} characters)",
            s.len()
        )));
    }
    Ok(())
}

/// Validate a field (column) name: pattern, not a reserved word, not a system column.
pub fn validate_field_name(s: &str) -> Result<()> {
    check_shape("field", s, MAX_IDENT_LEN)?;
    if SYSTEM_COLUMNS.contains(&s) {
        return Err(Error::validation(format!(
            "field name '{s}' is a system column and cannot be used"
        )));
    }
    if is_reserved(s) {
        return Err(Error::validation(format!(
            "field name '{s}' is a reserved word"
        )));
    }
    Ok(())
}

/// Validate a collection name. The physical table is always `c_<name>`, so
/// SQL reserved words are harmless here (`order`, `user`, `group` are fine),
/// but `ochna_`-prefixed names are refused to keep the namespace obvious.
pub fn validate_collection_name(s: &str) -> Result<()> {
    check_shape("collection", s, MAX_COLLECTION_NAME_LEN)?;
    if s.starts_with("ochna_") {
        return Err(Error::validation(
            "collection names must not start with 'ochna_' (reserved for the registry)",
        ));
    }
    Ok(())
}

pub fn is_reserved(s: &str) -> bool {
    RESERVED.contains(&s)
}

/// Physical table name for a collection.
pub fn table_name(collection: &str) -> String {
    format!("{TABLE_PREFIX}{collection}")
}

/// Deterministic index name for `table.column`. Falls back to a truncated name
/// plus a hash suffix when it would exceed the 63 byte limit, so two long
/// names can never collapse into the same truncated identifier.
pub fn index_name(table: &str, column: &str, suffix: &str) -> String {
    let full = format!("{table}_{column}_{suffix}");
    if full.len() <= MAX_IDENT_LEN {
        return full;
    }
    // FNV-1a: stable across runs/platforms (unlike std's DefaultHasher).
    let mut h: u32 = 0x811c_9dc5;
    for b in full.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    let tail = format!("_{h:08x}_{suffix}");
    let keep = MAX_IDENT_LEN - tail.len();
    format!("{}{}", &full[..keep], tail)
}

/// Quote an identifier for use in hand-written SQL. Only ever called with
/// names that already passed validation; embedded quotes are doubled anyway.
pub fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_names() {
        for ok in ["a", "title", "blog_post", "x1", "a_b_c_9"] {
            validate_field_name(ok).unwrap();
            validate_collection_name(ok).unwrap();
        }
        validate_field_name(&"a".repeat(63)).unwrap();
    }

    #[test]
    fn rejects_bad_shapes() {
        for bad in [
            "",
            "1abc",
            "_abc",
            "Abc",
            "ab-c",
            "ab c",
            "ab.c",
            "ab;c",
            "ab\"c",
            "ab'c",
            "é",
            "a\nb",
            "a--b;drop table x",
            "title\0",
        ] {
            assert!(validate_field_name(bad).is_err(), "field {bad:?}");
            assert!(validate_collection_name(bad).is_err(), "collection {bad:?}");
        }
    }

    #[test]
    fn rejects_too_long() {
        assert!(validate_field_name(&"a".repeat(64)).is_err());
        assert!(validate_collection_name(&"a".repeat(62)).is_err());
        validate_collection_name(&"a".repeat(61)).unwrap();
        // with prefix it must still fit in a PG identifier
        assert_eq!(table_name(&"a".repeat(61)).len(), 63);
    }

    #[test]
    fn reserved_and_system_names() {
        for r in [
            "select",
            "table",
            "order",
            "user",
            "id",
            "created_at",
            "updated_at",
        ] {
            assert!(validate_field_name(r).is_err(), "{r}");
        }
        // collections may use SQL words because of the c_ prefix
        validate_collection_name("order").unwrap();
        assert!(validate_collection_name("ochna_x").is_err());
    }

    #[test]
    fn index_names_fit_and_do_not_collide() {
        let t = table_name(&"a".repeat(61));
        let a = index_name(&t, &"b".repeat(40), "key");
        let b = index_name(&t, &format!("{}c", "b".repeat(39)), "key");
        assert!(a.len() <= 63 && b.len() <= 63);
        assert_ne!(a, b);
        assert_eq!(index_name("c_post", "slug", "key"), "c_post_slug_key");
    }

    #[test]
    fn quoting_doubles_quotes() {
        assert_eq!(quote_ident("a"), "\"a\"");
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
    }
}
