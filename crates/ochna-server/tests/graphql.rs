//! The GraphQL adapter over HTTP, against a real PostgreSQL: queries, filters,
//! paging, relations, mutations, the permission matrix (checked against REST
//! with the parity helper), errors, introspection, live schema changes and
//! the query limits.

mod common;

use std::time::Duration;

use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use common::*;
use ochna_graphql::{
    GraphqlOptions, Introspection,
    parity::{
        BulkTarget, GraphqlRequest, ListOp, LogicalOp, Outcome, Parity, RestReply, RestRequest,
        Transport,
    },
};
use serde_json::{Value, json};

// ------------------------------------------------------------------ helpers

/// POST a GraphQL request, return (HTTP status, body).
async fn gql(c: &Client, query: &str, vars: Value) -> (StatusCode, Value) {
    c.post("/graphql", json!({"query": query, "variables": vars}))
        .await
}

/// A query that must succeed without errors; returns `data`.
async fn ok(c: &Client, query: &str, vars: Value) -> Value {
    let (s, b) = gql(c, query, vars).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert!(b.get("errors").is_none(), "unexpected errors: {b}");
    b["data"].clone()
}

/// `extensions.code` of the first error.
fn code(body: &Value) -> &str {
    body["errors"][0]["extensions"]["code"]
        .as_str()
        .unwrap_or_else(|| panic!("no error code in {body}"))
}

/// A query that must fail with `code` (HTTP 200: execution errors).
async fn fails(c: &Client, query: &str, vars: Value, expected: &str) -> Value {
    let (s, b) = gql(c, query, vars).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(code(&b), expected, "{b}");
    b
}

fn titles(items: &Value) -> Vec<String> {
    items
        .as_array()
        .unwrap_or_else(|| panic!("not an array: {items}"))
        .iter()
        .map(|r| r["title"].as_str().unwrap_or("<none>").to_string())
        .collect()
}

#[async_trait]
impl Transport for Client {
    async fn rest(&self, req: RestRequest) -> RestReply {
        let method = Method::from_bytes(req.method.as_bytes()).unwrap();
        let (status, body) = self.send(method, &req.path, req.body).await;
        RestReply {
            status: status.as_u16(),
            body,
        }
    }

    async fn graphql(&self, req: GraphqlRequest) -> Value {
        self.post(
            "/graphql",
            json!({"query": req.query, "variables": req.variables}),
        )
        .await
        .1
    }
}

fn parity(env: &Env) -> Parity {
    Parity::new((*env.node.service.snapshot()).clone())
}

/// `article` with a few rows: (title, views, status).
async fn seeded() -> Env {
    let env = Env::new().await;
    env.article_collection().await;
    for (t, v, s) in [
        ("alpha", 10, "published"),
        ("beta", 20, "published"),
        ("gamma", 30, "draft"),
        ("Delta", 40, "draft"),
        ("epsilon", 50, "review"),
    ] {
        env.article(json!({"title": t, "views": v, "status": s, "slug": t.to_lowercase()}))
            .await;
    }
    env
}

// ------------------------------------------------------------------ queries

#[tokio::test(flavor = "multi_thread")]
async fn list_get_filter_sort_and_paging() {
    let env = seeded().await;
    let a = &env.admin;

    // plain list with total_count, default order is by id: just count and fields
    let d = ok(
        a,
        "{ article_list { items { id title views status created_at updated_at } total_count } }",
        json!({}),
    )
    .await;
    assert_eq!(d["article_list"]["total_count"], 5);
    assert_eq!(d["article_list"]["items"].as_array().unwrap().len(), 5);

    // sort + paging; total_count ignores limit/offset
    let q = "query($sort: [ArticleSort!], $limit: Int, $offset: Int) {
        article_list(sort: $sort, limit: $limit, offset: $offset) { items { title } total_count } }";
    let d = ok(
        a,
        q,
        json!({"sort": [{"field": "views", "direction": "DESC"}], "limit": 2, "offset": 1}),
    )
    .await;
    assert_eq!(titles(&d["article_list"]["items"]), ["Delta", "gamma"]);
    assert_eq!(d["article_list"]["total_count"], 5);
    let d = ok(a, q, json!({"sort": [{"field": "title"}], "limit": 0})).await;
    assert_eq!(d["article_list"]["items"], json!([]));
    assert_eq!(d["article_list"]["total_count"], 5);

    // several sort keys; the default direction is ASC
    let d = ok(
        a,
        q,
        json!({"sort": [{"field": "status"}, {"field": "views", "direction": "DESC"}]}),
    )
    .await;
    assert_eq!(
        titles(&d["article_list"]["items"]),
        ["Delta", "gamma", "beta", "alpha", "epsilon"]
    );

    // get by id, missing id is null, malformed id is invalid_value
    let id = env.article(json!({"title": "solo"})).await;
    let d = ok(
        a,
        "query($id: UUID!) { article(id: $id) { id title views body } }",
        json!({"id": id}),
    )
    .await;
    assert_eq!(d["article"]["title"], "solo");
    assert_eq!(d["article"]["views"], 0, "column default");
    assert_eq!(d["article"]["body"], Value::Null);
    let d = ok(
        a,
        "query($id: UUID!) { article(id: $id) { id } }",
        json!({"id": "00000000-0000-4000-8000-000000000000"}),
    )
    .await;
    assert_eq!(d["article"], Value::Null);
    let b = fails(
        a,
        "query($id: UUID!) { article(id: $id) { id } }",
        json!({"id": "nope"}),
        "invalid_value",
    )
    .await;
    assert_eq!(b["errors"][0]["extensions"]["details"]["field"], "id");
    assert_eq!(b["errors"][0]["extensions"]["status"], 400);

    // limits are the IR's
    fails(
        a,
        "{ article_list(limit: 1001) { items { id } } }",
        json!({}),
        "limit_exceeded",
    )
    .await;
    fails(
        a,
        "{ article_list(limit: -1) { items { id } } }",
        json!({}),
        "invalid_value",
    )
    .await;
    fails(
        a,
        "{ article_list(offset: -1) { items { id } } }",
        json!({}),
        "invalid_value",
    )
    .await;
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_filter_operator() {
    let env = seeded().await;
    let a = &env.admin;
    // one blank body so that _null / _empty have something to match
    env.article(json!({"title": "zeta", "body": ""})).await;
    env.article(json!({"title": "eta", "body": "has text", "owner": "00000000-0000-4000-8000-0000000000aa"}))
        .await;

    let list = |filter: Value| {
        let a = a.clone();
        async move {
            let d = ok(
                &a,
                "query($f: ArticleFilter) { article_list(filter: $f, sort: [{field: title}]) { items { title } total_count } }",
                json!({"f": filter}),
            )
            .await;
            let mut t = titles(&d["article_list"]["items"]);
            t.sort();
            assert_eq!(
                d["article_list"]["total_count"].as_u64().unwrap() as usize,
                t.len()
            );
            t
        }
    };

    assert_eq!(list(json!({"title": {"_eq": "alpha"}})).await, ["alpha"]);
    assert_eq!(
        list(json!({"status": {"_neq": "published"}})).await.len(),
        5,
        "_neq counts NULL as different: gamma, Delta, epsilon, zeta, eta"
    );
    assert_eq!(
        list(json!({"title": {"_in": ["alpha", "beta", "nope"]}})).await,
        ["alpha", "beta"]
    );
    assert_eq!(
        list(json!({"views": {"_nin": [10, 20, 30, 40, 50]}})).await,
        ["eta", "zeta"]
    );
    assert_eq!(
        list(json!({"views": {"_gt": 30}})).await,
        ["Delta", "epsilon"]
    );
    assert_eq!(
        list(json!({"views": {"_gte": 30, "_lt": 50}})).await,
        ["Delta", "gamma"]
    );
    assert_eq!(
        list(json!({"views": {"_lte": 10}})).await.len(),
        3,
        "0, 0 and 10"
    );
    assert_eq!(
        list(json!({"views": {"_between": [20, 40]}})).await,
        ["Delta", "beta", "gamma"]
    );
    assert_eq!(
        list(json!({"title": {"_contains": "lph"}})).await,
        ["alpha"]
    );
    assert_eq!(list(json!({"title": {"_contains": "LPH"}})).await.len(), 0);
    assert_eq!(
        list(json!({"title": {"_icontains": "LPH"}})).await,
        ["alpha"]
    );
    assert_eq!(
        list(json!({"title": {"_starts_with": "al"}})).await,
        ["alpha"]
    );
    assert_eq!(
        list(json!({"title": {"_istarts_with": "DEL"}})).await,
        ["Delta"]
    );
    assert_eq!(
        list(json!({"title": {"_ends_with": "ta"}})).await,
        ["Delta", "beta", "eta", "zeta"]
    );
    assert_eq!(list(json!({"owner": {"_nnull": true}})).await, ["eta"]);
    assert_eq!(list(json!({"owner": {"_null": false}})).await, ["eta"]);
    assert_eq!(
        list(json!({"body": {"_empty": true}})).await.len(),
        6,
        "NULL or ''"
    );
    assert_eq!(list(json!({"body": {"_empty": false}})).await, ["eta"]);
    // `null` as an operand is IS NULL
    assert_eq!(list(json!({"owner": {"_eq": null}})).await.len(), 6);
    // uuid, timestamp and system columns
    assert_eq!(
        list(json!({"owner": {"_eq": "00000000-0000-4000-8000-0000000000aa"}})).await,
        ["eta"]
    );
    assert_eq!(
        list(json!({"created_at": {"_gt": "2000-01-01T00:00:00Z"}}))
            .await
            .len(),
        7
    );
    assert_eq!(
        list(json!({"updated_at": {"_lt": "2000-01-01T00:00:00Z"}}))
            .await
            .len(),
        0
    );
    // logic: several fields are ANDed; _and / _or / _not nest
    assert_eq!(
        list(json!({"status": {"_eq": "draft"}, "views": {"_gt": 30}})).await,
        ["Delta"]
    );
    assert_eq!(
        list(json!({"_or": [{"title": {"_eq": "alpha"}}, {"title": {"_eq": "beta"}}]})).await,
        ["alpha", "beta"]
    );
    assert_eq!(
        list(json!({"_and": [{"status": {"_eq": "draft"}}, {"_not": {"views": {"_gt": 30}}}]}))
            .await,
        ["gamma"]
    );
    assert_eq!(
        list(json!({"_not": {"_or": [{"status": {"_eq": "published"}}, {"status": {"_eq": "draft"}}]}})).await,
        ["epsilon", "eta", "zeta"],
        "NOT over a NULL status keeps the rows (two-valued logic)"
    );
    assert_eq!(list(json!({})).await.len(), 7);
    assert_eq!(
        list(json!({"_and": []})).await.len(),
        7,
        "an empty _and matches everything"
    );
    assert_eq!(
        list(json!({"_or": []})).await.len(),
        0,
        "an empty _or matches nothing"
    );

    // json and boolean/bigint/decimal operators are tested with the types below.
    // Invalid input comes back with the filter language's own codes.
    fails(
        a,
        "{ article_list(filter: {title: {_eq: 5}}) { items { id } } }",
        json!({}),
        "invalid_request",
    )
    .await;
    fails(
        a,
        r#"{ article_list(filter: {owner: {_eq: "not-a-uuid"}}) { items { id } } }"#,
        json!({}),
        "invalid_value",
    )
    .await;
    fails(
        a,
        "{ article_list(filter: {_and: null}) { items { id } } }",
        json!({}),
        "invalid_filter",
    )
    .await;
    fails(
        a,
        "{ article_list(filter: {title: {}}) { items { id } } }",
        json!({}),
        "invalid_filter",
    )
    .await;
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn field_types_roundtrip() {
    let env = Env::new().await;
    env.collection(
        "thing",
        json!([
            {"name": "name", "type": "string"},
            {"name": "notes", "type": "text"},
            {"name": "small", "type": "integer"},
            {"name": "big", "type": "bigint"},
            {"name": "flag", "type": "boolean"},
            {"name": "price", "type": "decimal"},
            {"name": "at", "type": "timestamp"},
            {"name": "ref", "type": "uuid"},
            {"name": "meta", "type": "json"},
        ]),
    )
    .await;
    let a = &env.admin;
    let sel = "id name notes small big flag price at ref meta created_at updated_at";
    let d = ok(
        a,
        &format!("mutation($d: ThingCreateInput!) {{ create_thing(data: $d) {{ {sel} }} }}"),
        json!({"d": {
            "name": "n", "notes": "long", "small": 7, "big": 9007199254740993_i64, "flag": true,
            "price": "12.50", "at": "2026-12-07T10:00:00Z",
            "ref": "00000000-0000-4000-8000-0000000000aa", "meta": {"a": [1, {"b": null}]}
        }}),
    )
    .await;
    let t = &d["create_thing"];
    assert_eq!(
        t["big"], 9007199254740993_i64,
        "a BigInt is a JSON number, as in REST"
    );
    assert_eq!(t["price"], "12.50", "a Decimal is a string");
    assert_eq!(t["flag"], true);
    assert_eq!(t["meta"], json!({"a": [1, {"b": null}]}));
    assert!(t["at"].as_str().unwrap().starts_with("2026-12-07T10:00:00"));
    // the same row through REST is identical
    let id = t["id"].as_str().unwrap();
    let (_, r) = env.admin.get(&format!("/items/thing/{id}")).await;
    assert_eq!(r["data"], *t);

    // BigInt accepts a numeric string and a JSON number alike
    let d = ok(
        a,
        r#"mutation { create_thing(data: {big: "123456789012345678"}) { big } }"#,
        json!({}),
    )
    .await;
    assert_eq!(d["create_thing"]["big"], 123456789012345678_i64);
    fails(
        a,
        r#"mutation { create_thing(data: {big: "twelve"}) { big } }"#,
        json!({}),
        "invalid_value",
    )
    .await;
    // Decimal accepts numbers too
    let d = ok(
        a,
        "mutation { create_thing(data: {price: 3.25}) { price } }",
        json!({}),
    )
    .await;
    assert_eq!(d["create_thing"]["price"], "3.25");
    // an integer beyond 32 bits is rejected by the shared validation, as in REST
    fails(
        a,
        "mutation { create_thing(data: {small: 99999999999}) { id } }",
        json!({}),
        "invalid_value",
    )
    .await;

    // operators of every type
    let n = |f: Value| {
        let a = a.clone();
        async move {
            let d = ok(
                &a,
                "query($f: ThingFilter) { thing_list(filter: $f) { total_count } }",
                json!({"f": f}),
            )
            .await;
            d["thing_list"]["total_count"].as_u64().unwrap()
        }
    };
    assert_eq!(n(json!({"flag": {"_eq": true}})).await, 1);
    assert_eq!(n(json!({"flag": {"_neq": true}})).await, 2);
    assert_eq!(n(json!({"big": {"_gt": 9007199254740993_i64}})).await, 1);
    assert_eq!(n(json!({"big": {"_gte": 9007199254740993_i64}})).await, 2);
    assert_eq!(
        n(json!({"big": {"_in": [9007199254740993_i64, 5]}})).await,
        1
    );
    assert_eq!(n(json!({"price": {"_gte": "12.5"}})).await, 1);
    assert_eq!(n(json!({"price": {"_between": ["3", "13"]}})).await, 2);
    assert_eq!(
        n(json!({"at": {"_between": ["2026-12-07T00:00:00Z", "2026-12-08T00:00:00Z"]}})).await,
        1
    );
    assert_eq!(n(json!({"meta": {"_contains": {"a": [1]}}})).await, 1);
    assert_eq!(n(json!({"meta": {"_null": true}})).await, 2);
    // the operator inputs only offer what a type supports (the schema rejects the rest)
    fails(
        a,
        "{ thing_list(filter: {flag: {_gt: true}}) { total_count } }",
        json!({}),
        "invalid_request",
    )
    .await;
    fails(
        a,
        "{ thing_list(filter: {meta: {_in: [1]}}) { total_count } }",
        json!({}),
        "invalid_request",
    )
    .await;
    env.cleanup().await;
}

// ---------------------------------------------------------------- mutations

#[tokio::test(flavor = "multi_thread")]
async fn mutations_create_update_delete_and_bulk() {
    let env = Env::new().await;
    env.article_collection().await;
    let a = &env.admin;

    // create: returned fields, defaults
    let d = ok(
        a,
        r#"mutation { create_article(data: {title: "one", slug: "s1"}) { id title views status created_at updated_at } }"#,
        json!({}),
    )
    .await;
    let one = d["create_article"]["id"].as_str().unwrap().to_string();
    assert_eq!(d["create_article"]["views"], 0);

    // create many: all or none
    let d = ok(
        a,
        r#"mutation { create_article_many(data: [{title: "two", slug: "s2"}, {title: "three", slug: "s3"}]) { id title } }"#,
        json!({}),
    )
    .await;
    assert_eq!(titles(&d["create_article_many"]), ["two", "three"]);
    fails(
        a,
        r#"mutation { create_article_many(data: [{title: "four", slug: "s4"}, {title: "dup", slug: "s1"}]) { id } }"#,
        json!({}),
        "conflict",
    )
    .await;
    assert_eq!(
        env.article_count().await,
        3,
        "the failed batch left nothing behind"
    );

    // errors: missing required field, unique violation, unknown collection fields are schema errors
    fails(
        a,
        r#"mutation { create_article(data: {body: "x"}) { id } }"#,
        json!({}),
        "missing_field",
    )
    .await;
    let b = fails(
        a,
        r#"mutation { create_article(data: {title: "x", slug: "s1"}) { id } }"#,
        json!({}),
        "conflict",
    )
    .await;
    assert_eq!(b["errors"][0]["extensions"]["status"], 409);
    assert!(
        !b["errors"][0]["message"].as_str().unwrap().contains("s1"),
        "a conflict does not echo the clashing value"
    );
    fails(
        a,
        r#"mutation { create_article(data: {title: null}) { id } }"#,
        json!({}),
        "invalid_value",
    )
    .await;
    fails(
        a,
        r#"mutation { create_article(data: {foo: 1}) { id } }"#,
        json!({}),
        "invalid_request",
    )
    .await;

    // update: only the given fields change; explicit null clears
    let d = ok(
        a,
        r#"mutation($id: UUID!) { update_article(id: $id, data: {views: 5, status: "draft"}) { title views status } }"#,
        json!({"id": one}),
    )
    .await;
    assert_eq!(
        d["update_article"],
        json!({"title": "one", "views": 5, "status": "draft"})
    );
    let d = ok(
        a,
        r#"mutation($id: UUID!) { update_article(id: $id, data: {status: null}) { status } }"#,
        json!({"id": one}),
    )
    .await;
    assert_eq!(d["update_article"]["status"], Value::Null);
    fails(
        a,
        r#"mutation($id: UUID!) { update_article(id: $id, data: {}) { id } }"#,
        json!({"id": one}),
        "invalid_operation",
    )
    .await;
    fails(
        a,
        r#"mutation { update_article(id: "00000000-0000-4000-8000-000000000000", data: {views: 1}) { id } }"#,
        json!({}),
        "not_found",
    )
    .await;

    // bulk update by keys, by filter; keys xor filter; an empty key list is a no-op
    let all = ok(a, "{ article_list { items { id title } } }", json!({})).await;
    let ids: Vec<Value> = all["article_list"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].clone())
        .filter(|id| id != &json!(one))
        .collect();
    assert_eq!(ids.len(), 2);
    let d = ok(
        a,
        "mutation($k: [UUID!]) { update_article_many(keys: $k, data: {views: 9}) { title views } }",
        json!({"k": &ids}),
    )
    .await;
    assert_eq!(d["update_article_many"].as_array().unwrap().len(), 2);
    let d = ok(
        a,
        r#"mutation { update_article_many(filter: {views: {_eq: 9}}, data: {status: "bulk"}) { views status } }"#,
        json!({}),
    )
    .await;
    assert_eq!(d["update_article_many"].as_array().unwrap().len(), 2);
    let d = ok(
        a,
        "mutation { update_article_many(keys: [], data: {views: 1}) { id } }",
        json!({}),
    )
    .await;
    assert_eq!(d["update_article_many"], json!([]));
    for q in [
        "mutation { update_article_many(data: {views: 1}) { id } }",
        r#"mutation { update_article_many(keys: ["00000000-0000-4000-8000-000000000000"], filter: {views: {_eq: 1}}, data: {views: 1}) { id } }"#,
        "mutation { update_article_many(filter: {}, data: {views: 1}) { id } }",
        "mutation { update_article_many(filter: {_and: []}, data: {views: 1}) { id } }",
    ] {
        fails(a, q, json!({}), "invalid_operation").await;
    }

    // delete, bulk delete
    let d = ok(
        a,
        "mutation($id: UUID!) { delete_article(id: $id) { id title } }",
        json!({"id": one}),
    )
    .await;
    assert_eq!(d["delete_article"]["title"], "one");
    fails(
        a,
        "mutation($id: UUID!) { delete_article(id: $id) { id } }",
        json!({"id": one}),
        "not_found",
    )
    .await;
    let d = ok(
        a,
        "mutation { delete_article_many(filter: {views: {_eq: 9}}) }",
        json!({}),
    )
    .await;
    assert_eq!(d["delete_article_many"], 2, "the two rows updated to 9");
    let d = ok(a, "mutation { delete_article_many(keys: []) }", json!({})).await;
    assert_eq!(d["delete_article_many"], 0);
    fails(
        a,
        "mutation { delete_article_many }",
        json!({}),
        "invalid_operation",
    )
    .await;
    assert_eq!(env.article_count().await, 0);

    // a mutation request runs its fields in order
    let d = ok(
        a,
        r#"mutation {
            a: create_article(data: {title: "m1"}) { title }
            b: create_article(data: {title: "m2"}) { title }
            c: delete_article_many(filter: {title: {_in: ["m1", "m2"]}})
        }"#,
        json!({}),
    )
    .await;
    assert_eq!(d["c"], 2);
    // the IR's reserved fields cannot be set through the input types
    fails(
        a,
        r#"mutation { create_article(data: {id: "00000000-0000-4000-8000-000000000000", title: "x"}) { id } }"#,
        json!({}),
        "invalid_request",
    )
    .await;
    env.cleanup().await;
}

// ---------------------------------------------------------------- relations

async fn blog() -> Env {
    let env = Env::new().await;
    env.collection(
        "author",
        json!([{"name": "name", "type": "string", "nullable": false}]),
    )
    .await;
    env.collection(
        "post",
        json!([
            {"name": "title", "type": "string", "nullable": false},
            {"name": "author_id", "type": "uuid"},
            {"name": "views", "type": "integer", "nullable": false, "default": 0},
        ]),
    )
    .await;
    env.collection(
        "comment",
        json!([
            {"name": "body", "type": "string"},
            {"name": "post_id", "type": "uuid"},
        ]),
    )
    .await;
    env
}

async fn add(env: &Env, collection: &str, data: Value) -> String {
    let (s, b) = env.admin.post(&format!("/items/{collection}"), data).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    b["data"]["id"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn relations_many_to_one_and_one_to_many() {
    let env = blog().await;
    let ann = add(&env, "author", json!({"name": "Ann"})).await;
    let bob = add(&env, "author", json!({"name": "Bob"})).await;
    let _cy = add(&env, "author", json!({"name": "Cy"})).await;
    let mut posts = Vec::new();
    for (t, who, v) in [
        ("a1", Some(&ann), 1),
        ("a2", Some(&ann), 2),
        ("a3", Some(&ann), 3),
        ("b1", Some(&bob), 4),
        ("orphan", None, 5),
    ] {
        let mut d = json!({"title": t, "views": v});
        if let Some(w) = who {
            d["author_id"] = json!(w);
        }
        posts.push(add(&env, "post", d).await);
    }
    add(&env, "comment", json!({"body": "c1", "post_id": posts[0]})).await;
    add(&env, "comment", json!({"body": "c2", "post_id": posts[0]})).await;
    add(&env, "comment", json!({"body": "c3", "post_id": posts[3]})).await;
    let a = &env.admin;

    // many-to-one, including a null reference, and a nested select that
    // does not include the foreign key itself
    let d = ok(
        a,
        "{ post_list(sort: [{field: views}]) { items { title author { name } } } }",
        json!({}),
    )
    .await;
    let items = &d["post_list"]["items"];
    let pairs: Vec<(String, Value)> = items
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["title"].as_str().unwrap().to_string(),
                p["author"]["name"].clone(),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        [
            ("a1".to_string(), json!("Ann")),
            ("a2".to_string(), json!("Ann")),
            ("a3".to_string(), json!("Ann")),
            ("b1".to_string(), json!("Bob")),
            ("orphan".to_string(), Value::Null),
        ]
    );

    // one-to-many with its own filter, sort, paging and total_count; every
    // author gets its own page; authors without posts get an empty one
    let d = ok(
        a,
        "{ author_list(sort: [{field: name}]) { items { name
             post_by_author_id(sort: [{field: views, direction: DESC}], limit: 2) { items { title } total_count } } } }",
        json!({}),
    )
    .await;
    let authors = d["author_list"]["items"].as_array().unwrap();
    assert_eq!(
        titles(&authors[0]["post_by_author_id"]["items"]),
        ["a3", "a2"]
    );
    assert_eq!(
        authors[0]["post_by_author_id"]["total_count"], 3,
        "total ignores limit"
    );
    assert_eq!(titles(&authors[1]["post_by_author_id"]["items"]), ["b1"]);
    assert_eq!(authors[2]["post_by_author_id"]["items"], json!([]));
    assert_eq!(authors[2]["post_by_author_id"]["total_count"], 0);
    let d = ok(
        a,
        r#"{ author_list(filter: {name: {_eq: "Ann"}}) { items {
             post_by_author_id(filter: {views: {_gt: 1}}, offset: 1) { items { title } total_count } } } }"#,
        json!({}),
    )
    .await;
    let p = &d["author_list"]["items"][0]["post_by_author_id"];
    assert_eq!(
        p["total_count"], 2,
        "the relation filter applies to the count"
    );
    assert_eq!(p["items"].as_array().unwrap().len(), 1, "offset 1 of 2");

    // three levels, both directions, aliases on the same relation
    let d = ok(
        a,
        r#"{ comment_list { items { body post { title author { name } } } } }"#,
        json!({}),
    )
    .await;
    let mut got: Vec<String> = d["comment_list"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            format!(
                "{}:{}:{}",
                c["body"].as_str().unwrap(),
                c["post"]["title"].as_str().unwrap(),
                c["post"]["author"]["name"].as_str().unwrap()
            )
        })
        .collect();
    got.sort();
    assert_eq!(got, ["c1:a1:Ann", "c2:a1:Ann", "c3:b1:Bob"]);
    let d = ok(
        a,
        r#"{ author_list(filter: {name: {_eq: "Ann"}}) { items {
              first: post_by_author_id(limit: 1, sort: [{field: views}]) { items { title } }
              last: post_by_author_id(limit: 1, sort: [{field: views, direction: DESC}]) { items { title } } } } }"#,
        json!({}),
    )
    .await;
    let ann_item = &d["author_list"]["items"][0];
    assert_eq!(titles(&ann_item["first"]["items"]), ["a1"]);
    assert_eq!(titles(&ann_item["last"]["items"]), ["a3"]);

    // relations reached from a mutation payload and from get-by-id
    let d = ok(
        a,
        "mutation($a: UUID) { create_post(data: {title: \"new\", author_id: $a}) { title author { name } } }",
        json!({"a": bob}),
    )
    .await;
    assert_eq!(d["create_post"]["author"]["name"], "Bob");
    let d = ok(
        a,
        "query($id: UUID!) { author(id: $id) { name post_by_author_id { total_count items { title } } } }",
        json!({"id": bob}),
    )
    .await;
    assert_eq!(d["author"]["post_by_author_id"]["total_count"], 2);

    // a dangling reference is null
    let ghost = add(
        &env,
        "post",
        json!({"title": "ghost", "author_id": "00000000-0000-4000-8000-0000000000ff"}),
    )
    .await;
    let d = ok(
        a,
        "query($id: UUID!) { post(id: $id) { author { name } } }",
        json!({"id": ghost}),
    )
    .await;
    assert_eq!(d["post"]["author"], Value::Null);

    env.cleanup().await;
}

// -------------------------------------------------------------- permissions

fn list_op(collection: &str, fields: &[&str], filter: Option<Value>) -> LogicalOp {
    LogicalOp::List(ListOp {
        collection: collection.into(),
        fields: fields.iter().map(|s| s.to_string()).collect(),
        filter,
        total_count: true,
        ..ListOp::default()
    })
}

fn err(code: &str, status: u16) -> Outcome {
    Outcome::Err {
        code: code.into(),
        status,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn public_role_and_roleless_users() {
    let env = Env::new().await;
    env.article_collection().await;
    let pub1 = env
        .article(json!({"title": "pub1", "status": "published", "secret": "s1"}))
        .await;
    let draft = env
        .article(json!({"title": "draft1", "status": "draft", "secret": "s2"}))
        .await;
    env.permissions(
        "public",
        json!([{"collection": "article", "action": "read", "fields": ["title"],
                "filter": {"status": "published"}}]),
    )
    .await;
    let (_, roleless) = env.user("roleless", None).await;
    let empty_role = env.role("empty").await;
    let (_, with_role) = env.user("withrole", Some(&empty_role)).await;
    let p = parity(&env);

    for (who, c) in [("anonymous", &env.anon), ("user without role", &roleless)] {
        let d = ok(
            c,
            "{ article_list { items { id title } total_count } }",
            json!({}),
        )
        .await;
        assert_eq!(titles(&d["article_list"]["items"]), ["pub1"], "{who}");
        assert_eq!(
            d["article_list"]["total_count"], 1,
            "{who}: the count follows the permission"
        );
        // a hidden row is null, like REST's 404
        let q = "query($id: UUID!) { article(id: $id) { title } }";
        assert_eq!(
            ok(c, q, json!({"id": pub1})).await["article"]["title"],
            "pub1",
            "{who}"
        );
        assert_eq!(
            ok(c, q, json!({"id": draft})).await["article"],
            Value::Null,
            "{who}"
        );

        // hidden fields cannot be selected, filtered on or sorted by: the same
        // code and status as REST
        for q in [
            "{ article_list { items { secret } } }",
            r#"{ article_list(filter: {secret: {_eq: "s1"}}) { items { title } } }"#,
            "{ article_list(sort: [{field: secret}]) { items { title } } }",
            "{ article_list { items { title status } } }",
        ] {
            let b = fails(c, q, json!({}), "field_not_allowed").await;
            assert_eq!(b["errors"][0]["extensions"]["status"], 403, "{who}: {q}");
            assert!(
                b["data"].is_null() || b["data"]["article_list"].is_null(),
                "{who}: {q}"
            );
        }
        // nothing else is readable
        let (s, b) = gql(c, "{ article_list { items { id } } }", json!({})).await;
        assert_eq!(s, StatusCode::OK, "{b}");

        // parity with REST for reads, hits and misses
        for op in [
            list_op("article", &["id", "title"], None),
            list_op("article", &["secret"], None),
            list_op("article", &["title"], Some(json!({"secret": "s1"}))),
            list_op("article", &["title"], Some(json!({"status": "published"}))),
            LogicalOp::Get {
                collection: "article".into(),
                id: pub1.clone(),
                fields: vec!["title".into()],
            },
            LogicalOp::Get {
                collection: "article".into(),
                id: draft.clone(),
                fields: vec!["title".into()],
            },
            LogicalOp::Get {
                collection: "article".into(),
                id: pub1.clone(),
                fields: vec!["title".into(), "status".into()],
            },
        ] {
            let same = p.assert_same(c, &op).await;
            let _ = same;
        }
    }

    // Writes: anonymous callers are asked to log in, authenticated ones are told no
    let writes = |id: String| {
        vec![
            LogicalOp::Create {
                collection: "article".into(),
                fields: vec!["id".into()],
                data: json!({"title": "x"}),
            },
            LogicalOp::Update {
                collection: "article".into(),
                id: id.clone(),
                fields: vec!["id".into()],
                data: json!({"title": "x"}),
            },
            LogicalOp::Delete {
                collection: "article".into(),
                id,
            },
            LogicalOp::UpdateMany {
                collection: "article".into(),
                fields: vec!["id".into()],
                target: BulkTarget::Keys(vec![]),
                data: json!({"title": "x"}),
            },
            LogicalOp::DeleteMany {
                collection: "article".into(),
                target: BulkTarget::Keys(vec![]),
            },
        ]
    };
    for op in writes(pub1.clone()) {
        assert_eq!(
            p.assert_same(&env.anon, &op).await,
            err("unauthenticated", 401),
            "{op:?}"
        );
        assert_eq!(
            p.assert_same(&roleless, &op).await,
            err("forbidden", 403),
            "{op:?}"
        );
    }
    assert_eq!(env.article_count().await, 2, "nothing was written");
    // A user WITH a role does not inherit Public
    let op = list_op("article", &["title"], None);
    assert_eq!(p.assert_same(&with_role, &op).await, err("forbidden", 403));
    // `$CURRENT_ROLE` cannot be resolved for a user without a role
    env.permissions(
        "public",
        json!([{"collection": "article", "action": "read", "filter": {"owner": "$CURRENT_ROLE"}}]),
    )
    .await;
    assert_eq!(
        p.assert_same(&roleless, &op).await,
        err("unresolved_variable", 403)
    );
    assert_eq!(
        p.assert_same(&env.anon, &op).await,
        err("unauthenticated", 401)
    );
    env.cleanup().await;
}

/// The "author" role of the REST permission tests.
async fn author_env() -> (Env, (String, Client), (String, Client)) {
    let env = Env::new().await;
    env.article_collection().await;
    let role = env.role("author").await;
    env.permissions(
        &role,
        json!([
            {"collection": "article", "action": "read", "filter": {"owner": "$CURRENT_USER"}},
            {"collection": "article", "action": "create", "fields": ["title", "body", "status"],
             "presets": {"owner": "$CURRENT_USER"}, "filter": {"owner": "$CURRENT_USER"},
             "validation": {"status": {"_in": ["draft", "review"]}}},
            {"collection": "article", "action": "update", "fields": ["title", "body", "status"],
             "filter": {"owner": "$CURRENT_USER"},
             "validation": {"status": {"_in": ["draft", "review"]}}},
            {"collection": "article", "action": "delete",
             "filter": {"owner": "$CURRENT_USER", "status": "draft"}},
        ]),
    )
    .await;
    let alice = env.user("alice", Some(&role)).await;
    let bob = env.user("bob", Some(&role)).await;
    (env, alice, bob)
}

#[tokio::test(flavor = "multi_thread")]
async fn author_presets_validation_and_row_scope() {
    let (env, (alice_id, alice), (bob_id, bob)) = author_env().await;
    let p = parity(&env);
    let f = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let create = |data: Value| LogicalOp::Create {
        collection: "article".into(),
        fields: f(&["id", "title", "status", "owner"]),
        data,
    };

    // create: the preset sets the owner; both protocols answer alike (the
    // outcomes carry no id, so they compare equal across the two creates)
    let c = p
        .run(&alice, &create(json!({"title": "mine", "status": "draft"})))
        .await;
    let (Outcome::Ok { data: r, .. }, Outcome::Ok { data: g, .. }) = (&c.rest, &c.graphql) else {
        panic!("{c:?}")
    };
    assert_eq!(r["owner"], alice_id.as_str());
    assert_eq!(g["owner"], alice_id.as_str());
    assert_eq!(
        (r["title"].clone(), r["status"].clone()),
        (g["title"].clone(), g["status"].clone())
    );
    let mine = g["id"].as_str().unwrap().to_string();
    let mine_rest = r["id"].as_str().unwrap().to_string();
    assert_eq!(env.article_count().await, 2);

    // field allow-list on write; validation; batch all-or-nothing; the
    // outcomes are the same errors in both protocols
    let before = env.article_count().await;
    for (op, want) in [
        (
            create(json!({"title": "forged", "status": "draft", "owner": bob_id})),
            err("field_not_allowed", 403),
        ),
        (
            create(json!({"title": "t", "views": 9})),
            err("field_not_allowed", 403),
        ),
        (
            create(json!({"title": "x", "status": "published"})),
            err("validation_failed", 400),
        ),
        (create(json!({"title": "x"})), err("validation_failed", 400)),
        (
            LogicalOp::CreateMany {
                collection: "article".into(),
                fields: f(&["id"]),
                data: vec![
                    json!({"title": "ok1", "status": "draft"}),
                    json!({"title": "bad", "status": "published"}),
                ],
            },
            err("validation_failed", 400),
        ),
    ] {
        assert_eq!(p.assert_same(&alice, &op).await, want, "{op:?}");
    }
    assert_eq!(env.article_count().await, before, "nothing was stored");
    let b = fails(
        &alice,
        r#"mutation { create_article(data: {title: "x", status: "published"}) { id } }"#,
        json!({}),
        "validation_failed",
    )
    .await;
    assert_eq!(b["errors"][0]["extensions"]["details"]["rows"], 1);
    let b = fails(
        &alice,
        r#"mutation { create_article(data: {title: "f", status: "draft", owner: "00000000-0000-4000-8000-000000000001"}) { id } }"#,
        json!({}),
        "field_not_allowed",
    )
    .await;
    assert_eq!(b["errors"][0]["extensions"]["details"]["field"], "owner");

    // rows of other people do not exist for Alice
    let bobs = env
        .article(json!({"title": "bobs", "status": "draft", "owner": bob_id}))
        .await;
    let bobs_review = env
        .article(json!({"title": "bobs review", "status": "review", "owner": bob_id}))
        .await;
    let d = ok(
        &alice,
        "{ article_list { items { title } total_count } }",
        json!({}),
    )
    .await;
    assert_eq!(titles(&d["article_list"]["items"]), ["mine", "mine"]);
    assert_eq!(d["article_list"]["total_count"], 2);
    for op in [
        list_op("article", &["title"], None),
        list_op("article", &["title"], Some(json!({"owner": bob_id}))),
        list_op(
            "article",
            &["title"],
            Some(json!({"_or": [{"owner": bob_id}, {"title": "mine"}]})),
        ),
        LogicalOp::Get {
            collection: "article".into(),
            id: bobs.clone(),
            fields: f(&["title"]),
        },
    ] {
        p.assert_same(&alice, &op).await;
    }
    let Outcome::Ok { data, total_count } = p
        .assert_same(
            &alice,
            &list_op("article", &["title"], Some(json!({"owner": bob_id}))),
        )
        .await
    else {
        panic!()
    };
    assert_eq!(
        (data, total_count),
        (json!([]), Some(0)),
        "a client filter cannot widen the scope"
    );

    // update: own rows, writable fields, validation of the result
    let upd = |id: &str, data: Value| LogicalOp::Update {
        collection: "article".into(),
        id: id.into(),
        fields: f(&["title", "status"]),
        data,
    };
    assert!(matches!(
        p.assert_same(&alice, &upd(&mine, json!({"title": "mine v2"})))
            .await,
        Outcome::Ok { .. }
    ));
    for (op, want) in [
        (
            upd(&bobs, json!({"title": "stolen"})),
            err("not_found", 404),
        ),
        (
            upd(&mine, json!({"owner": alice_id})),
            err("field_not_allowed", 403),
        ),
        (
            upd(&mine, json!({"views": 1})),
            err("field_not_allowed", 403),
        ),
        (
            upd(&mine, json!({"status": "published"})),
            err("validation_failed", 400),
        ),
        (upd(&mine, json!({})), err("invalid_operation", 400)),
    ] {
        assert_eq!(p.assert_same(&alice, &op).await, want, "{op:?}");
    }
    let (_, row) = env.admin.get(&format!("/items/article/{bobs}")).await;
    assert_eq!(row["data"]["title"], "bobs");

    // bulk update: foreign rows are skipped; empty filters are refused; validation is all or nothing
    let upd_many = |target: BulkTarget, data: Value| LogicalOp::UpdateMany {
        collection: "article".into(),
        fields: f(&["title", "body"]),
        target,
        data,
    };
    let Outcome::Ok { data, .. } = p
        .assert_same(
            &alice,
            &upd_many(
                BulkTarget::Keys(vec![mine.clone(), bobs.clone()]),
                json!({"body": "edited"}),
            ),
        )
        .await
    else {
        panic!()
    };
    assert_eq!(data.as_array().unwrap().len(), 1);
    for (op, want) in [
        (
            upd_many(BulkTarget::Filter(json!({})), json!({"body": "all"})),
            err("invalid_operation", 400),
        ),
        (
            upd_many(
                BulkTarget::Filter(json!({"status": "draft"})),
                json!({"status": "published"}),
            ),
            err("validation_failed", 400),
        ),
    ] {
        assert_eq!(p.assert_same(&alice, &op).await, want, "{op:?}");
    }
    let (_, row) = env.admin.get(&format!("/items/article/{bobs}")).await;
    assert_eq!(row["data"]["body"], Value::Null, "Bob's draft is untouched");

    // delete: only own drafts. Compare REST on one row with GraphQL on an equivalent one.
    let d1 = add(
        &env,
        "article",
        json!({"title": "d", "status": "draft", "owner": alice_id}),
    )
    .await;
    let d2 = add(
        &env,
        "article",
        json!({"title": "d", "status": "draft", "owner": alice_id}),
    )
    .await;
    let r1 = add(
        &env,
        "article",
        json!({"title": "r", "status": "review", "owner": alice_id}),
    )
    .await;
    let r2 = add(
        &env,
        "article",
        json!({"title": "r", "status": "review", "owner": alice_id}),
    )
    .await;
    let del = |id: &str| LogicalOp::Delete {
        collection: "article".into(),
        id: id.into(),
    };
    let c = p.run_pair(&alice, &del(&d1), &del(&d2)).await;
    assert_eq!(c.rest, c.graphql);
    assert!(matches!(c.rest, Outcome::Ok { .. }), "{c:?}");
    let c = p.run_pair(&alice, &del(&r1), &del(&r2)).await;
    assert_eq!(
        (c.rest.clone(), c.graphql.clone()),
        (err("not_found", 404), err("not_found", 404))
    );
    let c = p.run(&alice, &del(&bobs)).await;
    assert_eq!(
        (c.rest, c.graphql),
        (err("not_found", 404), err("not_found", 404))
    );
    let dm = |t: BulkTarget| LogicalOp::DeleteMany {
        collection: "article".into(),
        target: t,
    };
    assert_eq!(
        p.assert_same(&alice, &dm(BulkTarget::Filter(json!({}))))
            .await,
        err("invalid_operation", 400)
    );
    // only drafts are deletable: ok2-like review rows survive a filter that names them all
    let n = ok(
        &alice,
        "mutation { delete_article_many(filter: {views: {_gte: 0}}) }",
        json!({}),
    )
    .await;
    assert_eq!(
        n["delete_article_many"], 2,
        "alice's two remaining drafts ('mine' twice); the review rows stay"
    );
    let left = ok(&alice, "{ article_list { items { status } } }", json!({})).await;
    assert!(
        left["article_list"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["status"] == "review")
    );
    // Bob's rows survived everything Alice did
    let d = ok(
        &bob,
        "{ article_list(sort: [{field: title}]) { items { title } } }",
        json!({}),
    )
    .await;
    assert_eq!(titles(&d["article_list"]["items"]), ["bobs", "bobs review"]);
    let _ = (bobs_review, mine_rest);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn post_write_scope_check_rolls_back() {
    let env = Env::new().await;
    env.article_collection().await;
    let role = env.role("scoped").await;
    env.permissions(
        &role,
        json!([
            {"collection": "article", "action": "read"},
            {"collection": "article", "action": "create", "filter": {"owner": "$CURRENT_USER"}},
            {"collection": "article", "action": "update", "filter": {"owner": "$CURRENT_USER"}},
        ]),
    )
    .await;
    let (me, c) = env.user("scoped", Some(&role)).await;
    let (other, _) = env.user("other", Some(&role)).await;
    let p = parity(&env);
    let f = vec!["id".to_string(), "owner".to_string()];

    let d = ok(
        &c,
        "mutation($o: UUID) { create_article(data: {title: \"own\", owner: $o}) { id owner } }",
        json!({"o": me}),
    )
    .await;
    let own1 = d["create_article"]["id"].as_str().unwrap().to_string();
    assert_eq!(env.article_count().await, 1);

    // creating outside the scope: forbidden, nothing left behind, the same as REST
    for data in [
        vec![json!({"title": "x", "owner": other})],
        vec![json!({"title": "x"})],
        vec![
            json!({"title": "a", "owner": me}),
            json!({"title": "b", "owner": other}),
        ],
    ] {
        let op = LogicalOp::CreateMany {
            collection: "article".into(),
            fields: f.clone(),
            data,
        };
        assert_eq!(
            p.assert_same(&c, &op).await,
            err("forbidden", 403),
            "{op:?}"
        );
        assert_eq!(env.article_count().await, 1, "rolled back");
    }
    // moving a row out of scope is refused and leaves it unchanged
    let upd = |data: Value| LogicalOp::Update {
        collection: "article".into(),
        id: own1.clone(),
        fields: f.clone(),
        data,
    };
    for data in [
        json!({"owner": other, "title": "moved"}),
        json!({"owner": null}),
    ] {
        assert_eq!(p.assert_same(&c, &upd(data)).await, err("forbidden", 403));
    }
    let (_, row) = env.admin.get(&format!("/items/article/{own1}")).await;
    assert_eq!(
        (row["data"]["owner"].as_str(), row["data"]["title"].as_str()),
        (Some(me.as_str()), Some("own"))
    );
    // bulk: if any row would leave the scope nothing changes
    let own2 = ok(
        &c,
        "mutation($o: UUID) { create_article(data: {title: \"own2\", owner: $o}) { id } }",
        json!({"o": me}),
    )
    .await["create_article"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let op = LogicalOp::UpdateMany {
        collection: "article".into(),
        fields: f.clone(),
        target: BulkTarget::Keys(vec![own1.clone(), own2.clone()]),
        data: json!({"owner": other}),
    };
    assert_eq!(p.assert_same(&c, &op).await, err("forbidden", 403));
    for id in [&own1, &own2] {
        let (_, row) = env.admin.get(&format!("/items/article/{id}")).await;
        assert_eq!(row["data"]["owner"], me.as_str());
    }
    // a change that stays in scope is fine
    let op = LogicalOp::UpdateMany {
        collection: "article".into(),
        fields: vec!["status".into()],
        target: BulkTarget::Keys(vec![own1, own2]),
        data: json!({"status": "x"}),
    };
    assert!(matches!(p.assert_same(&c, &op).await, Outcome::Ok { .. }));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_role_that_can_write_but_not_read_gets_the_system_columns_back() {
    let env = Env::new().await;
    env.article_collection().await;
    let role = env.role("dropbox").await;
    env.permissions(
        &role,
        json!([{"collection": "article", "action": "create"}]),
    )
    .await;
    let (_, c) = env.user("dropper", Some(&role)).await;

    // REST: the item comes back with system columns only
    let (s, b) = c
        .post("/items/article", json!({"title": "secret plans"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let mut keys: Vec<_> = b["data"].as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["created_at", "id", "updated_at"]);

    // GraphQL: the same, and a requested field it may not read is an error on
    // that field only: the write is not reported as failed
    let (s, b) = gql(
        &c,
        r#"mutation { create_article(data: {title: "more plans"}) { id title } }"#,
        json!({}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(b["data"]["create_article"]["id"].is_string(), "{b}");
    assert_eq!(b["data"]["create_article"]["title"], Value::Null);
    assert_eq!(code(&b), "field_not_allowed", "{b}");
    assert_eq!(b["errors"][0]["path"], json!(["create_article", "title"]));
    assert_eq!(env.article_count().await, 2, "both rows exist");
    let d = ok(
        &c,
        r#"mutation { create_article(data: {title: "x"}) { id created_at } }"#,
        json!({}),
    )
    .await;
    assert!(d["create_article"]["created_at"].is_string());
    // reading is still forbidden
    fails(
        &c,
        "{ article_list { items { id } } }",
        json!({}),
        "forbidden",
    )
    .await;
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn relations_obey_the_target_permissions() {
    let env = blog().await;
    let ann = add(&env, "author", json!({"name": "Ann"})).await;
    let hidden = add(&env, "author", json!({"name": "Hidden"})).await;
    add(&env, "post", json!({"title": "p1", "author_id": ann})).await;
    add(&env, "post", json!({"title": "p2", "author_id": hidden})).await;
    let role = env.role("reader").await;
    env.permissions(
        &role,
        json!([
            {"collection": "post", "action": "read"},
            {"collection": "author", "action": "read", "fields": ["name"],
             "filter": {"name": {"_neq": "Hidden"}}},
        ]),
    )
    .await;
    let (_, c) = env.user("reader", Some(&role)).await;

    // a related row the caller may not see is null, like a missing one
    let d = ok(
        &c,
        "{ post_list(sort: [{field: title}]) { items { title author { name } } } }",
        json!({}),
    )
    .await;
    let items = d["post_list"]["items"].as_array().unwrap();
    assert_eq!(items[0]["author"]["name"], "Ann");
    assert_eq!(items[1]["author"], Value::Null);
    // a target collection the role may not read: that field fails, the rest of the result stays
    let role2 = env.role("no_authors").await;
    env.permissions(&role2, json!([{"collection": "post", "action": "read"}]))
        .await;
    let (_, c2) = env.user("noauthors", Some(&role2)).await;
    let (s, b) = gql(
        &c2,
        "{ post_list(sort: [{field: title}]) { items { title author { name } } } }",
        json!({}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(code(&b), "forbidden", "{b}");
    assert_eq!(
        b["errors"][0]["path"],
        json!(["post_list", "items", 0, "author"])
    );
    assert_eq!(
        b["data"]["post_list"]["items"][0]["title"], "p1",
        "partial data"
    );
    assert_eq!(b["data"]["post_list"]["items"][0]["author"], Value::Null);
    // a role that cannot read the foreign key cannot follow the relation
    let role3 = env.role("title_only").await;
    env.permissions(
        &role3,
        json!([
            {"collection": "post", "action": "read", "fields": ["title"]},
            {"collection": "author", "action": "read"},
        ]),
    )
    .await;
    let (_, c3) = env.user("titleonly", Some(&role3)).await;
    let b = fails(
        &c3,
        "{ post_list { items { title author { name } } } }",
        json!({}),
        "field_not_allowed",
    )
    .await;
    assert_eq!(
        b["errors"][0]["extensions"]["details"]["field"],
        "author_id"
    );
    // ... and the reverse direction needs the child's foreign key readable
    let b = fails(
        &c3,
        "{ author_list { items { post_by_author_id { items { title } } } } }",
        json!({}),
        "field_not_allowed",
    )
    .await;
    assert_eq!(b["errors"][0]["path"][0], "author_list");
    env.cleanup().await;
}

// -------------------------------------------------------------- authentication

#[tokio::test(flavor = "multi_thread")]
async fn authentication_is_the_same_as_rest() {
    let env = seeded().await;
    let q = "{ article_list { total_count } }";

    // anonymous without a Public permission: a GraphQL error carrying the REST code
    let b = fails(&env.anon, q, json!({}), "unauthenticated").await;
    assert_eq!(b["errors"][0]["extensions"]["status"], 401);
    assert!(b["data"].is_null() || b["data"]["article_list"].is_null());

    // a bad credential is a 401, never anonymous (also when the Public role may read)
    env.permissions(
        "public",
        json!([{"collection": "article", "action": "read"}]),
    )
    .await;
    assert_eq!(
        ok(&env.anon, q, json!({})).await["article_list"]["total_count"],
        5
    );
    for token in ["not-a-token", "ochna_pat_does_not_exist", "ey.ey.ey"] {
        let c = env.anon.with_token(token);
        let (s, b) = gql(&c, q, json!({})).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{token}: {b}");
        assert_eq!(code(&b), "token_invalid", "{token}: {b}");
        assert!(b["errors"][0]["message"].is_string());
        // the same credential on REST
        let (s, rb) = c.get("/items/article").await;
        assert_eq!(
            (s, rb["error"]["code"].as_str()),
            (StatusCode::UNAUTHORIZED, Some("token_invalid"))
        );
    }
    // an Authorization header that is not a bearer credential
    let r = env
        .anon
        .request(
            Method::POST,
            "/graphql",
            &[
                ("content-type", "application/json"),
                ("authorization", "Basic abc"),
            ],
            axum::body::Body::from(json!({"query": q}).to_string()),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(code(&r.json()), "token_invalid");
    // the credential is checked before the body is looked at
    let r = env
        .anon
        .with_token("bad")
        .request(
            Method::POST,
            "/graphql",
            &[("content-type", "application/json")],
            axum::body::Body::from("not json"),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // a JWT and an API token both work and carry the user's role
    let role = env.role("limited").await;
    env.permissions(
        &role,
        json!([{"collection": "article", "action": "read", "filter": {"status": "draft"}}]),
    )
    .await;
    let (user_id, jwt_client) = env.user("jwt", Some(&role)).await;
    assert_eq!(
        ok(&jwt_client, q, json!({})).await["article_list"]["total_count"],
        2
    );
    let (s, b) = env
        .admin
        .post("/tokens", json!({"name": "gql", "user_id": user_id}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let pat = env.anon.with_token(b["data"]["token"].as_str().unwrap());
    assert_eq!(
        ok(&pat, q, json!({})).await["article_list"]["total_count"],
        2
    );
    // the token's role is looked up on every request: a role change applies at once
    env.permissions(&role, json!([])).await;
    wait_until(Duration::from_secs(5), || async {
        gql(&pat, q, json!({})).await.1["errors"][0]["extensions"]["code"] == "forbidden"
    })
    .await
    .expect("the permission change reaches GraphQL");
    // an administrator is unrestricted
    assert_eq!(
        ok(&env.admin, q, json!({})).await["article_list"]["total_count"],
        5
    );
    env.cleanup().await;
}

// -------------------------------------------------------------------- errors

#[tokio::test(flavor = "multi_thread")]
async fn malformed_requests_and_engine_errors_have_codes() {
    let env = seeded().await;
    let a = &env.admin;

    // transport level: not JSON, wrong content type, wrong shape, empty
    let post = |ct: Option<&'static str>, body: &'static str| {
        let a = a.clone();
        async move {
            let h: Vec<(&str, &str)> = ct.map(|c| ("content-type", c)).into_iter().collect();
            a.request(Method::POST, "/graphql", &h, axum::body::Body::from(body))
                .await
        }
    };
    for (ct, body) in [
        (Some("application/json"), "not json"),
        (Some("application/json"), r#"{"variables": {}}"#),
        (Some("application/json"), "[1]"),
        (Some("text/plain"), r#"{"query": "{ _schema_version }"}"#),
        (None, r#"{"query": "{ _schema_version }"}"#),
    ] {
        let r = post(ct, body).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{ct:?} {body}");
        assert_eq!(code(&r.json()), "invalid_request", "{ct:?} {body}");
    }
    // a charset parameter is fine
    let r = post(
        Some("application/json; charset=utf-8"),
        r#"{"query": "{ _schema_version }"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    // a body over the limit is refused like on REST
    let big =
        serde_json::to_string(&json!({"query": format!("{{ {} }}", "a".repeat(3 << 20))})).unwrap();
    let r = a
        .request(
            Method::POST,
            "/graphql",
            &[("content-type", "application/json")],
            axum::body::Body::from(big),
        )
        .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);

    // engine errors (syntax, unknown fields, wrong types, missing variables) are
    // client errors with a code, status 200 as GraphQL does it, and a location
    for (q, vars) in [
        ("{ article_list { items { nope } } }", json!({})),
        ("{ nope }", json!({})),
        ("{ article_list(limit: \"x\") { total_count } }", json!({})),
        (
            "query($x: Int!) { article_list(limit: $x) { total_count } }",
            json!({}),
        ),
        ("{ article_list { items { id } ", json!({})),
        (
            "mutation { create_article(data: {title: 5}) { id } }",
            json!({}),
        ),
        ("{ article(id: 5) { id } }", json!({})),
        (
            "{ article_list(sort: [{field: nope}]) { total_count } }",
            json!({}),
        ),
    ] {
        let (s, b) = gql(a, q, vars).await;
        assert_eq!(s, StatusCode::OK, "{q}: {b}");
        assert_eq!(code(&b), "invalid_request", "{q}: {b}");
        assert_eq!(b["errors"][0]["extensions"]["status"], 400, "{q}: {b}");
        assert!(b["data"].is_null(), "{q}: {b}");
    }
    // two operations in one document need an operationName
    let (_, b) = a
        .post(
            "/graphql",
            json!({"query": "query A { _schema_version } query B { _schema_version }", "operationName": "B"}),
        )
        .await;
    assert!(b["data"]["_schema_version"].is_i64(), "{b}");
    let (_, b) = a
        .post(
            "/graphql",
            json!({"query": "query A { _schema_version } query B { _schema_version }"}),
        )
        .await;
    assert_eq!(code(&b), "invalid_request");

    // every error of a response carries a code, also when several fields fail
    let (_, b) = gql(
        a,
        r#"{ x: article_list(limit: 5000) { total_count } y: article(id: "zz") { id } z: _schema_version }"#,
        json!({}),
    )
    .await;
    let errors = b["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 2, "{b}");
    assert!(
        errors
            .iter()
            .all(|e| e["extensions"]["code"].is_string() && e["path"].is_array())
    );
    assert!(
        b["data"]["z"].is_i64() && b["data"]["x"].is_null(),
        "partial data: {b}"
    );

    // internal details never reach the client
    let (_, b) = gql(a, "{ article_list { total_count } }", json!({})).await;
    assert!(b.get("errors").is_none());
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn error_codes_match_rest_for_the_same_failures() {
    let env = seeded().await;
    let p = parity(&env);
    let a = &env.admin;
    let some = env.article(json!({"title": "x"})).await;
    let update = |data: Value| LogicalOp::Update {
        collection: "article".into(),
        id: some.clone(),
        fields: vec!["id".into()],
        data,
    };
    let limit_op = LogicalOp::List(ListOp {
        collection: "article".into(),
        fields: vec!["id".into()],
        limit: Some(1001),
        ..ListOp::default()
    });
    let missing = LogicalOp::Create {
        collection: "article".into(),
        fields: vec!["id".into()],
        data: json!({"views": 3}),
    };
    let empty_branch = LogicalOp::DeleteMany {
        collection: "article".into(),
        target: BulkTarget::Filter(json!({"_or": [{}]})),
    };
    let no_keys = LogicalOp::UpdateMany {
        collection: "article".into(),
        fields: vec!["id".into()],
        target: BulkTarget::Keys(vec![]),
        data: json!({"views": 1}),
    };
    for (op, want) in [
        (limit_op, err("limit_exceeded", 400)),
        (update(json!({"slug": "alpha"})), err("conflict", 409)),
        (
            update(json!({"owner": "not-a-uuid"})),
            err("invalid_value", 400),
        ),
        (missing, err("missing_field", 422)),
        (empty_branch, err("invalid_operation", 400)),
        (
            no_keys,
            Outcome::Ok {
                data: json!([]),
                total_count: None,
            },
        ),
        (
            list_op(
                "article",
                &["title"],
                Some(json!({"owner": {"_eq": "not-a-uuid"}})),
            ),
            err("invalid_value", 400),
        ),
        (
            list_op(
                "article",
                &["title"],
                Some(json!({"created_at": {"_gt": "yesterday"}})),
            ),
            err("invalid_value", 400),
        ),
    ] {
        let c = p.run(a, &op).await;
        assert_eq!(c.rest, want, "REST {op:?}");
        assert_eq!(c.graphql, want, "GraphQL {op:?}");
    }

    // The generated types check what GraphQL can see (operator names, field
    // names, scalar kinds) before the shared validation runs, so these fail
    // earlier with `invalid_request` instead of REST's more specific code.
    for (op, rest, graphql) in [
        (
            list_op("article", &["title"], Some(json!({"title": {"_wat": 1}}))),
            err("invalid_operator", 400),
            err("invalid_request", 400),
        ),
        (
            list_op("article", &["title"], Some(json!({"nope": 1}))),
            err("unknown_field", 422),
            err("invalid_request", 400),
        ),
        (
            list_op(
                "article",
                &["title"],
                Some(json!({"views": {"_in": ["a"]}})),
            ),
            err("invalid_value", 400),
            err("invalid_request", 400),
        ),
        (
            list_op("article", &["nope"], None),
            err("unknown_field", 422),
            err("invalid_request", 400),
        ),
        (
            update(json!({"views": "many"})),
            err("invalid_value", 400),
            err("invalid_request", 400),
        ),
    ] {
        let c = p.run(a, &op).await;
        assert_eq!((c.rest, c.graphql), (rest, graphql), "{op:?}");
    }
    env.cleanup().await;
}

// ------------------------------------------------------------ introspection

const FULL_INTROSPECTION: &str = r#"
query IntrospectionQuery {
  __schema {
    queryType { name } mutationType { name } subscriptionType { name }
    types { ...FullType }
    directives { name description locations args { ...InputValue } }
  }
}
fragment FullType on __Type {
  kind name description
  fields(includeDeprecated: true) { name description args { ...InputValue } type { ...TypeRef } isDeprecated deprecationReason }
  inputFields { ...InputValue }
  interfaces { ...TypeRef }
  enumValues(includeDeprecated: true) { name description isDeprecated deprecationReason }
  possibleTypes { ...TypeRef }
}
fragment InputValue on __InputValue { name description type { ...TypeRef } defaultValue }
fragment TypeRef on __Type {
  kind name
  ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name ofType { kind name } } } } } } }
}"#;

fn type_names(d: &Value) -> Vec<String> {
    d["__schema"]["types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn introspection_is_on_for_callers_with_app_access() {
    let env = seeded().await;
    // the stock tooling query, which is deeper than the depth limit, works for an administrator
    let d = ok(&env.admin, FULL_INTROSPECTION, json!({})).await;
    let names = type_names(&d);
    for want in [
        "Query",
        "Mutation",
        "Article",
        "ArticlePage",
        "ArticleFilter",
        "ArticleSort",
        "ArticleSortField",
        "ArticleCreateInput",
        "ArticleUpdateInput",
        "StringFilter",
        "UUID",
        "DateTime",
        "SortDirection",
    ] {
        assert!(names.contains(&want.to_string()), "{want} in {names:?}");
    }
    assert_eq!(d["__schema"]["queryType"]["name"], "Query");
    let article = d["__schema"]["types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "Article")
        .unwrap();
    let fields: Vec<&str> = article["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    for f in [
        "id",
        "created_at",
        "updated_at",
        "title",
        "body",
        "views",
        "owner",
        "status",
        "secret",
        "slug",
    ] {
        assert!(fields.contains(&f), "{f} in {fields:?}");
    }
    // `__type` and `__typename` too
    let d = ok(
        &env.admin,
        r#"{ __type(name: "ArticleFilter") { inputFields { name } } }"#,
        json!({}),
    )
    .await;
    let inputs: Vec<&str> = d["__type"]["inputFields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    for f in ["_and", "_or", "_not", "title", "views", "id"] {
        assert!(inputs.contains(&f), "{f} in {inputs:?}");
    }
    let d = ok(&env.anon, "{ __typename }", json!({})).await;
    assert_eq!(d["__typename"], "Query", "__typename is not introspection");

    // anonymous callers and roles without app access do not learn the data model (REST's /schema is closed to them too)
    let b = fails(
        &env.anon,
        "{ __schema { types { name } } }",
        json!({}),
        "unauthenticated",
    )
    .await;
    assert_eq!(b["errors"][0]["extensions"]["status"], 401);
    let role = env.role("plain").await;
    let (_, plain) = env.user("plain", Some(&role)).await;
    fails(
        &plain,
        r#"{ __type(name: "Article") { name } }"#,
        json!({}),
        "forbidden",
    )
    .await;
    let (s, _) = plain.get("/schema").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // a role with app access may
    let (s, b) = env
        .admin
        .post("/roles", json!({"name": "appy", "app_access": true}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let (_, appy) = env
        .user("appy", Some(b["data"]["id"].as_str().unwrap()))
        .await;
    ok(&appy, "{ __schema { queryType { name } } }", json!({})).await;
    // introspection inside a fragment or an alias is still introspection
    fails(
        &env.anon,
        "{ ...F } fragment F on Query { s: __schema { queryType { name } } }",
        json!({}),
        "unauthenticated",
    )
    .await;
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn introspection_can_be_opened_to_everyone_or_closed() {
    for (mode, anon_ok, admin_ok) in [
        (Introspection::On, true, true),
        (Introspection::Off, false, false),
        (Introspection::AppAccess, false, true),
    ] {
        let mut opts = test_options();
        opts.graphql.introspection = mode;
        let env = Env::with_options(opts).await;
        env.article_collection().await;
        let q = "{ __schema { queryType { name } } }";
        let (_, b) = gql(&env.anon, q, json!({})).await;
        assert_eq!(
            b.get("errors").is_none(),
            anon_ok,
            "{mode:?} anonymous: {b}"
        );
        let (_, b) = gql(&env.admin, q, json!({})).await;
        assert_eq!(b.get("errors").is_none(), admin_ok, "{mode:?} admin: {b}");
        if !admin_ok {
            assert_eq!(code(&b), "forbidden");
        }
        env.cleanup().await;
    }
}

// ------------------------------------------------------------ schema changes

#[tokio::test(flavor = "multi_thread")]
async fn a_schema_change_is_visible_without_a_restart() {
    let env = Env::new().await;
    let a = &env.admin;
    let version = |c: Client| async move {
        ok(&c, "{ _schema_version }", json!({})).await["_schema_version"]
            .as_i64()
            .unwrap()
    };
    // an empty database: only the version field exists, and there is no Mutation type
    let v0 = version(a.clone()).await;
    let d = ok(a, "{ __schema { mutationType { name } } }", json!({})).await;
    assert_eq!(d["__schema"]["mutationType"], Value::Null);
    fails(
        a,
        "{ article_list { total_count } }",
        json!({}),
        "invalid_request",
    )
    .await;

    // a new collection
    env.article_collection().await;
    let v1 = version(a.clone()).await;
    assert!(v1 > v0);
    ok(a, "{ article_list { total_count } }", json!({})).await;
    ok(
        a,
        r#"mutation { create_article(data: {title: "x"}) { id } }"#,
        json!({}),
    )
    .await;

    // a new field is selectable, filterable, sortable and writable at once
    fails(
        a,
        "{ article_list { items { rating } } }",
        json!({}),
        "invalid_request",
    )
    .await;
    let (s, b) = a
        .post(
            "/schema/collections/article/fields",
            json!({"name": "rating", "type": "decimal"}),
        )
        .await;
    assert!(s.is_success(), "{b}");
    let d = ok(
        a,
        r#"mutation { create_article(data: {title: "y", rating: "4.5"}) { rating } }"#,
        json!({}),
    )
    .await;
    assert_eq!(d["create_article"]["rating"], "4.5");
    let d = ok(
        a,
        r#"{ article_list(filter: {rating: {_gt: "4"}}, sort: [{field: rating, direction: DESC}]) { items { title rating } total_count } }"#,
        json!({}),
    )
    .await;
    assert_eq!(d["article_list"]["total_count"], 1);
    assert!(version(a.clone()).await > v1);

    // a renamed field: the old name goes, the new one works
    let (s, b) = a
        .patch(
            "/schema/collections/article/fields/rating",
            json!({"name": "stars"}),
        )
        .await;
    assert!(s.is_success(), "{b}");
    fails(
        a,
        "{ article_list { items { rating } } }",
        json!({}),
        "invalid_request",
    )
    .await;
    let d = ok(
        a,
        "{ article_list(sort: [{field: stars}]) { items { stars } } }",
        json!({}),
    )
    .await;
    assert_eq!(d["article_list"]["items"].as_array().unwrap().len(), 2);

    // a dropped collection
    let (s, b) = a.delete("/schema/collections/article?confirm=true").await;
    assert!(s.is_success(), "{b}");
    fails(
        a,
        "{ article_list { total_count } }",
        json!({}),
        "invalid_request",
    )
    .await;
    // the SDL, via introspection, changed with it
    let d = ok(a, r#"{ __type(name: "Article") { name } }"#, json!({})).await;
    assert_eq!(d["__type"], Value::Null);
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn another_node_serves_the_new_schema_after_it_syncs() {
    let db = TestDb::create().await;
    let n1 = db.node("n1").await;
    let n2 = db.node("n2").await;
    let c1 = Client::admin(&n1).await;
    let c2 = Client::login(&n2, ADMIN_EMAIL, ADMIN_PASSWORD).await;
    // n2 has already built its GraphQL schema for the empty database
    fails(
        &c2,
        "{ widget_list { total_count } }",
        json!({}),
        "invalid_request",
    )
    .await;
    let (s, b) = c1
        .post(
            "/schema/collections",
            json!({"name": "widget", "fields": [{"name": "label", "type": "string"}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let took = wait_until(Duration::from_secs(5), || async {
        gql(&c2, "{ widget_list { total_count } }", json!({}))
            .await
            .1
            .get("errors")
            .is_none()
    })
    .await
    .expect("the other node serves the new collection over GraphQL");
    assert!(took < Duration::from_secs(5));
    // data written on one node is read on the other
    ok(
        &c1,
        r#"mutation { create_widget(data: {label: "w"}) { id } }"#,
        json!({}),
    )
    .await;
    let d = ok(&c2, "{ widget_list { items { label } } }", json!({})).await;
    assert_eq!(d["widget_list"]["items"][0]["label"], "w");
    drop((n1, n2));
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn awkward_snapshots_still_produce_a_valid_schema() {
    let env = Env::new().await;
    let a = &env.admin;
    // a collection with no fields of its own, names that collide with the
    // built-in ones, and names that differ only in underscores
    for name in [
        "empty",
        "string",
        "query",
        "a_b",
        "a__b",
        "sort_direction",
        "x",
        "x_list",
        "create_x",
    ] {
        let fields = if name == "empty" {
            json!([])
        } else {
            json!([{"name": "v", "type": "string"}])
        };
        env.collection(name, fields).await;
    }
    // the schema builds (a request needs it), and every collection is reachable
    let d = ok(a, "{ __schema { types { name } } }", json!({})).await;
    let names = type_names(&d);
    let mut sorted = names.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        names.len(),
        "type names are unique: {names:?}"
    );
    for c in ["empty", "string", "a_b", "a__b", "x"] {
        let d = ok(a, &format!("{{ {c}_list {{ total_count }} }}"), json!({})).await;
        assert_eq!(d[format!("{c}_list")]["total_count"], 0, "{c}");
    }
    // a collection without fields can still have items created
    let d = ok(a, "mutation { create_empty { id } }", json!({})).await;
    assert!(d["create_empty"]["id"].is_string());
    let d = ok(a, "{ empty_list { total_count } }", json!({})).await;
    assert_eq!(d["empty_list"]["total_count"], 1);
    // a collection called like the root field of another one gets a distinct root name
    let d = ok(
        a,
        r#"{ x_list_(id: "00000000-0000-4000-8000-000000000000") { id } }"#,
        json!({}),
    )
    .await;
    assert_eq!(d["x_list_"], Value::Null);
    env.cleanup().await;
}

// ------------------------------------------------------------------- limits

#[tokio::test(flavor = "multi_thread")]
async fn depth_and_complexity_limits() {
    let mut opts = test_options();
    opts.graphql = GraphqlOptions {
        max_depth: 4,
        max_complexity: 300,
        ..GraphqlOptions::default()
    };
    let env = Env::with_options(opts).await;
    env.collection("author", json!([{"name": "name", "type": "string"}]))
        .await;
    env.collection(
        "post",
        json!([{"name": "title", "type": "string"}, {"name": "author_id", "type": "uuid"}]),
    )
    .await;
    let a = &env.admin;

    // within the limits (depth 4: post_list > items > author > name)
    ok(
        a,
        "{ post_list(limit: 10) { items { title author { name } } } }",
        json!({}),
    )
    .await;
    // one level too deep
    let b = fails(
        a,
        "{ post_list { items { author { post_by_author_id { total_count } } } } }",
        json!({}),
        "query_too_deep",
    )
    .await;
    assert_eq!(b["errors"][0]["extensions"]["details"]["max_depth"], 4);
    assert_eq!(b["errors"][0]["extensions"]["status"], 400);
    // depth is counted through fragments, inline fragments and aliases
    fails(
        a,
        "{ post_list { items { ...F } } } fragment F on Post { author { x: post_by_author_id { total_count } } }",
        json!({}),
        "query_too_deep",
    )
    .await;
    // complexity multiplies by the list limit (default 100): 1 + 100 * (1 + 3) = 401 > 300
    let b = fails(
        a,
        "{ post_list { items { id title author_id } } }",
        json!({}),
        "query_too_complex",
    )
    .await;
    assert_eq!(
        b["errors"][0]["extensions"]["details"]["max_complexity"],
        300
    );
    ok(
        a,
        "{ post_list(limit: 70) { items { id title author_id } } }",
        json!({}),
    )
    .await;
    // the limit may come from a variable
    let q = "query($n: Int) { post_list(limit: $n) { items { id title author_id } } }";
    ok(a, q, json!({"n": 50})).await;
    fails(a, q, json!({"n": 500}), "query_too_complex").await;
    fails(a, q, json!({}), "query_too_complex").await;
    // a fragment bomb costs nothing to evaluate and is refused
    let mut bomb = String::from("{ post_list { items { ...F0 } } }");
    for i in 0..30 {
        bomb.push_str(&format!(
            " fragment F{i} on Post {{ title author {{ ...F{n} ...F{n} }} }}",
            n = i + 1
        ));
    }
    bomb.push_str(" fragment F30 on Post { title }");
    let (s, b) = gql(a, &bomb, json!({})).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        matches!(code(&b), "query_too_deep" | "query_too_complex"),
        "{b}"
    );
    // introspection is not subject to the depth limit
    ok(a, FULL_INTROSPECTION, json!({})).await;
    // the same limits apply to mutations' selections
    fails(
        a,
        r#"mutation { create_post(data: {title: "x"}) { author { post_by_author_id { items { author { name } } } } } }"#,
        json!({}),
        "query_too_deep",
    )
    .await;
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_relation_load_is_capped() {
    let mut opts = test_options();
    opts.graphql.max_relation_rows = 5;
    let env = Env::with_options(opts).await;
    env.collection("author", json!([{"name": "name", "type": "string"}]))
        .await;
    env.collection(
        "post",
        json!([{"name": "title", "type": "string"}, {"name": "author_id", "type": "uuid"}]),
    )
    .await;
    let ann = add(&env, "author", json!({"name": "Ann"})).await;
    let bob = add(&env, "author", json!({"name": "Bob"})).await;
    for i in 0..4 {
        add(
            &env,
            "post",
            json!({"title": format!("a{i}"), "author_id": ann}),
        )
        .await;
    }
    let q = "{ author_list(filter: {name: {_eq: \"Ann\"}}) { items { post_by_author_id { total_count } } } }";
    ok(&env.admin, q, json!({})).await;
    for i in 0..3 {
        add(
            &env,
            "post",
            json!({"title": format!("b{i}"), "author_id": bob}),
        )
        .await;
    }
    // 7 posts of the two authors > 5: the field fails, the rest of the result stays
    let (s, b) = gql(
        &env.admin,
        "{ author_list(sort: [{field: name}]) { items { name post_by_author_id(limit: 1) { items { title } } } } }",
        json!({}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(code(&b), "limit_exceeded", "{b}");
    assert_eq!(
        b["errors"][0]["extensions"]["details"]["max_relation_rows"],
        5
    );
    assert_eq!(b["data"]["author_list"]["items"][0]["name"], "Ann", "{b}");
    assert_eq!(
        b["data"]["author_list"]["items"][0]["post_by_author_id"],
        Value::Null
    );
    // the way out: ask the collection directly, with paging
    let d = ok(
        &env.admin,
        &format!(r#"{{ post_list(filter: {{author_id: {{_eq: "{ann}"}}}}, limit: 2) {{ items {{ title }} total_count }} }}"#),
        json!({}),
    )
    .await;
    assert_eq!(d["post_list"]["total_count"], 4);
    env.cleanup().await;
}

// ---------------------------------------------------------------- playground

#[tokio::test(flavor = "multi_thread")]
async fn the_playground_is_off_unless_enabled() {
    let env = Env::new().await;
    let (s, b) = env.anon.get("/graphql").await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{b}");
    assert_eq!(b["error"]["code"], "not_found");
    // other methods on the route are plain 405s
    let (s, b) = env.anon.put("/graphql", json!({})).await;
    assert_eq!(s, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(b["error"]["code"], "method_not_allowed");
    env.cleanup().await;

    let mut opts = test_options();
    opts.graphql.playground = true;
    let env = Env::with_options(opts).await;
    let r = env
        .anon
        .request(Method::GET, "/graphql", &[], axum::body::Body::empty())
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    let page = String::from_utf8(r.body).unwrap();
    assert!(page.contains("GraphiQL"));
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn graphql_options_come_from_the_environment() {
    let get = |pairs: Vec<(&'static str, &'static str)>| {
        ochna_server::ServerOptions::from_lookup(move |k| {
            if k == "OCHNA_JWT_SECRET" {
                return Some(JWT_SECRET.to_string());
            }
            pairs
                .iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.to_string())
        })
    };
    let o = get(vec![]).unwrap().graphql;
    assert_eq!(o, GraphqlOptions::default());
    assert!(!o.playground);
    let o = get(vec![
        ("OCHNA_GRAPHQL_PLAYGROUND", "true"),
        ("OCHNA_GRAPHQL_MAX_DEPTH", "4"),
        ("OCHNA_GRAPHQL_INTROSPECTION", "on"),
    ])
    .unwrap()
    .graphql;
    assert!(o.playground && o.max_depth == 4 && o.introspection == Introspection::On);
    let e = get(vec![("OCHNA_GRAPHQL_MAX_DEPTH", "-1")]).unwrap_err();
    assert!(e.to_string().contains("OCHNA_GRAPHQL_MAX_DEPTH"), "{e}");
}

// ------------------------------------------------- content workflow (ADR-013)

/// A `post` collection with the workflow, an editor (may publish) and a
/// writer (may not).
async fn workflow_env() -> (Env, Client, Client, String) {
    let env = Env::new().await;
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": "post", "workflow": "draft_publish",
                   "fields": [{"name": "title", "type": "string", "nullable": false}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let perms = |actions: &[&str]| {
        Value::Array(
            actions
                .iter()
                .map(|a| json!({"collection": "post", "action": a}))
                .collect(),
        )
    };
    env.permissions("public", perms(&["read"])).await;
    let writer_role = env.role("writer").await;
    env.permissions(&writer_role, perms(&["read", "create", "update"]))
        .await;
    let editor_role = env.role("editor").await;
    env.permissions(
        &editor_role,
        perms(&["read", "create", "update", "publish"]),
    )
    .await;
    let (_, writer) = env.user("writer", Some(&writer_role)).await;
    let (_, editor) = env.user("editor", Some(&editor_role)).await;
    let (s, b) = env
        .admin
        .post("/items/post", json!({"title": "first"}))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    let id = b["data"]["id"].as_str().unwrap().to_string();
    (env, writer, editor, id)
}

#[tokio::test(flavor = "multi_thread")]
async fn graphql_workflow_mutations_follow_the_publish_permission_and_default_visibility() {
    let (env, writer, editor, id) = workflow_env().await;
    let publish = "mutation($id: UUID!) { publish_post(id: $id) { id status published_at } }";

    // the writer may edit but not publish; the public sees no draft
    fails(&writer, publish, json!({"id": id}), "forbidden").await;
    let d = ok(
        &env.anon,
        "{ post_list { items { title } total_count } }",
        json!({}),
    )
    .await;
    assert_eq!(d["post_list"]["total_count"], 0);
    let d = ok(
        &writer,
        "{ post_list { items { title status } } }",
        json!({}),
    )
    .await;
    assert_eq!(titles(&d["post_list"]["items"]), ["first"]);
    let d = ok(
        &env.anon,
        "query($id: UUID!) { post(id: $id) { title } }",
        json!({"id": id}),
    )
    .await;
    assert!(d["post"].is_null());

    // managed fields are not part of the input types
    fails(
        &editor,
        "mutation { create_post(data: { title: \"x\", status: \"published\" }) { id } }",
        json!({}),
        "invalid_request",
    )
    .await;
    // anonymous callers cannot publish
    fails(&env.anon, publish, json!({"id": id}), "unauthenticated").await;

    // the editor publishes (idempotently); everybody sees it
    let d = ok(&editor, publish, json!({"id": id})).await;
    assert_eq!(d["publish_post"]["status"], "published");
    assert!(d["publish_post"]["published_at"].is_string());
    ok(&editor, publish, json!({"id": id})).await;
    let d = ok(
        &env.anon,
        "{ post_list { items { title status } } }",
        json!({}),
    )
    .await;
    assert_eq!(titles(&d["post_list"]["items"]), ["first"]);

    // unpublish, with and without archive; bulk by keys and by filter
    let d = ok(
        &editor,
        "mutation($id: UUID!) { unpublish_post(id: $id) { status } }",
        json!({"id": id}),
    )
    .await;
    assert_eq!(d["unpublish_post"]["status"], "draft");
    let d = ok(
        &editor,
        "mutation($keys: [UUID!]) { publish_post_many(keys: $keys) { id status } }",
        json!({"keys": [id]}),
    )
    .await;
    assert_eq!(d["publish_post_many"].as_array().unwrap().len(), 1);
    let d = ok(
        &editor,
        "mutation { unpublish_post_many(filter: {status: {_eq: \"published\"}}, archive: true) { status } }",
        json!({}),
    )
    .await;
    assert_eq!(d["unpublish_post_many"][0]["status"], "archived");
    fails(
        &editor,
        "mutation($keys: [UUID!]) { publish_post_many(keys: $keys, filter: {}) { id } }",
        json!({"keys": [id]}),
        "invalid_operation",
    )
    .await;

    // schedule: a date left out stays, null clears it, the past is refused
    let when = "2099-01-01T00:00:00Z";
    let sched = "mutation($id: UUID!, $at: DateTime) { schedule_post(id: $id, publish_at: $at) { publish_at unpublish_at } }";
    let d = ok(&editor, sched, json!({"id": id, "at": when})).await;
    assert!(
        d["schedule_post"]["publish_at"]
            .as_str()
            .unwrap()
            .starts_with("2099-01-01")
    );
    let d = ok(&editor, sched, json!({"id": id, "at": null})).await;
    assert!(d["schedule_post"]["publish_at"].is_null());
    fails(
        &editor,
        sched,
        json!({"id": id, "at": "2001-01-01T00:00:00Z"}),
        "invalid_value",
    )
    .await;
    fails(&writer, sched, json!({"id": id, "at": when}), "forbidden").await;
    env.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn graphql_has_no_workflow_fields_for_collections_that_did_not_opt_in() {
    let env = Env::new().await;
    env.article_collection().await;
    let (_, mutation_fields) = {
        let (s, b) = gql(
            &env.admin,
            "{ __schema { mutationType { fields { name } } } }",
            json!({}),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{b}");
        (s, b["data"]["__schema"]["mutationType"]["fields"].clone())
    };
    let names: Vec<&str> = mutation_fields
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["name"].as_str())
        .collect();
    assert!(names.contains(&"create_article"));
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("publish_") || n.starts_with("schedule_")),
        "{names:?}"
    );
    env.cleanup().await;
}
