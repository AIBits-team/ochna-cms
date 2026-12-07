//! Administration endpoints: roles, permissions, users, API tokens, and who
//! may call them.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use serde_json::{Value, json};

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("<no error code>")
}

#[tokio::test(flavor = "multi_thread")]
async fn only_administrators_may_administer() {
    let env = Env::new().await;
    env.article_collection().await;
    let role = env.role("editor").await;
    env.permissions(&role, json!([{"collection": "article", "action": "read"}]))
        .await;
    let (user_id, editor) = env.user("ed", Some(&role)).await;
    let id = uuid::Uuid::new_v4();

    let endpoints: Vec<(Method, String, Option<Value>)> = vec![
        (Method::GET, "/roles".into(), None),
        (Method::POST, "/roles".into(), Some(json!({"name": "x"}))),
        (Method::GET, format!("/roles/{role}"), None),
        (Method::GET, "/roles/public".into(), None),
        (
            Method::PATCH,
            format!("/roles/{role}"),
            Some(json!({"name": "y"})),
        ),
        (Method::DELETE, format!("/roles/{role}"), None),
        (Method::GET, format!("/roles/{role}/permissions"), None),
        (
            Method::PUT,
            format!("/roles/{role}/permissions"),
            Some(json!([])),
        ),
        (
            Method::PUT,
            "/roles/public/permissions".into(),
            Some(json!([])),
        ),
        (Method::GET, "/users".into(), None),
        (
            Method::POST,
            "/users".into(),
            Some(json!({"email": "n@example.com"})),
        ),
        (Method::GET, format!("/users/{user_id}"), None),
        (
            Method::PATCH,
            format!("/users/{user_id}"),
            Some(json!({"first_name": "x"})),
        ),
        (Method::DELETE, format!("/users/{user_id}"), None),
        (Method::GET, "/tokens".into(), None),
        (Method::POST, "/tokens".into(), Some(json!({"name": "t"}))),
        (Method::DELETE, format!("/tokens/{id}"), None),
        // schema management: reading needs app access, changing needs an administrator
        (
            Method::POST,
            "/schema/collections".into(),
            Some(json!({"name": "zzz"})),
        ),
        (Method::DELETE, "/schema/collections/article".into(), None),
        (
            Method::POST,
            "/schema/collections/article/fields".into(),
            Some(json!({"name": "f", "type": "string"})),
        ),
        (
            Method::PATCH,
            "/schema/collections/article/fields/title".into(),
            Some(json!({"nullable": true})),
        ),
        (
            Method::DELETE,
            "/schema/collections/article/fields/title".into(),
            None,
        ),
        (Method::GET, "/schema".into(), None),
        (Method::GET, "/openapi.json".into(), None),
    ];
    for (method, uri, body) in endpoints {
        let (s, b) = env.anon.send(method.clone(), &uri, body.clone()).await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::UNAUTHORIZED, "unauthenticated"),
            "anonymous {method} {uri}: {b}"
        );
        let (s, b) = editor.send(method.clone(), &uri, body).await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::FORBIDDEN, "forbidden"),
            "editor {method} {uri}: {b}"
        );
    }
    // Nothing happened.
    let (_, b) = env.admin.get("/schema").await;
    assert_eq!(b["collections"].as_array().unwrap().len(), 1);
    assert_eq!(b["collections"][0]["fields"].as_array().unwrap().len(), 7);
    let (_, b) = env.admin.get(&format!("/roles/{role}")).await;
    assert_eq!(b["data"]["name"], "editor");

    // /schema (read) needs only app access, writes still need an administrator.
    let app_role = env.role("app").await;
    env.admin
        .patch(&format!("/roles/{app_role}"), json!({"app_access": true}))
        .await;
    let (_, app_user) = env.user("app", Some(&app_role)).await;
    assert_eq!(app_user.get("/schema").await.0, StatusCode::OK);
    assert_eq!(app_user.get("/openapi.json").await.0, StatusCode::OK);
    let (s, b) = app_user
        .post("/schema/collections", json!({"name": "zzz"}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));
    assert_eq!(app_user.get("/roles").await.0, StatusCode::FORBIDDEN);

    // Admin checks come before body validation: no information for outsiders.
    let (s, b) = editor
        .request(
            Method::POST,
            "/roles",
            &[("content-type", "application/json")],
            "{broken".into(),
        )
        .await
        .into_pair();
    assert_eq!((s, code(&b)), (StatusCode::FORBIDDEN, "forbidden"));
    env.cleanup().await;
}

trait IntoPair {
    fn into_pair(self) -> (StatusCode, Value);
}
impl IntoPair for Reply {
    fn into_pair(self) -> (StatusCode, Value) {
        let v = self.json();
        (self.status, v)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn roles_crud() {
    let env = Env::new().await;
    let c = &env.admin;

    let (s, b) = c
        .post(
            "/roles",
            json!({"name": "Editors", "description": "write stuff", "app_access": true}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let role = &b["data"];
    let id = role["id"].as_str().unwrap().to_string();
    assert_eq!(role["name"], "Editors");
    assert_eq!(role["description"], "write stuff");
    assert_eq!(role["admin_access"], false);
    assert_eq!(role["app_access"], true);
    assert_eq!(role["is_system"], false);
    assert!(role["created_at"].is_string() && role["updated_at"].is_string());

    let (s, b) = c.post("/roles", json!({"name": "editors"})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::CONFLICT, "role_exists"),
        "names are case-insensitive"
    );
    for bad in ["", "   ", "Public", "administrator"] {
        let (s, b) = c.post("/roles", json!({"name": bad})).await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::UNPROCESSABLE_ENTITY, "invalid_input"),
            "{bad:?}"
        );
    }
    let (s, b) = c.post("/roles", json!({"name": "x", "bogus": 1})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "validation_error")
    );

    // List: sorted by name, with the built-in Administrator, without Public.
    c.post("/roles", json!({"name": "authors"})).await;
    let (s, b) = c.get("/roles").await;
    assert_eq!(s, StatusCode::OK);
    let names: Vec<&str> = b["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Administrator", "authors", "Editors"]);

    let (s, b) = c.get(&format!("/roles/{id}")).await;
    assert_eq!(
        (s, b["data"]["name"].as_str()),
        (StatusCode::OK, Some("Editors"))
    );
    let (s, b) = c.get("/roles/public").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["id"], "public");
    assert_eq!(b["data"]["name"], "Public");
    assert_eq!(b["data"]["admin_access"], false);
    let (s, b) = c.get(&format!("/roles/{}", uuid::Uuid::new_v4())).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, b) = c.get("/roles/nonsense").await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "invalid_value"));

    // Patch.
    let (s, b) = c
        .patch(
            &format!("/roles/{id}"),
            json!({"name": "Chief Editors", "app_access": false}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(
        (
            b["data"]["name"].as_str(),
            b["data"]["app_access"].as_bool()
        ),
        (Some("Chief Editors"), Some(false))
    );
    assert_eq!(
        b["data"]["description"], "write stuff",
        "unchanged keys stay"
    );
    let (s, b) = c.patch(&format!("/roles/{id}"), json!({})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_operation")
    );
    let (s, b) = c.patch("/roles/public", json!({"name": "x"})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_operation")
    );
    let (s, b) = c.delete("/roles/public").await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_operation")
    );
    let (s, b) = c
        .patch(
            &format!("/roles/{}", uuid::Uuid::new_v4()),
            json!({"name": "ghost"}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));

    // The built-in administrator role is protected.
    let (_, b) = c.get("/roles").await;
    let admin_role = b["data"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(b["data"][0]["is_system"], true);
    let (s, b) = c.delete(&format!("/roles/{admin_role}")).await;
    assert_eq!((s, code(&b)), (StatusCode::CONFLICT, "role_in_use"));
    let (s, b) = c
        .patch(
            &format!("/roles/{admin_role}"),
            json!({"admin_access": false}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "invalid_input")
    );

    // A role with users cannot be deleted, an empty one can.
    let (_, _) = env.user("member", Some(&id)).await;
    let (s, b) = c.delete(&format!("/roles/{id}")).await;
    assert_eq!((s, code(&b)), (StatusCode::CONFLICT, "role_in_use"));
    let (_, b) = c.get("/roles").await;
    let authors = b["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "authors")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = c
        .request(
            Method::DELETE,
            &format!("/roles/{authors}"),
            &[],
            Default::default(),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(r.body.is_empty());
    let (s, b) = c.delete(&format!("/roles/{authors}")).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn permissions_replace_the_whole_list() {
    let env = Env::new().await;
    env.article_collection().await;
    let c = &env.admin;
    let role = env.role("p").await;

    let (s, b) = c.get(&format!("/roles/{role}/permissions")).await;
    assert_eq!((s, b), (StatusCode::OK, json!({"data": []})));

    let input = json!([
        {"collection": "article", "action": "read", "fields": ["title", "views"],
         "filter": {"owner": {"_eq": "$CURRENT_USER"}}, "validation": null, "presets": null},
        {"collection": "article", "action": "create", "fields": null,
         "presets": {"owner": "$CURRENT_USER"}, "validation": {"status": {"_in": ["draft"]}}},
        {"collection": "other", "action": "delete", "fields": []},
    ]);
    let (s, b) = c.put(&format!("/roles/{role}/permissions"), input).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let list = b["data"].as_array().unwrap();
    assert_eq!(list.len(), 3);
    let read = list
        .iter()
        .find(|p| p["collection"] == "article" && p["action"] == "read")
        .unwrap();
    assert_eq!(read["fields"], json!(["title", "views"]));
    assert_eq!(read["filter"], json!({"owner": {"_eq": "$CURRENT_USER"}}));
    assert_eq!(read["role_id"], role);
    assert!(read["id"].is_string());
    let delete = list.iter().find(|p| p["action"] == "delete").unwrap();
    assert_eq!(delete["fields"], json!([]), "[] means no fields");
    let create = list.iter().find(|p| p["action"] == "create").unwrap();
    assert_eq!(create["fields"], Value::Null, "null means all fields");

    // GET returns the same and can be PUT back unchanged (id and role_id are ignored).
    let (_, got) = c.get(&format!("/roles/{role}/permissions")).await;
    assert_eq!(got["data"].as_array().unwrap().len(), 3);
    let (s, again) = c
        .put(&format!("/roles/{role}/permissions"), got["data"].clone())
        .await;
    assert_eq!(s, StatusCode::OK, "{again}");
    assert_eq!(again["data"].as_array().unwrap().len(), 3);

    // PUT replaces: the old rows are gone.
    let (s, b) = c
        .put(
            &format!("/roles/{role}/permissions"),
            json!([{"collection": "article", "action": "update", "fields": ["*"]}]),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"].as_array().unwrap().len(), 1);
    assert_eq!(
        b["data"][0]["fields"],
        Value::Null,
        "\"*\" means all fields"
    );
    let (_, got) = c.get(&format!("/roles/{role}/permissions")).await;
    assert_eq!(got["data"].as_array().unwrap().len(), 1);
    let (s, b) = c
        .put(&format!("/roles/{role}/permissions"), json!([]))
        .await;
    assert_eq!((s, b), (StatusCode::OK, json!({"data": []})));

    // Other roles and Public are separate lists.
    let other = env.role("q").await;
    env.permissions(&other, json!([{"collection": "article", "action": "read"}]))
        .await;
    env.permissions(
        "public",
        json!([{"collection": "article", "action": "read", "fields": ["title"]}]),
    )
    .await;
    let (_, b) = c.get("/roles/public/permissions").await;
    assert_eq!(b["data"].as_array().unwrap().len(), 1);
    assert_eq!(b["data"][0]["role_id"], Value::Null);
    let (_, b) = c.get(&format!("/roles/{role}/permissions")).await;
    assert_eq!(b["data"], json!([]));

    // Errors.
    let dup = json!([
        {"collection": "article", "action": "read"},
        {"collection": "article", "action": "read", "fields": ["title"]},
    ]);
    let (s, b) = c.put(&format!("/roles/{role}/permissions"), dup).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::CONFLICT, "duplicate_permission")
    );
    let bad = [
        (
            "unknown action",
            json!([{"collection": "article", "action": "explode"}]),
            "validation_error",
        ),
        (
            "not an array",
            json!({"collection": "article"}),
            "validation_error",
        ),
        (
            "unknown key",
            json!([{"collection": "article", "action": "read", "wat": 1}]),
            "validation_error",
        ),
        (
            "bad filter",
            json!([{"collection": "article", "action": "read", "filter": {"views": {"_wat": 1}}}]),
            "invalid_input",
        ),
        (
            "filter not an object",
            json!([{"collection": "article", "action": "read", "filter": [1]}]),
            "invalid_input",
        ),
        (
            "bad validation",
            json!([{"collection": "article", "action": "create", "validation": {"_and": 5}}]),
            "invalid_input",
        ),
        (
            "presets not an object",
            json!([{"collection": "article", "action": "create", "presets": "x"}]),
            "invalid_input",
        ),
        (
            "bad collection name",
            json!([{"collection": "Bad Name", "action": "read"}]),
            "invalid_input",
        ),
        (
            "bad field name",
            json!([{"collection": "article", "action": "read", "fields": ["a b"]}]),
            "invalid_input",
        ),
    ];
    for (label, body, want) in bad {
        let (s, b) = c.put(&format!("/roles/{role}/permissions"), body).await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::UNPROCESSABLE_ENTITY, want),
            "{label}: {b}"
        );
    }
    let (_, b) = c.get(&format!("/roles/{role}/permissions")).await;
    assert_eq!(b["data"], json!([]), "failed PUTs change nothing");
    let ghost = uuid::Uuid::new_v4();
    let (s, b) = c
        .put(&format!("/roles/{ghost}/permissions"), json!([]))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, b) = c.get(&format!("/roles/{ghost}/permissions")).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));

    // Deleting a role removes its permissions.
    let n = |role: String| {
        let pool = env.db.pool(1);
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM ochna_permissions WHERE role_id = $1::uuid",
            )
            .bind(role)
            .fetch_one(&pool.await)
            .await
            .unwrap()
        }
    };
    assert_eq!(n(other.clone()).await, 1);
    assert_eq!(
        c.delete(&format!("/roles/{other}")).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(n(other).await, 0);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn users_crud() {
    let env = Env::new().await;
    let c = &env.admin;
    let role = env.role("staff").await;

    let (s, b) = c
        .post(
            "/users",
            json!({"email": "  Ada@Example.COM ", "password": "analytical engine 1843",
                   "first_name": "Ada", "role_id": role}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let u = &b["data"];
    let id = u["id"].as_str().unwrap().to_string();
    assert_eq!(u["email"], "ada@example.com");
    assert_eq!(u["first_name"], "Ada");
    assert_eq!(u["last_name"], Value::Null);
    assert_eq!(u["status"], "active");
    assert_eq!(u["role_id"], role);
    assert_eq!(u["last_login_at"], Value::Null);
    assert!(
        !b.to_string().contains("password"),
        "no password material is returned: {b}"
    );
    assert!(!b.to_string().contains("argon2"));

    // Without a password the user is invited and cannot log in.
    let (s, b) = c
        .post("/users", json!({"email": "invitee@example.com"}))
        .await;
    assert_eq!(s, StatusCode::CREATED);
    assert_eq!(b["data"]["status"], "invited");
    assert_eq!(b["data"]["role_id"], Value::Null);

    // Errors.
    let (s, b) = c
        .post(
            "/users",
            json!({"email": "ADA@example.com", "password": "another long password"}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::CONFLICT, "user_exists"));
    let (s, b) = c
        .post(
            "/users",
            json!({"email": "weak@example.com", "password": "short"}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "weak_password")
    );
    let (s, b) = c.post("/users", json!({"email": "not an email"})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "invalid_input")
    );
    let (s, b) = c
        .post(
            "/users",
            json!({"email": "r@example.com", "role_id": uuid::Uuid::new_v4()}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::NOT_FOUND, "not_found"),
        "unknown role"
    );
    let (s, b) = c
        .post("/users", json!({"email": "x@example.com", "admin": true}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "validation_error")
    );

    // GET, list (sorted by email, paged).
    let (s, b) = c.get(&format!("/users/{id}")).await;
    assert_eq!(
        (s, b["data"]["email"].as_str()),
        (StatusCode::OK, Some("ada@example.com"))
    );
    let (s, b) = c.get(&format!("/users/{}", uuid::Uuid::new_v4())).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, b) = c.get("/users/not-a-uuid").await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "invalid_value"));
    let (_, b) = c.get("/users").await;
    let emails: Vec<&str> = b["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["email"].as_str().unwrap())
        .collect();
    assert_eq!(
        emails,
        [
            "ada@example.com",
            "admin@example.com",
            "invitee@example.com"
        ]
    );
    let (_, b) = c.get("/users?limit=1&offset=1").await;
    assert_eq!(b["data"].as_array().unwrap().len(), 1);
    assert_eq!(b["data"][0]["email"], "admin@example.com");
    for q in ["/users?limit=0", "/users?limit=1001"] {
        let (s, b) = c.get(q).await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::BAD_REQUEST, "limit_exceeded"),
            "{q}"
        );
    }
    assert_eq!(c.get("/users?offset=-1").await.0, StatusCode::BAD_REQUEST);
    assert_eq!(c.get("/users?bogus=1").await.0, StatusCode::BAD_REQUEST);

    // Patch: fields, role (null clears), email, status.
    let (s, b) = c
        .patch(
            &format!("/users/{id}"),
            json!({"last_name": "Lovelace", "first_name": null, "role_id": null}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["last_name"], "Lovelace");
    assert_eq!(b["data"]["first_name"], Value::Null);
    assert_eq!(b["data"]["role_id"], Value::Null);
    let (s, b) = c
        .patch(
            &format!("/users/{id}"),
            json!({"email": "ada.l@example.com"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"]["last_name"], "Lovelace", "untouched keys stay");
    assert_eq!(b["data"]["email"], "ada.l@example.com");
    let (s, b) = c
        .patch(
            &format!("/users/{id}"),
            json!({"email": "admin@example.com"}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::CONFLICT, "user_exists"));
    let (s, b) = c
        .patch(&format!("/users/{id}"), json!({"role_id": role}))
        .await;
    assert_eq!(
        (s, b["data"]["role_id"].as_str()),
        (StatusCode::OK, Some(role.as_str()))
    );
    let (s, b) = c
        .patch(&format!("/users/{id}"), json!({"status": "invited"}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "invalid_input")
    );
    let (s, b) = c
        .patch(&format!("/users/{id}"), json!({"password": "short"}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "weak_password")
    );
    let (s, b) = c.patch(&format!("/users/{id}"), json!({})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_operation")
    );
    let (s, b) = c
        .patch(
            &format!("/users/{}", uuid::Uuid::new_v4()),
            json!({"first_name": "x"}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, b) = c
        .patch(&format!("/users/{id}"), json!({"status": "suspended"}))
        .await;
    assert_eq!(
        (s, b["data"]["status"].as_str()),
        (StatusCode::OK, Some("suspended"))
    );
    let (s, b) = c
        .patch(&format!("/users/{id}"), json!({"status": "active"}))
        .await;
    assert_eq!(
        (s, b["data"]["status"].as_str()),
        (StatusCode::OK, Some("active"))
    );

    // An invited user gets a password and can log in.
    let (_, b) = c.get("/users?limit=1000").await;
    let invitee = b["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["email"] == "invitee@example.com")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, b) = c
        .patch(
            &format!("/users/{invitee}"),
            json!({"password": "a perfectly fine password"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["status"], "active");
    let (s, _) = env
        .anon
        .post(
            "/auth/login",
            json!({"email": "invitee@example.com", "password": "a perfectly fine password"}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);

    // Delete: not yourself; gone afterwards.
    let (_, me) = c.get("/users/me").await;
    let my_id = me["data"]["id"].as_str().unwrap();
    let (s, b) = c.delete(&format!("/users/{my_id}")).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_operation")
    );
    let r = c
        .request(
            Method::DELETE,
            &format!("/users/{id}"),
            &[],
            Default::default(),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(r.body.is_empty());
    let (s, b) = c.get(&format!("/users/{id}")).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, b) = c.delete(&format!("/users/{id}")).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn tokens_endpoints() {
    let env = Env::new().await;
    let c = &env.admin;
    let (other_id, _) = env.user("tokowner", None).await;

    let (s, b) = c.post("/tokens", json!({"name": "  ci  "})).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(b["data"]["name"], "ci");
    assert_eq!(b["data"]["prefix"].as_str().unwrap().len(), 8);
    let secret = b["data"]["token"].as_str().unwrap();
    assert!(
        secret.starts_with("ochna_pat_") && secret.contains(b["data"]["prefix"].as_str().unwrap())
    );
    assert_eq!(b["data"]["last_used_at"], Value::Null);
    assert_eq!(b["data"]["expires_at"], Value::Null);

    c.post("/tokens", json!({"name": "second", "user_id": other_id}))
        .await;
    // Default: the caller's own tokens; newest first.
    let (_, mine) = c.get("/tokens").await;
    assert_eq!(mine["data"].as_array().unwrap().len(), 1);
    let (_, theirs) = c.get(&format!("/tokens?user_id={other_id}")).await;
    assert_eq!(theirs["data"][0]["name"], "second");
    c.post("/tokens", json!({"name": "third"})).await;
    let (_, mine) = c.get("/tokens").await;
    let names: Vec<&str> = mine["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["third", "ci"]);
    assert!(
        !mine.to_string().contains("ochna_pat_"),
        "secrets are never listed"
    );

    for (label, body, status, want) in [
        (
            "empty name",
            json!({"name": ""}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_input",
        ),
        (
            "unknown user",
            json!({"name": "x", "user_id": uuid::Uuid::new_v4()}),
            StatusCode::NOT_FOUND,
            "not_found",
        ),
        (
            "name missing",
            json!({}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
        ),
        (
            "bad expiry",
            json!({"name": "x", "expires_at": "tomorrow"}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
        ),
        (
            "unknown key",
            json!({"name": "x", "scopes": []}),
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
        ),
    ] {
        let (s, b) = c.post("/tokens", body).await;
        assert_eq!((s, code(&b)), (status, want), "{label}: {b}");
    }
    let (s, b) = c
        .get(&format!("/tokens?user_id={}", uuid::Uuid::new_v4()))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, b) = c.get("/tokens?user_id=nope").await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "invalid_request"));
    let (s, b) = c.delete(&format!("/tokens/{}", uuid::Uuid::new_v4())).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, b) = c.delete("/tokens/nope").await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "invalid_value"));
    env.cleanup().await;
}
