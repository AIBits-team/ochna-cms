//! Typed bind parameters and JSON -> field type coercion.
//!
//! Every value that reaches SQL goes through [`coerce`], which turns an
//! untrusted JSON value into a [`Bind`] of the right type, or a typed error.
//! Values are never interpolated into SQL text.

use chrono::{DateTime, SecondsFormat, Utc};
use ochna_schema::FieldType;
use serde_json::Value as Json;
use uuid::Uuid;

use crate::error::{QueryError, Result};

/// A typed bind parameter.
///
/// `Numeric` and `Timestamp` carry canonical text and are cast in SQL
/// (`CAST($n AS numeric)`), which keeps full decimal precision without extra
/// driver features.
#[derive(Debug, Clone, PartialEq)]
pub enum Bind {
    Text(String),
    I64(i64),
    Bool(bool),
    Uuid(Uuid),
    UuidArray(Vec<Uuid>),
    Json(Json),
    /// Validated decimal text, cast to `numeric` in SQL.
    Numeric(String),
    /// RFC 3339 UTC text, cast to `timestamptz` in SQL.
    Timestamp(String),
    /// A typed SQL NULL for a field of the given type.
    Null(FieldType),
}

impl Bind {
    /// The SQL expression for parameter number `n` (1-based).
    pub fn placeholder(&self, n: usize) -> String {
        match self {
            Bind::Numeric(_) | Bind::Null(FieldType::Decimal) => format!("CAST(${n} AS numeric)"),
            Bind::Timestamp(_) | Bind::Null(FieldType::Timestamp) => {
                format!("CAST(${n} AS timestamptz)")
            }
            _ => format!("${n}"),
        }
    }
}

/// Where a value comes from; filters are a little more lenient (query-string
/// style `"5"`, `"true"`), writes are strict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Filter,
    Write,
}

/// Convert `v` to the bind for a field of type `ty`. `field` is only used for
/// error messages. JSON `null` is not accepted here (callers handle NULL).
pub fn coerce(ty: FieldType, field: &str, v: &Json, mode: Mode) -> Result<Bind> {
    let bad = |what: &str| QueryError::invalid_value(field, format!("expected {what}"));
    match ty {
        FieldType::String | FieldType::Text => {
            let Json::String(s) = v else {
                return Err(bad("a string"));
            };
            if s.contains('\0') {
                return Err(QueryError::invalid_value(
                    field,
                    "NUL characters are not allowed",
                ));
            }
            if ty == FieldType::String
                && mode == Mode::Write
                && s.chars().count() > ochna_schema::field::STRING_MAX_CHARS
            {
                return Err(QueryError::invalid_value(
                    field,
                    format!(
                        "longer than {} characters",
                        ochna_schema::field::STRING_MAX_CHARS
                    ),
                ));
            }
            Ok(Bind::Text(s.clone()))
        }
        FieldType::Integer | FieldType::Bigint => {
            let i = match v {
                Json::Number(n) => n.as_i64().ok_or_else(|| bad("an integer"))?,
                Json::String(s) if mode == Mode::Filter => {
                    s.trim().parse::<i64>().map_err(|_| bad("an integer"))?
                }
                _ => return Err(bad("an integer")),
            };
            if ty == FieldType::Integer && mode == Mode::Write && i32::try_from(i).is_err() {
                return Err(QueryError::invalid_value(
                    field,
                    "out of range for a 32-bit integer",
                ));
            }
            Ok(Bind::I64(i))
        }
        FieldType::Boolean => match v {
            Json::Bool(b) => Ok(Bind::Bool(*b)),
            Json::String(s) if mode == Mode::Filter && s == "true" => Ok(Bind::Bool(true)),
            Json::String(s) if mode == Mode::Filter && s == "false" => Ok(Bind::Bool(false)),
            _ => Err(bad("a boolean")),
        },
        FieldType::Decimal => match v {
            Json::Number(n) => Ok(Bind::Numeric(n.to_string())),
            Json::String(s) if is_decimal_literal(s) => Ok(Bind::Numeric(s.clone())),
            _ => Err(bad("a number or a decimal string like \"12.50\"")),
        },
        FieldType::Timestamp => {
            let Json::String(s) = v else {
                return Err(bad("an RFC 3339 timestamp string"));
            };
            let dt = DateTime::parse_from_rfc3339(s)
                .map_err(|_| bad("an RFC 3339 timestamp such as \"2026-01-01T00:00:00Z\""))?;
            Ok(Bind::Timestamp(
                dt.with_timezone(&Utc)
                    .to_rfc3339_opts(SecondsFormat::Micros, true),
            ))
        }
        FieldType::Uuid => {
            let Json::String(s) = v else {
                return Err(bad("a UUID string"));
            };
            Uuid::parse_str(s)
                .map(Bind::Uuid)
                .map_err(|_| bad("a UUID string"))
        }
        FieldType::Json => {
            if v.is_null() {
                return Err(bad("a JSON value other than null"));
            }
            // jsonb cannot store U+0000 inside strings.
            if v.to_string().contains("\\u0000") {
                return Err(QueryError::invalid_value(
                    field,
                    "JSON strings must not contain \\u0000",
                ));
            }
            Ok(Bind::Json(v.clone()))
        }
    }
}

/// `-?digits[.digits]`: the only string form accepted for decimals.
pub fn is_decimal_literal(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = s.split_once('.').map_or((s, None), |(a, b)| (a, Some(b)));
    let digits =
        |p: &str| !p.is_empty() && p.len() <= 1000 && p.bytes().all(|b| b.is_ascii_digit());
    digits(int) && frac.is_none_or(digits)
}

/// Escape `!`, `%` and `_` with `!` for use with `LIKE ... ESCAPE '!'`.
pub fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        if matches!(c, '!' | '%' | '_') {
            out.push('!');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn w(ty: FieldType, v: Json) -> Result<Bind> {
        coerce(ty, "f", &v, Mode::Write)
    }
    fn f(ty: FieldType, v: Json) -> Result<Bind> {
        coerce(ty, "f", &v, Mode::Filter)
    }

    #[test]
    fn strings() {
        assert_eq!(
            w(FieldType::String, json!("a")).unwrap(),
            Bind::Text("a".into())
        );
        assert!(w(FieldType::String, json!(1)).is_err());
        assert!(w(FieldType::String, json!("a".repeat(256))).is_err());
        assert!(f(FieldType::String, json!("a".repeat(256))).is_ok());
        assert!(w(FieldType::Text, json!("a".repeat(10_000))).is_ok());
        assert!(w(FieldType::Text, json!("a\0b")).is_err());
        assert!(f(FieldType::Text, json!("a\0b")).is_err());
        // multibyte chars count as characters, not bytes
        assert!(w(FieldType::String, json!("é".repeat(255))).is_ok());
    }

    #[test]
    fn integers() {
        assert_eq!(w(FieldType::Integer, json!(5)).unwrap(), Bind::I64(5));
        assert!(w(FieldType::Integer, json!(1.5)).is_err());
        assert!(w(FieldType::Integer, json!(i64::from(i32::MAX) + 1)).is_err());
        assert!(f(FieldType::Integer, json!(i64::from(i32::MAX) + 1)).is_ok());
        assert!(w(FieldType::Bigint, json!(i64::MAX)).is_ok());
        assert!(w(FieldType::Bigint, json!(u64::MAX)).is_err());
        assert!(w(FieldType::Integer, json!("5")).is_err());
        assert_eq!(f(FieldType::Integer, json!("5")).unwrap(), Bind::I64(5));
        assert!(f(FieldType::Integer, json!("5; drop table x")).is_err());
    }

    #[test]
    fn booleans() {
        assert_eq!(
            w(FieldType::Boolean, json!(true)).unwrap(),
            Bind::Bool(true)
        );
        assert!(w(FieldType::Boolean, json!("true")).is_err());
        assert_eq!(
            f(FieldType::Boolean, json!("false")).unwrap(),
            Bind::Bool(false)
        );
        assert!(f(FieldType::Boolean, json!(1)).is_err());
    }

    #[test]
    fn decimals() {
        assert_eq!(
            w(FieldType::Decimal, json!("12.50")).unwrap(),
            Bind::Numeric("12.50".into())
        );
        assert_eq!(
            w(FieldType::Decimal, json!(3)).unwrap(),
            Bind::Numeric("3".into())
        );
        assert_eq!(
            w(FieldType::Decimal, json!(1.5)).unwrap(),
            Bind::Numeric("1.5".into())
        );
        for bad in [
            "1e5",
            "1.",
            ".5",
            "",
            "NaN",
            "1; drop table x",
            "--1",
            "1.2.3",
            " 1",
        ] {
            assert!(w(FieldType::Decimal, json!(bad)).is_err(), "{bad:?}");
        }
        assert!(w(FieldType::Decimal, json!(true)).is_err());
    }

    #[test]
    fn timestamps_are_normalised_to_utc() {
        let b = w(FieldType::Timestamp, json!("2026-01-01T02:00:00+02:00")).unwrap();
        assert_eq!(b, Bind::Timestamp("2026-01-01T00:00:00.000000Z".into()));
        assert!(w(FieldType::Timestamp, json!("yesterday")).is_err());
        assert!(w(FieldType::Timestamp, json!("2026-01-01")).is_err());
        assert!(w(FieldType::Timestamp, json!(1_700_000_000)).is_err());
    }

    #[test]
    fn uuids() {
        let u = Uuid::new_v4();
        assert_eq!(
            w(FieldType::Uuid, json!(u.to_string())).unwrap(),
            Bind::Uuid(u)
        );
        assert!(w(FieldType::Uuid, json!("nope")).is_err());
        assert!(w(FieldType::Uuid, json!(5)).is_err());
    }

    #[test]
    fn json_values() {
        assert!(w(FieldType::Json, json!({"a": [1, 2]})).is_ok());
        assert!(w(FieldType::Json, json!("str")).is_ok());
        assert!(w(FieldType::Json, json!(null)).is_err());
        assert!(w(FieldType::Json, json!({"a": "x\u{0}y"})).is_err());
    }

    #[test]
    fn like_escaping() {
        assert_eq!(escape_like("50%_off!"), "50!%!_off!!");
        assert_eq!(escape_like("plain"), "plain");
    }

    #[test]
    fn placeholders() {
        assert_eq!(Bind::I64(1).placeholder(3), "$3");
        assert_eq!(
            Bind::Numeric("1".into()).placeholder(2),
            "CAST($2 AS numeric)"
        );
        assert_eq!(
            Bind::Null(FieldType::Timestamp).placeholder(1),
            "CAST($1 AS timestamptz)"
        );
    }
}
