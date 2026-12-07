//! [`AuditService`]: append to the log inside the caller's transaction, and
//! read it back.

use std::collections::HashMap;

use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool, Postgres, QueryBuilder, Row, postgres::PgRow};
use uuid::Uuid;

use crate::{
    error::{AuditError, Result},
    model::{
        Activity, ActivityFilter, ActivityRecord, Actor, ActorKind, Page, Recorded, Revision,
        RevisionRecord,
    },
};

/// The columns [`revision_row`] reads (a macro so it can be `concat!`ed into
/// static SQL, which sqlx requires).
macro_rules! revision_select {
    () => {
        "SELECT r.id, r.activity_id, r.collection, r.item_key, r.version, \
            r.data, r.delta, a.at, a.action, a.actor_kind, a.actor_id, a.on_behalf_of \
         FROM ochna_revisions r JOIN ochna_activity a ON a.id = r.activity_id"
    };
}

/// Writes and reads the activity log and revisions. Cheap to clone.
#[derive(Clone)]
pub struct AuditService {
    pool: PgPool,
}

impl AuditService {
    /// A service on `pool`. [`crate::migrate`] must have run.
    pub fn new(pool: PgPool) -> Self {
        AuditService { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    // ------------------------------------------------------------ writes

    /// Append one activity and, optionally, the revision it produced.
    ///
    /// `conn` must be the transaction that performs the change itself (pass
    /// `&mut tx`), so that the log and the change commit or roll back
    /// together: a rolled-back write leaves no trace in the log.
    ///
    /// The revision's version is the item's latest version + 1. Callers must
    /// hold a lock that serialises writers of the same item (the row lock of
    /// the `UPDATE`/`DELETE` does it for items, the DDL advisory lock for
    /// schema changes); otherwise a concurrent writer fails on the
    /// `(collection, item_key, version)` unique constraint, never silently.
    pub async fn record(
        &self,
        conn: &mut PgConnection,
        activity: ActivityRecord,
        revision: Option<RevisionRecord>,
    ) -> Result<Recorded> {
        let mut out = self.record_batch(conn, vec![(activity, revision)]).await?;
        out.pop()
            .ok_or_else(|| AuditError::Invalid("nothing was recorded".into()))
    }

    /// [`Self::record`] for many entries in three statements, whatever their
    /// number (bulk writes record one activity per item). The result is in the
    /// input order.
    pub async fn record_batch(
        &self,
        conn: &mut PgConnection,
        entries: Vec<(ActivityRecord, Option<RevisionRecord>)>,
    ) -> Result<Vec<Recorded>> {
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        for (a, _) in &entries {
            a.validate()?;
        }
        let n = i32::try_from(entries.len())
            .map_err(|_| AuditError::Invalid("too many audit entries".into()))?;

        // Ids first, so revisions can reference their activity without relying
        // on the order of RETURNING.
        let mut ids: Vec<i64> = sqlx::query_scalar(
            "SELECT nextval(pg_get_serial_sequence('ochna_activity', 'id')) \
             FROM generate_series(1, $1)",
        )
        .bind(n)
        .fetch_all(&mut *conn)
        .await?;
        ids.sort_unstable();

        let mut activity_rows = Vec::with_capacity(entries.len());
        let mut revision_rows = Vec::new();
        for (ord, ((a, r), id)) in entries.iter().zip(&ids).enumerate() {
            activity_rows.push(json!({
                "id": id,
                "actor_kind": a.actor.kind.as_str(),
                "actor_id": a.actor.id,
                "on_behalf_of": a.actor.on_behalf_of,
                "action": a.action,
                "collection": a.collection,
                "item_key": a.item_key,
                "change_set_id": a.change_set_id,
                "ip": a.ip,
                "summary": if a.summary.is_null() { json!({}) } else { a.summary.clone() },
            }));
            if let Some(r) = r {
                revision_rows.push(json!({
                    "ord": ord,
                    "activity_id": id,
                    "collection": r.collection,
                    "item_key": r.item_key,
                    "data": r.data,
                    "delta": r.delta,
                }));
            }
        }

        sqlx::query(
            "INSERT INTO ochna_activity \
                (id, actor_kind, actor_id, on_behalf_of, action, collection, item_key, \
                 change_set_id, ip, summary) \
             SELECT id, actor_kind, actor_id, on_behalf_of, action, collection, item_key, \
                    change_set_id, ip, summary \
             FROM jsonb_to_recordset($1) AS r(id bigint, actor_kind text, actor_id uuid, \
                  on_behalf_of uuid, action text, collection text, item_key text, \
                  change_set_id uuid, ip text, summary jsonb)",
        )
        .bind(Value::Array(activity_rows))
        .execute(&mut *conn)
        .await?;

        let mut revisions: HashMap<i64, (i64, i32)> = HashMap::new();
        if !revision_rows.is_empty() {
            // Several revisions of one item in one batch get consecutive versions.
            let rows = sqlx::query(
                "INSERT INTO ochna_revisions (activity_id, collection, item_key, version, data, delta) \
                 SELECT r.activity_id, r.collection, r.item_key, \
                        COALESCE((SELECT max(v.version) FROM ochna_revisions v \
                                  WHERE v.collection = r.collection AND v.item_key = r.item_key), 0) \
                        + (row_number() OVER (PARTITION BY r.collection, r.item_key ORDER BY r.ord))::int, \
                        NULLIF(r.data, 'null'::jsonb), NULLIF(r.delta, 'null'::jsonb) \
                 FROM jsonb_to_recordset($1) AS r(ord int, activity_id bigint, collection text, \
                      item_key text, data jsonb, delta jsonb) \
                 RETURNING id, activity_id, version",
            )
            .bind(Value::Array(revision_rows))
            .fetch_all(&mut *conn)
            .await?;
            for row in rows {
                revisions.insert(
                    row.try_get("activity_id")?,
                    (row.try_get("id")?, row.try_get("version")?),
                );
            }
        }

        Ok(ids
            .into_iter()
            .map(|id| {
                let rev = revisions.get(&id);
                Recorded {
                    activity_id: id,
                    revision_id: rev.map(|r| r.0),
                    version: rev.map(|r| r.1),
                }
            })
            .collect())
    }

    /// The data of the latest revision of each of `keys` (keys without a
    /// revision, or whose latest revision is a delete, are absent). Run it on
    /// the writing transaction to diff against what was there before.
    pub async fn latest_data(
        &self,
        conn: &mut PgConnection,
        collection: &str,
        keys: &[String],
    ) -> Result<HashMap<String, Map<String, Value>>> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(String, Option<Value>)> = sqlx::query_as(
            "SELECT DISTINCT ON (item_key) item_key, data FROM ochna_revisions \
             WHERE collection = $1 AND item_key = ANY($2) \
             ORDER BY item_key, version DESC",
        )
        .bind(collection)
        .bind(keys)
        .fetch_all(&mut *conn)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(k, d)| match d {
                Some(Value::Object(m)) => Some((k, m)),
                _ => None,
            })
            .collect())
    }

    // ------------------------------------------------------------- reads

    /// Activities matching `filter`, newest first, and the total when asked.
    pub async fn list_activity(
        &self,
        filter: &ActivityFilter,
        page: Page,
    ) -> Result<(Vec<Activity>, Option<i64>)> {
        page.validate()?;
        let mut q = QueryBuilder::<Postgres>::new(
            "SELECT a.id, a.at, a.actor_kind, a.actor_id, a.on_behalf_of, a.action, a.collection, \
                    a.item_key, a.change_set_id, a.ip, a.summary, \
                    (SELECT r.id FROM ochna_revisions r WHERE r.activity_id = a.id \
                     ORDER BY r.id LIMIT 1) AS revision_id \
             FROM ochna_activity a WHERE TRUE",
        );
        push_filter(&mut q, filter)?;
        q.push(" ORDER BY a.id DESC LIMIT ")
            .push_bind(page.limit)
            .push(" OFFSET ")
            .push_bind(page.offset);
        let rows = q.build().fetch_all(&self.pool).await?;
        let data = rows.iter().map(activity_row).collect::<Result<Vec<_>>>()?;

        let total = if page.total_count {
            let mut c =
                QueryBuilder::<Postgres>::new("SELECT count(*) FROM ochna_activity a WHERE TRUE");
            push_filter(&mut c, filter)?;
            Some(c.build_query_scalar::<i64>().fetch_one(&self.pool).await?)
        } else {
            None
        };
        Ok((data, total))
    }

    /// Revisions of one item, newest first, and the total when asked.
    pub async fn list_revisions(
        &self,
        collection: &str,
        item_key: &str,
        page: Page,
    ) -> Result<(Vec<Revision>, Option<i64>)> {
        page.validate()?;
        let rows = sqlx::query(concat!(
            revision_select!(),
            " WHERE r.collection = $1 AND r.item_key = $2 \
             ORDER BY r.version DESC LIMIT $3 OFFSET $4"
        ))
        .bind(collection)
        .bind(item_key)
        .bind(page.limit)
        .bind(page.offset)
        .fetch_all(&self.pool)
        .await?;
        let data = rows.iter().map(revision_row).collect::<Result<Vec<_>>>()?;
        let total = if page.total_count {
            Some(
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM ochna_revisions WHERE collection = $1 AND item_key = $2",
                )
                .bind(collection)
                .bind(item_key)
                .fetch_one(&self.pool)
                .await?,
            )
        } else {
            None
        };
        Ok((data, total))
    }

    /// One revision by id.
    pub async fn get_revision(&self, id: i64) -> Result<Option<Revision>> {
        let row = sqlx::query(concat!(revision_select!(), " WHERE r.id = $1"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(revision_row).transpose()
    }
}

fn push_filter(q: &mut QueryBuilder<Postgres>, f: &ActivityFilter) -> Result<()> {
    if let Some(c) = &f.collection {
        q.push(" AND a.collection = ").push_bind(c.clone());
    }
    if let Some(k) = &f.item_key {
        q.push(" AND a.item_key = ").push_bind(k.clone());
    }
    if let Some(id) = f.actor_id {
        q.push(" AND a.actor_id = ").push_bind(id);
    }
    if let Some(k) = f.actor_kind {
        q.push(" AND a.actor_kind = ").push_bind(k.as_str());
    }
    if let Some(action) = &f.action {
        match action.strip_suffix(".*") {
            Some(prefix) => {
                if !prefix
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.')
                    || prefix.is_empty()
                {
                    return Err(AuditError::Invalid(format!(
                        "action filter '{action}' is not a valid prefix"
                    )));
                }
                // The prefix holds no LIKE metacharacters except '_', which we escape.
                q.push(" AND a.action LIKE ")
                    .push_bind(format!("{}.%", prefix.replace('_', "\\_")));
            }
            None => {
                q.push(" AND a.action = ").push_bind(action.clone());
            }
        }
    }
    if let Some(cs) = f.change_set_id {
        q.push(" AND a.change_set_id = ").push_bind(cs);
    }
    if let Some(t) = f.since {
        q.push(" AND a.at >= ").push_bind(t);
    }
    if let Some(t) = f.until {
        q.push(" AND a.at < ").push_bind(t);
    }
    Ok(())
}

fn actor(row: &PgRow) -> Result<Actor> {
    let kind: String = row.try_get("actor_kind")?;
    Ok(Actor {
        kind: ActorKind::parse(&kind)
            .ok_or_else(|| AuditError::Invalid(format!("stored actor kind '{kind}'")))?,
        id: row.try_get::<Uuid, _>("actor_id")?,
        on_behalf_of: row.try_get("on_behalf_of")?,
    })
}

fn activity_row(row: &PgRow) -> Result<Activity> {
    Ok(Activity {
        id: row.try_get("id")?,
        at: row.try_get("at")?,
        actor: actor(row)?,
        action: row.try_get("action")?,
        collection: row.try_get("collection")?,
        item: row.try_get("item_key")?,
        change_set_id: row.try_get("change_set_id")?,
        ip: row.try_get("ip")?,
        summary: row.try_get("summary")?,
        revision_id: row.try_get("revision_id")?,
    })
}

fn revision_row(row: &PgRow) -> Result<Revision> {
    Ok(Revision {
        id: row.try_get("id")?,
        activity_id: row.try_get("activity_id")?,
        collection: row.try_get("collection")?,
        item: row.try_get("item_key")?,
        version: row.try_get("version")?,
        data: row.try_get("data")?,
        delta: row.try_get("delta")?,
        at: row.try_get("at")?,
        action: row.try_get("action")?,
        actor: actor(row)?,
    })
}
