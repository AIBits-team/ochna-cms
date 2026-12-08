//! The write ledger: every write the harness sent, with what the client
//! learned about it, and the arithmetic of "which database states are
//! allowed".
//!
//! A row is written by one request at a time, so its history is a sequence.
//! The set of states the database may hold for it is computed from that
//! sequence: an acknowledged write fixes the state, a refused write changes
//! nothing, and a write of unknown outcome (connection lost, timeout, 5xx)
//! may or may not have been applied, so the set grows by that one state. A row
//! with an unknown write is never written again, so the set never exceeds two
//! states and a late, still queued request cannot land on a state the
//! verifier does not allow.

use std::sync::Mutex;

/// A row's state: its `n`, or `None` when it does not exist.
pub type State = Option<i64>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Create { n: i64 },
    Update { n: i64 },
    Delete,
}

impl Op {
    pub fn name(self) -> &'static str {
        match self {
            Op::Create { .. } => "create",
            Op::Update { .. } => "update",
            Op::Delete => "delete",
        }
    }

    pub fn n(self) -> Option<i64> {
        match self {
            Op::Create { n } | Op::Update { n } => Some(n),
            Op::Delete => None,
        }
    }

    fn apply(self, s: State) -> State {
        match self {
            Op::Create { n } => Some(n),
            // An update of a row that does not exist fails (404).
            Op::Update { n } => s.map(|_| n),
            Op::Delete => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Acked,
    /// Refused or never sent: not applied.
    NotApplied,
    Unknown,
}

impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Outcome::Acked => "acked",
            Outcome::NotApplied => "not_applied",
            Outcome::Unknown => "unknown",
        }
    }
}

/// Advance the set of possible states by one write.
pub fn step(possible: &mut Vec<State>, op: Op, outcome: Outcome) {
    match outcome {
        Outcome::NotApplied => {}
        Outcome::Acked => {
            let next: Vec<State> = possible.iter().map(|s| op.apply(*s)).collect();
            *possible = dedup(next);
        }
        Outcome::Unknown => {
            let mut next = possible.clone();
            next.extend(possible.iter().map(|s| op.apply(*s)));
            *possible = dedup(next);
        }
    }
}

fn dedup(mut v: Vec<State>) -> Vec<State> {
    let mut out: Vec<State> = Vec::with_capacity(v.len());
    for s in v.drain(..) {
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct Event {
    pub seq: u64,
    pub t_ms: u64,
    pub coll: String,
    pub tok: String,
    pub op: Op,
    pub outcome: Outcome,
    pub proto: &'static str,
    pub node: usize,
    pub detail: String,
}

impl Event {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "seq": self.seq, "t_ms": self.t_ms, "coll": self.coll, "tok": self.tok,
            "op": self.op.name(), "n": self.op.n(), "outcome": self.outcome.name(),
            "proto": self.proto, "node": self.node, "detail": self.detail,
        })
    }
}

#[derive(Default)]
pub struct Ledger {
    events: Mutex<Vec<Event>>,
}

impl Ledger {
    pub fn record(&self, mut e: Event) {
        let mut g = self.events.lock().unwrap_or_else(|p| p.into_inner());
        e.seq = g.len() as u64;
        g.push(e);
    }

    pub fn snapshot(&self) -> Vec<Event> {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let g = self.events.lock().unwrap_or_else(|p| p.into_inner());
        let n = |o: Outcome| g.iter().filter(|e| e.outcome == o).count();
        (
            n(Outcome::Acked),
            n(Outcome::NotApplied),
            n(Outcome::Unknown),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acked_fixes_unknown_widens_refused_changes_nothing() {
        let mut p = vec![None];
        step(&mut p, Op::Create { n: 1 }, Outcome::Acked);
        assert_eq!(p, vec![Some(1)]);
        step(&mut p, Op::Update { n: 2 }, Outcome::NotApplied);
        assert_eq!(p, vec![Some(1)]);
        step(&mut p, Op::Update { n: 2 }, Outcome::Unknown);
        assert_eq!(p, vec![Some(1), Some(2)]);
        let mut q = vec![Some(5)];
        step(&mut q, Op::Delete, Outcome::Unknown);
        assert_eq!(q, vec![Some(5), None]);
        let mut c = vec![None];
        step(&mut c, Op::Create { n: 1 }, Outcome::Unknown);
        assert_eq!(c, vec![None, Some(1)]);
        // an update cannot create a row
        let mut u = vec![None];
        step(&mut u, Op::Update { n: 3 }, Outcome::Acked);
        assert_eq!(u, vec![None]);
    }
}
