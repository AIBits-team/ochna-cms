//! Running scenarios and judging the traces.
//!
//! A *run* is one scenario played through one protocol on its own fresh
//! database; it yields a [`Trace`]: per step the normalised outcome, and after
//! every write (and at the end) the post-state of every collection. REST is
//! the reference: the other protocols' traces are compared with it step by
//! step, and the declared [`Divergence`]s decide what a difference means.

use std::{collections::BTreeMap, sync::Arc};

use ochna_schema::SchemaSnapshot;
use serde_json::{Value as Json, json};
use tokio::sync::Semaphore;

use crate::{
    exec::{self, Raw},
    normalise::Normaliser,
    scenario::{Action, Alt, Expect, Op, Proto, Scenario, Step, collection_of, is_write},
    world::World,
};

/// What one step produced in one run.
#[derive(Debug, Clone, PartialEq)]
pub struct StepRecord {
    pub label: &'static str,
    pub outcome: Raw,
    /// Post-state of every collection, after a write.
    pub state: Option<Json>,
}

/// All steps of a run plus the final post-state.
#[derive(Debug, Clone)]
pub struct Trace {
    pub steps: Vec<StepRecord>,
    pub final_state: Json,
}

/// The verdict for one protocol on one scenario.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Pass,
    /// Differences that are declared by design; each is `step: reason`.
    Allowed(Vec<String>),
    Fail(Vec<String>),
}

impl Verdict {
    pub fn is_fail(&self) -> bool {
        matches!(self, Verdict::Fail(_))
    }
}

/// One scenario judged on every protocol.
#[derive(Debug, Clone)]
pub struct ScenarioResult {
    pub id: &'static str,
    pub title: &'static str,
    pub group: &'static str,
    pub steps: usize,
    pub verdicts: BTreeMap<Proto, Verdict>,
}

impl ScenarioResult {
    pub fn failed(&self) -> bool {
        self.verdicts.values().any(Verdict::is_fail)
    }
}

// ------------------------------------------------------------------- play

fn raw_of_admin(status: u16, body: &Json) -> Raw {
    if (200..300).contains(&status) {
        Raw::Ok {
            data: Json::Null,
            total_count: None,
        }
    } else {
        Raw::Err {
            code: body["error"]["code"]
                .as_str()
                .unwrap_or("<no error code>")
                .to_string(),
            status,
        }
    }
}

/// Post-state of every collection as the administrator sees it over REST,
/// with the row count PostgreSQL reports for the table.
async fn observe(world: &World, snapshot: &SchemaSnapshot, norm: &mut Normaliser) -> Json {
    let admin = world.client("admin");
    let mut out = serde_json::Map::new();
    for (name, def) in &snapshot.collections {
        let mut fields: Vec<String> = ochna_schema::ident::SYSTEM_COLUMNS
            .iter()
            .map(|s| s.to_string())
            .collect();
        fields.extend(def.fields.iter().map(|f| f.name.clone()));
        let (status, body) = admin
            .json(
                "GET",
                &format!("/items/{name}?limit=1000&fields={}", fields.join(",")),
                None,
            )
            .await;
        let rows = if status == 200 {
            norm.data(snapshot, name, &body["data"], false)
        } else {
            json!({"unreadable": status})
        };
        out.insert(
            name.clone(),
            json!({"db_count": world.db_count(name).await, "rows": rows}),
        );
    }
    Json::Object(out)
}

async fn play_step(world: &World, proto: Proto, step: &Step, norm: &mut Normaliser) -> StepRecord {
    let client = world.client(step.who);
    let snapshot = world.snapshot();
    match &step.action {
        Action::Admin(a) => {
            let (status, body) = client.json(a.method, &a.path, a.body.as_ref()).await;
            StepRecord {
                label: step.label,
                outcome: raw_of_admin(status, &body),
                state: None,
            }
        }
        Action::Tick(as_of) => {
            let at = chrono::DateTime::parse_from_rfc3339(as_of)
                .expect("a tick is an RFC 3339 instant")
                .with_timezone(&chrono::Utc);
            let outcome = match world.node.enforcer.run_scheduled(at, 100).await {
                Ok(run) => Raw::Ok {
                    data: json!({"published": run.published, "unpublished": run.unpublished}),
                    total_count: None,
                },
                Err(e) => Raw::Err {
                    code: format!("scheduler failed: {e:?}"),
                    status: 500,
                },
            };
            StepRecord {
                label: step.label,
                outcome,
                state: Some(observe(world, &world.snapshot(), norm).await),
            }
        }
        Action::Op(op) => {
            let op = exec::resolve(world, op, &snapshot);
            let raw = exec::run(client, &snapshot, proto, &op).await;
            let c = collection_of(&op);
            let outcome = match raw {
                Raw::Ok { data, total_count } => {
                    // Lists compare as sets unless sorted; bulk updates always do.
                    let ordered = match &op {
                        Op::List(l) => !l.sort.is_empty(),
                        Op::UpdateMany { .. } => false,
                        _ => true,
                    };
                    Raw::Ok {
                        data: norm.data(&snapshot, c, &data, ordered),
                        total_count,
                    }
                }
                other => other,
            };
            // The state is read after the response was normalised, so rows the
            // call created have their label already.
            let state = if is_write(&op) {
                Some(observe(world, &world.snapshot(), norm).await)
            } else {
                None
            };
            StepRecord {
                label: step.label,
                outcome,
                state,
            }
        }
    }
}

/// Play `scenario` through `proto` on a fresh database.
pub async fn play(scenario: &Scenario, proto: Proto) -> Trace {
    let world = World::build(&scenario.fixture).await;
    let mut norm = Normaliser::new(&world.rows, &world.users);
    let mut steps = Vec::new();
    for step in &scenario.steps {
        steps.push(play_step(&world, proto, step, &mut norm).await);
    }
    let final_state = observe(&world, &world.snapshot(), &mut norm).await;
    world.close().await;
    Trace { steps, final_state }
}

// ------------------------------------------------------------------ judge

fn describe(r: &Raw) -> String {
    match r {
        Raw::Ok { data, total_count } => match total_count {
            Some(t) => format!("ok {data} total_count={t}"),
            None => format!("ok {data}"),
        },
        Raw::Err { code, status } => format!("error {code} (status {status})"),
        Raw::NotExpressible(why) => format!("not expressible: {why}"),
    }
}

/// Does the reference outcome satisfy what the scenario wrote down?
fn check_expect(step: &Step, r: &Raw) -> Result<(), String> {
    let bad = |want: &str| Err(format!("expected {want}, REST gave {}", describe(r)));
    match (&step.expect, r) {
        (Expect::Any, _) => Ok(()),
        (Expect::Ok, Raw::Ok { .. }) => Ok(()),
        (Expect::Ok, _) => bad("success"),
        (
            Expect::Null,
            Raw::Ok {
                data: Json::Null, ..
            },
        ) => Ok(()),
        (Expect::Null, _) => bad("null"),
        (Expect::Rows(n), Raw::Ok { data, .. }) => {
            let got = data
                .as_array()
                .map(Vec::len)
                .unwrap_or(usize::from(!data.is_null()));
            if got == *n {
                Ok(())
            } else {
                bad(&format!("{n} rows"))
            }
        }
        (Expect::Rows(n), _) => bad(&format!("{n} rows")),
        (Expect::Total(n), Raw::Ok { total_count, .. }) if *total_count == Some(*n) => Ok(()),
        (Expect::Total(n), _) => bad(&format!("total_count {n}")),
        (Expect::Err(c, s), Raw::Err { code, status }) if c == code && s == status => Ok(()),
        (Expect::Err(c, s), _) => bad(&format!("error {c} ({s})")),
    }
}

/// Compare a protocol's trace with REST's.
fn judge_proto(scenario: &Scenario, proto: Proto, rest: &Trace, got: &Trace) -> Verdict {
    let mut fails = Vec::new();
    let mut allowed = Vec::new();
    for (i, step) in scenario.steps.iter().enumerate() {
        let (r, g) = (&rest.steps[i], &got.steps[i]);
        if proto == Proto::Rest {
            if let Err(e) = check_expect(step, &r.outcome) {
                fails.push(format!("step '{}': {e}", step.label));
            }
            continue;
        }
        let div = step.diverge.iter().find(|d| d.on.contains(&proto));
        let same = r.outcome == g.outcome && r.state == g.state;
        match (div, same) {
            (None, true) => {}
            (None, false) => fails.push(diff_message(step, r, g)),
            (Some(d), true) => fails.push(format!(
                "step '{}': a divergence is declared for {} ({}) but the outcome equals REST's: remove the stale entry",
                step.label,
                proto.label(),
                d.reason
            )),
            (Some(d), false) => {
                let matches_alt = match (&d.alt, &g.outcome) {
                    (Alt::Err(c, s), Raw::Err { code, status }) => c == code && s == status,
                    (Alt::NotExpressible, Raw::NotExpressible(_)) => true,
                    _ => false,
                };
                if matches_alt {
                    allowed.push(format!("{}: {}", step.label, d.reason));
                } else {
                    fails.push(format!(
                        "step '{}': allowed divergence ({}) expects {:?}, but {} gave {}\n    REST: {}",
                        step.label,
                        d.reason,
                        d.alt,
                        proto.label(),
                        describe(&g.outcome),
                        describe(&r.outcome)
                    ));
                }
            }
        }
    }
    if rest.final_state != got.final_state && !allowed_state_difference(scenario, proto) {
        fails.push(format!(
            "final post-state differs\n    REST: {}\n    {}: {}",
            rest.final_state,
            proto.label(),
            got.final_state
        ));
    }
    if !fails.is_empty() {
        Verdict::Fail(fails)
    } else if !allowed.is_empty() {
        Verdict::Allowed(allowed)
    } else {
        Verdict::Pass
    }
}

/// A declared divergence that changes what a protocol does (rather than only
/// how it fails) can leave a different post-state; the step that declares it
/// owns that difference.
fn allowed_state_difference(scenario: &Scenario, proto: Proto) -> bool {
    scenario.steps.iter().any(|s| {
        s.diverge
            .iter()
            .any(|d| d.on.contains(&proto) && matches!(d.alt, Alt::NotExpressible))
            && matches!(&s.action, Action::Op(op) if is_write(op))
    })
}

fn diff_message(step: &Step, r: &StepRecord, g: &StepRecord) -> String {
    if r.outcome != g.outcome {
        format!(
            "step '{}': outcomes differ\n    REST:  {}\n    other: {}",
            step.label,
            describe(&r.outcome),
            describe(&g.outcome)
        )
    } else {
        format!(
            "step '{}': post-state differs\n    REST:  {}\n    other: {}",
            step.label,
            r.state.as_ref().map(Json::to_string).unwrap_or_default(),
            g.state.as_ref().map(Json::to_string).unwrap_or_default()
        )
    }
}

/// Judge all four traces of a scenario.
pub fn judge(
    scenario: &Scenario,
    traces: &BTreeMap<Proto, Result<Trace, String>>,
) -> ScenarioResult {
    let mut verdicts = BTreeMap::new();
    let rest = traces.get(&Proto::Rest).and_then(|t| t.as_ref().ok());
    for proto in Proto::ALL {
        let verdict = match (traces.get(&proto), rest) {
            (Some(Err(panic)), _) => Verdict::Fail(vec![format!("the run panicked: {panic}")]),
            (None, _) => Verdict::Fail(vec!["not run".into()]),
            (Some(Ok(_)), None) => Verdict::Fail(vec![
                "the REST reference run failed, nothing to compare with".into(),
            ]),
            (Some(Ok(t)), Some(rest)) => judge_proto(scenario, proto, rest, t),
        };
        verdicts.insert(proto, verdict);
    }
    ScenarioResult {
        id: scenario.id,
        title: scenario.title,
        group: scenario.group(),
        steps: scenario.steps.len(),
        verdicts,
    }
}

/// Run every scenario through every protocol, `jobs` runs at a time.
pub async fn run_all(scenarios: Vec<Scenario>, jobs: usize) -> Vec<ScenarioResult> {
    let sem = Arc::new(Semaphore::new(jobs.max(1)));
    let scenarios: Vec<Arc<Scenario>> = scenarios.into_iter().map(Arc::new).collect();
    let mut handles = Vec::new();
    for s in &scenarios {
        for proto in Proto::ALL {
            let (s, sem) = (s.clone(), sem.clone());
            handles.push((
                s.id,
                proto,
                tokio::spawn(async move {
                    let _permit = sem.acquire().await.expect("semaphore");
                    play(&s, proto).await
                }),
            ));
        }
    }
    let mut traces: BTreeMap<&'static str, BTreeMap<Proto, Result<Trace, String>>> =
        BTreeMap::new();
    for (id, proto, h) in handles {
        let t = h.await.map_err(|e| {
            if e.is_panic() {
                let p = e.into_panic();
                p.downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_else(|| "unknown panic".into())
            } else {
                "cancelled".into()
            }
        });
        traces.entry(id).or_default().insert(proto, t);
    }
    scenarios.iter().map(|s| judge(s, &traces[s.id])).collect()
}
