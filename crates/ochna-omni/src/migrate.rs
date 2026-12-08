//! Migrations owned by this crate, same pattern as `ochna-audit`: idempotent
//! SQL embedded in the binary, recorded in `ochna_omni_migrations`, applied
//! under a transaction-level advisory lock so nodes starting together
//! serialise.

use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::error::{OmniError, Result};

/// 'ochnaomn' in ASCII; the advisory lock key (distinct from the other crates).
const ADVISORY_LOCK_KEY: i64 = 0x6f63_686e_616f_6d6e;

/// One embedded step.
#[derive(Debug, Clone, Copy)]
pub struct Step {
    pub name: &'static str,
    pub sql: &'static str,
}

/// All steps, in order. Never edit a released step: append a new one.
pub const STEPS: &[Step] = &[Step {
    name: "0001_omni",
    sql: include_str!("../migrations/0001_omni.sql"),
}];

/// Hex sha256 of a step's SQL.
pub fn checksum(sql: &str) -> String {
    Sha256::digest(sql.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Apply all pending steps; returns the names applied by this call.
pub async fn migrate(pool: &PgPool) -> Result<Vec<&'static str>> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(ADVISORY_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS ochna_omni_migrations (\
            name       text        PRIMARY KEY, \
            applied_at timestamptz NOT NULL DEFAULT now(), \
            checksum   text        NOT NULL)",
    )
    .execute(&mut *tx)
    .await?;
    let applied: Vec<(String, String)> =
        sqlx::query_as("SELECT name, checksum FROM ochna_omni_migrations")
            .fetch_all(&mut *tx)
            .await?;
    let mut newly = Vec::new();
    for step in STEPS {
        let sum = checksum(step.sql);
        if let Some((_, recorded)) = applied.iter().find(|(n, _)| n == step.name) {
            if *recorded != sum {
                return Err(OmniError::Internal(format!(
                    "migration step {} was modified after being applied",
                    step.name
                )));
            }
            continue;
        }
        sqlx::raw_sql(step.sql)
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                OmniError::Internal(format!("migration step {} failed: {e}", step.name))
            })?;
        sqlx::query("INSERT INTO ochna_omni_migrations (name, checksum) VALUES ($1, $2)")
            .bind(step.name)
            .bind(&sum)
            .execute(&mut *tx)
            .await?;
        newly.push(step.name);
    }
    tx.commit().await?;
    if !newly.is_empty() {
        tracing::info!(steps = ?newly, "applied ochna-omni migrations");
    }
    Ok(newly)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_key_spells_ochnaomn() {
        assert_eq!(&ADVISORY_LOCK_KEY.to_be_bytes(), b"ochnaomn");
    }

    #[test]
    fn steps_are_sorted_and_nonempty() {
        let names: Vec<_> = STEPS.iter().map(|s| s.name).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
        assert!(STEPS.iter().all(|s| !s.sql.trim().is_empty()));
    }
}
