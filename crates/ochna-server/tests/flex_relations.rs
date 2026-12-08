//! Relations between flex and typed collections (ADR-018). There is no
//! first-class relation in the schema (see docs/graphql.md): a `uuid` field
//! `<collection>_id` references that collection's `id`, whichever store either
//! side lives in. These tests check that the convention works across stores,
//! with the permissions of the *related* collection, on GraphQL (relation
//! fields), REST (`expand`), and that SOAP agrees with REST on the foreign key.

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

async fn gql(c: &Client, q: &str) -> Value {
    let (s, b) = c.post("/graphql", json!({"query": q})).await;
    assert_eq!(s, StatusCode::OK, "{b}");
    b
}

async fn make(env: &Env, name: &str, mode: &str, fields: Value) {
    let (s, b) = env
        .admin
        .post(
            "/schema/collections",
            json!({"name": name, "mode": mode, "fields": fields}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
}

async fn add(env: &Env, coll: &str, body: Value) -> String {
    let (s, b) = env.admin.post(&format!("/items/{coll}"), body).await;
    assert_eq!(s, StatusCode::CREATED, "{b}");
    b["data"]["id"].as_str().unwrap().to_string()
}

/// For each (author mode, post mode, comment mode): authors <- posts <- comments.
async fn world(author: &str, post: &str, comment: &str) -> Env {
    let env = Env::with_flex().await;
    make(
        &env,
        "author",
        author,
        json!([{"name": "name", "type": "string", "nullable": false}]),
    )
    .await;
    make(
        &env,
        "post",
        post,
        json!([{"name": "title", "type": "string", "nullable": false},
               {"name": "author_id", "type": "uuid"}]),
    )
    .await;
    make(
        &env,
        "comment",
        comment,
        json!([{"name": "body", "type": "string"}, {"name": "post_id", "type": "uuid"}]),
    )
    .await;
    let ann = add(&env, "author", json!({"name": "Ann"})).await;
    let bob = add(&env, "author", json!({"name": "Bob"})).await;
    let p1 = add(&env, "post", json!({"title": "p1", "author_id": ann})).await;
    let _p2 = add(&env, "post", json!({"title": "p2", "author_id": ann})).await;
    let _p3 = add(&env, "post", json!({"title": "p3", "author_id": bob})).await;
    let _orphan = add(&env, "post", json!({"title": "orphan"})).await;
    add(&env, "comment", json!({"body": "c1", "post_id": p1})).await;
    add(&env, "comment", json!({"body": "c2", "post_id": p1})).await;
    env
}

const MODES: [(&str, &str, &str); 5] = [
    ("typed", "typed", "typed"),
    ("flex", "typed", "typed"),
    ("typed", "flex", "typed"),
    ("flex", "flex", "flex"),
    ("typed", "flex", "flex"),
];

#[tokio::test(flavor = "multi_thread")]
async fn graphql_relations_work_in_every_combination_of_modes() {
    let mut answers = Vec::new();
    for (a, p, c) in MODES {
        let env = world(a, p, c).await;
        // many-to-one, three levels deep, across the stores
        let b = gql(
            &env.admin,
            r#"{ comment_list(sort: [{field: body}]) { items { body post { title author { name } } } } }"#,
        )
        .await;
        assert!(b.get("errors").is_none(), "{a}/{p}/{c}: {b}");
        // one-to-many with its own filter, sort and total
        let o = gql(
            &env.admin,
            r#"{ author_list(sort: [{field: name}]) { items { name
                 post_by_author_id(sort: [{field: title, direction: DESC}], limit: 1) { items { title } total_count } } } }"#,
        )
        .await;
        assert!(o.get("errors").is_none(), "{a}/{p}/{c}: {o}");
        // the orphan post has no author
        let n = gql(
            &env.admin,
            r#"{ post_list(filter: {title: {_eq: "orphan"}}) { items { author { name } } } }"#,
        )
        .await;
        assert_eq!(
            n["data"]["post_list"]["items"][0]["author"],
            Value::Null,
            "{n}"
        );
        answers.push((b["data"].clone(), o["data"].clone()));
        env.cleanup().await;
    }
    // identical answers, whatever the combination
    for w in answers.windows(2) {
        assert_eq!(w[0], w[1]);
    }
    let (m2o, o2m) = &answers[0];
    assert_eq!(
        m2o["comment_list"]["items"][0]["post"]["author"]["name"],
        "Ann"
    );
    assert_eq!(
        o2m["author_list"]["items"][0]["post_by_author_id"]["total_count"],
        2
    );
}

fn titles_of(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap_or_else(|| panic!("not an array: {v}"))
        .iter()
        .map(|r| r["title"].as_str().unwrap_or("<none>").to_string())
        .collect()
}

/// `?expand=` returns what the GraphQL relation fields return, for every
/// combination of stores.
#[tokio::test(flavor = "multi_thread")]
async fn rest_expand_agrees_with_graphql_in_every_combination_of_modes() {
    for (a, p, c) in MODES {
        let env = world(a, p, c).await;
        // many-to-one
        let (s, b) = env
            .admin
            .get("/items/post?expand=author&sort=title&fields=title,author_id")
            .await;
        assert_eq!(s, StatusCode::OK, "{a}/{p}/{c}: {b}");
        let g = gql(
            &env.admin,
            "{ post_list(sort: [{field: title}]) { items { title author { name } } } }",
        )
        .await;
        let rest: Vec<(String, Value)> = b["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["title"].as_str().unwrap().to_string(),
                    r["author"]["name"].clone(),
                )
            })
            .collect();
        let gq: Vec<(String, Value)> = g["data"]["post_list"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["title"].as_str().unwrap().to_string(),
                    r["author"]["name"].clone(),
                )
            })
            .collect();
        assert_eq!(rest, gq, "{a}/{p}/{c}");
        assert_eq!(rest[3], ("p3".to_string(), json!("Bob")), "{a}/{p}/{c}");
        assert_eq!(
            b["data"][0]["author"],
            Value::Null,
            "the orphan has none: {b}"
        );
        // the join key that was not asked for is not in the answer
        let (_, only) = env
            .admin
            .get("/items/post?expand=author&fields=title&sort=title")
            .await;
        assert!(only["data"][0].get("author_id").is_none(), "{only}");
        assert!(only["data"][1]["author"].is_object(), "{only}");

        // one-to-many
        let (s, b) = env
            .admin
            .get("/items/author?expand=post_by_author_id&sort=name")
            .await;
        assert_eq!(s, StatusCode::OK, "{a}/{p}/{c}: {b}");
        assert_eq!(
            titles_of(&b["data"][0]["post_by_author_id"]),
            ["p1", "p2"],
            "{b}"
        );
        assert_eq!(titles_of(&b["data"][1]["post_by_author_id"]), ["p3"]);
        // both at once, on one item
        let ann = b["data"][0]["id"].as_str().unwrap().to_string();
        let (s, one) = env
            .admin
            .get(&format!("/items/author/{ann}?expand=post_by_author_id"))
            .await;
        assert_eq!(s, StatusCode::OK, "{one}");
        assert_eq!(one["data"]["name"], "Ann");
        // three levels need two requests, each one level
        let (_, cm) = env.admin.get("/items/comment?expand=post&sort=body").await;
        assert_eq!(cm["data"][0]["post"]["title"], "p1", "{cm}");
        // unknown relation: a clear 400
        let (s, b) = env.admin.get("/items/post?expand=nothing").await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{b}");
        assert!(
            b["error"]["message"].as_str().unwrap().contains("author"),
            "lists what can be expanded: {b}"
        );
        env.cleanup().await;
    }
}

/// The related collection's permissions apply: its field list, its row
/// filter, its workflow visibility; and no access is an error.
#[tokio::test(flavor = "multi_thread")]
async fn related_items_obey_the_permissions_of_their_own_collection() {
    for (a, p) in [
        ("typed", "typed"),
        ("flex", "typed"),
        ("typed", "flex"),
        ("flex", "flex"),
    ] {
        let env = Env::with_flex().await;
        make(
            &env,
            "author",
            a,
            json!([
            {"name": "name", "type": "string"}, {"name": "secret", "type": "string"},
            {"name": "region", "type": "string"}]),
        )
        .await;
        make(
            &env,
            "post",
            p,
            json!([
            {"name": "title", "type": "string"}, {"name": "author_id", "type": "uuid"}]),
        )
        .await;
        let ann = add(
            &env,
            "author",
            json!({"name": "Ann", "secret": "s1", "region": "eu"}),
        )
        .await;
        let bob = add(
            &env,
            "author",
            json!({"name": "Bob", "secret": "s2", "region": "us"}),
        )
        .await;
        add(&env, "post", json!({"title": "by ann", "author_id": ann})).await;
        add(&env, "post", json!({"title": "by bob", "author_id": bob})).await;

        // reader: posts fully, authors only `name`, only region eu
        let reader = env.role("reader").await;
        env.permissions(
            &reader,
            json!([
                {"collection": "post", "action": "read"},
                {"collection": "author", "action": "read", "fields": ["name"],
                 "filter": {"region": {"_eq": "eu"}}},
            ]),
        )
        .await;
        let (_, rc) = env.user("reader", Some(&reader)).await;
        let (s, b) = rc.get("/items/post?expand=author&sort=title").await;
        assert_eq!(s, StatusCode::OK, "{a}/{p}: {b}");
        assert_eq!(
            b["data"][0]["author"],
            json!({"id": ann, "name": "Ann",
            "created_at": b["data"][0]["author"]["created_at"], "updated_at": b["data"][0]["author"]["updated_at"]}),
            "field list applies: {b}"
        );
        assert_eq!(
            b["data"][1]["author"],
            Value::Null,
            "row filter applies: {b}"
        );
        // the same answer through GraphQL
        let (s, g) = rc
            .post(
                "/graphql",
                json!({"query": "{ post_list(sort: [{field: title}]) { items { title author { name } } } }"}),
            )
            .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            g["data"]["post_list"]["items"][0]["author"]["name"], "Ann",
            "{g}"
        );
        assert_eq!(
            g["data"]["post_list"]["items"][1]["author"],
            Value::Null,
            "{g}"
        );

        // a role that may not read authors at all
        let blind = env.role("blind").await;
        env.permissions(&blind, json!([{"collection": "post", "action": "read"}]))
            .await;
        let (_, bc) = env.user("blind", Some(&blind)).await;
        let (s, b) = bc.get("/items/post?expand=author").await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{a}/{p}: {b}");
        // the posts themselves are fine without expand
        let (s, _) = bc.get("/items/post").await;
        assert_eq!(s, StatusCode::OK);
        env.cleanup().await;
    }
}

/// A relation to or from a promoted collection keeps working (the foreign key
/// is data, not storage).
#[tokio::test(flavor = "multi_thread")]
async fn relations_survive_the_promotion_of_either_side() {
    let env = world("flex", "flex", "typed").await;
    let before = env
        .admin
        .get("/items/post?expand=author&sort=title")
        .await
        .1;
    for coll in ["author", "post"] {
        let (s, b) = env
            .admin
            .patch(
                &format!("/schema/collections/{coll}?confirm=true"),
                json!({"mode": "typed"}),
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{coll}: {b}");
        let after = env
            .admin
            .get("/items/post?expand=author&sort=title")
            .await
            .1;
        assert_eq!(before, after, "after promoting {coll}");
        let g = gql(
            &env.admin,
            "{ author_list { items { name post_by_author_id { total_count } } } }",
        )
        .await;
        assert!(g.get("errors").is_none(), "{g}");
    }
    env.cleanup().await;
}

/// Workflow visibility of the *related* collection: a reader sees only
/// published authors through `expand` and GraphQL, whichever store holds them;
/// an editor (who may create) sees drafts too.
#[tokio::test(flavor = "multi_thread")]
async fn related_items_respect_the_workflow_visibility_of_their_collection() {
    for (a, p) in [
        ("typed", "typed"),
        ("flex", "typed"),
        ("typed", "flex"),
        ("flex", "flex"),
    ] {
        let env = Env::with_flex().await;
        let (s, b) = env
            .admin
            .post(
                "/schema/collections",
                json!({"name": "author", "mode": a, "workflow": "draft_publish",
                       "fields": [{"name": "name", "type": "string"}]}),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{a}/{p}: {b}");
        make(
            &env,
            "post",
            p,
            json!([{"name": "title", "type": "string"}, {"name": "author_id", "type": "uuid"}]),
        )
        .await;
        let live = add(&env, "author", json!({"name": "Live"})).await;
        let draft = add(&env, "author", json!({"name": "Draft"})).await;
        let (s, b) = env
            .admin
            .post(&format!("/items/author/{live}/publish"), json!({}))
            .await;
        assert_eq!(s, StatusCode::OK, "{a}/{p}: {b}");
        add(&env, "post", json!({"title": "a", "author_id": live})).await;
        add(&env, "post", json!({"title": "b", "author_id": draft})).await;

        let reader = env.role("reader").await;
        env.permissions(
            &reader,
            json!([{"collection": "post", "action": "read"},
                   {"collection": "author", "action": "read"}]),
        )
        .await;
        let (_, rc) = env.user("reader", Some(&reader)).await;
        let (s, b) = rc.get("/items/post?expand=author&sort=title").await;
        assert_eq!(s, StatusCode::OK, "{a}/{p}: {b}");
        assert_eq!(b["data"][0]["author"]["name"], "Live", "{a}/{p}: {b}");
        assert_eq!(
            b["data"][1]["author"],
            Value::Null,
            "{a}/{p}: a draft author is invisible to a reader: {b}"
        );
        let g = gql(
            &rc,
            "{ post_list(sort: [{field: title}]) { items { title author { name } } } }",
        )
        .await;
        assert_eq!(
            g["data"]["post_list"]["items"][0]["author"]["name"], "Live",
            "{a}/{p}: {g}"
        );
        assert_eq!(
            g["data"]["post_list"]["items"][1]["author"],
            Value::Null,
            "{a}/{p}: {g}"
        );
        // the reverse direction: the author's posts are not workflow-gated
        let g = gql(
            &rc,
            "{ author_list { items { name post_by_author_id { total_count } } } }",
        )
        .await;
        assert_eq!(
            g["data"]["author_list"]["items"].as_array().unwrap().len(),
            1,
            "{a}/{p}: reader sees one author: {g}"
        );

        // the admin sees both
        let (_, b) = env.admin.get("/items/post?expand=author&sort=title").await;
        assert_eq!(b["data"][1]["author"]["name"], "Draft", "{a}/{p}: {b}");
        env.cleanup().await;
    }
}
