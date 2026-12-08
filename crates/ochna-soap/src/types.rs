//! How Ochna field types appear in XML: XSD types, filter operand types and
//! the text form of values. Shared by the WSDL generator, the request decoder
//! and the response encoder, so the three cannot drift apart.

use ochna_schema::{CollectionDef, FieldType};
use serde_json::Value;

use crate::fault::Fault;

/// Most values in an `_in` / `_nin` list (`ochna_query::MAX_IN_VALUES`).
pub use ochna_query::MAX_IN_VALUES;

/// A field of a collection as the XSD sees it, system columns included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldInfo<'a> {
    pub name: &'a str,
    pub ty: FieldType,
    pub nullable: bool,
    /// A client must supply the field when creating an item.
    pub required: bool,
    /// `id`, `created_at`, `updated_at` and the managed workflow fields:
    /// never writable through create / update.
    pub system: bool,
}

/// `id`, `created_at`, `updated_at` followed by the declared fields, in
/// declaration order.
pub fn fields_of(c: &CollectionDef) -> Vec<FieldInfo<'_>> {
    let sys = |name, ty| FieldInfo {
        name,
        ty,
        nullable: false,
        required: false,
        system: true,
    };
    let mut out = vec![
        sys("id", FieldType::Uuid),
        sys("created_at", FieldType::Timestamp),
        sys("updated_at", FieldType::Timestamp),
    ];
    out.extend(c.fields.iter().map(|f| FieldInfo {
        name: &f.name,
        ty: f.field_type,
        nullable: f.nullable,
        required: !f.nullable && f.default.is_none(),
        system: c.has_workflow() && ochna_schema::workflow::is_managed(&f.name),
    }));
    out
}

pub fn field_info<'a>(c: &'a CollectionDef, name: &str) -> Option<FieldInfo<'a>> {
    fields_of(c).into_iter().find(|f| f.name == name)
}

/// XSD type of a field's value (as a QName in the `tns` / `xs` prefixes).
pub fn xsd_type(ty: FieldType) -> &'static str {
    match ty {
        FieldType::String => "tns:String255",
        FieldType::Text => "xs:string",
        FieldType::Integer => "xs:int",
        FieldType::Bigint => "xs:long",
        FieldType::Boolean => "xs:boolean",
        FieldType::Decimal => "tns:Decimal",
        FieldType::Timestamp => "tns:Timestamp",
        FieldType::Uuid => "tns:Uuid",
        FieldType::Json => "tns:JsonText",
    }
}

/// The families of operand types of the filter language. `string` and `text`
/// share one: only the 255 character limit on writes differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scalar {
    Str,
    Int,
    Long,
    Decimal,
    DateTime,
    Boolean,
    Uuid,
    Json,
}

impl Scalar {
    pub const ALL: [Scalar; 8] = [
        Scalar::Str,
        Scalar::Int,
        Scalar::Long,
        Scalar::Decimal,
        Scalar::DateTime,
        Scalar::Boolean,
        Scalar::Uuid,
        Scalar::Json,
    ];

    pub fn of(ty: FieldType) -> Scalar {
        match ty {
            FieldType::String | FieldType::Text => Scalar::Str,
            FieldType::Integer => Scalar::Int,
            FieldType::Bigint => Scalar::Long,
            FieldType::Decimal => Scalar::Decimal,
            FieldType::Timestamp => Scalar::DateTime,
            FieldType::Boolean => Scalar::Boolean,
            FieldType::Uuid => Scalar::Uuid,
            FieldType::Json => Scalar::Json,
        }
    }

    /// Prefix of the shared type names: `StringCondition`, `IntList`, ...
    pub fn prefix(self) -> &'static str {
        match self {
            Scalar::Str => "String",
            Scalar::Int => "Int",
            Scalar::Long => "Long",
            Scalar::Decimal => "Decimal",
            Scalar::DateTime => "DateTime",
            Scalar::Boolean => "Boolean",
            Scalar::Uuid => "Uuid",
            Scalar::Json => "Json",
        }
    }

    /// XSD type of one operand.
    pub fn value_type(self) -> &'static str {
        match self {
            Scalar::Str => "xs:string",
            Scalar::Int => "xs:int",
            Scalar::Long => "xs:long",
            Scalar::Decimal => "tns:Decimal",
            Scalar::DateTime => "tns:Timestamp",
            Scalar::Boolean => "xs:boolean",
            Scalar::Uuid => "tns:Uuid",
            Scalar::Json => "tns:JsonText",
        }
    }

    /// The field type whose text conversion operands use.
    pub fn field_type(self) -> FieldType {
        match self {
            Scalar::Str => FieldType::Text,
            Scalar::Int => FieldType::Integer,
            Scalar::Long => FieldType::Bigint,
            Scalar::Decimal => FieldType::Decimal,
            Scalar::DateTime => FieldType::Timestamp,
            Scalar::Boolean => FieldType::Boolean,
            Scalar::Uuid => FieldType::Uuid,
            Scalar::Json => FieldType::Json,
        }
    }

    /// Operators the compiler accepts for this kind of field
    /// (`ochna_query::compile::check_operator`).
    pub fn operators(self) -> &'static [&'static str] {
        match self {
            Scalar::Str => &[
                "_eq",
                "_neq",
                "_lt",
                "_lte",
                "_gt",
                "_gte",
                "_in",
                "_nin",
                "_null",
                "_nnull",
                "_contains",
                "_icontains",
                "_starts_with",
                "_istarts_with",
                "_ends_with",
                "_between",
                "_empty",
            ],
            Scalar::Int | Scalar::Long | Scalar::Decimal | Scalar::DateTime => &[
                "_eq", "_neq", "_lt", "_lte", "_gt", "_gte", "_in", "_nin", "_null", "_nnull",
                "_between",
            ],
            Scalar::Boolean | Scalar::Uuid => &["_eq", "_neq", "_in", "_nin", "_null", "_nnull"],
            Scalar::Json => &["_eq", "_neq", "_null", "_nnull", "_contains"],
        }
    }
}

/// The shape of an operator's operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperandShape {
    /// One value of the field's type; `nillable`: `xsi:nil` means NULL.
    Value { nillable: bool },
    /// `<value>` elements.
    List,
    /// `<from>` and `<to>`.
    Range,
    /// `true` or `false`.
    Flag,
}

pub fn operand_shape(op: &str) -> OperandShape {
    match op {
        "_eq" | "_neq" => OperandShape::Value { nillable: true },
        "_in" | "_nin" => OperandShape::List,
        "_between" => OperandShape::Range,
        "_null" | "_nnull" | "_empty" => OperandShape::Flag,
        _ => OperandShape::Value { nillable: false },
    }
}

/// Parse the text of an element into the JSON value the IR carries for a field
/// of type `ty`. Lexical forms follow XSD (`1`/`0` for booleans, surrounding
/// whitespace around numbers); the strict checks (ranges, RFC 3339, decimal
/// syntax) are the query layer's, so SOAP and REST refuse the same values.
pub fn text_to_json(ty: FieldType, field: &str, text: &str) -> Result<Value, Fault> {
    let bad = |what: &str| {
        Fault::invalid_value(
            field,
            format!("invalid value for field '{field}': expected {what}"),
        )
    };
    Ok(match ty {
        FieldType::String | FieldType::Text => Value::String(text.to_string()),
        FieldType::Integer | FieldType::Bigint => {
            let t = text.trim();
            Value::from(t.parse::<i64>().map_err(|_| bad("an integer"))?)
        }
        FieldType::Boolean => match text.trim() {
            "true" | "1" => Value::Bool(true),
            "false" | "0" => Value::Bool(false),
            _ => return Err(bad("a boolean (true or false)")),
        },
        FieldType::Decimal => {
            let t = text.trim();
            Value::String(t.strip_prefix('+').unwrap_or(t).to_string())
        }
        FieldType::Timestamp | FieldType::Uuid => Value::String(text.trim().to_string()),
        FieldType::Json => {
            serde_json::from_str(text.trim()).map_err(|e| bad(&format!("JSON text ({e})")))?
        }
    })
}

/// The inverse of [`text_to_json`], for responses and for the client side.
/// `None` for JSON null (written as `xsi:nil`).
pub fn json_to_text(ty: FieldType, v: &Value) -> Option<String> {
    Some(match (ty, v) {
        (_, Value::Null) => return None,
        (FieldType::Json, v) => v.to_string(),
        (_, Value::String(s)) => s.clone(),
        (_, other) => other.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn text_values_follow_xsd_lexical_forms() {
        let t = |ty, s| text_to_json(ty, "f", s);
        assert_eq!(t(FieldType::Integer, " 42 ").unwrap(), json!(42));
        assert_eq!(t(FieldType::Bigint, "+7").unwrap(), json!(7));
        assert_eq!(
            t(FieldType::Bigint, "-9223372036854775808").unwrap(),
            json!(i64::MIN)
        );
        assert!(t(FieldType::Integer, "4.5").is_err());
        assert!(t(FieldType::Integer, "").is_err());
        assert_eq!(t(FieldType::Boolean, "1").unwrap(), json!(true));
        assert_eq!(t(FieldType::Boolean, "false").unwrap(), json!(false));
        assert!(t(FieldType::Boolean, "yes").is_err());
        assert_eq!(t(FieldType::Decimal, "+12.50").unwrap(), json!("12.50"));
        assert_eq!(t(FieldType::Text, "  keep  ").unwrap(), json!("  keep  "));
        assert_eq!(
            t(FieldType::Json, r#" {"a":[1,null]} "#).unwrap(),
            json!({"a": [1, null]})
        );
        assert!(t(FieldType::Json, "{oops").is_err());
        let e = t(FieldType::Integer, "x").unwrap_err();
        assert_eq!(
            (e.status, e.code.as_str(), e.field()),
            (400, "invalid_value", Some("f"))
        );
    }

    #[test]
    fn json_text_round_trip() {
        for (ty, v) in [
            (FieldType::Integer, json!(5)),
            (FieldType::Boolean, json!(true)),
            (FieldType::Decimal, json!("1.50")),
            (FieldType::Json, json!({"a": "b"})),
            (FieldType::Text, json!("héllo <&>")),
            (
                FieldType::Uuid,
                json!("00000000-0000-0000-0000-000000000000"),
            ),
        ] {
            let text = json_to_text(ty, &v).unwrap();
            assert_eq!(text_to_json(ty, "f", &text).unwrap(), v, "{ty}");
        }
        assert_eq!(json_to_text(FieldType::Text, &Value::Null), None);
    }

    #[test]
    fn operators_match_the_compiler() {
        // compile.rs::check_operator
        assert!(Scalar::Json.operators().contains(&"_contains"));
        assert!(!Scalar::Json.operators().contains(&"_in"));
        assert!(!Scalar::Uuid.operators().contains(&"_lt"));
        assert!(!Scalar::Boolean.operators().contains(&"_between"));
        assert!(!Scalar::Int.operators().contains(&"_icontains"));
        assert!(Scalar::Str.operators().contains(&"_empty"));
    }
}
