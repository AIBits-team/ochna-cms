//! `ochna-audit` against a real PostgreSQL: migrations, transactional
//! recording, versioning, the append-only triggers and the readers.
//!
//! Needs `TEST_DATABASE_URL` (see `crates/scripts/test-pg.sh`); every test
//! creates and drops its own database.

use ochna_audit::{
    ActivityFilter, ActivityRecord, Actor, ActorKind, AuditError, AuditService, Page,
    RevisionRecord, actions, migrate,
};
use serde_json::json;
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

const DEFAULT_TEST_URL: &str = "postgres://postgres@127.0.0.1:5433/ochna_test";

struct Db {
    admin: PgPool,
    name: String,
    pool: PgPool,
}

impl Db {
    async fn new() -> Db {
        let url = std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| DEFAULT_TEST_URL.into());
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .unwrap_or_else(|e| panic!("cannot connect to {url}: {e}"));
        let name = format!("ochna_audit_t_{}", Uuid::new_v4().simple());
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE \"{name}\"")))
            .execute(&admin)
            .await
            .unwrap();
        let base = url.rsplit_once('/').map(|(b, _)| b).unwrap_or(&url);
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .connect(&format!("{base}/{name}"))
            .await
            .unwrap();
        migrate(&pool).await.expect("migrate");
        Db { admin, name, pool }
    }

    async fn cleanup(self) {
        self.pool.close().await;
        let _ = sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)",
            self.name
        )))
        .execute(&self.admin)
        .await;
    }

    async fn count(&self, table: &'static str) -> i64 {
        sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

fn update(actor: Actor, key: &str, title: &str) -> (ActivityRecord, Option<RevisionRecord>) {
    (
        ActivityRecord::new(actor, actions::ITEM_UPDATE).item("article", key),
        Some(RevisionRecord {
            collection: "article".into(),
            item_key: key.into(),
            data: Some(json!({ "id": key, "title": title })),
            delta: Some(json!({ "title": title })),
        }),
    )
}

#[tokio::test]
async fn migrations_are_idempotent() {
    let db = Db::new().await;
    assert!(migrate(&db.pool).await.unwrap().is_empty());
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM ochna_audit_migrations")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(n, 1);
    db.cleanup().await;
}

#[tokio::test]
async fn a_rolled_back_transaction_leaves_no_log() {
    let db = Db::new().await;
    let audit = AuditService::new(db.pool.clone());
    let mut tx = db.pool.begin().await.unwrap();
    let (a, r) = update(Actor::user(Uuid::new_v4()), "k1", "x");
    let rec = audit.record(&mut tx, a, r).await.unwrap();
    assert_eq!(rec.version, Some(1));
    tx.rollback().await.unwrap();
    assert_eq!(db.count("ochna_activity").await, 0);
    assert_eq!(db.count("ochna_revisions").await, 0);

    // committed: both rows exist
    let mut tx = db.pool.begin().await.unwrap();
    let (a, r) = update(Actor::user(Uuid::new_v4()), "k1", "x");
    audit.record(&mut tx, a, r).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(db.count("ochna_activity").await, 1);
    assert_eq!(db.count("ochna_revisions").await, 1);
    db.cleanup().await;
}

#[tokio::test]
async fn versions_increase_per_item() {
    let db = Db::new().await;
    let audit = AuditService::new(db.pool.clone());
    let actor = Actor::user(Uuid::new_v4());
    let mut tx = db.pool.begin().await.unwrap();
    let (a, r) = update(actor, "k1", "one");
    assert_eq!(audit.record(&mut tx, a, r).await.unwrap().version, Some(1));
    let (a, r) = update(actor, "k1", "two");
    assert_eq!(audit.record(&mut tx, a, r).await.unwrap().version, Some(2));
    // a batch with the same item twice and another item
    let out = audit
        .record_batch(
            &mut tx,
            vec![
                update(actor, "k1", "three"),
                update(actor, "k2", "a"),
                update(actor, "k1", "four"),
                (ActivityRecord::new(actor, actions::AUTH_LOGIN), None),
            ],
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let versions: Vec<_> = out.iter().map(|r| r.version).collect();
    assert_eq!(versions, vec![Some(3), Some(1), Some(4), None]);
    assert!(out.windows(2).all(|w| w[0].activity_id < w[1].activity_id));

    let (revs, total) = audit
        .list_revisions(
            "article",
            "k1",
            Page {
                total_count: true,
                ..Page::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(total, Some(4));
    assert_eq!(
        revs.iter().map(|r| r.version).collect::<Vec<_>>(),
        vec![4, 3, 2, 1]
    );
    assert_eq!(revs[0].data, Some(json!({"id": "k1", "title": "four"})));
    assert_eq!(revs[0].actor, actor);
    assert_eq!(revs[0].action, "item.update");

    let one = audit.get_revision(revs[3].id).await.unwrap().unwrap();
    assert_eq!(one.version, 1);
    assert_eq!(one.delta, Some(json!({"title": "one"})));
    assert!(audit.get_revision(-1).await.unwrap().is_none());

    // latest_data: the newest snapshot; a delete hides it
    let mut tx = db.pool.begin().await.unwrap();
    let latest = audit
        .latest_data(
            &mut tx,
            "article",
            &["k1".into(), "k2".into(), "nope".into()],
        )
        .await
        .unwrap();
    assert_eq!(latest["k1"]["title"], "four");
    assert_eq!(latest.len(), 2);
    audit
        .record(
            &mut tx,
            ActivityRecord::new(actor, actions::ITEM_DELETE).item("article", "k2"),
            Some(RevisionRecord {
                collection: "article".into(),
                item_key: "k2".into(),
                data: None,
                delta: None,
            }),
        )
        .await
        .unwrap();
    let latest = audit
        .latest_data(&mut tx, "article", &["k2".into()])
        .await
        .unwrap();
    assert!(latest.is_empty());
    tx.commit().await.unwrap();
    let (revs, _) = audit
        .list_revisions("article", "k2", Page::default())
        .await
        .unwrap();
    assert_eq!(revs[0].version, 2);
    assert_eq!(revs[0].data, None, "a delete stores no data (SQL NULL)");
    db.cleanup().await;
}

#[tokio::test]
async fn the_log_is_append_only() {
    let db = Db::new().await;
    let audit = AuditService::new(db.pool.clone());
    let mut tx = db.pool.begin().await.unwrap();
    let (a, r) = update(Actor::system(), "k1", "x");
    audit.record(&mut tx, a, r).await.unwrap();
    tx.commit().await.unwrap();

    for sql in [
        "UPDATE ochna_activity SET action = 'item.delete'",
        "DELETE FROM ochna_activity",
        "TRUNCATE ochna_activity CASCADE",
        "UPDATE ochna_revisions SET version = 7",
        "DELETE FROM ochna_revisions",
        "TRUNCATE ochna_revisions",
    ] {
        let err = sqlx::query(sql).execute(&db.pool).await.unwrap_err();
        let code = err
            .as_database_error()
            .and_then(|d| d.code())
            .map(|c| c.to_string());
        assert_eq!(code.as_deref(), Some("42501"), "{sql}: {err}");
        assert!(err.to_string().contains("append-only"), "{sql}: {err}");
    }
    assert_eq!(db.count("ochna_activity").await, 1);
    assert_eq!(db.count("ochna_revisions").await, 1);
    db.cleanup().await;
}

#[tokio::test]
async fn invalid_records_are_refused() {
    let db = Db::new().await;
    let audit = AuditService::new(db.pool.clone());
    let mut tx = db.pool.begin().await.unwrap();
    let err = audit
        .record(
            &mut tx,
            ActivityRecord::new(Actor::system(), "Bad Action"),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AuditError::Invalid(_)), "{err}");
    drop(tx);
    db.cleanup().await;
}

#[tokio::test]
async fn activity_filters_and_paging() {
    let db = Db::new().await;
    let audit = AuditService::new(db.pool.clone());
    let alice = Actor::user(Uuid::new_v4());
    let bob = Actor::user(Uuid::new_v4());
    let cs = Uuid::new_v4();
    let mut tx = db.pool.begin().await.unwrap();
    audit
        .record_batch(
            &mut tx,
            vec![
                update(alice, "k1", "a"),
                update(bob, "k1", "b"),
                update(alice, "k2", "c"),
                (
                    ActivityRecord::new(Actor::anonymous(), actions::ITEM_CREATE)
                        .item("page", "p1")
                        .change_set(Some(cs))
                        .ip(Some("10.0.0.9".into()))
                        .summary(json!({"fields": ["title"]})),
                    None,
                ),
                (
                    ActivityRecord::new(alice, actions::SCHEMA_APPLY).item("$schema", "page"),
                    None,
                ),
            ],
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let list = |f: ActivityFilter| {
        let audit = audit.clone();
        async move {
            audit
                .list_activity(
                    &f,
                    Page {
                        total_count: true,
                        ..Page::default()
                    },
                )
                .await
                .unwrap()
        }
    };
    let (all, total) = list(ActivityFilter::default()).await;
    assert_eq!(total, Some(5));
    assert!(all.windows(2).all(|w| w[0].id > w[1].id), "newest first");
    assert_eq!(all[0].action, "schema.apply");
    assert!(all[1].revision_id.is_none());
    assert!(all[2].revision_id.is_some());

    let (rows, _) = list(ActivityFilter {
        collection: Some("article".into()),
        item_key: Some("k1".into()),
        ..Default::default()
    })
    .await;
    assert_eq!(rows.len(), 2);
    let (rows, _) = list(ActivityFilter {
        actor_id: Some(alice.id),
        ..Default::default()
    })
    .await;
    assert_eq!(rows.len(), 3);
    let (rows, _) = list(ActivityFilter {
        actor_kind: Some(ActorKind::Anonymous),
        ..Default::default()
    })
    .await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].ip.as_deref(), Some("10.0.0.9"));
    assert_eq!(rows[0].change_set_id, Some(cs));
    assert_eq!(rows[0].summary, json!({"fields": ["title"]}));
    let (rows, _) = list(ActivityFilter {
        action: Some("item.*".into()),
        ..Default::default()
    })
    .await;
    assert_eq!(rows.len(), 4);
    let (rows, _) = list(ActivityFilter {
        action: Some("item.update".into()),
        ..Default::default()
    })
    .await;
    assert_eq!(rows.len(), 3);
    let (rows, _) = list(ActivityFilter {
        change_set_id: Some(cs),
        ..Default::default()
    })
    .await;
    assert_eq!(rows.len(), 1);
    let (rows, _) = list(ActivityFilter {
        since: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
        ..Default::default()
    })
    .await;
    assert!(rows.is_empty());
    let (rows, _) = list(ActivityFilter {
        until: Some(chrono::Utc::now() + chrono::Duration::hours(1)),
        ..Default::default()
    })
    .await;
    assert_eq!(rows.len(), 5);

    // paging
    let (page2, total) = audit
        .list_activity(
            &ActivityFilter::default(),
            Page {
                limit: 2,
                offset: 2,
                total_count: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(total, None);
    assert_eq!(
        page2.iter().map(|a| a.id).collect::<Vec<_>>(),
        all[2..4].iter().map(|a| a.id).collect::<Vec<_>>()
    );
    // bad prefix / paging
    assert!(
        audit
            .list_activity(
                &ActivityFilter {
                    action: Some("%.*".into()),
                    ..Default::default()
                },
                Page::default()
            )
            .await
            .is_err()
    );
    assert!(
        audit
            .list_activity(
                &ActivityFilter::default(),
                Page {
                    limit: 5000,
                    ..Page::default()
                }
            )
            .await
            .is_err()
    );
    db.cleanup().await;
}
