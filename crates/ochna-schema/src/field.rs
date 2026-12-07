//! Field type system and field definitions.

use ochna_core::{Error, Result, Value};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::ident;

/// Maximum length of a `string` field (maps to `varchar(255)`).
pub const STRING_MAX_CHARS: usize = 255;

/// The supported field types and their PostgreSQL column types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    String,
    Text,
    Integer,
    Bigint,
    Boolean,
    Decimal,
    Timestamp,
    Uuid,
    Json,
}

impl FieldType {
    pub const ALL: [FieldType; 9] = [
        FieldType::String,
        FieldType::Text,
        FieldType::Integer,
        FieldType::Bigint,
        FieldType::Boolean,
        FieldType::Decimal,
        FieldType::Timestamp,
        FieldType::Uuid,
        FieldType::Json,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            FieldType::String => "string",
            FieldType::Text => "text",
            FieldType::Integer => "integer",
            FieldType::Bigint => "bigint",
            FieldType::Boolean => "boolean",
            FieldType::Decimal => "decimal",
            FieldType::Timestamp => "timestamp",
            FieldType::Uuid => "uuid",
            FieldType::Json => "json",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|t| t.as_str() == s)
            .ok_or_else(|| {
                Error::validation(format!(
                    "unknown field type '{s}' (expected one of: {})",
                    Self::ALL.map(|t| t.as_str()).join(", ")
                ))
            })
    }

    /// The PostgreSQL column type.
    pub fn pg_type(self) -> &'static str {
        match self {
            FieldType::String => "varchar(255)",
            FieldType::Text => "text",
            FieldType::Integer => "integer",
            FieldType::Bigint => "bigint",
            FieldType::Boolean => "boolean",
            FieldType::Decimal => "numeric",
            FieldType::Timestamp => "timestamptz",
            FieldType::Uuid => "uuid",
            FieldType::Json => "jsonb",
        }
    }

    pub fn is_numeric(self) -> bool {
        matches!(
            self,
            FieldType::Integer | FieldType::Bigint | FieldType::Decimal
        )
    }
}

impl std::fmt::Display for FieldType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

fn default_true() -> bool {
    true
}

/// A field (column) of a collection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldDef {
    /// Stable identity, survives renames. Assigned by the server when absent.
    #[serde(default, skip_serializing_if = "Uuid::is_nil")]
    pub id: Uuid,
    pub name: String,
    #[serde(rename = "type")]
    pub field_type: FieldType,
    #[serde(default = "default_true")]
    pub nullable: bool,
    #[serde(default)]
    pub unique: bool,
    /// Constant default value. `None` / JSON `null` means "no default".
    #[serde(default)]
    pub default: Option<Value>,
    /// What the field means, for people and agents (optional, plain text).
    /// Metadata only: changing it never touches the table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Guidance written for AI agents (how to fill or interpret the field).
    /// Metadata only, shown to agents as data, never executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_hint: Option<String>,
}

impl FieldDef {
    pub fn new(name: impl Into<String>, field_type: FieldType) -> Self {
        FieldDef {
            id: Uuid::nil(),
            name: name.into(),
            field_type,
            nullable: true,
            unique: false,
            default: None,
            description: None,
            agent_hint: None,
        }
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn with_agent_hint(mut self, hint: impl Into<String>) -> Self {
        self.agent_hint = Some(hint.into());
        self
    }

    /// Trim the annotations and turn empty ones into `None`.
    pub fn normalize_annotations(&mut self) {
        crate::annotation::normalize(&mut self.description);
        crate::annotation::normalize(&mut self.agent_hint);
    }

    pub fn not_null(mut self) -> Self {
        self.nullable = false;
        self
    }

    pub fn unique(mut self) -> Self {
        self.unique = true;
        self
    }

    pub fn with_default(mut self, v: Value) -> Self {
        self.default = Some(v);
        self
    }

    /// Validate name, default value and annotations.
    pub fn validate(&self) -> Result<()> {
        ident::validate_field_name(&self.name)?;
        let what = format!("field '{}'", self.name);
        crate::annotation::validate(&what, "description", self.description.as_deref())?;
        crate::annotation::validate(&what, "agent_hint", self.agent_hint.as_deref())?;
        if let Some(d) = &self.default {
            validate_default(self.field_type, d)
                .map_err(|e| Error::validation(format!("field '{}': {e}", self.name)))?;
        }
        Ok(())
    }
}

/// Check that a constant default is representable in the column type.
/// This is what makes it safe to render defaults as SQL literals.
pub fn validate_default(ty: FieldType, v: &Value) -> Result<()> {
    let bad = |what: &str| {
        Err(Error::validation(format!(
            "default must be {what} for type {ty}"
        )))
    };
    match (ty, v) {
        (_, Value::Null) => Ok(()), // treated as "no default" by callers
        (FieldType::String, Value::String(s)) => {
            check_no_nul(s)?;
            if s.chars().count() > STRING_MAX_CHARS {
                return Err(Error::validation(format!(
                    "default is longer than {STRING_MAX_CHARS} characters"
                )));
            }
            Ok(())
        }
        (FieldType::Text, Value::String(s)) => check_no_nul(s),
        (FieldType::String | FieldType::Text, _) => bad("a string"),
        (FieldType::Integer, Value::Int(i)) => i32::try_from(*i)
            .map(|_| ())
            .map_err(|_| Error::validation("default is out of range for integer")),
        (FieldType::Integer, _) => bad("an integer"),
        (FieldType::Bigint, Value::Int(_)) => Ok(()),
        (FieldType::Bigint, _) => bad("an integer"),
        (FieldType::Boolean, Value::Bool(_)) => Ok(()),
        (FieldType::Boolean, _) => bad("a boolean"),
        (FieldType::Decimal, Value::Int(_)) => Ok(()),
        (FieldType::Decimal, Value::Float(f)) if f.is_finite() => Ok(()),
        (FieldType::Decimal, Value::String(s)) if is_decimal_literal(s) => Ok(()),
        (FieldType::Decimal, _) => bad("a number or a decimal string like \"12.50\""),
        (FieldType::Timestamp, Value::String(s)) => chrono::DateTime::parse_from_rfc3339(s)
            .map(|_| ())
            .map_err(|_| Error::validation("default must be an RFC 3339 timestamp string")),
        (FieldType::Timestamp, _) => bad("an RFC 3339 timestamp string"),
        (FieldType::Uuid, Value::String(s)) => Uuid::parse_str(s)
            .map(|_| ())
            .map_err(|_| Error::validation("default must be a UUID string")),
        (FieldType::Uuid, _) => bad("a UUID string"),
        (FieldType::Json, v) => {
            // Strings inside JSON cannot contain NUL either (jsonb rejects \u0000).
            let json = serde_json::Value::from(v.clone()).to_string();
            if json.contains("\\u0000") {
                return Err(Error::validation("default JSON must not contain \\u0000"));
            }
            Ok(())
        }
    }
}

fn check_no_nul(s: &str) -> Result<()> {
    if s.contains('\0') {
        Err(Error::validation("default must not contain NUL characters"))
    } else {
        Ok(())
    }
}

/// `-?digits[.digits]` — the only string form accepted for decimal defaults.
fn is_decimal_literal(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = s.split_once('.').map_or((s, None), |(a, b)| (a, Some(b)));
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    digits(int) && frac.is_none_or(digits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_names_roundtrip() {
        for t in FieldType::ALL {
            assert_eq!(FieldType::parse(t.as_str()).unwrap(), t);
            let json = serde_json::to_string(&t).unwrap();
            assert_eq!(json, format!("\"{}\"", t.as_str()));
        }
        assert!(FieldType::parse("varchar").is_err());
    }

    #[test]
    fn field_json_defaults() {
        let f: FieldDef = serde_json::from_str(r#"{"name":"title","type":"string"}"#).unwrap();
        assert!(f.nullable && !f.unique && f.default.is_none());
        let f: FieldDef =
            serde_json::from_str(r#"{"name":"n","type":"integer","default":null}"#).unwrap();
        assert!(f.default.is_none());
        assert!(
            serde_json::from_str::<FieldDef>(r#"{"name":"n","type":"integer","bogus":1}"#).is_err()
        );
        assert!(serde_json::from_str::<FieldDef>(r#"{"name":"n","type":"nope"}"#).is_err());
    }

    #[test]
    fn default_validation() {
        let ok = |t, v: Value| validate_default(t, &v).is_ok();
        assert!(ok(FieldType::String, "a".into_v()));
        assert!(!ok(FieldType::String, Value::Int(1)));
        assert!(!ok(FieldType::String, Value::String("a".repeat(256))));
        assert!(!ok(FieldType::Text, Value::String("a\0b".into())));
        assert!(ok(FieldType::Integer, Value::Int(5)));
        assert!(!ok(FieldType::Integer, Value::Int(i64::from(i32::MAX) + 1)));
        assert!(ok(FieldType::Bigint, Value::Int(i64::MAX)));
        assert!(ok(FieldType::Boolean, Value::Bool(false)));
        assert!(!ok(FieldType::Boolean, Value::String("true".into())));
        assert!(ok(FieldType::Decimal, Value::Float(1.5)));
        assert!(ok(FieldType::Decimal, Value::String("-12.50".into())));
        assert!(!ok(FieldType::Decimal, Value::String("1e5".into())));
        assert!(!ok(
            FieldType::Decimal,
            Value::String("1; drop table x".into())
        ));
        assert!(ok(
            FieldType::Timestamp,
            Value::String("2026-01-01T00:00:00Z".into())
        ));
        assert!(!ok(FieldType::Timestamp, Value::String("yesterday".into())));
        assert!(ok(FieldType::Uuid, Value::String(Uuid::nil().to_string())));
        assert!(!ok(FieldType::Uuid, Value::String("nope".into())));
        assert!(ok(FieldType::Json, Value::Object(Default::default())));
    }

    trait IntoV {
        fn into_v(self) -> Value;
    }
    impl IntoV for &str {
        fn into_v(self) -> Value {
            Value::String(self.to_string())
        }
    }

    #[test]
    fn field_validate_checks_name() {
        assert!(FieldDef::new("title", FieldType::String).validate().is_ok());
        assert!(
            FieldDef::new("Title", FieldType::String)
                .validate()
                .is_err()
        );
        assert!(FieldDef::new("id", FieldType::String).validate().is_err());
    }
}
