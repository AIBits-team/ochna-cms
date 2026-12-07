//! Item CRUD through the REST adapter as an administrator: filters, sorting,
//! pagination, bulk operations, validation errors and the error envelope.

mod common;

use axum::{
    body::Body,
    http::{Method, StatusCode},
};
use common::*;
use serde_json::{Value, json};

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("<no error code>")
}

fn titles(body: &Value) -> Vec<String> {
    body["data"]
        .as_array()
        .unwrap_or_else(|| panic!("no data array in {body}"))
        .iter()
        .map(|r| r["title"].as_str().unwrap().to_string())
        .collect()
}

/// Five articles: a(1,draft) b(5,published) c(10,published) d(10,draft) e(0, no status).
async fn seed(env: &Env) -> Vec<String> {
    let rows = [
        json!({"title": "alpha", "views": 1, "status": "draft", "body": "Hello World"}),
        json!({"title": "beta", "views": 5, "status": "published", "body": "hello there"}),
        json!({"title": "gamma", "views": 10, "status": "published"}),
        json!({"title": "delta", "views": 10, "status": "draft", "slug": "d"}),
        json!({"title": "epsilon", "views": 0}),
    ];
    let mut ids = Vec::new();
    for r in rows {
        ids.push(env.article(r).await);
    }
    ids
}

#[tokio::test(flavor = "multi_thread")]
async fn create_get_update_delete() {
    let env = Env::new().await;
    env.article_collection().await;
    let c = &env.admin;

    let (s, b) = c
        .post("/items/article", json!({"title": "Hello", "body": "text"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let item = &b["data"];
    let id = item["id"].as_str().unwrap().to_string();
    assert_eq!(item["title"], "Hello");
    assert_eq!(item["views"], 0, "column default applies");
    assert_eq!(item["status"], Value::Null);
    assert!(item["created_at"].as_str().unwrap().ends_with('Z'));
    let created_at = item["created_at"].clone();
    let updated_at = item["updated_at"].clone();

    let (s, b) = c.get(&format!("/items/article/{id}")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"]["title"], "Hello");
    let (s, b) = c.get(&format!("/items/article/{id}?fields=title,id")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"], json!({"id": id, "title": "Hello"}));

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let (s, b) = c
        .patch(
            &format!("/items/article/{id}"),
            json!({"title": "Changed", "views": 3}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"]["title"], "Changed");
    assert_eq!(b["data"]["views"], 3);
    assert_eq!(b["data"]["body"], "text", "untouched fields stay");
    assert_eq!(b["data"]["created_at"], created_at);
    assert_ne!(b["data"]["updated_at"], updated_at, "updated_at moves");

    // null clears a nullable field.
    let (s, b) = c
        .patch(&format!("/items/article/{id}"), json!({"body": null}))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"]["body"], Value::Null);

    let r = c
        .request(
            Method::DELETE,
            &format!("/items/article/{id}"),
            &[],
            Body::empty(),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(r.body.is_empty());
    let (s, b) = c.get(&format!("/items/article/{id}")).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, b) = c.delete(&format!("/items/article/{id}")).await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, b) = c
        .patch(&format!("/items/article/{id}"), json!({"title": "x"}))
        .await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn create_many_is_all_or_nothing() {
    let env = Env::new().await;
    env.article_collection().await;
    let c = &env.admin;
    let (s, b) = c
        .post(
            "/items/article",
            json!([{"title": "one"}, {"title": "two", "views": 2}]),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    assert_eq!(titles(&b), ["one", "two"]);
    assert_eq!(env.article_count().await, 2);

    // The second item is invalid: nothing is stored.
    let (s, b) = c
        .post(
            "/items/article",
            json!([{"title": "three"}, {"body": "no title"}]),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "missing_field")
    );
    assert_eq!(env.article_count().await, 2);

    // Unique violation in the batch rolls back the first item too.
    env.article(json!({"title": "s", "slug": "taken"})).await;
    let (s, b) = c
        .post(
            "/items/article",
            json!([{"title": "four"}, {"title": "five", "slug": "taken"}]),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::CONFLICT, "conflict"));
    assert_eq!(env.article_count().await, 3);

    // Limits on the batch.
    let (s, b) = c.post("/items/article", json!([])).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_operation")
    );
    let many: Vec<Value> = (0..1001)
        .map(|i| json!({"title": format!("t{i}")}))
        .collect();
    let (s, b) = c.post("/items/article", json!(many)).await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "limit_exceeded"));
    assert_eq!(env.article_count().await, 3);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn validation_errors() {
    let env = Env::new().await;
    env.article_collection().await;
    let c = &env.admin;
    let id = env.article(json!({"title": "x", "slug": "dup"})).await;

    type Case = (
        &'static str,
        Method,
        String,
        Option<Value>,
        StatusCode,
        &'static str,
    );
    let cases: Vec<Case> = vec![
        (
            "missing required",
            Method::POST,
            "/items/article".into(),
            Some(json!({"body": "b"})),
            StatusCode::UNPROCESSABLE_ENTITY,
            "missing_field",
        ),
        (
            "unknown field",
            Method::POST,
            "/items/article".into(),
            Some(json!({"title": "t", "nope": 1})),
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown_field",
        ),
        (
            "wrong type",
            Method::POST,
            "/items/article".into(),
            Some(json!({"title": "t", "views": "many"})),
            StatusCode::BAD_REQUEST,
            "invalid_value",
        ),
        (
            "null for NOT NULL",
            Method::POST,
            "/items/article".into(),
            Some(json!({"title": null})),
            StatusCode::BAD_REQUEST,
            "invalid_value",
        ),
        (
            "too long string",
            Method::POST,
            "/items/article".into(),
            Some(json!({"title": "x".repeat(300)})),
            StatusCode::BAD_REQUEST,
            "invalid_value",
        ),
        (
            "bad uuid value",
            Method::POST,
            "/items/article".into(),
            Some(json!({"title": "t", "owner": "nope"})),
            StatusCode::BAD_REQUEST,
            "invalid_value",
        ),
        (
            "unique",
            Method::POST,
            "/items/article".into(),
            Some(json!({"title": "t", "slug": "dup"})),
            StatusCode::CONFLICT,
            "conflict",
        ),
        (
            "body is an array of scalars",
            Method::POST,
            "/items/article".into(),
            Some(json!([1, 2])),
            StatusCode::BAD_REQUEST,
            "invalid_operation",
        ),
        (
            "body is a scalar",
            Method::POST,
            "/items/article".into(),
            Some(json!("x")),
            StatusCode::BAD_REQUEST,
            "invalid_operation",
        ),
        (
            "empty patch",
            Method::PATCH,
            format!("/items/article/{id}"),
            Some(json!({})),
            StatusCode::BAD_REQUEST,
            "invalid_operation",
        ),
        (
            "patch unknown field",
            Method::PATCH,
            format!("/items/article/{id}"),
            Some(json!({"zzz": 1})),
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown_field",
        ),
        (
            "unknown collection",
            Method::GET,
            "/items/nothing".into(),
            None,
            StatusCode::NOT_FOUND,
            "unknown_collection",
        ),
        (
            "unknown collection on write",
            Method::POST,
            "/items/nothing".into(),
            Some(json!({"a": 1})),
            StatusCode::NOT_FOUND,
            "unknown_collection",
        ),
        (
            "item id is not a uuid",
            Method::GET,
            "/items/article/abc".into(),
            None,
            StatusCode::BAD_REQUEST,
            "invalid_value",
        ),
        (
            "limit too large",
            Method::GET,
            "/items/article?limit=1001".into(),
            None,
            StatusCode::BAD_REQUEST,
            "limit_exceeded",
        ),
        (
            "limit not a number",
            Method::GET,
            "/items/article?limit=abc".into(),
            None,
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            "negative offset",
            Method::GET,
            "/items/article?offset=-1".into(),
            None,
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            "unknown query parameter",
            Method::GET,
            "/items/article?bogus=1".into(),
            None,
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            "unknown meta",
            Method::GET,
            "/items/article?meta=everything".into(),
            None,
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            "filter not json",
            Method::GET,
            format!("/items/article?filter={}", enc("{oops")),
            None,
            StatusCode::BAD_REQUEST,
            "invalid_filter",
        ),
        (
            "filter is an array",
            Method::GET,
            format!("/items/article?filter={}", enc("[1]")),
            None,
            StatusCode::BAD_REQUEST,
            "invalid_filter",
        ),
        (
            "filter unknown operator",
            Method::GET,
            list_uri("article", &json!({"views": {"_wat": 1}}), ""),
            None,
            StatusCode::BAD_REQUEST,
            "invalid_operator",
        ),
        (
            "filter unknown field",
            Method::GET,
            list_uri("article", &json!({"nope": 1}), ""),
            None,
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown_field",
        ),
        (
            "filter bad value",
            Method::GET,
            list_uri("article", &json!({"views": {"_gt": "abc"}}), ""),
            None,
            StatusCode::BAD_REQUEST,
            "invalid_value",
        ),
        (
            "sort unknown field",
            Method::GET,
            "/items/article?sort=nope".into(),
            None,
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown_field",
        ),
        (
            "fields unknown field",
            Method::GET,
            "/items/article?fields=nope".into(),
            None,
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown_field",
        ),
        (
            "fields empty",
            Method::GET,
            "/items/article?fields=".into(),
            None,
            StatusCode::BAD_REQUEST,
            "invalid_operation",
        ),
        (
            "get has no filter parameter",
            Method::GET,
            format!("/items/article/{id}?filter=1"),
            None,
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
    ];
    for (label, method, uri, body, status, want) in cases {
        let (s, b) = c.send(method, &uri, body).await;
        assert_eq!((s, code(&b)), (status, want), "{label}: {b}");
        assert!(
            b["error"]["message"]
                .as_str()
                .is_some_and(|m| !m.is_empty()),
            "{label}"
        );
    }
    // Nothing above changed the row.
    let (_, b) = c.get(&format!("/items/article/{id}")).await;
    assert_eq!(b["data"]["title"], "x");

    // `id`, `created_at`, `updated_at` belong to the server.
    for field in ["id", "created_at", "updated_at"] {
        let (s, b) = c
            .post(
                "/items/article",
                json!({"title": "t", field: "2001-01-01T00:00:00Z"}),
            )
            .await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::BAD_REQUEST, "invalid_value"),
            "{field}"
        );
        assert_eq!(b["error"]["details"]["field"], field);
        let (s, b) = c
            .patch(
                &format!("/items/article/{id}"),
                json!({field: "2001-01-01T00:00:00Z"}),
            )
            .await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::BAD_REQUEST, "invalid_value"),
            "{field}"
        );
    }
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_bodies_use_the_error_envelope() {
    let env = Env::new().await;
    env.article_collection().await;
    let c = &env.admin;
    let json_ct = [("content-type", "application/json")];

    let r = c
        .request(
            Method::POST,
            "/items/article",
            &json_ct,
            Body::from("{not json"),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(code(&r.json()), "invalid_request");

    let r = c
        .request(
            Method::POST,
            "/items/article",
            &[("content-type", "text/plain")],
            Body::from("{}"),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(code(&r.json()), "invalid_request");

    let r = c
        .request(Method::POST, "/items/article", &[], Body::from("{}"))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Unknown route / method use the same envelope.
    let (s, b) = c.get("/nothing/here").await;
    assert_eq!((s, code(&b)), (StatusCode::NOT_FOUND, "not_found"));
    let (s, b) = c.delete("/health").await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed")
    );
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn filter_operators() {
    let env = Env::new().await;
    env.article_collection().await;
    seed(&env).await;
    let c = &env.admin;

    let q = |filter: Value| {
        let uri = list_uri("article", &filter, "sort=title");
        let c = c.clone();
        async move {
            let (s, b) = c.get(&uri).await;
            assert_eq!(s, StatusCode::OK, "{filter}: {b}");
            titles(&b)
        }
    };
    assert_eq!(q(json!({})).await.len(), 5);
    assert_eq!(q(json!({"title": "beta"})).await, ["beta"]);
    assert_eq!(q(json!({"title": {"_eq": "beta"}})).await, ["beta"]);
    assert_eq!(
        q(json!({"views": {"_neq": 10}})).await,
        ["alpha", "beta", "epsilon"]
    );
    assert_eq!(q(json!({"views": {"_gt": 5}})).await, ["delta", "gamma"]);
    assert_eq!(
        q(json!({"views": {"_gte": 5}})).await,
        ["beta", "delta", "gamma"]
    );
    assert_eq!(q(json!({"views": {"_lt": 1}})).await, ["epsilon"]);
    assert_eq!(q(json!({"views": {"_lte": 1}})).await, ["alpha", "epsilon"]);
    assert_eq!(
        q(json!({"views": {"_between": [1, 5]}})).await,
        ["alpha", "beta"]
    );
    assert_eq!(
        q(json!({"views": {"_in": [0, 10]}})).await,
        ["delta", "epsilon", "gamma"]
    );
    assert_eq!(
        q(json!({"views": {"_nin": [0, 10]}})).await,
        ["alpha", "beta"]
    );
    assert_eq!(q(json!({"status": {"_null": true}})).await, ["epsilon"]);
    assert_eq!(q(json!({"status": {"_nnull": true}})).await.len(), 4);
    assert_eq!(q(json!({"title": {"_contains": "lta"}})).await, ["delta"]);
    assert_eq!(q(json!({"body": {"_contains": "hello"}})).await, ["beta"]);
    assert_eq!(
        q(json!({"body": {"_icontains": "hello"}})).await,
        ["alpha", "beta"]
    );
    assert_eq!(q(json!({"title": {"_starts_with": "ga"}})).await, ["gamma"]);
    assert_eq!(
        q(json!({"title": {"_istarts_with": "GA"}})).await,
        ["gamma"]
    );
    assert_eq!(
        q(json!({"title": {"_ends_with": "ta"}})).await,
        ["beta", "delta"]
    );
    assert_eq!(
        q(json!({"body": {"_empty": true}})).await,
        ["delta", "epsilon", "gamma"]
    );
    assert_eq!(
        q(json!({"status": "published", "views": {"_gt": 5}})).await,
        ["gamma"],
        "several keys are ANDed"
    );
    assert_eq!(
        q(json!({"_or": [{"title": "alpha"}, {"views": 10}]})).await,
        ["alpha", "delta", "gamma"]
    );
    assert_eq!(
        q(json!({"_and": [{"views": {"_gte": 5}}, {"_not": {"status": "draft"}}]})).await,
        ["beta", "gamma"]
    );
    // `_neq` and `_not` match NULL rows (two-valued logic, documented in ochna-query).
    assert_eq!(
        q(json!({"status": {"_neq": "draft"}})).await,
        ["beta", "epsilon", "gamma"]
    );
    // Query-string style numbers and the id column work in filters.
    assert_eq!(q(json!({"views": "5"})).await, ["beta"]);
    let (_, b) = c.get("/items/article?fields=id&limit=1").await;
    let id = b["data"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(q(json!({"id": id})).await.len(), 1);
    // `$CURRENT_USER` in a client filter resolves to the caller (nobody owns these rows).
    assert_eq!(q(json!({"owner": "$CURRENT_USER"})).await.len(), 0);
    assert_eq!(q(json!({"owner": {"_null": true}})).await.len(), 5);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sorting_pagination_fields_and_total_count() {
    let env = Env::new().await;
    env.article_collection().await;
    seed(&env).await;
    let c = &env.admin;

    let (s, b) = c.get("/items/article?sort=-views,title").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(titles(&b), ["delta", "gamma", "beta", "alpha", "epsilon"]);
    assert!(b.get("meta").is_none(), "no meta unless asked");

    // Pages through the whole set, no duplicates, no gaps.
    let mut seen = Vec::new();
    for page in 0..3 {
        let (s, b) = c
            .get(&format!(
                "/items/article?sort=title&limit=2&offset={}&meta=total_count",
                page * 2
            ))
            .await;
        assert_eq!(s, StatusCode::OK, "{b}");
        assert_eq!(b["meta"]["total_count"], 5, "count ignores limit/offset");
        seen.extend(titles(&b));
    }
    assert_eq!(seen, ["alpha", "beta", "delta", "epsilon", "gamma"]);

    // total_count honours the filter; limit=0 is a pure count.
    let uri = list_uri(
        "article",
        &json!({"status": "published"}),
        "limit=0&meta=total_count",
    );
    let (s, b) = c.get(&uri).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"], json!([]));
    assert_eq!(b["meta"]["total_count"], 2);
    let (_, b) = c.get("/items/article?meta=*&limit=1").await;
    assert_eq!(b["meta"]["total_count"], 5);

    // Newest first; created_at is sortable.
    let (s, b) = c.get("/items/article?sort=-created_at&limit=1").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(titles(&b), ["epsilon"]);

    // fields selection.
    let (s, b) = c
        .get("/items/article?fields=title,views&sort=title&limit=1")
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"][0], json!({"title": "alpha", "views": 1}));
    let (_, b) = c.get("/items/article?fields=*&limit=1").await;
    let keys: Vec<&String> = b["data"][0].as_object().unwrap().keys().collect();
    assert!(keys.len() >= 10, "all fields: {keys:?}");
    // Default limit is 100 and the cap is 1000.
    let (s, _) = c.get("/items/article?limit=1000").await;
    assert_eq!(s, StatusCode::OK);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bulk_update_and_delete() {
    let env = Env::new().await;
    env.article_collection().await;
    let ids = seed(&env).await;
    let c = &env.admin;

    // By keys.
    let (s, b) = c
        .patch(
            "/items/article",
            json!({"keys": [ids[0], ids[1]], "data": {"status": "archived"}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["data"].as_array().unwrap().len(), 2);
    assert!(
        b["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] == "archived")
    );

    // By filter.
    let (s, b) = c
        .patch(
            "/items/article",
            json!({"filter": {"views": {"_gte": 10}}, "data": {"status": "top"}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(titles(&b).len(), 2);

    // Missing keys are skipped silently; an empty key list is a no-op.
    let ghost = uuid::Uuid::new_v4().to_string();
    let (s, b) = c
        .patch(
            "/items/article",
            json!({"keys": [ghost, ids[4]], "data": {"views": 99}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"].as_array().unwrap().len(), 1);
    let (s, b) = c
        .patch("/items/article", json!({"keys": [], "data": {"views": 1}}))
        .await;
    assert_eq!((s, b), (StatusCode::OK, json!({"data": []})));

    // Rules for the target.
    for (label, body) in [
        ("empty filter", json!({"filter": {}, "data": {"views": 1}})),
        (
            "or with an empty branch matches every row",
            json!({"filter": {"_or": [{}]}, "data": {"views": 1}}),
        ),
        (
            "or with a real and an empty branch",
            json!({"filter": {"_or": [{"views": 1}, {}]}, "data": {"views": 1}}),
        ),
        (
            "keys and filter",
            json!({"keys": [ids[0]], "filter": {"views": 1}, "data": {"views": 1}}),
        ),
        ("neither", json!({"data": {"views": 1}})),
        ("empty data", json!({"keys": [ids[0]], "data": {}})),
    ] {
        let (s, b) = c.patch("/items/article", body).await;
        assert_eq!(
            (s, code(&b)),
            (StatusCode::BAD_REQUEST, "invalid_operation"),
            "{label}: {b}"
        );
    }
    let (s, b) = c
        .patch(
            "/items/article",
            json!({"keys": [ids[0]], "data": {"views": 1}, "extra": 1}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "validation_error")
    );
    let too_many: Vec<String> = (0..1001).map(|_| ghost.clone()).collect();
    let (s, b) = c
        .patch(
            "/items/article",
            json!({"keys": too_many, "data": {"views": 1}}),
        )
        .await;
    assert_eq!((s, code(&b)), (StatusCode::BAD_REQUEST, "limit_exceeded"));
    let (s, b) = c
        .patch(
            "/items/article",
            json!({"keys": ["not-a-uuid"], "data": {"views": 1}}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::UNPROCESSABLE_ENTITY, "validation_error")
    );
    assert_eq!(env.article_count().await, 5, "nothing was deleted or added");

    // Bulk delete: by filter, by keys, and refusals.
    let (s, b) = c.delete_with("/items/article", json!({"filter": {}})).await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_operation")
    );
    let (s, b) = c
        .delete_with("/items/article", json!({"filter": {"_or": [{}]}}))
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_operation"),
        "an `_or` with an empty branch must not delete everything"
    );
    assert_eq!(env.article_count().await, 5);
    let (s, _) = c
        .delete_with("/items/article", json!({"filter": {"status": "archived"}}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(env.article_count().await, 3);
    let (s, _) = c
        .delete_with("/items/article", json!({"keys": [ids[2], ghost]}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "unknown keys do not matter");
    assert_eq!(env.article_count().await, 2);
    let (s, _) = c.delete_with("/items/article", json!({"keys": []})).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(env.article_count().await, 2);
    let (s, b) = c
        .delete_with(
            "/items/article",
            json!({"keys": [ids[3]], "filter": {"views": 1}}),
        )
        .await;
    assert_eq!(
        (s, code(&b)),
        (StatusCode::BAD_REQUEST, "invalid_operation")
    );
    // A filter that matches nothing is fine too.
    let (s, _) = c
        .delete_with("/items/article", json!({"filter": {"title": "nothing"}}))
        .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_field_type_round_trips() {
    let env = Env::new().await;
    env.collection(
        "kitchen",
        json!([
            {"name": "s", "type": "string"},
            {"name": "t", "type": "text"},
            {"name": "i", "type": "integer"},
            {"name": "b", "type": "bigint"},
            {"name": "flag", "type": "boolean"},
            {"name": "price", "type": "decimal"},
            {"name": "at", "type": "timestamp"},
            {"name": "ref", "type": "uuid"},
            {"name": "doc", "type": "json"},
        ]),
    )
    .await;
    let uuid = uuid::Uuid::new_v4().to_string();
    let (s, b) = env
        .admin
        .post(
            "/items/kitchen",
            json!({"s": "x", "t": "long text", "i": 7, "b": 9007199254740993_i64, "flag": true,
                   "price": "12.50", "at": "2026-03-04T05:06:07+02:00", "ref": uuid,
                   "doc": {"a": [1, {"b": null}]}}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let d = &b["data"];
    assert_eq!(d["i"], 7);
    assert_eq!(d["b"], 9007199254740993_i64);
    assert_eq!(d["flag"], true);
    assert_eq!(
        d["price"], "12.50",
        "decimals travel as strings with their scale"
    );
    assert_eq!(
        d["at"],
        "2026-03-04T03:06:07Z".replace('Z', ".000000Z"),
        "UTC, microseconds"
    );
    assert_eq!(d["ref"], uuid);
    assert_eq!(d["doc"], json!({"a": [1, {"b": null}]}));
    // Filtering on those types.
    let (s, b) = env
        .admin
        .get(&list_uri(
            "kitchen",
            &json!({"price": {"_gt": "12.4"}, "flag": true}),
            "",
        ))
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(b["data"].as_array().unwrap().len(), 1);
    let (_, b) = env
        .admin
        .get(&list_uri(
            "kitchen",
            &json!({"doc": {"_contains": {"a": [1]}}}),
            "",
        ))
        .await;
    assert_eq!(b["data"].as_array().unwrap().len(), 1);
    env.cleanup().await;
}
