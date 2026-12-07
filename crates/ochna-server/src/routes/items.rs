//! `/items/{collection}`: the REST adapter of the content operations. It only
//! parses requests into IR parameters and renders results; permissions are the
//! business of [`crate::enforce`].

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use ochna_auth::Action;
use ochna_query::{Filter, QueryError, Record, SortSpec, Target};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::parse_uuid;
use crate::{
    enforce::{ReadParams, not_found_item},
    error::ApiError,
    extract::{ApiJson, ApiQuery, Auth},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/items/{collection}",
            get(list_items)
                .post(create_items)
                .patch(update_many)
                .delete(delete_many),
        )
        .route(
            "/items/{collection}/{id}",
            get(get_item).patch(update_item).delete(delete_item),
        )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    fields: Option<String>,
    filter: Option<String>,
    sort: Option<String>,
    limit: Option<u32>,
    offset: Option<u64>,
    meta: Option<String>,
}

fn parse_fields(raw: &str) -> Option<Vec<String>> {
    let fields: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if fields.iter().any(|f| f == "*") {
        return None;
    }
    Some(fields)
}

fn parse_sort(raw: &str) -> Result<Vec<SortSpec>, ApiError> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s.strip_prefix('-') {
            Some(f) if !f.is_empty() => Ok(SortSpec::desc(f)),
            Some(_) => Err(ApiError::BadRequest("empty sort key".into())),
            None => Ok(SortSpec::asc(s)),
        })
        .collect()
}

fn parse_filter_param(raw: &str) -> Result<Filter, ApiError> {
    let v: Value = serde_json::from_str(raw)
        .map_err(|e| QueryError::InvalidFilter(format!("filter is not valid JSON: {e}")))?;
    Ok(Filter::from_json(&v)?)
}

async fn list_items(
    Auth(who): Auth,
    State(st): State<AppState>,
    Path(collection): Path<String>,
    ApiQuery(q): ApiQuery<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let mut total_count = false;
    for part in q.meta.as_deref().unwrap_or("").split(',').map(str::trim) {
        match part {
            "" => {}
            "total_count" | "*" => total_count = true,
            other => {
                return Err(ApiError::BadRequest(format!(
                    "unknown meta value '{other}' (expected total_count)"
                )));
            }
        }
    }
    let params = ReadParams {
        fields: q.fields.as_deref().and_then(parse_fields),
        filter: q.filter.as_deref().map(parse_filter_param).transpose()?,
        sort: q
            .sort
            .as_deref()
            .map(parse_sort)
            .transpose()?
            .unwrap_or_default(),
        limit: q.limit,
        offset: q.offset.unwrap_or(0),
        total_count,
    };
    let out = st.enforcer().read(&who, &collection, params).await?;
    let mut body = json!({ "data": out.rows });
    if let Some(n) = out.total_count {
        body["meta"] = json!({ "total_count": n });
    }
    Ok(Json(body))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetQuery {
    fields: Option<String>,
}

async fn get_item(
    Auth(who): Auth,
    State(st): State<AppState>,
    Path((collection, id)): Path<(String, String)>,
    ApiQuery(q): ApiQuery<GetQuery>,
) -> Result<Json<Value>, ApiError> {
    let id = parse_uuid(&id, "item")?;
    let fields = q.fields.as_deref().and_then(parse_fields);
    let row = st.enforcer().get(&who, &collection, id, fields).await?;
    Ok(Json(json!({ "data": row })))
}

fn object(v: Value, what: &str) -> Result<Record, ApiError> {
    match v {
        Value::Object(m) => Ok(m),
        _ => Err(ApiError::invalid_operation(format!(
            "{what} must be a JSON object"
        ))),
    }
}

async fn create_items(
    Auth(who): Auth,
    State(st): State<AppState>,
    Path(collection): Path<String>,
    ApiJson(body): ApiJson<Value>,
) -> Result<Response, ApiError> {
    let (items, many) = match body {
        Value::Array(list) => (
            list.into_iter()
                .map(|v| object(v, "every item"))
                .collect::<Result<Vec<_>, _>>()?,
            true,
        ),
        other => (vec![object(other, "the body")?], false),
    };
    let rows = st.enforcer().create(&who, &collection, items).await?;
    let data = if many {
        Value::Array(rows.into_iter().map(Value::Object).collect())
    } else {
        rows.into_iter()
            .next()
            .map(Value::Object)
            .ok_or_else(|| ApiError::internal("create returned no row"))?
    };
    Ok((StatusCode::CREATED, Json(json!({ "data": data }))).into_response())
}

async fn update_item(
    Auth(who): Auth,
    State(st): State<AppState>,
    Path((collection, id)): Path<(String, String)>,
    ApiJson(body): ApiJson<Value>,
) -> Result<Json<Value>, ApiError> {
    let id = parse_uuid(&id, "item")?;
    let patch = object(body, "the body")?;
    let rows = st
        .enforcer()
        .update(&who, &collection, Target::Id(id), patch)
        .await?;
    let row = rows.into_iter().next().ok_or_else(not_found_item)?;
    Ok(Json(json!({ "data": row })))
}

async fn delete_item(
    Auth(who): Auth,
    State(st): State<AppState>,
    Path((collection, id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let id = parse_uuid(&id, "item")?;
    let rows = st
        .enforcer()
        .delete(&who, &collection, Target::Id(id))
        .await?;
    if rows.is_empty() {
        return Err(not_found_item());
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `keys` xor `filter`. `Ok(None)` means "empty key list": nothing to do.
fn bulk_target(keys: Option<Vec<Uuid>>, filter: Option<Value>) -> Result<Option<Target>, ApiError> {
    match (keys, filter) {
        (Some(_), Some(_)) | (None, None) => Err(ApiError::invalid_operation(
            "exactly one of 'keys' or 'filter' is required",
        )),
        (Some(keys), None) if keys.is_empty() => Ok(None),
        (Some(keys), None) => Ok(Some(Target::Ids(keys))),
        (None, Some(f)) => Ok(Some(Target::Filter(Filter::from_json(&f)?))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BulkUpdateBody {
    keys: Option<Vec<Uuid>>,
    filter: Option<Value>,
    data: Value,
}

async fn update_many(
    Auth(who): Auth,
    State(st): State<AppState>,
    Path(collection): Path<String>,
    ApiJson(body): ApiJson<BulkUpdateBody>,
) -> Result<Json<Value>, ApiError> {
    let patch = object(body.data, "'data'")?;
    let Some(target) = bulk_target(body.keys, body.filter)? else {
        st.enforcer().authorize(&who, &collection, Action::Update)?;
        return Ok(Json(json!({ "data": [] })));
    };
    let rows = st
        .enforcer()
        .update(&who, &collection, target, patch)
        .await?;
    Ok(Json(json!({ "data": rows })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BulkDeleteBody {
    keys: Option<Vec<Uuid>>,
    filter: Option<Value>,
}

async fn delete_many(
    Auth(who): Auth,
    State(st): State<AppState>,
    Path(collection): Path<String>,
    ApiJson(body): ApiJson<BulkDeleteBody>,
) -> Result<StatusCode, ApiError> {
    match bulk_target(body.keys, body.filter)? {
        Some(target) => {
            st.enforcer().delete(&who, &collection, target).await?;
        }
        None => st.enforcer().authorize(&who, &collection, Action::Delete)?,
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_parameter() {
        assert_eq!(
            parse_fields("title, views ,,id"),
            Some(vec!["title".into(), "views".into(), "id".into()])
        );
        assert_eq!(parse_fields("*"), None, "star means every readable field");
        assert_eq!(parse_fields("title,*"), None);
        assert_eq!(
            parse_fields(""),
            Some(vec![]),
            "rejected later as an empty selection"
        );
    }

    #[test]
    fn sort_parameter() {
        let s = parse_sort("-created_at, title").unwrap();
        assert_eq!(
            s,
            vec![SortSpec::desc("created_at"), SortSpec::asc("title")]
        );
        assert!(parse_sort("").unwrap().is_empty());
        assert!(matches!(parse_sort("-"), Err(ApiError::BadRequest(_))));
    }

    #[test]
    fn bulk_target_rules() {
        let id = Uuid::new_v4();
        assert!(matches!(
            bulk_target(Some(vec![id]), None),
            Ok(Some(Target::Ids(_)))
        ));
        assert!(matches!(bulk_target(Some(vec![]), None), Ok(None)));
        assert!(matches!(
            bulk_target(None, Some(json!({"a": 1}))),
            Ok(Some(Target::Filter(_)))
        ));
        assert!(bulk_target(None, None).is_err());
        assert!(bulk_target(Some(vec![id]), Some(json!({"a": 1}))).is_err());
        assert!(bulk_target(None, Some(json!([1]))).is_err());
    }

    #[test]
    fn filter_parameter_is_json() {
        assert!(parse_filter_param(r#"{"a": {"_eq": 1}}"#).is_ok());
        assert!(parse_filter_param("{oops").is_err());
    }
}
