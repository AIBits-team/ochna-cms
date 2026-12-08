//! The fault plan: a pure function of the seed.

use std::time::Duration;

use crate::rng::Rng;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultKind {
    /// (a) `kill -9` of a node, restarted after a pause.
    Kill,
    /// (b) PostgreSQL restart: all connections dropped.
    PgRestart,
    /// (c) a node frozen with SIGSTOP, resumed with SIGCONT.
    Freeze,
    /// (d) a schema change while another node is down; it then rejoins.
    SchemaWhileDown,
    /// (e) the Flex database is stopped.
    FlexDown,
    /// Beyond the gate: SIGTERM (graceful shutdown), restarted after a pause.
    Term,
}

impl FaultKind {
    pub const GATE: [FaultKind; 5] = [
        FaultKind::Kill,
        FaultKind::PgRestart,
        FaultKind::Freeze,
        FaultKind::SchemaWhileDown,
        FaultKind::FlexDown,
    ];

    pub fn letter(self) -> &'static str {
        match self {
            FaultKind::Kill => "a",
            FaultKind::PgRestart => "b",
            FaultKind::Freeze => "c",
            FaultKind::SchemaWhileDown => "d",
            FaultKind::FlexDown => "e",
            FaultKind::Term => "f",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            FaultKind::Kill => "kill -9 a node",
            FaultKind::PgRestart => "PostgreSQL restart",
            FaultKind::Freeze => "node frozen (SIGSTOP/SIGCONT)",
            FaultKind::SchemaWhileDown => "schema change while a node is down",
            FaultKind::FlexDown => "Flex database down",
            FaultKind::Term => "SIGTERM (graceful shutdown)",
        }
    }

    pub fn parse(s: &str) -> Option<FaultKind> {
        match s.trim().to_ascii_lowercase().as_str() {
            "a" | "kill" => Some(FaultKind::Kill),
            "b" | "pg" | "pg-restart" => Some(FaultKind::PgRestart),
            "c" | "freeze" => Some(FaultKind::Freeze),
            "d" | "schema" | "schema-while-down" => Some(FaultKind::SchemaWhileDown),
            "e" | "flex" | "flex-down" => Some(FaultKind::FlexDown),
            "f" | "term" | "sigterm" => Some(FaultKind::Term),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// Every gate fault once, in seeded order, short pauses (CI, `cargo test`).
    Smoke,
    /// Every fault once in order, then a seeded random sequence until the
    /// duration is used.
    Full,
}

#[derive(Debug, Clone)]
pub struct Planned {
    pub kind: FaultKind,
    pub node: usize,
    /// Load only, before the fault.
    pub quiet: Duration,
    /// How long the fault lasts (down time, freeze, outage), where it has one.
    pub hold: Duration,
    /// Kind-specific: (b) 0 fast, 1 immediate, 2 terminate backends, 3 stopped for `hold`, 4 stopped for `hold` with a node started meanwhile;
    /// (d) 0 kill -9, 1 freeze; (e) 0 fast, 1 immediate, 2 fast and a node is restarted during the outage.
    pub variant: u8,
}

impl std::fmt::Display for Planned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "({}) {} node={} quiet={}ms hold={}ms variant={}",
            self.kind.letter(),
            self.kind.name(),
            self.node + 1,
            self.quiet.as_millis(),
            self.hold.as_millis(),
            self.variant
        )
    }
}

fn one(
    rng: &mut Rng,
    kind: FaultKind,
    nodes: usize,
    freeze: Duration,
    quiet: (u64, u64),
    long_outages: bool,
) -> Planned {
    let node = rng.below(nodes);
    let (hold, variant) = match kind {
        FaultKind::Kill | FaultKind::Term => (Duration::from_millis(rng.range(1000, 3000)), 0),
        FaultKind::PgRestart => {
            // 0 fast, 1 immediate, 2 terminate backends; in the long profile also
            // 3: stopped for several seconds (longer than a pool's acquire timeout),
            // 4: like 3, and a node is started while PostgreSQL is down
            let v = rng.below(if long_outages { 5 } else { 3 }) as u8;
            let hold = if v >= 3 { rng.range(3000, 14000) } else { 0 };
            (Duration::from_millis(hold), v)
        }
        FaultKind::Freeze => (freeze, 0),
        FaultKind::SchemaWhileDown => (
            Duration::from_millis(rng.range(3000, 5000)),
            rng.below(2) as u8,
        ),
        FaultKind::FlexDown => (
            Duration::from_millis(rng.range(3000, 6000)),
            rng.below(3) as u8,
        ),
    };
    Planned {
        kind,
        node,
        quiet: Duration::from_millis(rng.range(quiet.0, quiet.1)),
        hold,
        variant,
    }
}

/// Time one fault is expected to take, for filling the duration.
fn estimate(p: &Planned) -> Duration {
    p.quiet + p.hold + Duration::from_secs(8)
}

/// The plan for `seed`: the same arguments always give the same plan.
pub fn make_plan(
    seed: u64,
    profile: Profile,
    duration: Duration,
    freeze: Duration,
    kinds: &[FaultKind],
    nodes: usize,
) -> Vec<Planned> {
    let mut rng = Rng::new(seed).fork("faults");
    let mut plan = Vec::new();
    match profile {
        Profile::Smoke => {
            let mut order = kinds.to_vec();
            rng.shuffle(&mut order);
            for k in order {
                plan.push(one(&mut rng, k, nodes, freeze, (1200, 2200), false));
            }
        }
        Profile::Full => {
            let mut used = Duration::ZERO;
            // one at a time, in the order of the gate
            for k in kinds {
                let p = one(&mut rng, *k, nodes, freeze, (2500, 4000), true);
                used += estimate(&p);
                plan.push(p);
            }
            // then a random sequence
            loop {
                let k = *rng.pick(kinds);
                let p = one(&mut rng, k, nodes, freeze, (800, 3500), true);
                if used + estimate(&p) > duration {
                    break;
                }
                used += estimate(&p);
                plan.push(p);
            }
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plan_depends_only_on_the_seed() {
        let k = FaultKind::GATE;
        let d = Duration::from_secs(120);
        let f = Duration::from_secs(10);
        let a = make_plan(42, Profile::Full, d, f, &k, 3);
        let b = make_plan(42, Profile::Full, d, f, &k, 3);
        let c = make_plan(43, Profile::Full, d, f, &k, 3);
        let show = |p: &[Planned]| p.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(show(&a), show(&b));
        assert_ne!(show(&a), show(&c));
        assert!(a.len() >= 5);
        let s = make_plan(1, Profile::Smoke, d, f, &k, 3);
        assert_eq!(s.len(), 5);
    }
}
