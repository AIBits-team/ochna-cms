//! The verifier: the ledger against the database, the registry against the
//! physical tables, the nodes against each other.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    time::Duration,
};

use serde_json::Value;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};

use crate::{
    api::{Api, Res, Row as ApiRow},
    ledger::{Op, Outcome, State, step},
    model::{ALL_DATA, FLEX},
    schema::{SchemaEvent, Tri, expected},
    state::Shared,
};

pub async fn connect(url: &str) -> Result<PgConnection, String> {
    match tokio::time::timeout(Duration::from_secs(3), PgConnection::connect(url)).await {
        Err(_) => Err("connect timeout".into()),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(c)) => Ok(c),
    }
}

/// The version counter of the registry.
pub async fn db_version(url: &str) -> Result<i64, String> {
    let mut c = connect(url).await?;
    sqlx::query_scalar::<_, i64>("SELECT version FROM ochna_schema_counter")
        .fetch_one(&mut c)
        .await
        .map_err(|e| e.to_string())
}

/// The registry's collections and fields, and the physical columns, read in
/// ONE repeatable-read snapshot. Returns what disagrees (empty: consistent).
pub async fn registry_vs_physical(url: &str) -> Result<Vec<String>, String> {
    let mut c = connect(url).await?;
    let mut tx = c.begin().await.map_err(|e| e.to_string())?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    let reg = sqlx::query(
        "SELECT c.name AS coll, c.mode AS mode, f.name AS field \
         FROM ochna_collections c LEFT JOIN ochna_fields f ON f.collection_id = c.id",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let phys = sqlx::query(
        "SELECT table_name, column_name FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name LIKE 'c\\_%'",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let _ = tx.rollback().await;

    let mut registry: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for r in &reg {
        let coll: String = r.try_get("coll").map_err(|e| e.to_string())?;
        let mode: String = r.try_get("mode").map_err(|e| e.to_string())?;
        if mode != "typed" {
            continue;
        }
        let set = registry.entry(coll).or_default();
        if let Ok(Some(f)) = r.try_get::<Option<String>, _>("field") {
            set.insert(f);
        }
    }
    let mut physical: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for r in &phys {
        let t: String = r.try_get("table_name").map_err(|e| e.to_string())?;
        let col: String = r.try_get("column_name").map_err(|e| e.to_string())?;
        let coll = t.strip_prefix("c_").unwrap_or(&t).to_string();
        if !["id", "created_at", "updated_at"].contains(&col.as_str()) {
            physical.entry(coll.clone()).or_default().insert(col);
        } else {
            physical.entry(coll).or_default();
        }
    }
    let mut diffs = Vec::new();
    for (coll, fields) in &registry {
        match physical.get(coll) {
            None => diffs.push(format!(
                "registry has '{coll}' but there is no table c_{coll}"
            )),
            Some(cols) if cols != fields => diffs.push(format!(
                "'{coll}': registry fields {fields:?} but table columns {cols:?}"
            )),
            _ => {}
        }
    }
    for coll in physical.keys() {
        if !registry.contains_key(coll) {
            diffs.push(format!(
                "table c_{coll} exists but the registry does not know '{coll}'"
            ));
        }
    }
    Ok(diffs)
}

/// What one node serves as its schema: `(version, collections JSON)`.
pub async fn node_schema(api: &Api, node: usize) -> Result<(i64, Value), String> {
    let r = api
        .raw(node, "GET", "/schema", None, true, Duration::from_secs(5))
        .await
        .map_err(|e| e.to_string())?;
    if r.status != 200 {
        return Err(format!("GET /schema answered {}", r.status));
    }
    let v = r.json();
    let version = v["version"].as_i64().ok_or("no version in /schema")?;
    Ok((version, normalise(&v["collections"])))
}

/// Field ids are random per collection and identical on every node; keep the
/// part that identifies the content model.
fn normalise(collections: &Value) -> Value {
    let mut out = BTreeMap::new();
    for c in collections.as_array().into_iter().flatten() {
        let name = c["name"].as_str().unwrap_or_default().to_string();
        let fields: Vec<String> = c["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| {
                format!(
                    "{}:{}:{}",
                    f["name"].as_str().unwrap_or_default(),
                    f["type"].as_str().unwrap_or_default(),
                    f["nullable"]
                )
            })
            .collect();
        out.insert(
            name,
            serde_json::json!({"mode": c["mode"], "fields": fields}),
        );
    }
    serde_json::to_value(out).unwrap_or(Value::Null)
}

#[derive(Debug)]
pub struct Converged {
    pub version: i64,
}

/// One look: every node ready, one version everywhere, equal to the
/// database's and to the same content model.
pub async fn converged_now(api: &Api, main_url: &str) -> Result<Converged, String> {
    let db = db_version(main_url).await?;
    let mut first: Option<(i64, Value)> = None;
    for node in 0..api.addrs.len() {
        match crate::cluster::ready(api.addrs[node], Duration::from_secs(2)).await {
            Some((200, _)) => {}
            Some((s, _)) => return Err(format!("node {} /ready answers {s}", node + 1)),
            None => return Err(format!("node {} /ready does not answer", node + 1)),
        }
        let (v, cols) = node_schema(api, node).await?;
        if v != db {
            return Err(format!(
                "node {} serves schema v{v}, the database is at v{db}",
                node + 1
            ));
        }
        match &first {
            None => first = Some((v, cols)),
            Some((_, c0)) if *c0 != cols => {
                return Err(format!(
                    "node {} serves a different content model at v{v}",
                    node + 1
                ));
            }
            _ => {}
        }
    }
    Ok(Converged { version: db })
}

/// Poll [`converged_now`]; `Ok(elapsed)` on the first success.
pub async fn wait_converged(
    api: &Api,
    main_url: &str,
    max: Duration,
) -> Result<Duration, (Duration, String)> {
    let t = std::time::Instant::now();
    loop {
        match converged_now(api, main_url).await {
            Ok(_) => return Ok(t.elapsed()),
            Err(e) if t.elapsed() >= max => return Err((t.elapsed(), e)),
            Err(_) => {}
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn read_typed(url: &str, coll: &str) -> Result<Vec<ApiRow>, String> {
    let mut c = connect(url).await?;
    let sql = format!("SELECT id::text AS id, tok, n, body, chk FROM c_{coll}");
    let rows = sqlx::query(AssertSqlSafe(sql))
        .fetch_all(&mut c)
        .await
        .map_err(|e| e.to_string())?;
    rows.iter()
        .map(|r| {
            Ok(ApiRow {
                id: r.try_get("id").map_err(|e: sqlx::Error| e.to_string())?,
                doc: crate::model::Doc {
                    tok: r.try_get("tok").map_err(|e: sqlx::Error| e.to_string())?,
                    n: i64::from(r.try_get::<i32, _>("n").map_err(|e| e.to_string())?),
                    body: r
                        .try_get::<Option<String>, _>("body")
                        .map_err(|e| e.to_string())?
                        .unwrap_or_default(),
                    chk: r.try_get("chk").map_err(|e| e.to_string())?,
                },
            })
        })
        .collect()
}

async fn read_flex(api: &Api) -> Result<Vec<ApiRow>, String> {
    let mut out = Vec::new();
    let mut offset = 0;
    loop {
        let mut page = None;
        for node in 0..api.addrs.len() {
            if let Res::Ok(rows) = api
                .list(node, crate::api::Proto::Rest, FLEX, 1000, offset)
                .await
            {
                page = Some(rows);
                break;
            }
        }
        let rows = page.ok_or("no node could list the flex collection")?;
        let n = rows.len();
        out.extend(rows);
        if n < 1000 {
            return Ok(out);
        }
        offset += 1000;
    }
}

/// Compare every write of the ledger with what the databases hold.
pub async fn check_ledger(shared: &Shared, main_url: &str) {
    let events = shared.ledger.snapshot();
    let mut hist: HashMap<(String, String), Vec<State>> = HashMap::new();
    let mut ops: HashMap<(String, String), Vec<(Op, Outcome)>> = HashMap::new();
    for e in &events {
        let key = (e.coll.clone(), e.tok.clone());
        let p = hist.entry(key.clone()).or_insert_with(|| vec![None]);
        step(p, e.op, e.outcome);
        ops.entry(key).or_default().push((e.op, e.outcome));
    }
    let (acked, refused, unknown) = shared.ledger.counts();
    shared.log(format!(
        "ledger: {} writes ({acked} acknowledged, {refused} refused, {unknown} unknown), {} rows",
        events.len(),
        hist.len()
    ));
    for coll in ALL_DATA {
        let rows = if coll == FLEX {
            read_flex(&shared.api).await
        } else {
            read_typed(main_url, coll).await
        };
        let rows = match rows {
            Ok(r) => r,
            Err(e) => {
                shared.violation("verify_failed", format!("cannot read {coll}: {e}"));
                continue;
            }
        };
        let mut by_tok: HashMap<&str, Vec<&ApiRow>> = HashMap::new();
        for r in &rows {
            by_tok.entry(r.doc.tok.as_str()).or_default().push(r);
            if !r.doc.is_intact() {
                shared.violation(
                    "corrupt_row",
                    format!(
                        "{coll}/{}: {:?} is not what its token and n produce",
                        r.id, r.doc
                    ),
                );
            }
        }
        for (tok, rs) in &by_tok {
            if rs.len() > 1 {
                shared.violation(
                    "duplicate_row",
                    format!("{coll}: token {tok} exists {} times", rs.len()),
                );
            }
            if !hist.contains_key(&(coll.to_string(), tok.to_string())) {
                shared.violation(
                    "phantom_row",
                    format!(
                        "{coll}/{} (token {tok}) was never written by the load",
                        rs[0].id
                    ),
                );
            }
        }
        for ((c, tok), possible) in hist.iter().filter(|((c, _), _)| c == coll) {
            let actual: State = by_tok
                .get(tok.as_str())
                .and_then(|r| r.first())
                .map(|r| r.doc.n);
            if !possible.contains(&actual) {
                let kind = if actual.is_none() {
                    "acked_write_lost"
                } else {
                    "wrong_state"
                };
                shared.violation(
                    kind,
                    format!(
                        "{c} token {tok}: the database has {actual:?}, the ledger allows {possible:?}; history {:?}",
                        ops.get(&(c.clone(), tok.clone())).cloned().unwrap_or_default()
                    ),
                );
            }
        }
        shared.log(format!(
            "verified {coll}: {} rows in the database",
            rows.len()
        ));
    }
}

/// The schema ledger against the registry the nodes serve.
pub async fn check_schema_ledger(shared: &Shared, events: &[SchemaEvent], api: &Api) {
    let exp = expected(events);
    let (_, cols) = match node_schema(api, 0).await {
        Ok(x) => x,
        Err(e) => {
            shared.violation("verify_failed", format!("cannot read the schema: {e}"));
            return;
        }
    };
    for (coll, (exists, fields)) in &exp.collections {
        let actual = &cols[coll];
        let present = !actual.is_null();
        match (exists, present) {
            (Tri::Yes, false) => shared.violation(
                "schema_change_lost",
                format!(
                    "collection '{coll}' was created (acknowledged) but is not in the registry"
                ),
            ),
            (Tri::No, true) => shared.violation(
                "schema_change_lost",
                format!("collection '{coll}' was dropped (acknowledged) but is in the registry"),
            ),
            _ => {}
        }
        if !present {
            continue;
        }
        let have: Vec<String> = actual["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| {
                f.as_str()
                    .and_then(|s| s.split(':').next())
                    .map(str::to_string)
            })
            .collect();
        for (f, t) in fields {
            let there = have.contains(f);
            match (t, there) {
                (Tri::Yes, false) => shared.violation(
                    "schema_change_lost",
                    format!(
                        "field '{coll}.{f}' was added (acknowledged) but is not in the registry"
                    ),
                ),
                (Tri::No, true) => shared.violation(
                    "schema_change_lost",
                    format!("field '{coll}.{f}' was dropped (acknowledged) but is in the registry"),
                ),
                _ => {}
            }
        }
    }
    let mut seen = BTreeSet::new();
    for v in shared_acked(events) {
        if !seen.insert(v) {
            shared.violation(
                "duplicate_schema_version",
                format!("two acknowledged schema changes were answered with version {v}"),
            );
        }
    }
}

fn shared_acked(events: &[SchemaEvent]) -> Vec<i64> {
    events
        .iter()
        .filter(|e| e.outcome == Outcome::Acked)
        .filter_map(|e| e.version)
        .collect()
}
