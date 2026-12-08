//! Migrations owned by this crate.
//!
//! They are deliberately NOT run through the workspace sqlx migrator (whose
//! `_sqlx_migrations` table belongs to `ochna-db`). Each step is idempotent SQL
//! embedded in the binary and recorded in `ochna_auth_migrations
//! (name, applied_at, checksum)`.
//!
//! [`migrate`] runs everything in ONE transaction holding a transaction-level
//! advisory lock, so two nodes starting at the same time serialise: the second
//! one waits, sees every step recorded and does nothing. DDL is transactional in
//! PostgreSQL, so a failing step leaves no partial state.

use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::error::{AuthError, Result};

/// 'ochnauth' in ASCII; the key of the advisory lock.
const ADVISORY_LOCK_KEY: i64 = 0x6f63_686e_6175_7468;

/// One embedded step.
#[derive(Debug, Clone, Copy)]
pub struct Step {
    pub name: &'static str,
    pub sql: &'static str,
}

/// All steps, in order. Never edit a released step: append a new one (an edit
/// changes its checksum and `migrate` refuses to continue).
pub const STEPS: &[Step] = &[
    Step {
        name: "0001_roles_users",
        sql: include_str!("../migrations/0001_roles_users.sql"),
    },
    Step {
        name: "0002_permissions",
        sql: include_str!("../migrations/0002_permissions.sql"),
    },
    Step {
        name: "0003_tokens",
        sql: include_str!("../migrations/0003_tokens.sql"),
    },
    Step {
        name: "0004_agents",
        sql: include_str!("../migrations/0004_agents.sql"),
    },
    Step {
        name: "0005_publish_action",
        sql: include_str!("../migrations/0005_publish_action.sql"),
    },
    Step {
        name: "0006_approvers_and_budgets",
        sql: include_str!("../migrations/0006_approvers_and_budgets.sql"),
    },
];

/// Hex sha256 of a step's SQL.
pub fn checksum(sql: &str) -> String {
    Sha256::digest(sql.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Apply all pending steps. Returns the names of the steps applied by this call.
pub async fn migrate(pool: &PgPool) -> Result<Vec<&'static str>> {
    let mut tx = pool.begin().await?;

    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(ADVISORY_LOCK_KEY)
        .execute(&mut *tx)
        .await?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS ochna_auth_migrations (\
            name       text        PRIMARY KEY, \
            applied_at timestamptz NOT NULL DEFAULT now(), \
            checksum   text        NOT NULL)",
    )
    .execute(&mut *tx)
    .await?;

    let applied: Vec<(String, String)> =
        sqlx::query_as("SELECT name, checksum FROM ochna_auth_migrations")
            .fetch_all(&mut *tx)
            .await?;

    let mut newly = Vec::new();
    for step in STEPS {
        let sum = checksum(step.sql);
        if let Some((_, recorded)) = applied.iter().find(|(n, _)| n == step.name) {
            if *recorded != sum {
                return Err(AuthError::Migration(format!(
                    "step {} was modified after being applied (checksum mismatch)",
                    step.name
                )));
            }
            continue;
        }
        sqlx::raw_sql(step.sql)
            .execute(&mut *tx)
            .await
            .map_err(|e| AuthError::Migration(format!("step {} failed: {e}", step.name)))?;
        sqlx::query("INSERT INTO ochna_auth_migrations (name, checksum) VALUES ($1, $2)")
            .bind(step.name)
            .bind(&sum)
            .execute(&mut *tx)
            .await?;
        newly.push(step.name);
    }

    // Unknown applied steps mean a newer binary ran against this database.
    for (name, _) in &applied {
        if !STEPS.iter().any(|s| s.name == name) {
            tracing::warn!(step = %name, "database has an auth migration this binary does not know");
        }
    }

    tx.commit().await?;
    if !newly.is_empty() {
        tracing::info!(steps = ?newly, "applied ochna-auth migrations");
    }
    Ok(newly)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_names_are_unique_ordered_and_nonempty() {
        let names: Vec<_> = STEPS.iter().map(|s| s.name).collect();
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(names, sorted, "steps must be unique and sorted by name");
        assert!(STEPS.iter().all(|s| !s.sql.trim().is_empty()));
    }

    #[test]
    fn checksum_is_stable_hex() {
        assert_eq!(
            checksum("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
