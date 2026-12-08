//! State shared by the load generator, the fault controller and the checkers.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicI64},
    },
    time::Instant,
};

use crate::{api::Api, ledger::Ledger};

#[derive(Debug, Clone)]
pub struct Violation {
    pub t_ms: u64,
    pub kind: String,
    pub detail: String,
}

/// One request of the load, for the availability statistics.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    /// When the request was sent (ms since the start of the run).
    pub t_ms: u64,
    pub node: usize,
    pub coll: &'static str,
    pub write: bool,
    pub error: bool,
    pub latency_ms: u64,
}

pub struct Shared {
    pub api: Api,
    pub ledger: Ledger,
    pub t0: Instant,
    pub stop: AtomicBool,
    /// Highest schema version a schema change was acknowledged with.
    pub max_acked_version: AtomicI64,
    violations: Mutex<Vec<Violation>>,
    samples: Mutex<Vec<Sample>>,
}

const MAX_VIOLATIONS: usize = 400;

impl Shared {
    pub fn new(api: Api) -> Self {
        Shared {
            api,
            ledger: Ledger::default(),
            t0: Instant::now(),
            stop: AtomicBool::new(false),
            max_acked_version: AtomicI64::new(0),
            violations: Mutex::new(Vec::new()),
            samples: Mutex::new(Vec::new()),
        }
    }

    pub fn now_ms(&self) -> u64 {
        self.t0.elapsed().as_millis() as u64
    }

    pub fn violation(&self, kind: &str, detail: impl Into<String>) {
        let detail = detail.into();
        let t_ms = self.now_ms();
        eprintln!(
            "[{:>7.1}s] VIOLATION {kind}: {detail}",
            t_ms as f64 / 1000.0
        );
        let mut g = self.violations.lock().unwrap_or_else(|p| p.into_inner());
        if g.len() < MAX_VIOLATIONS {
            g.push(Violation {
                t_ms,
                kind: kind.to_string(),
                detail,
            });
        }
    }

    pub fn violations(&self) -> Vec<Violation> {
        self.violations
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn sample(&self, s: Sample) {
        self.samples
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(s);
    }

    pub fn samples(&self) -> Vec<Sample> {
        self.samples
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Record a write the harness itself made outside the load (setup,
    /// probes), so that the verifier knows the row.
    pub fn record_probe(
        &self,
        coll: &str,
        tok: &str,
        n: i64,
        node: usize,
        outcome: crate::ledger::Outcome,
    ) {
        self.ledger.record(crate::ledger::Event {
            seq: 0,
            t_ms: self.now_ms(),
            coll: coll.to_string(),
            tok: tok.to_string(),
            op: crate::ledger::Op::Create { n },
            outcome,
            proto: "rest",
            node,
            detail: "harness probe".into(),
        });
    }

    pub fn log(&self, msg: impl AsRef<str>) {
        eprintln!("[{:>7.1}s] {}", self.now_ms() as f64 / 1000.0, msg.as_ref());
    }
}
