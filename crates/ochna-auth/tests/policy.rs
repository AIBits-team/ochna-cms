//! Permissions in the database, the policy engine and cross-node reload.

mod common;

use std::time::{Duration, Instant};

use common::{PASSWORD, TestDb};
use ochna_auth::{
    Accountability, Action, AuthError, NewRole, NewUser, PermissionInput, PolicyEngine,
};
use serde_json::json;
use uuid::Uuid;

fn role(name: &str) -> NewRole {
    NewRole {
        name: name.into(),
        app_access: true,
        ..Default::default()
    }
}

fn who(role_id: Option<Uuid>, admin: bool) -> Accountability {
    Accountability {
        user_id: Uuid::new_v4(),
        role_id,
        admin,
        app_access: true,
        ip: None,
        ..Default::default()
    }
}

#[tokio::test]
async fn set_permissions_replaces_and_resolves() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let editors = svc.create_role(role("Editors")).await.unwrap();

    let filter = json!({"author": {"_eq": "$CURRENT_USER"}});
    let stored = svc
        .set_permissions(
            Some(editors.id),
            vec![
                PermissionInput {
                    fields: Some(vec!["title".into(), "body".into()]),
                    filter: Some(filter.clone()),
                    presets: Some(json!({"status": "draft"})),
                    validation: Some(json!({"title": {"_nempty": true}})),
                    ..PermissionInput::new("articles", Action::Update)
                },
                PermissionInput::new("articles", Action::Read),
            ],
        )
        .await
        .unwrap();
    assert_eq!(stored.len(), 2);

    let ed = who(Some(editors.id), false);
    let r = svc
        .policy()
        .resolve(&ed, "articles", Action::Update)
        .unwrap();
    assert_eq!(r.fields, Some(vec!["title".into(), "body".into()]));
    assert_eq!(r.filter, Some(filter));
    assert_eq!(r.presets, json!({"status": "draft"}));
    assert_eq!(r.validation, Some(json!({"title": {"_nempty": true}})));
    assert!(
        svc.policy()
            .resolve(&ed, "articles", Action::Read)
            .unwrap()
            .fields
            .is_none()
    );
    assert!(
        svc.policy()
            .resolve(&ed, "articles", Action::Delete)
            .is_none()
    );

    // replacing the set drops what is not listed
    svc.set_permissions(
        Some(editors.id),
        vec![PermissionInput::new("pages", Action::Read)],
    )
    .await
    .unwrap();
    assert!(
        svc.policy()
            .resolve(&ed, "articles", Action::Read)
            .is_none()
    );
    assert!(svc.policy().resolve(&ed, "pages", Action::Read).is_some());
    assert_eq!(
        svc.list_permissions(Some(editors.id)).await.unwrap().len(),
        1
    );

    // the filter survives a round trip through the database untouched
    svc.set_permissions(
        Some(editors.id),
        vec![PermissionInput {
            filter: Some(json!({"_or": [{"a": {"_gt": 1.5}}, {"b": null}], "c": [1, "x"]})),
            ..PermissionInput::new("pages", Action::Read)
        }],
    )
    .await
    .unwrap();
    let back = svc.list_permissions(Some(editors.id)).await.unwrap();
    assert_eq!(
        back[0].filter,
        Some(json!({"_or": [{"a": {"_gt": 1.5}}, {"b": null}], "c": [1, "x"]}))
    );

    // admin bypass even for a collection with no rows
    let admin = who(None, true);
    assert!(
        svc.policy()
            .resolve(&admin, "never_configured", Action::Delete)
            .unwrap()
            .is_unrestricted()
    );
    db.cleanup().await;
}

#[tokio::test]
async fn duplicates_are_rejected_at_write_time() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let r = svc.create_role(role("Editors")).await.unwrap();

    let dup = vec![
        PermissionInput::new("articles", Action::Read),
        PermissionInput {
            fields: Some(vec!["title".into()]),
            ..PermissionInput::new("articles", Action::Read)
        },
    ];
    assert!(matches!(
        svc.set_permissions(Some(r.id), dup.clone()).await,
        Err(AuthError::DuplicatePermission)
    ));
    // also for Public
    assert!(matches!(
        svc.set_permissions(None, dup).await,
        Err(AuthError::DuplicatePermission)
    ));
    // nothing was written
    assert!(svc.list_permissions(Some(r.id)).await.unwrap().is_empty());

    // the unique index backs it up against direct SQL
    sqlx::query(
        "INSERT INTO ochna_permissions (role_id, collection, action) VALUES ($1, 'a', 'read')",
    )
    .bind(r.id)
    .execute(svc.pool())
    .await
    .unwrap();
    assert!(
        sqlx::query(
            "INSERT INTO ochna_permissions (role_id, collection, action) VALUES ($1, 'a', 'read')"
        )
        .bind(r.id)
        .execute(svc.pool())
        .await
        .is_err()
    );

    // validation errors and unknown role
    assert!(matches!(
        svc.set_permissions(
            Some(r.id),
            vec![PermissionInput::new("Bad Name", Action::Read)]
        )
        .await,
        Err(AuthError::InvalidInput(_))
    ));
    assert!(matches!(
        svc.set_permissions(Some(Uuid::new_v4()), vec![]).await,
        Err(AuthError::NotFound("role"))
    ));
    db.cleanup().await;
}

#[tokio::test]
async fn concurrent_set_permissions_leaves_a_consistent_set() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let r = svc.create_role(role("Editors")).await.unwrap();
    let mut handles = vec![];
    for i in 0..8 {
        let svc = svc.clone();
        handles.push(tokio::spawn(async move {
            svc.set_permissions(
                Some(r.id),
                vec![
                    PermissionInput::new("articles", Action::Read),
                    PermissionInput::new(format!("c{i}"), Action::Create),
                ],
            )
            .await
        }));
    }
    for h in handles {
        h.await
            .unwrap()
            .expect("writers are serialised, none fails");
    }
    let rows = svc.list_permissions(Some(r.id)).await.unwrap();
    assert_eq!(
        rows.len(),
        2,
        "exactly one writer's full set remains: {rows:?}"
    );
    db.cleanup().await;
}

#[tokio::test]
async fn public_permissions_apply_to_anonymous_requests() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    svc.set_permissions(
        None,
        vec![PermissionInput {
            fields: Some(vec!["title".into()]),
            filter: Some(json!({"status": {"_eq": "published"}})),
            ..PermissionInput::new("articles", Action::Read)
        }],
    )
    .await
    .unwrap();

    let anon = Accountability::anonymous();
    let r = svc
        .policy()
        .resolve(&anon, "articles", Action::Read)
        .unwrap();
    assert_eq!(r.fields, Some(vec!["title".into()]));
    assert!(
        svc.policy()
            .resolve(&anon, "articles", Action::Update)
            .is_none()
    );
    assert!(
        svc.policy()
            .resolve(&anon, "secrets", Action::Read)
            .is_none()
    );

    // an authenticated user with a role does NOT inherit Public
    let editors = svc.create_role(role("Editors")).await.unwrap();
    assert!(
        svc.policy()
            .resolve(&who(Some(editors.id), false), "articles", Action::Read)
            .is_none()
    );
    assert_eq!(svc.list_permissions(None).await.unwrap().len(), 1);
    db.cleanup().await;
}

#[tokio::test]
async fn deleting_a_role_removes_its_permissions_from_the_policy() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let r = svc.create_role(role("Editors")).await.unwrap();
    svc.set_permissions(Some(r.id), vec![PermissionInput::new("a", Action::Read)])
        .await
        .unwrap();
    assert!(
        svc.policy()
            .is_allowed(&who(Some(r.id), false), "a", Action::Read)
    );
    svc.delete_role(r.id).await.unwrap();
    assert!(
        !svc.policy()
            .is_allowed(&who(Some(r.id), false), "a", Action::Read)
    );
    assert_eq!(
        common::count(svc.pool(), "SELECT count(*) FROM ochna_permissions").await,
        0
    );
    db.cleanup().await;
}

#[tokio::test]
async fn other_nodes_reload_quickly_via_listen_notify() {
    let db = TestDb::create().await;
    // Node A writes; node B only listens.
    let a = db.service().await;
    let b_pool = db.pool(4).await;
    let engine_b = PolicyEngine::new();
    let _listener = engine_b
        .start_listener(&b_pool, Duration::from_secs(3600)) // poll effectively off
        .await
        .unwrap();

    let r = a.create_role(role("Editors")).await.unwrap();
    let ed = who(Some(r.id), false);
    assert!(!engine_b.is_allowed(&ed, "articles", Action::Read));

    let t0 = Instant::now();
    a.set_permissions(
        Some(r.id),
        vec![PermissionInput::new("articles", Action::Read)],
    )
    .await
    .unwrap();
    let seen = wait_for(
        || engine_b.is_allowed(&ed, "articles", Action::Read),
        Duration::from_secs(3),
    )
    .await;
    let latency = t0.elapsed();
    assert!(seen, "node B never saw the change");
    assert!(
        latency < Duration::from_millis(500),
        "propagation took {latency:?}"
    );
    eprintln!("cross-node permission propagation: {latency:?}");

    // changes made with plain SQL (no service involved) propagate as well,
    // thanks to the trigger.
    sqlx::query("DELETE FROM ochna_permissions")
        .execute(&b_pool)
        .await
        .unwrap();
    assert!(
        wait_for(
            || !engine_b.is_allowed(&ed, "articles", Action::Read),
            Duration::from_secs(3)
        )
        .await
    );

    // role deletion (FK cascade) propagates too
    a.set_permissions(
        Some(r.id),
        vec![PermissionInput::new("pages", Action::Read)],
    )
    .await
    .unwrap();
    assert!(
        wait_for(
            || engine_b.is_allowed(&ed, "pages", Action::Read),
            Duration::from_secs(3)
        )
        .await
    );
    a.delete_role(r.id).await.unwrap();
    assert!(
        wait_for(
            || !engine_b.is_allowed(&ed, "pages", Action::Read),
            Duration::from_secs(3)
        )
        .await
    );
    db.cleanup().await;
}

#[tokio::test]
async fn fallback_poll_recovers_without_notifications() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let r = svc.create_role(role("Editors")).await.unwrap();
    let pool = db.pool(4).await;
    let engine = PolicyEngine::new();
    let _l = engine
        .start_listener(&pool, Duration::from_millis(100))
        .await
        .unwrap();
    // disable the trigger so no NOTIFY is sent, then write directly
    sqlx::query("ALTER TABLE ochna_permissions DISABLE TRIGGER ochna_permissions_notify")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO ochna_permissions (role_id, collection, action) VALUES ($1, 'x', 'read')",
    )
    .bind(r.id)
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        wait_for(
            || engine.is_allowed(&who(Some(r.id), false), "x", Action::Read),
            Duration::from_secs(3)
        )
        .await
    );
    db.cleanup().await;
}

#[tokio::test]
async fn reload_is_fail_closed_before_first_load_and_listener_stops_on_drop() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    svc.set_permissions(None, vec![PermissionInput::new("a", Action::Read)])
        .await
        .unwrap();
    let pool = db.pool(2).await;
    let engine = PolicyEngine::new();
    assert!(!engine.is_allowed(&Accountability::anonymous(), "a", Action::Read));
    engine.reload(&pool).await.unwrap();
    assert!(engine.is_allowed(&Accountability::anonymous(), "a", Action::Read));
    assert_eq!(engine.snapshot().version, 1);

    let l = engine
        .start_listener(&pool, Duration::from_secs(3600))
        .await
        .unwrap();
    drop(l);
    svc.set_permissions(None, vec![PermissionInput::new("b", Action::Read)])
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // listener is gone: engine still has the old snapshot
    assert!(engine.is_allowed(&Accountability::anonymous(), "a", Action::Read));
    assert!(!engine.is_allowed(&Accountability::anonymous(), "b", Action::Read));
    db.cleanup().await;
}

#[tokio::test]
async fn end_to_end_user_to_permission() {
    let db = TestDb::create().await;
    let svc = db.service().await;
    let editors = svc.create_role(role("Editors")).await.unwrap();
    svc.set_permissions(
        Some(editors.id),
        vec![PermissionInput {
            fields: Some(vec!["title".into()]),
            ..PermissionInput::new("articles", Action::Read)
        }],
    )
    .await
    .unwrap();
    svc.create_user(NewUser::new("ed@example.com", PASSWORD).with_role(editors.id))
        .await
        .unwrap();
    let pair = svc
        .login("ed@example.com", PASSWORD, None, None)
        .await
        .unwrap();
    let acc = svc.verify_bearer(pair.access_token.expose()).await.unwrap();
    let r = svc
        .policy()
        .resolve(&acc, "articles", Action::Read)
        .unwrap();
    assert_eq!(r.fields, Some(vec!["title".into()]));
    assert!(
        svc.policy()
            .resolve(&acc, "articles", Action::Delete)
            .is_none()
    );
    db.cleanup().await;
}

async fn wait_for(mut f: impl FnMut() -> bool, timeout: Duration) -> bool {
    let start = Instant::now();
    loop {
        if f() {
            return true;
        }
        if start.elapsed() > timeout {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}
