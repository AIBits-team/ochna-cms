//! The load generator: an open loop of mixed reads and writes over REST,
//! GraphQL and SOAP against random nodes.
//!
//! Open loop on purpose: a request stuck on a frozen node must not stop the
//! load on the other nodes, or the availability criterion of fault (c) would
//! measure nothing. Every row is touched by one request at a time (`busy`),
//! so its history is a sequence the ledger can reason about.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use crate::{
    api::{Proto, Res, Row},
    ledger::{Event, Op, Outcome, State, step},
    model::{Doc, EVOLVING, FLEX, TYPED},
    rng::Rng,
    state::{Sample, Shared},
};

/// Largest number of requests in flight (a frozen node accumulates them).
const MAX_INFLIGHT: usize = 2500;
/// Live rows per collection above which the load prefers deleting.
const SOFT_CAP: usize = 250;

#[derive(Debug, Clone)]
struct Slot {
    coll: &'static str,
    tok: String,
    id: Option<String>,
    possible: Vec<State>,
    next_n: i64,
    busy: bool,
    /// An unknown-outcome write was made: the row is only read from now on.
    frozen: bool,
    dead: bool,
}

#[derive(Default)]
pub struct Slots(Mutex<Vec<Slot>>);

impl Slots {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Slot>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

enum Job {
    Create {
        slot: usize,
        n: i64,
    },
    Update {
        slot: usize,
        id: String,
        n: i64,
    },
    Delete {
        slot: usize,
        id: String,
    },
    Get {
        slot: usize,
        id: String,
    },
    List {
        coll: &'static str,
        limit: u32,
        offset: u32,
    },
}

fn pick_coll(rng: &mut Rng) -> &'static str {
    // alpha/beta/gamma 22 % each, evolving 17 %, flex 17 %
    let r = rng.range(0, 100);
    match r {
        0..22 => TYPED[0],
        22..44 => TYPED[1],
        44..66 => TYPED[2],
        66..83 => EVOLVING,
        _ => FLEX,
    }
}

fn plan(slots: &Slots, rng: &mut Rng, prefix: &str, counter: &mut u64) -> Job {
    let coll = pick_coll(rng);
    let mut g = slots.lock();
    let live: usize = g
        .iter()
        .filter(|s| s.coll == coll && !s.dead && s.possible == [Some(s.next_n - 1)])
        .count();
    let roll = rng.range(0, 100);
    let want_create = live == 0 || (live < SOFT_CAP && roll < 30);
    let want_delete = live > SOFT_CAP && roll < 40;
    let want_list = !want_create && roll >= 85;

    if want_list {
        return Job::List {
            coll,
            limit: [10, 50, 100][rng.below(3)],
            offset: rng.range(0, 40) as u32,
        };
    }
    if !want_create {
        // find a usable slot of this collection by random probing
        let len = g.len();
        for _ in 0..24 {
            if len == 0 {
                break;
            }
            let i = rng.below(len);
            let s = &mut g[i];
            if s.coll != coll || s.busy || s.dead || s.id.is_none() {
                continue;
            }
            let id = s.id.clone().unwrap_or_default();
            if s.frozen {
                // only reads on rows with an unknown write
                s.busy = true;
                return Job::Get { slot: i, id };
            }
            s.busy = true;
            return if want_delete || roll < 40 + 5 && live > 20 {
                Job::Delete { slot: i, id }
            } else if roll < 60 {
                let n = s.next_n;
                Job::Update { slot: i, id, n }
            } else {
                Job::Get { slot: i, id }
            };
        }
    }
    *counter += 1;
    let tok = format!("{prefix}-{:06}", *counter);
    g.push(Slot {
        coll,
        tok,
        id: None,
        possible: vec![None],
        next_n: 1,
        busy: true,
        frozen: false,
        dead: false,
    });
    Job::Create {
        slot: g.len() - 1,
        n: 1,
    }
}

fn outcome_of<T>(r: &Res<T>) -> Outcome {
    match r {
        Res::Ok(_) => Outcome::Acked,
        Res::Rejected { .. } | Res::NotSent(_) => Outcome::NotApplied,
        Res::Unknown(_) => Outcome::Unknown,
    }
}

struct Ctx {
    shared: Arc<Shared>,
    slots: Arc<Slots>,
    inflight: Arc<AtomicUsize>,
}

impl Ctx {
    // each argument is one fact about the finished request; a struct would only rename them
    #[allow(clippy::too_many_arguments)]
    fn finish_write(
        &self,
        slot: usize,
        op: Op,
        outcome: Outcome,
        detail: String,
        proto: Proto,
        node: usize,
        id: Option<String>,
    ) {
        let (coll, tok) = {
            let mut g = self.slots.lock();
            let s = &mut g[slot];
            step(&mut s.possible, op, outcome);
            match outcome {
                Outcome::Acked => {
                    if let Op::Create { .. } = op {
                        s.id = id;
                    }
                    match op {
                        Op::Delete => s.dead = true,
                        _ => s.next_n += 1,
                    }
                }
                Outcome::Unknown => {
                    s.frozen = true;
                    if matches!(op, Op::Create { .. }) {
                        // the id is unknown: nothing more can be done with it
                        s.dead = s.id.is_none();
                    }
                }
                Outcome::NotApplied => {
                    if matches!(op, Op::Create { .. }) {
                        s.dead = true;
                    }
                }
            }
            s.busy = false;
            (s.coll, s.tok.clone())
        };
        self.shared.ledger.record(Event {
            seq: 0,
            t_ms: self.shared.now_ms(),
            coll: coll.to_string(),
            tok,
            op,
            outcome,
            proto: proto.name(),
            node,
            detail,
        });
    }

    fn release(&self, slot: usize) {
        self.slots.lock()[slot].busy = false;
    }

    fn sample(
        &self,
        t_ms: u64,
        node: usize,
        coll: &'static str,
        write: bool,
        error: bool,
        started: Instant,
    ) {
        self.shared.sample(Sample {
            t_ms,
            node,
            coll,
            write,
            error,
            latency_ms: started.elapsed().as_millis() as u64,
        });
    }

    fn unexpected(
        &self,
        what: &str,
        coll: &str,
        proto: Proto,
        node: usize,
        status: u16,
        code: &str,
    ) {
        self.shared.violation(
            "unexpected_rejection",
            format!(
                "{what} on {coll} via {} on node {} answered {status} {code}",
                proto.name(),
                node + 1
            ),
        );
    }
}

async fn run_job(cx: Arc<Ctx>, job: Job, node: usize, proto: Proto) {
    let started = Instant::now();
    let t_ms = cx.shared.now_ms();
    let api = &cx.shared.api;
    match job {
        Job::Create { slot, n } => {
            let (coll, tok) = {
                let g = cx.slots.lock();
                (g[slot].coll, g[slot].tok.clone())
            };
            let doc = Doc::make(&tok, n);
            let r = api.create(node, proto, coll, &doc).await;
            cx.sample(t_ms, node, coll, true, r.is_availability_error(), started);
            if let Res::Rejected { status, code } = &r
                && *status < 500
            {
                cx.unexpected("create", coll, proto, node, *status, code);
            }
            let id = if let Res::Ok(id) = &r {
                Some(id.clone())
            } else {
                None
            };
            cx.finish_write(
                slot,
                Op::Create { n },
                outcome_of(&r),
                r.describe(),
                proto,
                node,
                id,
            );
        }
        Job::Update { slot, id, n } => {
            let (coll, tok) = {
                let g = cx.slots.lock();
                (g[slot].coll, g[slot].tok.clone())
            };
            let doc = Doc::make(&tok, n);
            let r = api.update(node, proto, coll, &id, &doc).await;
            cx.sample(t_ms, node, coll, true, r.is_availability_error(), started);
            if let Res::Rejected { status, code } = &r
                && *status < 500
            {
                cx.unexpected(
                    "update of an acknowledged row",
                    coll,
                    proto,
                    node,
                    *status,
                    code,
                );
            }
            cx.finish_write(
                slot,
                Op::Update { n },
                outcome_of(&r),
                r.describe(),
                proto,
                node,
                None,
            );
        }
        Job::Delete { slot, id } => {
            let coll = cx.slots.lock()[slot].coll;
            let r = api.delete(node, proto, coll, &id).await;
            cx.sample(t_ms, node, coll, true, r.is_availability_error(), started);
            if let Res::Rejected { status, code } = &r
                && *status < 500
            {
                cx.unexpected(
                    "delete of an acknowledged row",
                    coll,
                    proto,
                    node,
                    *status,
                    code,
                );
            }
            cx.finish_write(
                slot,
                Op::Delete,
                outcome_of(&r),
                r.describe(),
                proto,
                node,
                None,
            );
        }
        Job::Get { slot, id } => {
            let (coll, tok, possible) = {
                let g = cx.slots.lock();
                (g[slot].coll, g[slot].tok.clone(), g[slot].possible.clone())
            };
            let r = api.get(node, proto, coll, &id).await;
            cx.sample(t_ms, node, coll, false, r.is_availability_error(), started);
            match &r {
                Res::Ok(Some(row)) => check_row(
                    &cx,
                    "read",
                    coll,
                    proto,
                    node,
                    row,
                    Some((&tok, &id, &possible)),
                ),
                Res::Ok(None) => {
                    if !possible.contains(&None) {
                        cx.shared.violation(
                            "acked_write_lost",
                            format!(
                                "{coll}/{id} (tok {tok}) is acknowledged as {possible:?} but node {} answers not found via {}",
                                node + 1,
                                proto.name()
                            ),
                        );
                    }
                }
                Res::Rejected { status, code } if *status < 500 => cx.unexpected(
                    "read of an acknowledged row",
                    coll,
                    proto,
                    node,
                    *status,
                    code,
                ),
                _ => {}
            }
            cx.release(slot);
        }
        Job::List {
            coll,
            limit,
            offset,
        } => {
            let r = api.list(node, proto, coll, limit, offset).await;
            cx.sample(t_ms, node, coll, false, r.is_availability_error(), started);
            match &r {
                Res::Ok(rows) => {
                    let mut seen = std::collections::HashSet::new();
                    for row in rows {
                        check_row(&cx, "list", coll, proto, node, row, None);
                        if !seen.insert(row.id.clone()) {
                            cx.shared.violation(
                                "duplicate_in_page",
                                format!(
                                    "{coll}: id {} twice in one page via {}",
                                    row.id,
                                    proto.name()
                                ),
                            );
                        }
                    }
                }
                Res::Rejected { status, code } if *status < 500 => {
                    cx.unexpected("list", coll, proto, node, *status, code)
                }
                _ => {}
            }
        }
    }
    cx.inflight.fetch_sub(1, Ordering::Relaxed);
}

fn check_row(
    cx: &Ctx,
    how: &str,
    coll: &str,
    proto: Proto,
    node: usize,
    row: &Row,
    expect: Option<(&String, &String, &Vec<State>)>,
) {
    if !row.doc.is_intact() {
        cx.shared.violation(
            "corrupt_row",
            format!(
                "{how} of {coll}/{} via {} on node {}: {:?} is not what its token and n produce",
                row.id,
                proto.name(),
                node + 1,
                row.doc
            ),
        );
    }
    if let Some((tok, id, possible)) = expect {
        if row.doc.tok != *tok || row.id != *id {
            cx.shared.violation(
                "wrong_row",
                format!(
                    "{how} of {coll}/{id} returned {}/{} ({})",
                    row.id, row.doc.tok, tok
                ),
            );
        } else if !possible.contains(&Some(row.doc.n)) {
            cx.shared.violation(
                "stale_or_lost_write",
                format!(
                    "{how} of {coll}/{id} (tok {tok}) via {} on node {} returned n={} but only {possible:?} is possible",
                    proto.name(),
                    node + 1,
                    row.doc.n
                ),
            );
        }
    }
}

/// Run the load until `shared.stop`, then wait for the requests in flight.
/// Returns the number of requests started.
pub async fn run(shared: Arc<Shared>, rps: u64, mut rng: Rng, prefix: String) -> u64 {
    let slots = Arc::new(Slots::default());
    let inflight = Arc::new(AtomicUsize::new(0));
    let cx = Arc::new(Ctx {
        shared: shared.clone(),
        slots,
        inflight: inflight.clone(),
    });
    let nodes = shared.api.addrs.len();
    let mut tick = tokio::time::interval(Duration::from_micros(1_000_000 / rps.max(1)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut counter = 0u64;
    let mut started = 0u64;
    while !shared.stop.load(Ordering::Relaxed) {
        tick.tick().await;
        if inflight.load(Ordering::Relaxed) >= MAX_INFLIGHT {
            continue;
        }
        let job = plan(&cx.slots, &mut rng, &prefix, &mut counter);
        let node = rng.below(nodes);
        let proto = *rng.pick(&Proto::ALL);
        inflight.fetch_add(1, Ordering::Relaxed);
        started += 1;
        tokio::spawn(run_job(cx.clone(), job, node, proto));
    }
    // Drain: every request has a timeout, so this ends.
    let deadline = Instant::now() + shared.api.timeout + Duration::from_secs(10);
    while inflight.load(Ordering::Relaxed) > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    started
}
