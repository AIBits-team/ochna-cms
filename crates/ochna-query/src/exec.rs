//! Execution of compiled statements.

use ochna_schema::SchemaSnapshot;
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Row, postgres::PgRow};

use crate::{
    coerce::Bind,
    compile::{Compiled, OpKind, compile},
    error::{QueryError, Result},
    filter::VarContext,
    ir::{Operation, Output, Record, Scope},
};

/// Compile and run `op`. Writes use `RETURNING`, so [`Output::rows`] holds the
/// rows that were created / updated / deleted (readable fields only); an
/// update or delete that matches nothing (including rows hidden by the scope
/// filter) returns zero rows and no error.
///
/// A multi-row create is a single `INSERT` statement, which PostgreSQL
/// executes atomically: if any row is rejected, none is inserted.
pub async fn execute(
    pool: &PgPool,
    schema: &SchemaSnapshot,
    op: Operation,
    scope: Scope,
    vars: VarContext,
) -> Result<Output> {
    let compiled = compile(schema, &op, &scope, &vars)?;
    run(pool, &compiled).await
}

/// Like [`execute`], but on an existing connection or transaction
/// (`&mut *tx`). Nothing is committed here: the caller owns the transaction,
/// so it can run follow-up checks on the written rows (for example the
/// enforcement point's post-write scope and validation checks) and roll
/// everything back if one fails.
pub async fn execute_in(
    conn: &mut PgConnection,
    schema: &SchemaSnapshot,
    op: Operation,
    scope: Scope,
    vars: VarContext,
) -> Result<Output> {
    let compiled = compile(schema, &op, &scope, &vars)?;
    run_in(conn, &compiled).await
}

/// Run an already compiled statement on an existing connection or
/// transaction. A read with `total_count` runs its two statements one after
/// the other on `conn`; they see one snapshot when `conn` is inside a
/// `REPEATABLE READ` (or stricter) transaction.
pub async fn run_in(conn: &mut PgConnection, c: &Compiled) -> Result<Output> {
    let rows = decode(bind_all(&c.sql, &c.binds).fetch_all(&mut *conn).await?)?;
    let total_count = match (c.kind, &c.count) {
        (OpKind::Read, Some(count)) => {
            let total: i64 = bind_all(&count.sql, &count.binds)
                .fetch_one(&mut *conn)
                .await?
                .try_get(0)?;
            Some(u64::try_from(total).unwrap_or(0))
        }
        _ => None,
    };
    Ok(Output { rows, total_count })
}

/// Run an already compiled statement.
pub async fn run(pool: &PgPool, c: &Compiled) -> Result<Output> {
    match (c.kind, &c.count) {
        (OpKind::Read, Some(count)) => {
            // Rows and count from one snapshot of the data.
            let mut tx = pool
                .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .await?;
            let rows = bind_all(&c.sql, &c.binds).fetch_all(&mut *tx).await?;
            let total: i64 = bind_all(&count.sql, &count.binds)
                .fetch_one(&mut *tx)
                .await?
                .try_get(0)?;
            tx.commit().await?;
            Ok(Output {
                rows: decode(rows)?,
                total_count: Some(u64::try_from(total).unwrap_or(0)),
            })
        }
        _ => {
            let rows = bind_all(&c.sql, &c.binds).fetch_all(pool).await?;
            Ok(Output {
                rows: decode(rows)?,
                total_count: None,
            })
        }
    }
}

/// A query with the binds of a compiled statement attached.
pub type PgQuery<'q> = sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>;

/// `sql` only ever comes from `compile`: quoted identifiers from the schema
/// snapshot and `$n` placeholders, never user values.
pub fn bind_all<'q>(sql: &str, binds: &'q [Bind]) -> PgQuery<'q> {
    let mut q = sqlx::query(AssertSqlSafe(sql.to_string()));
    for b in binds {
        q = match b {
            Bind::Text(s) | Bind::Numeric(s) | Bind::Timestamp(s) => q.bind(s.as_str()),
            Bind::I64(i) => q.bind(*i),
            Bind::Bool(v) => q.bind(*v),
            Bind::Uuid(u) => q.bind(*u),
            Bind::UuidArray(u) => q.bind(u.as_slice()),
            Bind::Json(j) => q.bind(j),
            Bind::Null(ty) => {
                use ochna_schema::FieldType as T;
                match ty {
                    T::String | T::Text | T::Decimal | T::Timestamp => q.bind(None::<&str>),
                    T::Integer | T::Bigint => q.bind(None::<i64>),
                    T::Boolean => q.bind(None::<bool>),
                    T::Uuid => q.bind(None::<uuid::Uuid>),
                    T::Json => q.bind(None::<serde_json::Value>),
                }
            }
        };
    }
    q
}

fn decode(rows: Vec<PgRow>) -> Result<Vec<Record>> {
    rows.iter()
        .map(|r| match r.try_get::<serde_json::Value, _>(0)? {
            serde_json::Value::Object(m) => Ok(m),
            other => Err(QueryError::Internal(format!(
                "row was not a JSON object: {other}"
            ))),
        })
        .collect()
}
