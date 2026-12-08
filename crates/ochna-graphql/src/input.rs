//! GraphQL arguments to Operation IR parameters.
//!
//! All the semantics (operators, coercion, limits) live in `ochna-query`; this
//! module only reshapes values: a GraphQL input object for the filter *is*
//! the JSON filter language (`{_and: [...], title: {_icontains: "x"}}`), so
//! the conversion is a JSON conversion followed by `Filter::from_json`, which
//! validates it exactly as it does for REST.

use async_graphql::{
    Value,
    dynamic::{ObjectAccessor, ValueAccessor},
};
use ochna_query::{Filter, Record, SortSpec};
use ochna_schema::{CollectionDef, FieldType};
use serde_json::Value as Json;
use uuid::Uuid;

use crate::backend::GqlError;

/// A GraphQL value as JSON (enum values become strings).
pub(crate) fn to_json(v: &Value) -> Result<Json, GqlError> {
    v.clone()
        .into_json()
        .map_err(|e| GqlError::invalid_request(format!("invalid value: {e}")))
}

/// A `UUID!` argument.
pub(crate) fn uuid_arg(a: &ObjectAccessor<'_>, name: &str) -> Result<Uuid, GqlError> {
    let v = a
        .get(name)
        .ok_or_else(|| GqlError::invalid_request(format!("argument '{name}' is required")))?;
    parse_uuid(v.string().map_err(arg_err)?, name)
}

pub(crate) fn parse_uuid(raw: &str, field: &str) -> Result<Uuid, GqlError> {
    Uuid::parse_str(raw).map_err(|_| GqlError::invalid_value(field, "item id must be a UUID"))
}

fn arg_err(e: async_graphql::Error) -> GqlError {
    GqlError::invalid_request(e.message)
}

/// `filter: XFilter` -> `Filter`. `null` and absent are the same: no filter.
pub(crate) fn filter_arg(a: &ObjectAccessor<'_>) -> Result<Option<Filter>, GqlError> {
    match a.get("filter") {
        Some(v) if !v.is_null() => filter_from(v).map(Some),
        _ => Ok(None),
    }
}

/// The raw JSON of the `filter` argument.
pub(crate) fn filter_json_arg(a: &ObjectAccessor<'_>) -> Result<Option<Json>, GqlError> {
    match a.get("filter") {
        Some(v) if !v.is_null() => to_json(v.as_value()).map(Some),
        _ => Ok(None),
    }
}

pub(crate) fn filter_from(v: ValueAccessor<'_>) -> Result<Filter, GqlError> {
    let json = to_json(v.as_value())?;
    Ok(Filter::from_json(&json)?)
}

/// `sort: [XSort!]`.
pub(crate) fn sort_arg(a: &ObjectAccessor<'_>) -> Result<Vec<SortSpec>, GqlError> {
    let Some(list) = a.get("sort").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    list.list()
        .map_err(arg_err)?
        .iter()
        .map(|item| {
            let o = item.object().map_err(arg_err)?;
            let field = o
                .try_get("field")
                .and_then(|f| f.enum_name().map(str::to_string))
                .map_err(arg_err)?;
            let desc = match o.get("direction") {
                Some(d) if !d.is_null() => d.enum_name().map_err(arg_err)? == "DESC",
                _ => false,
            };
            Ok(SortSpec { field, desc })
        })
        .collect()
}

/// `limit: Int`, `offset: Int`: `(limit, offset)`.
pub(crate) fn page_args(a: &ObjectAccessor<'_>) -> Result<(Option<u32>, u64), GqlError> {
    let limit = match a.get("limit").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => {
            let n = v.i64().map_err(arg_err)?;
            Some(u32::try_from(n).map_err(|_| {
                GqlError::invalid_value("limit", "limit must be between 0 and 1000")
            })?)
        }
    };
    let offset = match a.get("offset").filter(|v| !v.is_null()) {
        None => 0,
        Some(v) => u64::try_from(v.i64().map_err(arg_err)?)
            .map_err(|_| GqlError::invalid_value("offset", "offset must not be negative"))?,
    };
    Ok((limit, offset))
}

/// An optional `BigInt` argument (a number or a numeric string).
pub(crate) fn opt_i64_arg(a: &ObjectAccessor<'_>, name: &str) -> Result<Option<i64>, GqlError> {
    match a.get(name) {
        None => Ok(None),
        Some(v) if v.is_null() => Ok(None),
        Some(v) => {
            if let Ok(n) = v.i64() {
                return Ok(Some(n));
            }
            v.string()
                .ok()
                .and_then(|s| s.trim().parse::<i64>().ok())
                .map(Some)
                .ok_or_else(|| GqlError::invalid_value(name, format!("{name} must be an integer")))
        }
    }
}

/// The optional `version: ItemVersion` argument.
pub(crate) fn version_arg(a: &ObjectAccessor<'_>) -> Result<ochna_query::ItemVersion, GqlError> {
    match a.get("version") {
        None => Ok(ochna_query::ItemVersion::Published),
        Some(v) if v.is_null() => Ok(ochna_query::ItemVersion::Published),
        Some(v) => {
            let name = v.enum_name().map_err(arg_err)?;
            ochna_query::ItemVersion::parse(name).ok_or_else(|| {
                GqlError::invalid_value("version", "version must be PUBLISHED or DRAFT")
            })
        }
    }
}

/// An input object (`XCreateInput` / `XUpdateInput`) as an item. Fields that
/// are absent stay absent; an explicit `null` is sent as `null`. A `BigInt`
/// given as a numeric string is turned into a number, because the IR (like
/// REST) wants JSON numbers for integers.
pub(crate) fn item_from(coll: &CollectionDef, v: ValueAccessor<'_>) -> Result<Record, GqlError> {
    let Json::Object(mut map) = to_json(v.as_value())? else {
        return Err(GqlError::invalid_request("item data must be an object"));
    };
    for f in &coll.fields {
        if f.field_type != FieldType::Bigint {
            continue;
        }
        if let Some(Json::String(s)) = map.get(&f.name) {
            let n: i64 = s
                .trim()
                .parse()
                .map_err(|_| GqlError::invalid_value(&f.name, "expected an integer"))?;
            map.insert(f.name.clone(), Json::from(n));
        }
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use async_graphql::Name;

    use super::*;

    #[test]
    fn enums_and_objects_become_json() {
        let v = Value::Object(
            [
                (Name::new("a"), Value::Enum(Name::new("ASC"))),
                (Name::new("b"), Value::from(3)),
            ]
            .into_iter()
            .collect(),
        );
        assert_eq!(
            to_json(&v).unwrap(),
            serde_json::json!({"a": "ASC", "b": 3})
        );
    }

    #[test]
    fn uuid_errors_are_invalid_value() {
        let e = parse_uuid("nope", "id").unwrap_err();
        assert_eq!(e.code, "invalid_value");
        assert_eq!(e.details.unwrap()["field"], "id");
        assert!(parse_uuid(&Uuid::new_v4().to_string(), "id").is_ok());
    }
}
