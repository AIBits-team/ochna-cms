//! `/openapi.json`: an OpenAPI 3.1 document generated from the live
//! [`SchemaSnapshot`]. The document is cached per schema version and rebuilt
//! lazily when the version changes, so it always describes exactly the
//! collections that exist.

use std::sync::Mutex;

use axum::body::Bytes;
use ochna_schema::{CollectionDef, FieldDef, FieldType, SchemaSnapshot};
use serde_json::{Map, Value, json};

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
    if f.field_type == FieldType::Decimal {
        s.insert(
            "description".into(),
            json!("decimal number as a string; JSON numbers are accepted as input"),
        );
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
        let s = field_schema(f);
        read_props.insert(f.name.clone(), s.clone());
        write_props.insert(f.name.clone(), s);
        if !f.nullable && f.default.is_none() {
            required.push(Value::String(f.name.clone()));
        }
    }
    let read = json!({
        "type": "object",
        "description": "A stored item. A role may see only a subset of the fields; the system columns are always present.",
        "properties": read_props,
        "required": ["id", "created_at", "updated_at"],
    });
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

    let list_params = json!([
        fields_param,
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
                "parameters": [fields_param],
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

fn fixed_paths(paths: &mut Map<String, Value>) {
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
                "operationId": "listChangeSets", "summary": "List change sets (administrators see all, others their own), newest first", "tags": ["change-sets"],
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
            "summary": "Approve and apply in one transaction, with the author's permissions (administrators only)",
            "tags": ["change-sets"],
            "parameters": id_param,
            "responses": {
                "200": set_ok("applied"),
                "403": error_response("administrator access is required"),
                "409": error_response("not proposed, or the schema moved and the plan changed (details.plan holds the new plan)"),
                "422": error_response("applying failed and was rolled back; the set is now failed"),
                "501": error_response("an operation kind that cannot be applied yet (permission, publish)"),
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

fn fixed_schemas(schemas: &mut Map<String, Value>) {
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
            },
            "required": ["id", "email", "role", "admin", "app_access"],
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
    let mut schemas = Map::new();
    fixed_schemas(&mut schemas);
    for c in snapshot.collections.values() {
        item_paths(c, &mut paths);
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
        "security": [{ "bearerAuth": [] }, { "apiToken": [] }, {}],
        "paths": paths,
        "components": {
            "securitySchemes": {
                "bearerAuth": { "type": "http", "scheme": "bearer", "bearerFormat": "JWT",
                    "description": "access token from POST /auth/login" },
                "apiToken": { "type": "http", "scheme": "bearer", "bearerFormat": "ochna_pat_...",
                    "description": "static API token (sent as a bearer credential)" },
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
        assert!(doc["components"]["securitySchemes"]["bearerAuth"].is_object());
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
