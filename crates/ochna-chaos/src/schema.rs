//! The schema-change load and its ledger: creating and dropping scratch
//! collections and adding fields while the data load runs.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};

use crate::{api::Res, ledger::Outcome, rng::Rng, state::Shared};

#[derive(Debug, Clone)]
pub struct SchemaEvent {
    pub t_ms: u64,
    pub node: usize,
    pub op: String,
    pub coll: String,
    pub field: Option<String>,
    pub outcome: Outcome,
    pub version: Option<i64>,
    pub detail: String,
}

/// Control and ledger of the schema worker.
pub struct SchemaCtl {
    pub paused: AtomicBool,
    in_flight: AtomicBool,
    /// Issue changes back to back (fault (d)).
    pub burst: AtomicBool,
    down: Vec<AtomicBool>,
    events: Mutex<Vec<SchemaEvent>>,
    /// Versions of acknowledged changes, to detect two changes answered with
    /// the same version.
    acked_versions: Mutex<Vec<i64>>,
    /// Highest version acknowledged.
    pub max_version: AtomicI64,
    acked_while_burst: Mutex<Vec<i64>>,
}

impl SchemaCtl {
    pub fn new(nodes: usize) -> Self {
        SchemaCtl {
            paused: AtomicBool::new(false),
            in_flight: AtomicBool::new(false),
            burst: AtomicBool::new(false),
            down: (0..nodes).map(|_| AtomicBool::new(false)).collect(),
            events: Mutex::new(Vec::new()),
            acked_versions: Mutex::new(Vec::new()),
            max_version: AtomicI64::new(0),
            acked_while_burst: Mutex::new(Vec::new()),
        }
    }

    /// Mark a node as known to be down: no schema change is sent to it.
    pub fn set_down(&self, node: usize, down: bool) {
        self.down[node].store(down, Ordering::Relaxed);
    }

    /// Stop issuing changes and wait for the one in flight.
    pub async fn pause(&self) {
        self.paused.store(true, Ordering::Relaxed);
        while self.in_flight.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::Relaxed);
    }

    pub fn events(&self) -> Vec<SchemaEvent> {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn acked_versions(&self) -> Vec<i64> {
        self.acked_versions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// How many changes were acknowledged since `mark` (a count taken before).
    pub fn acked_count(&self) -> usize {
        self.acked_versions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len()
    }

    pub fn burst_versions(&self) -> Vec<i64> {
        self.acked_while_burst
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn clear_burst_versions(&self) {
        self.acked_while_burst
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    fn up_nodes(&self) -> Vec<usize> {
        (0..self.down.len())
            .filter(|i| !self.down[*i].load(Ordering::Relaxed))
            .collect()
    }

    pub fn record(&self, shared: &Shared, e: SchemaEvent) {
        if e.outcome == Outcome::Acked
            && let Some(v) = e.version
        {
            self.acked_versions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(v);
            self.max_version.fetch_max(v, Ordering::Relaxed);
            shared.max_acked_version.fetch_max(v, Ordering::Relaxed);
            if self.burst.load(Ordering::Relaxed) {
                self.acked_while_burst
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(v);
            }
        }
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(e);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tri {
    Yes,
    No,
    Maybe,
}

/// What the schema ledger says should exist at the end.
#[derive(Debug, Default)]
pub struct Expected {
    /// collection -> (exists, fields)
    pub collections: BTreeMap<String, (Tri, BTreeMap<String, Tri>)>,
}

pub fn expected(events: &[SchemaEvent]) -> Expected {
    let mut e = Expected::default();
    for ev in events {
        let touched = |o: Outcome| match o {
            Outcome::Acked => Some(true),
            Outcome::Unknown => None,
            Outcome::NotApplied => Some(false),
        };
        let Some(applied) = touched(ev.outcome) else {
            // unknown: whatever it did, it may or may not have happened
            let entry = e
                .collections
                .entry(ev.coll.clone())
                .or_insert((Tri::Maybe, BTreeMap::new()));
            match ev.op.as_str() {
                "create_collection" => {
                    entry.0 = Tri::Maybe;
                    for f in ["a", "b"] {
                        entry.1.insert(f.to_string(), Tri::Maybe);
                    }
                }
                "drop_collection" => entry.0 = Tri::Maybe,
                "add_field" | "drop_field" => {
                    if let Some(f) = &ev.field {
                        entry.1.insert(f.clone(), Tri::Maybe);
                    }
                }
                _ => {}
            }
            continue;
        };
        if !applied {
            continue;
        }
        let entry = e
            .collections
            .entry(ev.coll.clone())
            .or_insert((Tri::Maybe, BTreeMap::new()));
        match ev.op.as_str() {
            "create_collection" => {
                entry.0 = Tri::Yes;
                entry.1.clear();
                for f in ["a", "b"] {
                    entry.1.insert(f.to_string(), Tri::Yes);
                }
            }
            "drop_collection" => {
                entry.0 = Tri::No;
                entry.1.clear();
            }
            "add_field" => {
                if let Some(f) = &ev.field {
                    entry.1.insert(f.clone(), Tri::Yes);
                }
            }
            "drop_field" => {
                if let Some(f) = &ev.field {
                    entry.1.insert(f.clone(), Tri::No);
                }
            }
            _ => {}
        }
    }
    e
}

fn version_of(v: &Value) -> Option<i64> {
    v["version"]
        .as_i64()
        .or_else(|| v["data"]["version"].as_i64())
}

/// One schema change as a request.
#[derive(Debug, Clone)]
pub struct Change {
    pub op: &'static str,
    pub coll: String,
    pub field: Option<String>,
    method: &'static str,
    path: String,
    body: Option<Value>,
}

impl Change {
    pub fn create_collection(name: &str) -> Change {
        Change {
            op: "create_collection",
            coll: name.to_string(),
            field: None,
            method: "POST",
            path: "/schema/collections".to_string(),
            body: Some(json!({"name": name, "fields": [
                {"name": "a", "type": "string"}, {"name": "b", "type": "integer"}]})),
        }
    }

    pub fn add_field(coll: &str, field: &str, ty: &str) -> Change {
        Change {
            op: "add_field",
            coll: coll.to_string(),
            field: Some(field.to_string()),
            method: "POST",
            path: format!("/schema/collections/{coll}/fields"),
            body: Some(json!({"name": field, "type": ty})),
        }
    }

    pub fn drop_field(coll: &str, field: &str) -> Change {
        Change {
            op: "drop_field",
            coll: coll.to_string(),
            field: Some(field.to_string()),
            method: "DELETE",
            path: format!("/schema/collections/{coll}/fields/{field}?confirm=true"),
            body: None,
        }
    }

    pub fn drop_collection(coll: &str) -> Change {
        Change {
            op: "drop_collection",
            coll: coll.to_string(),
            field: None,
            method: "DELETE",
            path: format!("/schema/collections/{coll}?confirm=true"),
            body: None,
        }
    }
}

/// Send `change` to `node` and record it in the schema ledger.
pub async fn perform(
    shared: &Shared,
    ctl: &SchemaCtl,
    node: usize,
    change: &Change,
) -> SchemaEvent {
    let started = std::time::Instant::now();
    let r = shared
        .api
        .json(node, change.method, &change.path, change.body.as_ref())
        .await;
    let took = started.elapsed().as_millis();
    let (outcome, version) = match &r {
        Res::Ok(v) => (Outcome::Acked, version_of(v)),
        Res::Rejected { .. } | Res::NotSent(_) => (Outcome::NotApplied, None),
        Res::Unknown(_) => (Outcome::Unknown, None),
    };
    if outcome == Outcome::Acked && version.is_none() {
        shared.violation(
            "schema_ack_without_version",
            format!(
                "{} on {} was acknowledged without a version",
                change.op, change.coll
            ),
        );
    }
    if let Res::Rejected { status, code } = &r
        && *status < 500
    {
        shared.violation(
            "unexpected_schema_rejection",
            format!(
                "{} {} {:?} on node {} answered {status} {code}",
                change.op,
                change.coll,
                change.field,
                node + 1
            ),
        );
    }
    let ev = SchemaEvent {
        t_ms: shared.now_ms(),
        node,
        op: change.op.to_string(),
        coll: change.coll.clone(),
        field: change.field.clone(),
        outcome,
        version,
        detail: format!("{} in {took} ms", r.describe()),
    };
    ctl.record(shared, ev.clone());
    ev
}

/// Run until `shared.stop`.
pub async fn run(shared: Arc<Shared>, ctl: Arc<SchemaCtl>, mut rng: Rng) {
    // Scratch collections the worker knows to exist, with their live fields.
    let mut scratch: Vec<(String, Vec<String>)> = Vec::new();
    let (mut next_coll, mut next_field, mut next_evolving) = (0u32, 0u32, 0u32);
    while !shared.stop.load(Ordering::Relaxed) {
        if ctl.paused.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        }
        let up = ctl.up_nodes();
        if up.is_empty() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        ctl.in_flight.store(true, Ordering::Relaxed);
        let node = up[rng.below(up.len())];
        let roll = rng.range(0, 100);
        let change = if scratch.len() < 3 || roll < 25 {
            next_coll += 1;
            Change::create_collection(&format!("sc{next_coll}"))
        } else if roll < 55 {
            next_evolving += 1;
            Change::add_field(
                crate::model::EVOLVING,
                &format!("x{next_evolving}"),
                "string",
            )
        } else if roll < 78 {
            next_field += 1;
            let i = rng.below(scratch.len());
            Change::add_field(&scratch[i].0, &format!("f{next_field}"), "text")
        } else if roll < 90 {
            let i = rng.below(scratch.len());
            match scratch[i].1.iter().find(|f| f.starts_with('f')) {
                Some(f) => Change::drop_field(&scratch[i].0, f),
                None => {
                    ctl.in_flight.store(false, Ordering::Relaxed);
                    continue;
                }
            }
        } else {
            let i = rng.below(scratch.len());
            Change::drop_collection(&scratch[i].0)
        };

        let ev = perform(&shared, &ctl, node, &change).await;

        // keep the worker's own picture of what exists
        match (change.op, ev.outcome) {
            ("create_collection", Outcome::Acked) => {
                scratch.push((change.coll.clone(), vec!["a".into(), "b".into()]));
            }
            ("add_field", Outcome::Acked) if change.coll != crate::model::EVOLVING => {
                if let Some(s) = scratch.iter_mut().find(|s| s.0 == change.coll)
                    && let Some(f) = &change.field
                {
                    s.1.push(f.clone());
                }
            }
            ("drop_field", Outcome::Acked) => {
                if let Some(s) = scratch.iter_mut().find(|s| s.0 == change.coll)
                    && let Some(f) = &change.field
                {
                    s.1.retain(|x| x != f);
                }
            }
            ("drop_collection", Outcome::Acked) => scratch.retain(|s| s.0 != change.coll),
            // after an unknown outcome the collection is left alone
            (_, Outcome::Unknown) if change.coll != crate::model::EVOLVING => {
                scratch.retain(|s| s.0 != change.coll);
            }
            _ => {}
        }
        ctl.in_flight.store(false, Ordering::Relaxed);
        let gap = if ctl.burst.load(Ordering::Relaxed) {
            rng.range(30, 120)
        } else {
            rng.range(400, 1100)
        };
        tokio::time::sleep(Duration::from_millis(gap)).await;
    }
}
