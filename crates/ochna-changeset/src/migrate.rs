//! Migrations owned by this crate, following the pattern of `ochna-auth`:
//! idempotent SQL steps embedded in the binary, recorded with a checksum in
//! this crate's own table `ochna_changeset_migrations`, applied in ONE
//! transaction under a transaction-level advisory lock (with a key of its
//! own), so concurrent node start-ups serialise and a failing step leaves no
//! partial state.

use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::error::{ChangeSetError, Result};

/// 'ochnachg' in ASCII; the key of the advisory lock.
const ADVISORY_LOCK_KEY: i64 = 0x6f63_686e_6163_6867;

/// One embedded step.
#[derive(Debug, Clone, Copy)]
pub struct Step {
    pub name: &'static str,
    pub sql: &'static str,
}

/// All steps, in order. Never edit a released step: append a new one.
pub const STEPS: &[Step] = &[Step {
    name: "0001_change_sets",
    sql: include_str!("../migrations/0001_change_sets.sql"),
}];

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
        "CREATE TABLE IF NOT EXISTS ochna_changeset_migrations (\
            name       text        PRIMARY KEY, \
            applied_at timestamptz NOT NULL DEFAULT now(), \
            checksum   text        NOT NULL)",
    )
    .execute(&mut *tx)
    .await?;
    let applied: Vec<(String, String)> =
        sqlx::query_as("SELECT name, checksum FROM ochna_changeset_migrations")
            .fetch_all(&mut *tx)
            .await?;

    let mut newly = Vec::new();
    for step in STEPS {
        let sum = checksum(step.sql);
        if let Some((_, recorded)) = applied.iter().find(|(n, _)| n == step.name) {
            if *recorded != sum {
                return Err(ChangeSetError::Internal(format!(
                    "change set migration {} was modified after being applied (checksum mismatch)",
                    step.name
                )));
            }
            continue;
        }
        sqlx::raw_sql(step.sql)
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                ChangeSetError::Internal(format!("change set migration {} failed: {e}", step.name))
            })?;
        sqlx::query("INSERT INTO ochna_changeset_migrations (name, checksum) VALUES ($1, $2)")
            .bind(step.name)
            .bind(&sum)
            .execute(&mut *tx)
            .await?;
        newly.push(step.name);
    }
    for (name, _) in &applied {
        if !STEPS.iter().any(|s| s.name == name) {
            tracing::warn!(step = %name, "database has a change set migration this binary does not know");
        }
    }
    tx.commit().await?;
    if !newly.is_empty() {
        tracing::info!(steps = ?newly, "applied ochna-changeset migrations");
    }
    Ok(newly)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_unique_sorted_and_nonempty() {
        let names: Vec<_> = STEPS.iter().map(|s| s.name).collect();
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(names, sorted);
        assert!(STEPS.iter().all(|s| !s.sql.trim().is_empty()));
    }

    #[test]
    fn lock_key_differs_from_the_other_crates() {
        // ochna-auth uses 'ochnauth', the schema service 'ochnaDL1'.
        assert_ne!(ADVISORY_LOCK_KEY, 0x6f63_686e_6175_7468);
        assert_ne!(ADVISORY_LOCK_KEY, ochna_schema::service::DDL_LOCK_KEY);
    }
}
