//! The `/omni` routes in the OpenAPI document (docs/omni.md has the prose).

use serde_json::{Map, Value, json};

use super::{error_response, json_content};

/// Add the omnichannel publishing paths. Bodies and results are described in
/// words: the engine's types are documented in `docs/omni.md`.
pub(super) fn omni_paths(paths: &mut Map<String, Value>) {
    let obj = || json!({ "type": "object", "additionalProperties": true });
    let ok = |desc: &str| {
        json!({ "description": desc, "content": json_content(json!({
            "type": "object", "properties": { "data": obj() }, "required": ["data"],
        })) })
    };
    let list = |desc: &str| {
        json!({ "description": desc, "content": json_content(json!({
            "type": "object",
            "properties": { "data": { "type": "array", "items": obj() } },
            "required": ["data"],
        })) })
    };
    let id = json!({ "name": "id", "in": "path", "required": true,
        "schema": { "type": "string", "format": "uuid" } });
    let denied = |mut m: Map<String, Value>| {
        m.insert("401".into(), error_response("authentication required"));
        m.insert(
            "403".into(),
            error_response("the role lacks the omni permission"),
        );
        m.insert(
            "503".into(),
            error_response("omnichannel publishing is not configured (OCHNA_OMNI_SECRET_KEY)"),
        );
        Value::Object(m)
    };
    let resp = |pairs: Vec<(&str, Value)>| {
        denied(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    };
    let body = |desc: &str| json!({ "required": true, "description": desc, "content": json_content(obj()) });
    let bad = || ("422", error_response("invalid input"));
    let conflict = || ("409", error_response("not allowed in the current state"));
    let missing = || ("404", error_response("not found"));
    let t = |name: &str| json!([name]);

    paths.insert(
        "/omni/status".into(),
        json!({ "get": { "operationId": "omniStatus", "summary": "Delivery counts and channels needing attention",
            "tags": t("omni"), "responses": resp(vec![("200", ok("status"))]) } }),
    );
    paths.insert(
        "/omni/channels".into(),
        json!({
            "get": { "operationId": "omniListChannels", "summary": "Connected channels (never their credentials)",
                "tags": t("omni"), "responses": resp(vec![("200", list("channels"))]) },
            "post": { "operationId": "omniCreateChannel",
                "summary": "Connect a channel: kind (telegram | facebook | mastodon), name, config, credentials (checked against the platform, stored encrypted, never returned)",
                "tags": t("omni"), "requestBody": body("kind, name, config, credentials, rate_per_minute?, burst?"),
                "responses": resp(vec![("201", ok("the channel")), bad(), conflict()]) },
        }),
    );
    paths.insert(
        "/omni/channels/{id}".into(),
        json!({
            "parameters": [id.clone()],
            "get": { "operationId": "omniGetChannel", "summary": "One channel", "tags": t("omni"),
                "responses": resp(vec![("200", ok("the channel")), missing()]) },
            "patch": { "operationId": "omniUpdateChannel",
                "summary": "Rename, disable, change limits, or replace config or credentials (re-validated)",
                "tags": t("omni"), "requestBody": body("any of name, status, config, credentials, rate_per_minute, burst"),
                "responses": resp(vec![("200", ok("the channel")), missing(), bad(), conflict()]) },
            "delete": { "operationId": "omniDeleteChannel", "summary": "Remove an unused channel", "tags": t("omni"),
                "responses": resp(vec![("204", json!({ "description": "removed" })), missing(), conflict()]) },
        }),
    );
    paths.insert(
        "/omni/channels/{id}/validate".into(),
        json!({ "parameters": [id.clone()], "post": { "operationId": "omniValidateChannel",
            "summary": "Check the stored credentials against the platform now", "tags": t("omni"),
            "responses": resp(vec![("200", ok("the channel")), missing(), ("422", error_response("the platform refused the credentials")),
                ("502", error_response("the platform could not be reached"))]) } }),
    );
    paths.insert(
        "/omni/posts".into(),
        json!({
            "get": { "operationId": "omniListPosts", "summary": "Posts, newest first (filters: status, source_collection, source_item)",
                "tags": t("omni"), "responses": resp(vec![("200", list("posts"))]) },
            "post": { "operationId": "omniCreatePost",
                "summary": "Propose a post for channel_ids; it waits for approval (approve: true needs the publish ability)",
                "tags": t("omni"), "requestBody": body("body, link?, media?, channel_ids, publish_at?, title?, source_collection? + source_item?, approve?"),
                "responses": resp(vec![("201", ok("the post")), bad()]) },
        }),
    );
    paths.insert(
        "/omni/posts/{id}".into(),
        json!({
            "parameters": [id.clone()],
            "get": { "operationId": "omniGetPost", "summary": "A post with its deliveries", "tags": t("omni"),
                "responses": resp(vec![("200", ok("the post")), missing()]) },
            "patch": { "operationId": "omniUpdatePost", "summary": "Edit a post that is still pending approval", "tags": t("omni"),
                "requestBody": body("any of title, body, link, media, channel_ids, publish_at"),
                "responses": resp(vec![("200", ok("the post")), missing(), bad(), conflict()]) },
        }),
    );
    for (suffix, op, summary) in [
        (
            "approve",
            "omniApprovePost",
            "Approve (publish ability): queue one delivery per channel",
        ),
        (
            "reject",
            "omniRejectPost",
            "Reject a post that is pending approval (publish ability)",
        ),
        (
            "cancel",
            "omniCancelPost",
            "Cancel: nothing further is sent",
        ),
        (
            "schedule",
            "omniSchedulePost",
            "Set or clear publish_at (publish ability)",
        ),
    ] {
        paths.insert(
            format!("/omni/posts/{{id}}/{suffix}"),
            json!({ "parameters": [id.clone()], "post": { "operationId": op, "summary": summary, "tags": t("omni"),
                "requestBody": { "required": false, "content": json_content(obj()) },
                "responses": resp(vec![("200", ok("the post")), missing(), conflict()]) } }),
        );
    }
    paths.insert(
        "/omni/deliveries".into(),
        json!({ "get": { "operationId": "omniListDeliveries",
            "summary": "Deliveries (filters: post_id, channel_id, state)", "tags": t("omni"),
            "responses": resp(vec![("200", list("deliveries"))]) } }),
    );
    paths.insert(
        "/omni/deliveries/{id}".into(),
        json!({ "parameters": [id.clone()], "get": { "operationId": "omniGetDelivery",
            "summary": "A delivery with its attempts", "tags": t("omni"),
            "responses": resp(vec![("200", ok("the delivery")), missing()]) } }),
    );
    for (suffix, op, summary) in [
        (
            "retry",
            "omniRetryDelivery",
            "Queue a failed delivery again (publish ability; allow_duplicate when the outcome was unknown)",
        ),
        ("cancel", "omniCancelDelivery", "Cancel a queued delivery"),
        (
            "unpublish",
            "omniUnpublishDelivery",
            "Delete a sent post from its platform (publish ability)",
        ),
    ] {
        paths.insert(
            format!("/omni/deliveries/{{id}}/{suffix}"),
            json!({ "parameters": [id.clone()], "post": { "operationId": op, "summary": summary, "tags": t("omni"),
                "requestBody": { "required": false, "content": json_content(obj()) },
                "responses": resp(vec![("200", ok("the delivery")), missing(), conflict()]) } }),
        );
    }
}
