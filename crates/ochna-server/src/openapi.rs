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
                "max_runs_per_day": { "type": ["integer", "null"] },
                "max_tokens_per_day": { "type": ["integer", "null"], "format": "int64" },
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
                "agent": { "type": "object", "description": "present for agent tokens",
                    "properties": {
                        "id": { "type": "string", "format": "uuid" },
                        "on_behalf_of": { "type": "string", "format": "uuid" },
                        "autonomy_level": { "type": "string", "enum": ["suggest", "draft", "edit", "publish"] },
                        "cap_role_id": { "type": ["string", "null"], "format": "uuid" },
                    } },
            },
            "required": ["id", "email", "role", "admin", "app_access"],
        }),
    );
}

/// Build the whole document for one schema snapshot.
pub fn build(snapshot: &SchemaSnapshot) -> Value {
    let mut paths = Map::new();
    fixed_paths(&mut paths);
    agent_paths(&mut paths);
    let mut schemas = Map::new();
    fixed_schemas(&mut schemas);
    agent_schemas(&mut schemas);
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
    fn describes_the_collection() {
        let doc = build(&snapshot(3));
        assert_eq!(doc["openapi"], "3.1.0");
        assert_eq!(doc["x-ochna-schema-version"], 3);
        for p in [
            "/items/article",
            "/items/article/{id}",
            "/auth/login",
            "/users/me",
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
        for p in [
            "/agents",
            "/agents/{id}",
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
