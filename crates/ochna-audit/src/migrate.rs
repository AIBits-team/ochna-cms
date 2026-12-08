//! Migrations owned by this crate.
//!
//! Same pattern as `ochna-auth`: idempotent SQL embedded in the binary and
//! recorded in `ochna_audit_migrations (name, applied_at, checksum)`, NOT in
//! the workspace sqlx migrator (whose `_sqlx_migrations` table belongs to
//! `ochna-db`).
//!
//! [`migrate`] runs everything in ONE transaction holding a transaction-level
//! advisory lock (a key of its own), so two nodes starting at the same time
//! serialise: the second one waits, sees every step recorded and does nothing.

use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::error::{AuditError, Result};

/// 'ochnaudt' in ASCII; the key of the advisory lock (distinct from the auth
/// and schema keys).
const ADVISORY_LOCK_KEY: i64 = 0x6f63_686e_6175_6474;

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
        name: "0001_activity_revisions",
        sql: include_str!("../migrations/0001_activity_revisions.sql"),
    },
    Step {
        name: "0002_item_drafts",
        sql: include_str!("../migrations/0002_item_drafts.sql"),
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
        "CREATE TABLE IF NOT EXISTS ochna_audit_migrations (\
            name       text        PRIMARY KEY, \
            applied_at timestamptz NOT NULL DEFAULT now(), \
            checksum   text        NOT NULL)",
    )
    .execute(&mut *tx)
    .await?;

    let applied: Vec<(String, String)> =
        sqlx::query_as("SELECT name, checksum FROM ochna_audit_migrations")
            .fetch_all(&mut *tx)
            .await?;

    let mut newly = Vec::new();
    for step in STEPS {
        let sum = checksum(step.sql);
        if let Some((_, recorded)) = applied.iter().find(|(n, _)| n == step.name) {
            if *recorded != sum {
                return Err(AuditError::Migration(format!(
                    "step {} was modified after being applied (checksum mismatch)",
                    step.name
                )));
            }
            continue;
        }
        sqlx::raw_sql(step.sql)
            .execute(&mut *tx)
            .await
            .map_err(|e| AuditError::Migration(format!("step {} failed: {e}", step.name)))?;
        sqlx::query("INSERT INTO ochna_audit_migrations (name, checksum) VALUES ($1, $2)")
            .bind(step.name)
            .bind(&sum)
            .execute(&mut *tx)
            .await?;
        newly.push(step.name);
    }

    for (name, _) in &applied {
        if !STEPS.iter().any(|s| s.name == name) {
            tracing::warn!(step = %name, "database has an audit migration this binary does not know");
        }
    }

    tx.commit().await?;
    if !newly.is_empty() {
        tracing::info!(steps = ?newly, "applied ochna-audit migrations");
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
    fn lock_key_is_distinct_from_the_other_crates() {
        // ochna-auth 'ochnauth', ochna-schema DDL 'ochnaDL1'
        assert_ne!(ADVISORY_LOCK_KEY, 0x6f63_686e_6175_7468);
        assert_ne!(ADVISORY_LOCK_KEY, 0x6f63_686e_6144_4c31);
        assert_eq!(&ADVISORY_LOCK_KEY.to_be_bytes(), b"ochnaudt");
    }
}
