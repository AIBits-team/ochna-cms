mod common;

use common::TestDb;
use ochna_auth::{AuthError, MIGRATION_STEPS, migrate};

async fn tables(pool: &sqlx::PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name LIKE 'ochna\\_%' ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn creates_all_tables_and_is_idempotent() {
    let db = TestDb::create().await;
    let pool = db.pool(2).await;

    let applied = migrate(&pool).await.unwrap();
    assert_eq!(applied.len(), MIGRATION_STEPS.len());
    assert_eq!(
        tables(&pool).await,
        [
            "ochna_agent_tokens",
            "ochna_agent_usage",
            "ochna_agents",
            "ochna_api_tokens",
            "ochna_auth_migrations",
            "ochna_permissions",
            "ochna_refresh_tokens",
            "ochna_roles",
            "ochna_users"
        ]
    );

    // Second run: nothing to do, nothing changes.
    assert!(migrate(&pool).await.unwrap().is_empty());
    let rows: i64 = common::count(&pool, "SELECT count(*) FROM ochna_auth_migrations").await;
    assert_eq!(rows as usize, MIGRATION_STEPS.len());

    // It does not use (or create) the workspace sqlx migrator table.
    let sqlx_table: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!sqlx_table);
    db.cleanup().await;
}

#[tokio::test]
async fn concurrent_startup_is_safe() {
    let db = TestDb::create().await;
    // Separate pools, like separate nodes.
    let mut handles = vec![];
    for _ in 0..6 {
        let pool = db.pool(2).await;
        handles.push(tokio::spawn(async move { migrate(&pool).await }));
    }
    let mut total_applied = 0;
    for h in handles {
        total_applied += h
            .await
            .unwrap()
            .expect("concurrent migrate must not fail")
            .len();
    }
    // Every step was applied exactly once across all nodes.
    assert_eq!(total_applied, MIGRATION_STEPS.len());
    let pool = db.pool(1).await;
    assert_eq!(
        common::count(&pool, "SELECT count(*) FROM ochna_auth_migrations").await as usize,
        MIGRATION_STEPS.len()
    );
    db.cleanup().await;
}

#[tokio::test]
async fn checksum_mismatch_is_detected() {
    let db = TestDb::create().await;
    let pool = db.pool(2).await;
    migrate(&pool).await.unwrap();
    sqlx::query("UPDATE ochna_auth_migrations SET checksum = 'tampered' WHERE name = $1")
        .bind(MIGRATION_STEPS[0].name)
        .execute(&pool)
        .await
        .unwrap();
    let err = migrate(&pool).await.unwrap_err();
    assert!(matches!(err, AuthError::Migration(_)), "{err:?}");
    assert_eq!(err.code(), "migration_failed");
    db.cleanup().await;
}

#[tokio::test]
async fn schema_constraints_hold_at_database_level() {
    let db = TestDb::create().await;
    let pool = db.pool(2).await;
    migrate(&pool).await.unwrap();

    // lower-case email invariant, even for writers that bypass the crate
    let r = sqlx::query("INSERT INTO ochna_users (email) VALUES ('Mixed@Case.com')")
        .execute(&pool)
        .await;
    assert!(r.is_err());
    sqlx::query("INSERT INTO ochna_users (email) VALUES ('a@b.co')")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        sqlx::query("INSERT INTO ochna_users (email) VALUES ('a@b.co')")
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("INSERT INTO ochna_users (email, status) VALUES ('c@d.co', 'bogus')")
            .execute(&pool)
            .await
            .is_err()
    );

    // permissions: unique even for the Public role (NULL role_id)
    sqlx::query(
        "INSERT INTO ochna_permissions (role_id, collection, action) VALUES (NULL, 'a', 'read')",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        sqlx::query(
            "INSERT INTO ochna_permissions (role_id, collection, action) VALUES (NULL, 'a', 'read')"
        )
        .execute(&pool)
        .await
        .is_err(),
        "duplicate Public permission must be rejected"
    );
    // different action is fine
    sqlx::query(
        "INSERT INTO ochna_permissions (role_id, collection, action) VALUES (NULL, 'a', 'update')",
    )
    .execute(&pool)
    .await
    .unwrap();
    // invalid action / non-object filter rejected
    assert!(
        sqlx::query(
            "INSERT INTO ochna_permissions (role_id, collection, action) VALUES (NULL, 'b', 'drop')"
        )
        .execute(&pool)
        .await
        .is_err()
    );
    assert!(
        sqlx::query(
            "INSERT INTO ochna_permissions (role_id, collection, action, filter) \
             VALUES (NULL, 'b', 'read', '[1]'::jsonb)"
        )
        .execute(&pool)
        .await
        .is_err()
    );
    db.cleanup().await;
}
