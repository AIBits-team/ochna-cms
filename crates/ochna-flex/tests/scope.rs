//! Permission scope parity: row filter, readable/writable fields and presets
//! behave exactly as in the typed path (compare `ochna-query/tests/integration.rs`).

mod common;

use common::*;
use ochna_flex::CollectionOptions;
use ochna_query::VarContext;
use ochna_schema::FieldType;
use serde_json::json;
use uuid::Uuid;

fn col(out: &ochna_query::Output, field: &str) -> Vec<String> {
    let mut v: Vec<String> = out
        .rows
        .iter()
        .map(|r| r[field].as_str().unwrap_or_default().to_string())
        .collect();
    v.sort();
    v
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

async fn posts(projection: bool) -> (TestDb, Uuid, Uuid) {
    let db = TestDb::create().await;
    db.collection(
        "post",
        CollectionOptions {
            infer_attributes: true,
            projection,
        },
    )
    .await;
    db.attrs(
        "post",
        &[
            ("title", FieldType::String),
            ("body", FieldType::Text),
            ("author", FieldType::Uuid),
            ("published", FieldType::Boolean),
        ],
    )
    .await;
    let (alice, bob) = (Uuid::new_v4(), Uuid::new_v4());
    db.ok(json!({"op": "create", "collection": "post", "items": [
        {"title": "a1", "body": "secret-a1", "author": alice, "published": true},
        {"title": "a2", "body": "secret-a2", "author": alice, "published": false},
        {"title": "b1", "body": "secret-b1", "author": bob,   "published": true},
        {"title": "b2", "body": "secret-b2", "author": bob,   "published": false}
    ]}))
    .await;
    (db, alice, bob)
}

async fn id_of(db: &TestDb, title: &str) -> String {
    db.ok(json!({"op": "read", "collection": "post", "filter": {"title": title}}))
        .await
        .rows[0]["id"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn scope_filter_hides_rows_on_read() {
    for projection in [true, false] {
        let (db, alice, _bob) = posts(projection).await;
        let s =
            scope(json!({"filter": {"_or": [{"author": "$CURRENT_USER"}, {"published": true}]}}));
        let vars = VarContext::for_user(alice, None);
        let out = db
            .run_as(
                json!({"op": "read", "collection": "post", "total_count": true}),
                s.clone(),
                vars.clone(),
            )
            .await
            .unwrap();
        assert_eq!(
            col(&out, "title"),
            strs(&["a1", "a2", "b1"]),
            "b2 is hidden"
        );
        assert_eq!(out.total_count, Some(3));

        // user filters narrow further, they cannot widen
        let out = db
            .run_as(
                json!({"op": "read", "collection": "post",
                       "filter": {"_or": [{"title": "b2"}, {"title": "a1"}]}}),
                s.clone(),
                vars.clone(),
            )
            .await
            .unwrap();
        assert_eq!(col(&out, "title"), strs(&["a1"]));
        let out = db
            .run_as(
                json!({"op": "read", "collection": "post", "filter": {"title": "b2"}}),
                s.clone(),
                vars.clone(),
            )
            .await
            .unwrap();
        assert!(out.rows.is_empty());

        // an unresolvable variable in the rule fails closed
        let e = db
            .run_as(
                json!({"op": "read", "collection": "post"}),
                s,
                VarContext::anonymous(),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "unresolved_variable");
        db.cleanup().await;
    }
}

#[tokio::test]
async fn scope_readable_fields() {
    for projection in [true, false] {
        let (db, alice, _) = posts(projection).await;
        let s = scope(json!({"readable_fields": ["title", "published"]}));
        let out = db
            .run_as(
                json!({"op": "read", "collection": "post", "filter": {"title": "a1"}}),
                s.clone(),
                VarContext::anonymous(),
            )
            .await
            .unwrap();
        let mut keys: Vec<_> = out.rows[0].keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            strs(&["created_at", "id", "published", "title", "updated_at"])
        );
        assert!(
            !out.rows[0].values().any(|v| v == "secret-a1"),
            "the value never leaves the store"
        );

        for bad in [
            json!({"op": "read", "collection": "post", "fields": ["body"]}),
            json!({"op": "read", "collection": "post", "filter": {"body": {"_contains": "secret-a1"}}}),
            json!({"op": "read", "collection": "post", "sort": [{"field": "author"}]}),
        ] {
            let e = db
                .run_as(bad.clone(), s.clone(), VarContext::anonymous())
                .await
                .unwrap_err();
            assert_eq!(e.code(), "field_not_allowed", "{bad}");
        }

        // the rule's own filter may use fields the caller cannot read
        let s_hidden = scope(
            json!({"readable_fields": ["title"], "filter": {"body": {"_starts_with": "secret-a"}}}),
        );
        let out = db
            .run_as(
                json!({"op": "read", "collection": "post"}),
                s_hidden,
                VarContext::anonymous(),
            )
            .await
            .unwrap();
        assert_eq!(col(&out, "title"), strs(&["a1", "a2"]));

        // writes only return readable fields too
        let s2 = scope(json!({"readable_fields": ["title"]}));
        let out = db
            .run_as(
                json!({"op": "update", "collection": "post", "target": {"filter": {"title": "a1"}}, "patch": {"body": "x"}}),
                s2.clone(),
                VarContext::for_user(alice, None),
            )
            .await
            .unwrap();
        assert!(!out.rows[0].contains_key("body") && out.rows[0]["title"] == "a1");
        let out = db
            .run_as(
                json!({"op": "create", "collection": "post", "items": [{"title": "c", "body": "z"}]}),
                s2.clone(),
                VarContext::anonymous(),
            )
            .await
            .unwrap();
        assert!(!out.rows[0].contains_key("body"));
        let out = db
            .run_as(
                json!({"op": "delete", "collection": "post", "target": {"filter": {"title": "c"}}}),
                s2,
                VarContext::anonymous(),
            )
            .await
            .unwrap();
        assert!(!out.rows[0].contains_key("body") && out.rows[0]["title"] == "c");
        db.cleanup().await;
    }
}

#[tokio::test]
async fn out_of_scope_update_and_delete_affect_nothing() {
    let (db, alice, bob) = posts(true).await;
    let s = scope(json!({"filter": {"author": "$CURRENT_USER"}}));
    let alice_vars = VarContext::for_user(alice, None);
    let b1 = id_of(&db, "b1").await;
    let a1 = id_of(&db, "a1").await;

    let out = db
        .run_as(
            json!({"op": "update", "collection": "post", "target": {"id": b1}, "patch": {"title": "hacked"}}),
            s.clone(),
            alice_vars.clone(),
        )
        .await
        .unwrap();
    assert!(out.rows.is_empty());
    let out = db
        .run_as(
            json!({"op": "update", "collection": "post", "target": {"ids": [a1, b1]}, "patch": {"body": "edited"}}),
            s.clone(),
            alice_vars.clone(),
        )
        .await
        .unwrap();
    assert_eq!(col(&out, "title"), strs(&["a1"]));
    let out = db
        .run_as(
            json!({"op": "update", "collection": "post", "target": {"filter": {"published": {"_nnull": true}}}, "patch": {"published": true}}),
            s.clone(),
            alice_vars.clone(),
        )
        .await
        .unwrap();
    assert_eq!(col(&out, "title"), strs(&["a1", "a2"]));

    for target in [
        json!({"id": b1}),
        json!({"filter": {"title": {"_starts_with": "b"}}}),
    ] {
        let out = db
            .run_as(
                json!({"op": "delete", "collection": "post", "target": target}),
                s.clone(),
                alice_vars.clone(),
            )
            .await
            .unwrap();
        assert!(out.rows.is_empty());
    }
    assert_eq!(db.count("flex_entities").await, 4);
    let all = db.ok(json!({"op": "read", "collection": "post"})).await;
    for r in &all.rows {
        if r["author"] == bob.to_string() {
            assert!(r["title"].as_str().unwrap().starts_with('b'));
            assert!(r["body"].as_str().unwrap().starts_with("secret-"));
        }
    }
    let out = db
        .run_as(
            json!({"op": "delete", "collection": "post", "target": {"id": a1}}),
            s,
            alice_vars,
        )
        .await
        .unwrap();
    assert_eq!(col(&out, "title"), strs(&["a1"]));
    assert_eq!(db.count("flex_entities").await, 3);
    db.cleanup().await;
}

#[tokio::test]
async fn an_unknown_name_is_unknown_field_even_when_it_is_not_writable_without_inference() {
    // Same answer as the typed path: the collection does not know the name.
    let (db, alice, _) = posts(false).await;
    db.store
        .update_collection("post", Some(false), None)
        .await
        .unwrap();
    let s = scope(json!({"writable_fields": ["title", "body"]}));
    let vars = VarContext::for_user(alice, None);
    let e = db
        .run_as(
            json!({"op": "create", "collection": "post", "items": [{"title": "x", "nope": 1}]}),
            s.clone(),
            vars.clone(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "unknown_field");
    // a known name outside writable_fields is still refused as such
    let e = db
        .run_as(
            json!({"op": "create", "collection": "post", "items": [{"title": "x", "published": true}]}),
            s,
            vars,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "field_not_allowed");
    db.cleanup().await;
}

#[tokio::test]
async fn non_writable_fields_are_rejected_and_nothing_is_written() {
    let (db, alice, _) = posts(true).await;
    let s = scope(json!({"writable_fields": ["title", "body"]}));
    let vars = VarContext::for_user(alice, None);

    let e = db
        .run_as(
            json!({"op": "create", "collection": "post", "items": [
                {"title": "ok"}, {"title": "sneaky", "published": true}]}),
            s.clone(),
            vars.clone(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "field_not_allowed");
    assert_eq!(db.count("flex_entities").await, 4, "nothing created");

    // a non-writable name that is not even defined is not inferred either
    let e = db
        .run_as(
            json!({"op": "create", "collection": "post", "items": [{"title": "x", "sneaky_new": 1}]}),
            s.clone(),
            vars.clone(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "field_not_allowed");
    let meta = db.store.registry("post").await.unwrap();
    assert!(meta.attribute("sneaky_new").is_none());

    let id = id_of(&db, "a1").await;
    let e = db
        .run_as(
            json!({"op": "update", "collection": "post", "target": {"id": id}, "patch": {"author": Uuid::new_v4()}}),
            s.clone(),
            vars.clone(),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), "field_not_allowed");
    for sys in ["id", "created_at", "updated_at"] {
        let e = db
            .run(json!({"op": "update", "collection": "post", "target": {"id": id}, "patch": {sys: null}}))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "field_not_allowed", "{sys}");
    }
    let out = db
        .run_as(
            json!({"op": "update", "collection": "post", "target": {"id": id}, "patch": {"body": "fine"}}),
            s,
            vars,
        )
        .await
        .unwrap();
    assert_eq!(out.rows[0]["body"], "fine");
    db.cleanup().await;
}

#[tokio::test]
async fn presets_are_applied_and_override_client_values() {
    for projection in [true, false] {
        let (db, alice, bob) = posts(projection).await;
        let s = scope(json!({"presets": {"author": "$CURRENT_USER", "published": false}}));
        let vars = VarContext::for_user(alice, None);

        let out = db
            .run_as(
                json!({"op": "create", "collection": "post", "items": [
                    {"title": "mine"},
                    {"title": "forged", "author": bob, "published": true}]}),
                s.clone(),
                vars.clone(),
            )
            .await
            .unwrap();
        for r in &out.rows {
            assert_eq!(r["author"], alice.to_string(), "{r:?}");
            assert_eq!(r["published"], false);
        }
        let out = db
            .run_as(
                json!({"op": "update", "collection": "post", "target": {"filter": {"title": "forged"}},
                       "patch": {"title": "renamed", "published": true, "author": bob}}),
                s.clone(),
                vars.clone(),
            )
            .await
            .unwrap();
        assert_eq!(out.rows.len(), 1);
        assert_eq!(out.rows[0]["author"], alice.to_string());
        assert_eq!(out.rows[0]["published"], false);
        assert_eq!(out.rows[0]["title"], "renamed");

        let before = db.count("flex_entities").await;
        let e = db
            .run_as(
                json!({"op": "create", "collection": "post", "items": [{"title": "x"}]}),
                s,
                VarContext::anonymous(),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "unresolved_variable");
        assert_eq!(db.count("flex_entities").await, before);

        // a preset may name an attribute that does not exist yet (inferred)...
        let s2 = scope(json!({"presets": {"tenant": "acme"}}));
        let out = db
            .run_as(
                json!({"op": "create", "collection": "post", "items": [{"title": "t", "tenant": "evil"}]}),
                s2.clone(),
                VarContext::anonymous(),
            )
            .await
            .unwrap();
        assert_eq!(out.rows[0]["tenant"], "acme");
        // ...but presets for system columns are refused
        let e = db
            .run_as(
                json!({"op": "create", "collection": "post", "items": [{"title": "t"}]}),
                scope(json!({"presets": {"id": "x"}})),
                VarContext::anonymous(),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), "invalid_operation");
        db.cleanup().await;
    }
}

#[tokio::test]
async fn now_variable_in_filters_and_presets() {
    let db = TestDb::create().await;
    db.collection("ev", CollectionOptions::default()).await;
    db.attrs(
        "ev",
        &[("name", FieldType::String), ("at", FieldType::Timestamp)],
    )
    .await;
    db.ok(json!({"op": "create", "collection": "ev", "items": [
        {"name": "past", "at": "2000-01-01T00:00:00Z"},
        {"name": "future", "at": "2999-01-01T00:00:00Z"}]}))
        .await;
    let out = db
        .ok(json!({"op": "read", "collection": "ev", "filter": {"at": {"_lt": "$NOW"}}}))
        .await;
    assert_eq!(col(&out, "name"), strs(&["past"]));
    let out = db
        .run_as(
            json!({"op": "create", "collection": "ev", "items": [{"name": "now"}]}),
            scope(json!({"presets": {"at": "$NOW"}})),
            VarContext::anonymous(),
        )
        .await
        .unwrap();
    assert!(out.rows[0]["at"].as_str().unwrap().starts_with("20"));
    db.cleanup().await;
}

#[tokio::test]
async fn injection_strings_are_just_data() {
    let db = TestDb::create().await;
    db.collection("inj", CollectionOptions::default()).await;
    db.attrs("inj", &[("name", FieldType::String)]).await;
    let nasty = "x'); DROP TABLE flex_entities; --";
    db.ok(json!({"op": "create", "collection": "inj", "items": [{"name": nasty}, {"name": "ok"}]}))
        .await;
    let out = db
        .ok(json!({"op": "read", "collection": "inj", "filter": {"name": nasty}}))
        .await;
    assert_eq!(out.rows.len(), 1);
    let out = db
        .ok(json!({"op": "read", "collection": "inj", "filter": {"name": {"_contains": "'); DROP"}}}))
        .await;
    assert_eq!(out.rows.len(), 1);
    // attribute and field names are never interpolated
    for f in [
        json!({"name\"; DROP TABLE flex_entities; --": 1}),
        json!({"name) OR (1=1": 1}),
    ] {
        let e = db
            .run(json!({"op": "read", "collection": "inj", "filter": f}))
            .await
            .unwrap_err();
        assert_eq!(e.code(), "unknown_field");
    }
    let e = db
        .run(json!({"op": "create", "collection": "inj", "items": [{"a\"; DROP TABLE flex_entities; --": 1}]}))
        .await
        .unwrap_err();
    assert_eq!(e.code(), "invalid_operation");
    assert_eq!(db.count("flex_entities").await, 2);
    db.cleanup().await;
}
