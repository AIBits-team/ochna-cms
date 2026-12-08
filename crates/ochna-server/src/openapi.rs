//! `/openapi.json`: an OpenAPI 3.1 document generated from the live
//! [`SchemaSnapshot`]. The document is cached per schema version and rebuilt
//! lazily when the version changes, so it always describes exactly the
//! collections that exist.

use std::sync::Mutex;

use axum::body::Bytes;
use ochna_schema::{CollectionDef, FieldDef, FieldType, SchemaSnapshot, workflow};
use serde_json::{Map, Value, json};

#[path = "openapi_omni.rs"]
mod omni_doc;
use omni_doc::omni_paths;

/// Cache of the rendered document, keyed by schema version.
#[derive(Default)]
pub struct OpenApiCache {
    slot: Mutex<Option<(i64, Bytes)>>,
}

impl OpenApiCache {
    /// The document for `snapshot`, rendered at most once per version.
    pub fn get(&self, snapshot: &SchemaSnapshot) -> Bytes {
        let mut slot = self.slot.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((version, body)) = slot.as_ref()
            && *version == snapshot.version
        {
            return body.clone();
        }
        let body = Bytes::from(
            serde_json::to_vec(&build(snapshot)).expect("an OpenAPI document serialises"),
        );
        *slot = Some((snapshot.version, body.clone()));
        body
    }
}

fn schema_ref(name: &str) -> Value {
    json!({ "$ref": format!("#/components/schemas/{name}") })
}

fn json_content(schema: Value) -> Value {
    json!({ "application/json": { "schema": schema } })
}

fn error_response(description: &str) -> Value {
    json!({ "description": description, "content": json_content(schema_ref("Error")) })
}

/// JSON schema of one field's value.
fn field_schema(f: &FieldDef) -> Value {
    let (ty, format): (Option<&str>, Option<&str>) = match f.field_type {
        FieldType::String | FieldType::Text => (Some("string"), None),
        FieldType::Integer => (Some("integer"), Some("int32")),
        FieldType::Bigint => (Some("integer"), Some("int64")),
        FieldType::Boolean => (Some("boolean"), None),
        FieldType::Decimal => (Some("string"), Some("decimal")),
        FieldType::Timestamp => (Some("string"), Some("date-time")),
        FieldType::Uuid => (Some("string"), Some("uuid")),
        FieldType::Json => (None, None),
    };
    let mut s = Map::new();
    if let Some(ty) = ty {
        if f.nullable {
            s.insert("type".into(), json!([ty, "null"]));
        } else {
            s.insert("type".into(), json!(ty));
        }
    }
    if let Some(format) = format {
        s.insert("format".into(), json!(format));
    }
    if f.field_type == FieldType::String {
        s.insert("maxLength".into(), json!(255));
    }
    let mut description = f.description.clone().unwrap_or_default();
    if f.field_type == FieldType::Decimal {
        if !description.is_empty() {
            description.push_str("\n\n");
        }
        description.push_str("decimal number as a string; JSON numbers are accepted as input");
    }
    if !description.is_empty() {
        s.insert("description".into(), json!(description));
    }
    if let Some(hint) = &f.agent_hint {
        s.insert("x-agent-hint".into(), json!(hint));
    }
    if let Some(d) = f
        .default
        .as_ref()
        .and_then(|d| serde_json::to_value(d).ok())
    {
        s.insert("default".into(), d);
    }
    Value::Object(s)
}

/// `<name>`, `<name>Create`, `<name>Update`. Collection names are lower case,
/// so these can never collide with each other or with the fixed names.
fn collection_schemas(c: &CollectionDef) -> [(String, Value); 3] {
    let mut read_props = Map::new();
    read_props.insert(
        "id".into(),
        json!({ "type": "string", "format": "uuid", "readOnly": true }),
    );
    read_props.insert(
        "created_at".into(),
        json!({ "type": "string", "format": "date-time", "readOnly": true }),
    );
    read_props.insert(
        "updated_at".into(),
        json!({ "type": "string", "format": "date-time", "readOnly": true }),
    );
    let mut write_props = Map::new();
    let mut required = Vec::new();
    for f in &c.fields {
        let mut s = field_schema(f);
        if c.has_workflow() && workflow::is_managed(&f.name) {
            // Written only by publish, unpublish, schedule and the scheduler.
            s["readOnly"] = json!(true);
            if f.name == workflow::STATUS {
                s["enum"] = json!(workflow::STATUSES);
            }
            read_props.insert(f.name.clone(), s);
            continue;
        }
        read_props.insert(f.name.clone(), s.clone());
        write_props.insert(f.name.clone(), s);
        if !f.nullable && f.default.is_none() {
            required.push(Value::String(f.name.clone()));
        }
    }
    let generic = "A stored item. A role may see only a subset of the fields; the system columns are always present.";
    let mut read = json!({
        "type": "object",
        "description": match &c.description {
            Some(d) => format!("{d}\n\n{generic}"),
            None => generic.to_string(),
        },
        "properties": read_props,
        "required": ["id", "created_at", "updated_at"],
    });
    if let Some(hint) = &c.agent_hint {
        read["x-agent-hint"] = json!(hint);
    }
    // How the collection stores its items (`typed` table or `flex` EAV rows,
    // ADR-008): the same API either way, but the performance profile and the
    // schema-change cost differ, so clients and generators may want to know.
    read["x-ochna-mode"] = json!(c.mode.as_str());
    let mut create = json!({
        "type": "object",
        "properties": write_props,
        "additionalProperties": false,
    });
    if !required.is_empty() {
        create["required"] = Value::Array(required);
    }
    let update = json!({
        "type": "object",
        "properties": write_props,
        "additionalProperties": false,
        "minProperties": 1,
    });
    [
        (c.name.clone(), read),
        (format!("{}Create", c.name), create),
        (format!("{}Update", c.name), update),
    ]
}

fn item_paths(c: &CollectionDef, paths: &mut Map<String, Value>) {
    let name = &c.name;
    let tag = json!([name]);
    let item = schema_ref(name);
    let create = schema_ref(&format!("{name}Create"));
    let update = schema_ref(&format!("{name}Update"));
    let id_param = json!({ "name": "id", "in": "path", "required": true, "schema": { "type": "string", "format": "uuid" } });
    let fields_param = json!({ "name": "fields", "in": "query", "description": "comma separated field names; `*` = all readable", "schema": { "type": "string" } });

    let expand_param = json!({ "name": "expand", "in": "query", "description": "comma separated relations to embed: `<collection>` for a many-to-one through a `uuid` field `<collection>_id`, `<source>_by_<field>` for the reverse (one level; the related collection's permissions apply)", "schema": { "type": "string" } });
    let list_params = json!([
        fields_param,
        expand_param,
        { "name": "filter", "in": "query", "description": "filter expression (URL encoded JSON)", "schema": { "type": "string" } },
        { "name": "sort", "in": "query", "description": "comma separated, leading `-` = descending", "schema": { "type": "string" } },
        { "name": "limit", "in": "query", "schema": { "type": "integer", "minimum": 0, "maximum": 1000, "default": 100 } },
        { "name": "offset", "in": "query", "schema": { "type": "integer", "minimum": 0, "default": 0 } },
        { "name": "meta", "in": "query", "description": "`total_count` adds meta.total_count", "schema": { "type": "string" } },
    ]);
    let bulk_target = json!({
        "type": "object",
        "properties": {
            "keys": { "type": "array", "items": { "type": "string", "format": "uuid" }, "maxItems": 1000 },
            "filter": { "type": "object" },
        },
        "additionalProperties": false,
    });
    let mut bulk_update_body = bulk_target.clone();
    bulk_update_body["properties"]["data"] = update.clone();
    bulk_update_body["required"] = json!(["data"]);

    paths.insert(
        format!("/items/{name}"),
        json!({
            "get": {
                "operationId": format!("list_{name}"),
                "summary": format!("List {name} items"),
                "tags": tag,
                "parameters": list_params,
                "responses": {
                    "200": { "description": "items", "content": json_content(json!({
                        "type": "object",
                        "properties": {
                            "data": { "type": "array", "items": item },
                            "meta": { "type": "object", "properties": { "total_count": { "type": "integer" } } },
                        },
                        "required": ["data"],
                    })) },
                    "400": error_response("invalid query"),
                    "401": error_response("authentication required"),
                    "403": error_response("forbidden"),
                    "404": error_response("unknown collection"),
                },
            },
            "post": {
                "operationId": format!("create_{name}"),
                "summary": format!("Create one or many {name} items"),
                "tags": tag,
                "requestBody": { "required": true, "content": json_content(json!({
                    "oneOf": [create, { "type": "array", "items": create, "minItems": 1, "maxItems": 1000 }],
                })) },
                "responses": {
                    "201": { "description": "created", "content": json_content(json!({
                        "type": "object",
                        "properties": { "data": { "oneOf": [item, { "type": "array", "items": item }] } },
                        "required": ["data"],
                    })) },
                    "400": error_response("invalid request"),
                    "401": error_response("authentication required"),
                    "403": error_response("forbidden"),
                    "404": error_response("unknown collection"),
                    "409": error_response("unique constraint violated"),
                    "422": error_response("unknown or missing field"),
                },
            },
            "patch": {
                "operationId": format!("update_many_{name}"),
                "summary": format!("Update many {name} items by keys or filter"),
                "tags": tag,
                "requestBody": { "required": true, "content": json_content(bulk_update_body) },
                "responses": {
                    "200": { "description": "updated items", "content": json_content(json!({
                        "type": "object",
                        "properties": { "data": { "type": "array", "items": item } },
                        "required": ["data"],
                    })) },
                    "400": error_response("invalid request"),
                    "401": error_response("authentication required"),
                    "403": error_response("forbidden"),
                    "404": error_response("unknown collection"),
                    "422": error_response("unknown field"),
                },
            },
            "delete": {
                "operationId": format!("delete_many_{name}"),
                "summary": format!("Delete many {name} items by keys or filter"),
                "tags": tag,
                "requestBody": { "required": true, "content": json_content(bulk_target) },
                "responses": {
                    "204": { "description": "deleted" },
                    "400": error_response("invalid request"),
                    "401": error_response("authentication required"),
                    "403": error_response("forbidden"),
                    "404": error_response("unknown collection"),
                },
            },
        }),
    );
    paths.insert(
        format!("/items/{name}/{{id}}"),
        json!({
            "parameters": [id_param],
            "get": {
                "operationId": format!("get_{name}"),
                "summary": format!("Get one {name} item"),
                "tags": tag,
                "parameters": [fields_param, expand_param],
                "responses": {
                    "200": { "description": "the item", "content": json_content(json!({
                        "type": "object", "properties": { "data": item }, "required": ["data"],
                    })) },
                    "401": error_response("authentication required"),
                    "403": error_response("forbidden"),
                    "404": error_response("not found or not visible"),
                },
            },
            "patch": {
                "operationId": format!("update_{name}"),
                "summary": format!("Update one {name} item"),
                "tags": tag,
                "requestBody": { "required": true, "content": json_content(update) },
                "responses": {
                    "200": { "description": "the updated item", "content": json_content(json!({
                        "type": "object", "properties": { "data": item }, "required": ["data"],
                    })) },
                    "400": error_response("invalid request"),
                    "401": error_response("authentication required"),
                    "403": error_response("forbidden"),
                    "404": error_response("not found or not visible"),
                    "409": error_response("unique constraint violated"),
                    "422": error_response("unknown field"),
                },
            },
            "delete": {
                "operationId": format!("delete_{name}"),
                "summary": format!("Delete one {name} item"),
                "tags": tag,
                "responses": {
                    "204": { "description": "deleted" },
                    "401": error_response("authentication required"),
                    "403": error_response("forbidden"),
                    "404": error_response("not found or not visible"),
                },
            },
        }),
    );
}

/// The content workflow routes of a collection that opted in (ADR-013).
fn workflow_paths(c: &CollectionDef, paths: &mut Map<String, Value>) {
    let name = &c.name;
    let tag = json!([name]);
    let item = schema_ref(name);
    let id_param = json!({ "name": "id", "in": "path", "required": true, "schema": { "type": "string", "format": "uuid" } });
    let one = json!({ "description": "the item after the transition", "content": json_content(json!({
        "type": "object", "properties": { "data": item }, "required": ["data"],
    })) });
    let many = json!({ "description": "the items that changed", "content": json_content(json!({
        "type": "object", "properties": { "data": { "type": "array", "items": item } }, "required": ["data"],
    })) });
    let to_param = json!({ "name": "to", "in": "query", "description": "`draft` (default) or `archived`", "schema": { "type": "string", "enum": ["draft", "archived"] } });
    let needs = "Needs the `publish` permission (its row filter applies); the item must be visible to the caller. ";
    let errors = |extra: Value| {
        let mut r = json!({
            "400": error_response("invalid request"),
            "401": error_response("authentication required"),
            "403": error_response("forbidden (no publish permission, or an agent below the publish autonomy level)"),
            "404": error_response("not found or not visible"),
        });
        if let (Some(r), Some(e)) = (r.as_object_mut(), extra.as_object()) {
            r.extend(e.clone());
        }
        r
    };
    let bulk_body = json!({
        "type": "object",
        "properties": {
            "keys": { "type": "array", "items": { "type": "string", "format": "uuid" }, "maxItems": 1000 },
            "filter": { "type": "object" },
        },
        "additionalProperties": false,
        "description": "exactly one of `keys` or `filter`",
    });
    let mut publish = errors(json!({}));
    publish["200"] = one.clone();
    let mut unpublish = errors(json!({}));
    unpublish["200"] = one.clone();
    let mut schedule = errors(
        json!({ "422": error_response("not a collection with a workflow, or the schedule is invalid (a past date, unpublish_at not after publish_at)") }),
    );
    schedule["200"] = one.clone();
    paths.insert(
        format!("/items/{name}/{{id}}/publish"),
        json!({
            "parameters": [id_param],
            "post": {
                "operationId": format!("publish_{name}"),
                "summary": format!("Publish one {name} item"),
                "description": format!("{needs}Idempotent: an item that is already published is returned unchanged. A pending `publish_at` is consumed."),
                "tags": tag,
                "responses": publish,
            },
        }),
    );
    paths.insert(
        format!("/items/{name}/{{id}}/unpublish"),
        json!({
            "parameters": [id_param],
            "post": {
                "operationId": format!("unpublish_{name}"),
                "summary": format!("Take one {name} item back to draft (or archive it)"),
                "description": format!("{needs}Idempotent: an item that is not published is returned unchanged. A pending `unpublish_at` is consumed."),
                "tags": tag,
                "parameters": [to_param],
                "responses": unpublish,
            },
        }),
    );
    paths.insert(
        format!("/items/{name}/{{id}}/schedule"),
        json!({
            "parameters": [id_param],
            "put": {
                "operationId": format!("schedule_{name}"),
                "summary": format!("Schedule publication and/or unpublication of one {name} item"),
                "description": format!("{needs}A date that is left out stays as it is, `null` clears it. Dates are RFC 3339 and must lie in the future; `unpublish_at` must follow `publish_at`. The node's scheduler applies them when they fall due (ADR-013). Not available for flex collections."),
                "tags": tag,
                "requestBody": { "required": true, "content": json_content(json!({
                    "type": "object",
                    "properties": {
                        "publish_at": { "type": ["string", "null"], "format": "date-time" },
                        "unpublish_at": { "type": ["string", "null"], "format": "date-time" },
                    },
                    "additionalProperties": false,
                })) },
                "responses": schedule,
            },
            "delete": {
                "operationId": format!("unschedule_{name}"),
                "summary": format!("Clear both schedule dates of one {name} item"),
                "description": needs,
                "tags": tag,
                "responses": schedule,
            },
        }),
    );
    let mut bulk_pub = errors(json!({}));
    bulk_pub["200"] = many.clone();
    let mut bulk_unpub = errors(json!({}));
    bulk_unpub["200"] = many;
    paths.insert(
        format!("/items/{name}/publish"),
        json!({
            "post": {
                "operationId": format!("publish_{name}_many"),
                "summary": format!("Publish many {name} items"),
                "description": format!("{needs}Answers the items that changed; the ones already published are not part of the answer."),
                "tags": tag,
                "requestBody": { "required": true, "content": json_content(bulk_body.clone()) },
                "responses": bulk_pub,
            },
        }),
    );
    paths.insert(
        format!("/items/{name}/unpublish"),
        json!({
            "post": {
                "operationId": format!("unpublish_{name}_many"),
                "summary": format!("Unpublish many {name} items"),
                "description": format!("{needs}Answers the items that changed."),
                "tags": tag,
                "parameters": [to_param],
                "requestBody": { "required": true, "content": json_content(bulk_body) },
                "responses": bulk_unpub,
            },
        }),
    );

    versions_paths(c, paths);
}

/// Content versions (ADR-017): the pending draft version of a published item.
/// Adds the `version` and `expected_draft_version` parameters to the item
/// routes of a typed collection with a workflow and the `/draft` route.
fn versions_paths(c: &CollectionDef, paths: &mut Map<String, Value>) {
    // Flex collections keep the single-version behaviour (ADR-017).
    if c.mode == ochna_schema::CollectionMode::Flex {
        return;
    }
    let name = &c.name;
    let tag = json!([name]);
    let item = schema_ref(name);
    let id_param = json!({ "name": "id", "in": "path", "required": true, "schema": { "type": "string", "format": "uuid" } });
    let version_param = json!({ "name": "version", "in": "query", "description": "`published` (default) or `draft`: the item with its pending draft version applied. `draft` needs the update or publish permission.", "schema": { "type": "string", "enum": ["published", "draft"] } });
    let expected_param = json!({ "name": "expected_draft_version", "in": "query", "description": "act only if the item's pending draft version is this one (`0`: it has none); otherwise 409 `version_conflict`", "schema": { "type": "integer", "minimum": 0 } });
    let mut push = |path: String, method: &str, params: Vec<Value>| {
        if let Some(list) = paths
            .get_mut(&path)
            .and_then(|p| p.get_mut(method))
            .and_then(|o| o.as_object_mut())
            .map(|o| o.entry("parameters").or_insert_with(|| json!([])))
            .and_then(|v| v.as_array_mut())
        {
            list.extend(params);
        }
    };
    push(format!("/items/{name}"), "get", vec![version_param.clone()]);
    push(
        format!("/items/{name}/{{id}}"),
        "get",
        vec![version_param.clone()],
    );
    push(
        format!("/items/{name}/{{id}}"),
        "patch",
        vec![expected_param.clone()],
    );
    push(
        format!("/items/{name}/{{id}}/publish"),
        "post",
        vec![expected_param.clone()],
    );
    let draft_info = json!({
        "type": "object",
        "properties": {
            "id": { "type": "string", "format": "uuid" },
            "version": { "type": "integer", "description": "opaque, only grows; pass it back as `expected_draft_version`" },
            "created_at": { "type": "string", "format": "date-time" },
            "updated_at": { "type": "string", "format": "date-time" },
            "created_by": { "type": ["string", "null"] },
            "updated_by": { "type": ["string", "null"] },
            "changed_fields": { "type": "array", "items": { "type": "string" } },
        },
        "required": ["id", "version", "changed_fields"],
    });
    paths.insert(
        format!("/items/{name}/{{id}}/draft"),
        json!({
            "parameters": [id_param],
            "get": {
                "operationId": format!("draft_{name}"),
                "summary": format!("What is pending on one {name} item"),
                "description": "The pending draft version of a published item: its version token and the fields it changes. Needs the update or publish permission (the editing filter applies). 404 when nothing is pending (ADR-017).",
                "tags": tag,
                "responses": {
                    "200": { "description": "the pending version", "content": json_content(json!({
                        "type": "object", "properties": { "data": draft_info }, "required": ["data"],
                    })) },
                    "401": error_response("authentication required"),
                    "403": error_response("forbidden"),
                    "404": error_response("not found, not visible or nothing pending"),
                    "422": error_response("not a collection with a workflow"),
                    "501": error_response("flex collection"),
                },
            },
            "delete": {
                "operationId": format!("discard_draft_{name}"),
                "summary": format!("Discard the pending draft version of one {name} item"),
                "description": "Drops the pending version and clears a schedule of its publication; the published item stays. Idempotent. Needs the update or publish permission.",
                "tags": tag,
                "parameters": [expected_param],
                "responses": {
                    "200": { "description": "the published item", "content": json_content(json!({
                        "type": "object", "properties": { "data": item }, "required": ["data"],
                    })) },
                    "401": error_response("authentication required"),
                    "403": error_response("forbidden"),
                    "404": error_response("not found or not visible"),
                    "409": error_response("version_conflict: the pending version is not the expected one"),
                },
            },
        }),
    );
}

/// `GET /items/{name}/{id}/revisions`.
fn revision_paths(c: &CollectionDef, paths: &mut Map<String, Value>) {
    let name = &c.name;
    paths.insert(
        format!("/items/{name}/{{id}}/revisions"),
        json!({
            "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string", "format": "uuid" } }],
            "get": {
                "operationId": format!("revisions_{name}"),
                "summary": format!("Revisions of one {name} item, newest first"),
                "description": "Needs read permission on the item (administrators also see revisions of deleted items). Data and delta are limited to the fields the caller may read.",
                "tags": [name],
                "parameters": paging_params(),
                "responses": {
                    "200": { "description": "revisions", "content": json_content(list_of(schema_ref("Revision"))) },
                    "400": error_response("invalid query"),
                    "401": error_response("authentication required"),
                    "403": error_response("forbidden"),
                    "404": error_response("item not found or not visible"),
                },
            },
        }),
    );
}

fn paging_params() -> Value {
    json!([
        { "name": "limit", "in": "query", "schema": { "type": "integer", "minimum": 0, "maximum": 1000, "default": 100 } },
        { "name": "offset", "in": "query", "schema": { "type": "integer", "minimum": 0, "default": 0 } },
        { "name": "meta", "in": "query", "description": "`total_count` adds meta.total_count", "schema": { "type": "string" } },
    ])
}

fn list_of(item: Value) -> Value {
    json!({
        "type": "object",
        "properties": {
            "data": { "type": "array", "items": item },
            "meta": { "type": "object", "properties": { "total_count": { "type": "integer" } } },
        },
        "required": ["data"],
    })
}

/// `/activity` and `/revisions/{id}` (administrators).
fn audit_paths(paths: &mut Map<String, Value>) {
    let mut params = vec![
        json!({ "name": "collection", "in": "query", "description": "collection name; `$schema` for schema changes", "schema": { "type": "string" } }),
        json!({ "name": "item", "in": "query", "description": "item key (with `collection`)", "schema": { "type": "string" } }),
        json!({ "name": "actor", "in": "query", "description": "actor id", "schema": { "type": "string", "format": "uuid" } }),
        json!({ "name": "actor_kind", "in": "query", "schema": { "type": "string", "enum": ["user", "agent", "token", "anonymous", "system"] } }),
        json!({ "name": "action", "in": "query", "description": "exact action (`item.update`) or a prefix ending in `.*` (`item.*`)", "schema": { "type": "string" } }),
        json!({ "name": "change_set", "in": "query", "schema": { "type": "string", "format": "uuid" } }),
        json!({ "name": "since", "in": "query", "description": "RFC 3339, inclusive", "schema": { "type": "string", "format": "date-time" } }),
        json!({ "name": "until", "in": "query", "description": "RFC 3339, exclusive", "schema": { "type": "string", "format": "date-time" } }),
    ];
    if let Value::Array(p) = paging_params() {
        params.extend(p);
    }
    paths.insert(
        "/activity".into(),
        json!({ "get": {
            "operationId": "list_activity", "summary": "The activity log, newest first (administrators)", "tags": ["audit"],
            "parameters": params,
            "responses": {
                "200": { "description": "activities", "content": json_content(list_of(schema_ref("Activity"))) },
                "400": error_response("invalid query"),
                "401": error_response("authentication required"),
                "403": error_response("administrator access is required"),
            },
        } }),
    );
    paths.insert(
        "/revisions/{id}".into(),
        json!({ "get": {
            "operationId": "get_revision", "summary": "One revision (administrators)", "tags": ["audit"],
            "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "integer", "format": "int64" } }],
            "responses": {
                "200": { "description": "the revision", "content": json_content(json!({
                    "type": "object", "properties": { "data": schema_ref("Revision") }, "required": ["data"],
                })) },
                "401": error_response("authentication required"),
                "403": error_response("administrator access is required"),
                "404": error_response("not found"),
            },
        } }),
    );
}

fn fixed_paths(paths: &mut Map<String, Value>) {
    audit_paths(paths);
    let token_pair_ok = json!({ "description": "tokens", "content": json_content(json!({
        "type": "object",
        "properties": { "data": schema_ref("TokenPair") },
        "required": ["data"],
    })) });
    paths.insert(
        "/auth/login".into(),
        json!({ "post": {
            "operationId": "login", "summary": "Log in with email and password", "tags": ["auth"],
            "security": [],
            "requestBody": { "required": true, "content": json_content(json!({
                "type": "object",
                "properties": { "email": { "type": "string" }, "password": { "type": "string" } },
                "required": ["email", "password"], "additionalProperties": false,
            })) },
            "responses": {
                "200": token_pair_ok,
                "401": error_response("invalid credentials"),
                "429": error_response("too many attempts"),
            },
        } }),
    );
    paths.insert(
        "/auth/refresh".into(),
        json!({ "post": {
            "operationId": "refresh", "summary": "Exchange a refresh token (single use) for new tokens", "tags": ["auth"],
            "security": [],
            "requestBody": { "required": true, "content": json_content(json!({
                "type": "object",
                "properties": { "refresh_token": { "type": "string" } },
                "required": ["refresh_token"], "additionalProperties": false,
            })) },
            "responses": {
                "200": token_pair_ok,
                "401": error_response("token invalid or expired"),
            },
        } }),
    );
    paths.insert(
        "/auth/logout".into(),
        json!({ "post": {
            "operationId": "logout", "summary": "Revoke the session of a refresh token", "tags": ["auth"],
            "security": [],
            "requestBody": { "required": true, "content": json_content(json!({
                "type": "object",
                "properties": { "refresh_token": { "type": "string" } },
                "required": ["refresh_token"], "additionalProperties": false,
            })) },
            "responses": { "204": { "description": "session revoked" } },
        } }),
    );
    paths.insert(
        "/users/me".into(),
        json!({ "get": {
            "operationId": "me", "summary": "The authenticated user", "tags": ["auth"],
            "responses": {
                "200": { "description": "the user", "content": json_content(json!({
                    "type": "object", "properties": { "data": schema_ref("Me") }, "required": ["data"],
                })) },
                "401": error_response("authentication required"),
            },
        } }),
    );
    paths.insert(
        "/health".into(),
        json!({ "get": {
            "operationId": "health", "summary": "Liveness", "tags": ["system"], "security": [],
            "responses": { "200": { "description": "ok" } },
        } }),
    );
    paths.insert(
        "/ready".into(),
        json!({ "get": {
            "operationId": "ready", "summary": "Readiness (database reachable)", "tags": ["system"], "security": [],
            "responses": { "200": { "description": "ready" }, "503": { "description": "unavailable" } },
        } }),
    );
}

/// `/change-sets` (ochna-changeset, docs/change-sets.md).
fn change_set_paths(paths: &mut Map<String, Value>) {
    let id_param = json!([{ "name": "id", "in": "path", "required": true,
        "schema": { "type": "string", "format": "uuid" } }]);
    let set_ok = |description: &str| {
        json!({ "description": description, "content": json_content(json!({
        "type": "object", "properties": { "data": schema_ref("ChangeSet") }, "required": ["data"],
    })) })
    };
    let proposed_ok = |description: &str| {
        json!({ "description": description, "content": json_content(json!({
        "type": "object",
        "properties": { "data": schema_ref("ChangeSetProposed") },
        "required": ["data"],
    })) })
    };
    paths.insert(
        "/change-sets".into(),
        json!({
            "get": {
                "operationId": "listChangeSets", "summary": "List change sets (administrators and designated approvers see all, others their own), newest first", "tags": ["change-sets"],
                "parameters": [
                    { "name": "status", "in": "query", "schema": { "type": "string",
                        "enum": ["proposed", "approved", "applied", "rejected", "failed", "undone", "superseded"] } },
                    { "name": "limit", "in": "query", "schema": { "type": "integer", "minimum": 1, "maximum": 200, "default": 50 } },
                    { "name": "offset", "in": "query", "schema": { "type": "integer", "minimum": 0, "default": 0 } },
                ],
                "responses": {
                    "200": { "description": "change sets", "content": json_content(json!({
                        "type": "object",
                        "properties": { "data": { "type": "array", "items": schema_ref("ChangeSet") } },
                        "required": ["data"],
                    })) },
                    "401": error_response("authentication required"),
                },
            },
            "post": {
                "operationId": "proposeChangeSet",
                "summary": "Propose a change set: it is stored, planned (dry run with the caller's permissions) and decided",
                "tags": ["change-sets"],
                "requestBody": { "required": true, "content": json_content(json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string", "maxLength": 200 },
                        "reason": { "type": "string", "maxLength": 4000 },
                        "ops": { "type": "array", "minItems": 1, "maxItems": 200, "items": schema_ref("ChangeOp") },
                        "on_behalf_of": { "type": ["string", "null"], "format": "uuid" },
                    },
                    "required": ["ops"], "additionalProperties": false,
                })) },
                "responses": {
                    "201": proposed_ok("stored, planned and decided (a refused set is stored as rejected)"),
                    "401": error_response("authentication required"),
                    "422": error_response("malformed change set"),
                },
            },
        }),
    );
    paths.insert(
        "/change-sets/{id}".into(),
        json!({ "get": {
            "operationId": "getChangeSet", "summary": "One change set with its operations and last plan", "tags": ["change-sets"],
            "parameters": id_param,
            "responses": { "200": set_ok("the change set"), "404": error_response("not found or not visible") },
        } }),
    );
    paths.insert(
        "/change-sets/{id}/activity".into(),
        json!({ "get": {
            "operationId": "getChangeSetActivity",
            "summary": "The activity trail of a change set (lifecycle, schema changes, item writes); item write summaries are left out for non-administrators",
            "tags": ["change-sets"],
            "parameters": id_param,
            "responses": {
                "200": { "description": "activity entries, oldest first", "content": json_content(json!({
                    "type": "object",
                    "properties": { "data": { "type": "array", "items": schema_ref("Activity") } },
                    "required": ["data"],
                })) },
                "404": error_response("not found or not visible"),
            },
        } }),
    );
    paths.insert(
        "/change-sets/{id}/plan".into(),
        json!({ "post": {
            "operationId": "planChangeSet", "summary": "Re-plan a proposed change set against the current schema and permissions", "tags": ["change-sets"],
            "parameters": id_param,
            "responses": {
                "200": { "description": "plan and decision", "content": json_content(json!({
                    "type": "object",
                    "properties": { "data": { "type": "object", "properties": {
                        "plan": schema_ref("PlanReport"), "decision": schema_ref("Decision"),
                    } } },
                    "required": ["data"],
                })) },
                "404": error_response("not found or not visible"),
                "409": error_response("not proposed"),
            },
        } }),
    );
    paths.insert(
        "/change-sets/{id}/approve".into(),
        json!({ "post": {
            "operationId": "approveChangeSet",
            "summary": "Approve and apply in one transaction, with the author's permissions (administrators, or designated approvers whose role's approve_change_sets covers the risk class; never an agent, never one's own proposal)",
            "tags": ["change-sets"],
            "parameters": id_param,
            "responses": {
                "200": set_ok("applied"),
                "403": error_response("not an approver (forbidden), the risk class is above the role's ability (approval_level_too_low) or the caller proposed it (separation_of_duties)"),
                "409": error_response("not proposed, or the schema moved and the plan changed (details.plan holds the new plan)"),
                "422": error_response("applying failed and was rolled back; the set is now failed"),
                "501": error_response("an operation kind that cannot be applied yet (permission), or a publish operation on a collection without a content workflow"),
            },
        } }),
    );
    paths.insert(
        "/change-sets/{id}/reject".into(),
        json!({ "post": {
            "operationId": "rejectChangeSet", "summary": "Reject a proposed change set (administrators, or the author withdrawing it)", "tags": ["change-sets"],
            "parameters": id_param,
            "requestBody": { "required": false, "content": json_content(json!({
                "type": "object", "properties": { "note": { "type": "string" } }, "additionalProperties": false,
            })) },
            "responses": { "200": set_ok("rejected"), "403": error_response("forbidden"), "409": error_response("not proposed") },
        } }),
    );
    paths.insert(
        "/change-sets/{id}/undo".into(),
        json!({ "post": {
            "operationId": "undoChangeSet",
            "summary": "Undo an applied change set: a new change set of its inverses, applied at once for an administrator, proposed otherwise",
            "tags": ["change-sets"],
            "parameters": id_param,
            "responses": {
                "201": proposed_ok("the undo change set"),
                "409": error_response("not applied"),
                "422": error_response("an operation has no inverse, or applying failed"),
            },
        } }),
    );
}

/// Agent administration (ADR-010); administrators only.
fn agent_paths(paths: &mut Map<String, Value>) {
    let one = |desc: &str, schema: &str| {
        json!({ "description": desc, "content": json_content(json!({
            "type": "object", "properties": { "data": schema_ref(schema) }, "required": ["data"],
        })) })
    };
    let many = |desc: &str, schema: &str| {
        json!({ "description": desc, "content": json_content(json!({
            "type": "object",
            "properties": { "data": { "type": "array", "items": schema_ref(schema) } },
            "required": ["data"],
        })) })
    };
    let id_param = json!({ "name": "id", "in": "path", "required": true,
        "schema": { "type": "string", "format": "uuid" } });
    let tid_param = json!({ "name": "tid", "in": "path", "required": true,
        "schema": { "type": "string", "format": "uuid" } });
    let denied = |m: &mut Map<String, Value>| {
        m.insert("401".into(), error_response("authentication required"));
        m.insert(
            "403".into(),
            error_response("administrator access is required"),
        );
    };
    let responses = |pairs: Vec<(&str, Value)>| {
        let mut m = Map::new();
        for (k, v) in pairs {
            m.insert(k.into(), v);
        }
        denied(&mut m);
        Value::Object(m)
    };
    paths.insert(
        "/agents".into(),
        json!({
            "get": { "operationId": "listAgents", "summary": "List agents", "tags": ["agents"],
                "responses": responses(vec![("200", many("agents", "Agent"))]) },
            "post": { "operationId": "createAgent", "summary": "Create an agent", "tags": ["agents"],
                "requestBody": { "required": true, "content": json_content(schema_ref("AgentCreate")) },
                "responses": responses(vec![
                    ("201", one("the agent", "Agent")),
                    ("404", error_response("owner or cap role not found")),
                    ("422", error_response("invalid input")),
                ]) },
        }),
    );
    paths.insert(
        "/agents/mine".into(),
        json!({ "get": { "operationId": "listMyAgents",
            "summary": "The caller's own agents with today's usage (any signed-in person; not for agent tokens)",
            "tags": ["agents"],
            "responses": responses(vec![("200", many("agents", "Agent"))]) } }),
    );
    paths.insert(
        "/agents/{id}".into(),
        json!({
            "parameters": [id_param.clone()],
            "get": { "operationId": "getAgent", "summary": "One agent", "tags": ["agents"],
                "responses": responses(vec![("200", one("the agent", "Agent")),
                    ("404", error_response("not found"))]) },
            "patch": { "operationId": "updateAgent", "summary": "Change an agent", "tags": ["agents"],
                "requestBody": { "required": true, "content": json_content(schema_ref("AgentUpdate")) },
                "responses": responses(vec![("200", one("the agent", "Agent")),
                    ("404", error_response("not found"))]) },
            "delete": { "operationId": "deleteAgent", "summary": "Delete an agent and its tokens", "tags": ["agents"],
                "responses": responses(vec![("204", json!({ "description": "deleted" })),
                    ("404", error_response("not found"))]) },
        }),
    );
    for (path, op, summary) in [
        (
            "/agents/{id}/pause",
            "pauseAgent",
            "Pause an agent: its tokens are refused (403)",
        ),
        (
            "/agents/{id}/resume",
            "resumeAgent",
            "Resume a paused agent",
        ),
    ] {
        paths.insert(
            path.into(),
            json!({ "parameters": [id_param.clone()], "post": {
                "operationId": op, "summary": summary, "tags": ["agents"],
                "responses": responses(vec![("200", one("the agent", "Agent")),
                    ("404", error_response("not found"))]),
            } }),
        );
    }
    paths.insert(
        "/agents/{id}/tokens".into(),
        json!({
            "parameters": [id_param.clone()],
            "get": { "operationId": "listAgentTokens", "summary": "Tokens of an agent", "tags": ["agents"],
                "responses": responses(vec![("200", many("tokens", "AgentToken")),
                    ("404", error_response("agent not found"))]) },
            "post": { "operationId": "createAgentToken",
                "summary": "Issue an agent token; the secret is returned only here", "tags": ["agents"],
                "requestBody": { "required": true, "content": json_content(json!({
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "expires_at": { "type": "string", "format": "date-time",
                            "description": "default: now + OCHNA_AGENT_TOKEN_TTL_SECS (24 h)" },
                    },
                    "required": ["name"], "additionalProperties": false,
                })) },
                "responses": responses(vec![("201", one("the token, with its secret", "CreatedAgentToken")),
                    ("404", error_response("agent not found"))]) },
        }),
    );
    paths.insert(
        "/agents/{id}/tokens/{tid}".into(),
        json!({ "parameters": [id_param, tid_param], "delete": {
            "operationId": "revokeAgentToken", "summary": "Revoke an agent token (idempotent)", "tags": ["agents"],
            "responses": responses(vec![("204", json!({ "description": "revoked" })),
                ("404", error_response("not found"))]),
        } }),
    );
}

fn agent_schemas(schemas: &mut Map<String, Value>) {
    let autonomy = json!({ "type": "string", "enum": ["suggest", "draft", "edit", "publish"] });
    let uuid = json!({ "type": "string", "format": "uuid" });
    let nullable_uuid = json!({ "type": ["string", "null"], "format": "uuid" });
    schemas.insert(
        "Agent".into(),
        json!({
            "type": "object",
            "properties": {
                "id": uuid, "name": { "type": "string" }, "description": { "type": "string" },
                "owner_user_id": uuid,
                "status": { "type": "string", "enum": ["active", "paused"] },
                "autonomy_level": autonomy,
                "cap_role_id": nullable_uuid,
                "max_runs_per_day": { "type": ["integer", "null"], "description": "change set proposals per UTC day (enforced)" },
                "max_tokens_per_day": { "type": ["integer", "null"], "format": "int64", "description": "stored only: Ochna cannot see model tokens" },
                "max_tool_calls_per_day": { "type": ["integer", "null"], "description": "MCP tool calls per UTC day (enforced)" },
                "usage": { "type": "object", "description": "today's counters (UTC day)", "properties": {
                    "day": { "type": "string", "format": "date" },
                    "resets_at": { "type": "string", "format": "date-time" },
                    "proposals": { "type": "integer" }, "tool_calls": { "type": "integer" },
                    "proposals_denied": { "type": "integer" }, "tool_calls_denied": { "type": "integer" },
                } },
                "created_at": { "type": "string", "format": "date-time" },
                "updated_at": { "type": "string", "format": "date-time" },
            },
            "required": ["id", "name", "description", "owner_user_id", "status", "autonomy_level",
                "cap_role_id", "created_at", "updated_at"],
        }),
    );
    schemas.insert(
        "AgentCreate".into(),
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }, "description": { "type": "string" },
                "owner_user_id": { "type": "string", "format": "uuid", "description": "default: the caller" },
                "autonomy_level": autonomy,
                "cap_role_id": nullable_uuid,
                "max_runs_per_day": { "type": ["integer", "null"] },
                "max_tokens_per_day": { "type": ["integer", "null"] },
                "max_tool_calls_per_day": { "type": ["integer", "null"] },
            },
            "required": ["name"], "additionalProperties": false,
        }),
    );
    schemas.insert(
        "AgentUpdate".into(),
        json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }, "description": { "type": "string" },
                "owner_user_id": uuid,
                "status": { "type": "string", "enum": ["active", "paused"] },
                "autonomy_level": autonomy,
                "cap_role_id": nullable_uuid,
                "max_runs_per_day": { "type": ["integer", "null"] },
                "max_tokens_per_day": { "type": ["integer", "null"] },
                "max_tool_calls_per_day": { "type": ["integer", "null"] },
            },
            "minProperties": 1, "additionalProperties": false,
        }),
    );
    let token_props = json!({
        "id": uuid, "agent_id": uuid, "name": { "type": "string" },
        "prefix": { "type": "string" },
        "created_at": { "type": "string", "format": "date-time" },
        "expires_at": { "type": ["string", "null"], "format": "date-time" },
        "last_used_at": { "type": ["string", "null"], "format": "date-time" },
        "revoked_at": { "type": ["string", "null"], "format": "date-time" },
    });
    schemas.insert(
        "AgentToken".into(),
        json!({ "type": "object", "properties": token_props.clone(),
            "required": ["id", "agent_id", "name", "prefix", "created_at"] }),
    );
    let mut created = token_props;
    created["token"] = json!({ "type": "string", "description": "ochna_agt_..., shown once" });
    schemas.insert(
        "CreatedAgentToken".into(),
        json!({ "type": "object", "properties": created,
            "required": ["id", "agent_id", "name", "prefix", "created_at", "token"] }),
    );
}

fn fixed_schemas(schemas: &mut Map<String, Value>) {
    let actor = json!({
        "type": "object",
        "properties": {
            "kind": { "type": "string", "enum": ["user", "agent", "token", "anonymous", "system"] },
            "id": { "type": "string", "format": "uuid" },
            "on_behalf_of": { "type": ["string", "null"], "format": "uuid" },
        },
        "required": ["kind", "id", "on_behalf_of"],
    });
    schemas.insert(
        "Activity".into(),
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer", "format": "int64" },
                "at": { "type": "string", "format": "date-time" },
                "actor": actor,
                "action": { "type": "string", "examples": ["item.update"] },
                "collection": { "type": ["string", "null"] },
                "item": { "type": ["string", "null"] },
                "change_set_id": { "type": ["string", "null"], "format": "uuid" },
                "ip": { "type": ["string", "null"] },
                "summary": { "type": "object" },
                "revision_id": { "type": ["integer", "null"], "format": "int64" },
            },
            "required": ["id", "at", "actor", "action", "summary"],
        }),
    );
    schemas.insert(
        "Revision".into(),
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer", "format": "int64" },
                "activity_id": { "type": "integer", "format": "int64" },
                "collection": { "type": "string" },
                "item": { "type": "string" },
                "version": { "type": "integer", "minimum": 1 },
                "data": { "type": ["object", "null"], "description": "the item after the write; null for a delete" },
                "delta": { "type": ["object", "null"], "description": "the fields that changed" },
                "at": { "type": "string", "format": "date-time" },
                "action": { "type": "string" },
                "actor": actor,
            },
            "required": ["id", "activity_id", "collection", "item", "version", "at", "action", "actor"],
        }),
    );
    schemas.insert(
        "Error".into(),
        json!({
            "type": "object",
            "properties": { "error": {
                "type": "object",
                "properties": {
                    "code": { "type": "string" },
                    "message": { "type": "string" },
                    "details": { "type": "object" },
                },
                "required": ["code", "message"],
            } },
            "required": ["error"],
        }),
    );
    schemas.insert(
        "TokenPair".into(),
        json!({
            "type": "object",
            "properties": {
                "access_token": { "type": "string" },
                "refresh_token": { "type": "string" },
                "expires_in": { "type": "integer", "description": "seconds" },
            },
            "required": ["access_token", "refresh_token", "expires_in"],
        }),
    );
    schemas.insert(
        "Me".into(),
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "format": "uuid" },
                "email": { "type": "string" },
                "first_name": { "type": ["string", "null"] },
                "last_name": { "type": ["string", "null"] },
                "role": { "type": ["object", "null"], "properties": {
                    "id": { "type": "string", "format": "uuid" },
                    "name": { "type": "string" },
                } },
                "admin": { "type": "boolean" },
                "app_access": { "type": "boolean" },
                "approve_change_sets": { "type": "string", "enum": ["none", "instant", "rewrite", "destructive"],
                    "description": "the highest risk class of change set the caller may approve (administrators: destructive, and permission changes)" },
                "agent": { "type": "object", "description": "present for agent tokens",
                    "properties": {
                        "id": { "type": "string", "format": "uuid" },
                        "on_behalf_of": { "type": "string", "format": "uuid" },
                        "autonomy_level": { "type": "string", "enum": ["suggest", "draft", "edit", "publish"] },
                        "cap_role_id": { "type": ["string", "null"], "format": "uuid" },
                    } },
            },
            "required": ["id", "email", "role", "admin", "app_access", "approve_change_sets"],
        }),
    );
    schemas.insert(
        "ChangeOp".into(),
        json!({
            "type": "object",
            "description": "One operation. kind: schema (with action create_collection | drop_collection | add_field | update_field | drop_field and the body of the matching /schema endpoint), item_create {collection, data, draft?}, item_update {collection, key, data, draft?}, item_delete {collection, key}, item_restore {collection, data} (administrators), permission {role, permissions}, publish {collection, key, unpublish?}. See docs/change-sets.md.",
            "properties": {
                "kind": { "type": "string", "enum": ["schema", "item_create", "item_update", "item_delete", "item_restore", "permission", "publish"] },
                "action": { "type": "string", "enum": ["create_collection", "drop_collection", "add_field", "update_field", "drop_field"] },
                "collection": { "type": "string" },
                "key": { "type": "string", "format": "uuid" },
                "data": { "type": "object" },
                "draft": { "type": "boolean" },
            },
            "required": ["kind"],
        }),
    );
    schemas.insert(
        "PlanReport".into(),
        json!({
            "type": "object",
            "properties": {
                "base_schema_version": { "type": "integer" },
                "risk": { "type": "string", "enum": ["instant", "rewrite", "destructive"] },
                "valid": { "type": "boolean" },
                "permitted": { "type": "boolean" },
                "requires_human": { "type": "boolean" },
                "reasons": { "type": "array", "items": { "type": "string" } },
                "planned_at": { "type": "string", "format": "date-time" },
                "ops": { "type": "array", "items": { "type": "object", "properties": {
                    "seq": { "type": "integer" },
                    "kind": { "type": "string" },
                    "summary": { "type": "string" },
                    "class": { "type": "string", "enum": ["instant", "rewrite", "destructive"] },
                    "affected_rows": { "type": "integer" },
                    "permission": { "type": "object", "properties": {
                        "allowed": { "type": "boolean" }, "reason": { "type": "string" } } },
                    "error": { "type": "string" },
                    "warnings": { "type": "array", "items": { "type": "string" } },
                    "reversible": { "type": "boolean" },
                    "steps": { "type": "array", "items": { "type": "object" } },
                } } },
            },
            "required": ["base_schema_version", "risk", "valid", "permitted", "requires_human", "ops"],
        }),
    );
    schemas.insert(
        "Decision".into(),
        json!({
            "type": "object",
            "properties": {
                "outcome": { "type": "string", "enum": ["auto_apply", "needs_approval", "refused"] },
                "reasons": { "type": "array", "items": { "type": "string" } },
            },
            "required": ["outcome"],
        }),
    );
    schemas.insert(
        "ChangeSet".into(),
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "format": "uuid" },
                "title": { "type": "string" },
                "reason": { "type": "string" },
                "status": { "type": "string", "enum": ["proposed", "approved", "applied", "rejected", "failed", "undone", "superseded"] },
                "risk": { "type": "string", "enum": ["instant", "rewrite", "destructive"] },
                "author": { "type": "object", "properties": {
                    "kind": { "type": "string", "enum": ["user", "api_token", "agent"] },
                    "id": { "type": "string", "format": "uuid" },
                    "on_behalf_of": { "type": "string", "format": "uuid" },
                    "autonomy": { "type": "string", "enum": ["suggest", "draft", "edit", "publish"] },
                } },
                "base_schema_version": { "type": "integer" },
                "plan": { "oneOf": [schema_ref("PlanReport"), { "type": "null" }] },
                "decision": { "oneOf": [schema_ref("Decision"), { "type": "null" }] },
                "created_at": { "type": "string", "format": "date-time" },
                "decided_by": { "type": ["string", "null"], "format": "uuid" },
                "decided_at": { "type": ["string", "null"], "format": "date-time" },
                "applied_at": { "type": ["string", "null"], "format": "date-time" },
                "undo_of": { "type": ["string", "null"], "format": "uuid" },
                "error": { "type": ["string", "null"] },
                "ops": { "type": "array", "items": { "type": "object", "properties": {
                    "seq": { "type": "integer" },
                    "kind": { "type": "string" },
                    "class": { "type": "string" },
                    "payload": schema_ref("ChangeOp"),
                    "inverse": { "type": ["array", "null"], "items": schema_ref("ChangeOp"),
                        "description": "operations that undo this one (administrators only)" },
                } } },
            },
            "required": ["id", "status", "risk", "author", "ops"],
        }),
    );
    schemas.insert(
        "ChangeSetProposed".into(),
        json!({
            "type": "object",
            "properties": {
                "change_set": schema_ref("ChangeSet"),
                "plan": schema_ref("PlanReport"),
                "decision": schema_ref("Decision"),
                "applied": { "type": "boolean" },
            },
            "required": ["change_set", "plan", "decision", "applied"],
        }),
    );
}

/// Build the whole document for one schema snapshot.
pub fn build(snapshot: &SchemaSnapshot) -> Value {
    let mut paths = Map::new();
    fixed_paths(&mut paths);
    change_set_paths(&mut paths);
    agent_paths(&mut paths);
    omni_paths(&mut paths);
    let mut schemas = Map::new();
    fixed_schemas(&mut schemas);
    agent_schemas(&mut schemas);
    for c in snapshot.collections.values() {
        item_paths(c, &mut paths);
        if c.has_workflow() {
            workflow_paths(c, &mut paths);
        }
        revision_paths(c, &mut paths);
        for (name, schema) in collection_schemas(c) {
            schemas.insert(name, schema);
        }
    }
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Ochna CMS API",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "Generated from the live schema. Anonymous callers get the permissions of the Public role.",
        },
        "x-ochna-schema-version": snapshot.version,
        "servers": [{ "url": "/" }],
        "security": [{ "bearerAuth": [] }, { "apiToken": [] }, { "agentToken": [] }, {}],
        "paths": paths,
        "components": {
            "securitySchemes": {
                "bearerAuth": { "type": "http", "scheme": "bearer", "bearerFormat": "JWT",
                    "description": "access token from POST /auth/login" },
                "apiToken": { "type": "http", "scheme": "bearer", "bearerFormat": "ochna_pat_...",
                    "description": "static API token (sent as a bearer credential)" },
                "agentToken": { "type": "http", "scheme": "bearer", "bearerFormat": "ochna_agt_...",
                    "description": "agent token: acts as the agent, on behalf of its owner (ADR-010)" },
            },
            "schemas": schemas,
        },
    })
}

#[cfg(test)]
mod tests {
    use ochna_core::Value as CoreValue;
    use ochna_schema::CollectionDef;

    use super::*;

    fn field(name: &str, ty: FieldType, nullable: bool, default: Option<CoreValue>) -> FieldDef {
        let mut f = FieldDef::new(name, ty);
        f.nullable = nullable;
        f.default = default;
        f
    }

    fn snapshot(version: i64) -> SchemaSnapshot {
        SchemaSnapshot::new(
            version,
            [CollectionDef::new(
                "article",
                vec![
                    field("title", FieldType::String, false, None),
                    field("views", FieldType::Integer, false, Some(CoreValue::Int(0))),
                    field("price", FieldType::Decimal, true, None),
                    field("meta", FieldType::Json, true, None),
                    field("big", FieldType::Bigint, true, None),
                ],
            )],
        )
    }

    #[test]
    fn workflow_collections_get_their_routes_and_read_only_fields() {
        let mut c =
            CollectionDef::new("post", vec![field("title", FieldType::String, false, None)]);
        c.workflow = ochna_schema::WorkflowMode::DraftPublish;
        c.fields.extend(workflow::fields());
        let doc = build(&SchemaSnapshot::new(1, [c]));
        for (p, ops) in [
            ("/items/post/{id}/publish", &["post"][..]),
            ("/items/post/{id}/unpublish", &["post"]),
            ("/items/post/{id}/schedule", &["put", "delete"]),
            ("/items/post/publish", &["post"]),
            ("/items/post/unpublish", &["post"]),
        ] {
            for op in ops {
                assert!(doc["paths"][p][op].is_object(), "{op} {p}");
            }
        }
        let s = &doc["components"]["schemas"];
        assert_eq!(s["post"]["properties"]["status"]["readOnly"], true);
        assert_eq!(
            s["post"]["properties"]["status"]["enum"],
            json!(["draft", "published", "archived"])
        );
        // the managed fields cannot be written through create or update
        for f in workflow::FIELDS {
            assert!(s["postCreate"]["properties"][f].is_null(), "{f}");
            assert!(s["postUpdate"]["properties"][f].is_null(), "{f}");
        }
        assert!(s["postCreate"]["properties"]["title"].is_object());
        assert_eq!(s["postCreate"]["required"], json!(["title"]));
        // a collection that did not opt in has none of it
        let plain = build(&snapshot(1));
        assert!(plain["paths"]["/items/article/{id}/publish"].is_null());
        assert!(plain["paths"]["/items/article/publish"].is_null());
        // pending draft versions (ADR-017): typed workflow collections only
        assert!(doc["paths"]["/items/post/{id}/draft"]["get"].is_object());
        assert!(doc["paths"]["/items/post/{id}/draft"]["delete"].is_object());
        let has = |p: &str, m: &str, name: &str| {
            doc["paths"][p][m]["parameters"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x["name"] == name))
        };
        assert!(has("/items/post/{id}", "get", "version"));
        assert!(has("/items/post", "get", "version"));
        assert!(has("/items/post/{id}", "patch", "expected_draft_version"));
        assert!(has(
            "/items/post/{id}/publish",
            "post",
            "expected_draft_version"
        ));
        assert!(plain["paths"]["/items/article/{id}/draft"].is_null());
    }

    #[test]
    fn describes_the_collection() {
        let doc = build(&snapshot(3));
        assert_eq!(doc["openapi"], "3.1.0");
        assert_eq!(doc["x-ochna-schema-version"], 3);
        for p in [
            "/items/article",
            "/items/article/{id}",
            "/auth/login",
            "/users/me",
            "/change-sets",
            "/change-sets/{id}/approve",
        ] {
            assert!(doc["paths"][p].is_object(), "{p}");
        }
        for op in ["get", "post", "patch", "delete"] {
            assert!(doc["paths"]["/items/article"][op].is_object(), "{op}");
        }
        for op in ["get", "patch", "delete"] {
            assert!(doc["paths"]["/items/article/{id}"][op].is_object(), "{op}");
        }
        let s = &doc["components"]["schemas"];
        assert_eq!(s["article"]["properties"]["title"]["type"], json!("string"));
        assert_eq!(
            s["article"]["properties"]["price"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(s["article"]["properties"]["price"]["format"], "decimal");
        assert_eq!(s["article"]["properties"]["big"]["format"], "int64");
        assert_eq!(s["article"]["properties"]["views"]["format"], "int32");
        assert_eq!(s["article"]["properties"]["views"]["default"], 0);
        // json accepts any value
        assert!(s["article"]["properties"]["meta"].get("type").is_none());
        // only NOT NULL fields without a default are required on create
        assert_eq!(s["articleCreate"]["required"], json!(["title"]));
        assert_eq!(s["articleUpdate"]["minProperties"], 1);
        assert_eq!(
            s["article"]["required"],
            json!(["id", "created_at", "updated_at"])
        );
        assert!(s["Error"].is_object());
        assert!(s["Activity"].is_object() && s["Revision"].is_object());
        assert!(doc["paths"]["/activity"]["get"].is_object());
        assert!(doc["paths"]["/revisions/{id}"]["get"].is_object());
        assert!(doc["paths"]["/items/article/{id}/revisions"]["get"].is_object());
        for p in [
            "/agents",
            "/agents/mine",
            "/agents/{id}",
            "/change-sets/{id}/activity",
            "/agents/{id}/tokens",
            "/agents/{id}/tokens/{tid}",
            "/agents/{id}/pause",
            "/agents/{id}/resume",
        ] {
            assert!(doc["paths"][p].is_object(), "{p}");
        }
        assert_eq!(
            s["Agent"]["properties"]["autonomy_level"]["enum"][1],
            "draft"
        );
        assert!(doc["components"]["securitySchemes"]["agentToken"].is_object());
        assert!(doc["components"]["securitySchemes"]["bearerAuth"].is_object());
    }

    #[test]
    fn annotations_become_descriptions() {
        let c = CollectionDef::new(
            "post",
            vec![
                FieldDef::new("title", FieldType::String)
                    .with_description("Headline shown on the site")
                    .with_agent_hint("Under 60 characters"),
                FieldDef::new("price", FieldType::Decimal).with_description("Price in EUR"),
            ],
        )
        .with_description("Blog posts")
        .with_agent_hint("Never invent authors");
        let doc = build(&SchemaSnapshot::new(1, [c]));
        let s = &doc["components"]["schemas"]["post"];
        assert!(
            s["description"]
                .as_str()
                .unwrap()
                .starts_with("Blog posts\n\n")
        );
        assert_eq!(s["x-agent-hint"], "Never invent authors");
        let title = &s["properties"]["title"];
        assert_eq!(title["description"], "Headline shown on the site");
        assert_eq!(title["x-agent-hint"], "Under 60 characters");
        let price = s["properties"]["price"]["description"].as_str().unwrap();
        assert!(price.starts_with("Price in EUR\n\n") && price.contains("decimal number"));
    }

    #[test]
    fn cache_is_per_version() {
        let cache = OpenApiCache::default();
        let a = cache.get(&snapshot(1));
        let again = cache.get(&snapshot(1));
        assert_eq!(
            a.as_ptr(),
            again.as_ptr(),
            "same version is served from the cache"
        );
        let b = cache.get(&SchemaSnapshot::new(2, []));
        let doc: Value = serde_json::from_slice(&b).unwrap();
        assert!(doc["paths"]["/items/article"].is_null());
        assert_eq!(doc["x-ochna-schema-version"], 2);
    }
}
