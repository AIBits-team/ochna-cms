//! The orchestrator: set up the world, run the load and the faults, verify.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use serde_json::json;

use crate::{
    api::{Api, Proto, Res},
    cluster::{self, Cluster},
    ledger::Outcome,
    load,
    model::{self, Doc, EVOLVING, FLEX, TYPED},
    pg::{self, PgCluster, StopMode},
    plan::{FaultKind, Planned, Profile, make_plan},
    rng::Rng,
    schema::{self, Change, SchemaCtl},
    state::{Shared, Violation},
    verify,
};

/// The roadmap's bound: schema versions equal and `/ready` green this long
/// after the recovery.
pub const CONVERGENCE_BOUND: Duration = Duration::from_secs(5);
/// A graceful shutdown must be finished within this.
const SHUTDOWN_BOUND: Duration = Duration::from_secs(10);
/// At most this share of requests may fail where the gate says they must keep
/// succeeding.
const ERROR_BUDGET_PERCENT: u64 = 1;
const NODES: usize = 3;

#[derive(Debug, Clone)]
pub struct Config {
    pub seed: u64,
    pub duration: Duration,
    pub profile: Profile,
    /// How long fault (c) freezes a node (the gate says 10 s).
    pub freeze: Duration,
    pub kinds: Vec<FaultKind>,
    /// Overrides how long (a), (d), (e), (f) and long (b) outages last.
    pub hold: Option<Duration>,
    pub rps: u64,
    pub workdir: Option<PathBuf>,
    pub keep: bool,
    pub server_bin: Option<PathBuf>,
    pub pg_bin: Option<PathBuf>,
    /// Ports of the main and the flex PostgreSQL (free ports when `None`).
    pub pg_ports: Option<(u16, u16)>,
}

impl Config {
    pub fn smoke(seed: u64) -> Config {
        Config {
            seed,
            duration: Duration::from_secs(60),
            profile: Profile::Smoke,
            freeze: Duration::from_secs(4),
            kinds: FaultKind::GATE.to_vec(),
            hold: None,
            rps: 80,
            workdir: None,
            keep: false,
            server_bin: None,
            pg_bin: None,
            pg_ports: None,
        }
    }

    pub fn full(seed: u64, duration: Duration) -> Config {
        Config {
            seed,
            duration,
            profile: Profile::Full,
            freeze: Duration::from_secs(10),
            kinds: {
                let mut k = FaultKind::GATE.to_vec();
                k.push(FaultKind::Term);
                k
            },
            hold: None,
            rps: 80,
            workdir: None,
            keep: false,
            server_bin: None,
            pg_bin: None,
            pg_ports: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Window {
    pub kind: FaultKind,
    pub start_ms: u64,
    pub end_ms: u64,
    pub node: usize,
    /// Requests to this node are left out of the availability budget (the
    /// harness itself restarts it during the window).
    pub skip_node: Option<usize>,
}

#[derive(Debug)]
pub struct Report {
    pub seed: u64,
    pub plan: Vec<Planned>,
    pub violations: Vec<Violation>,
    pub workdir: PathBuf,
    pub summary: Vec<String>,
}

impl Report {
    pub fn passed(&self) -> bool {
        self.violations.is_empty()
    }

    pub fn render(&self, cmd: &str) -> String {
        let mut s = String::new();
        s.push_str(&format!("seed: {}\n", self.seed));
        s.push_str("fault plan:\n");
        for p in &self.plan {
            s.push_str(&format!("  {p}\n"));
        }
        for l in &self.summary {
            s.push_str(&format!("{l}\n"));
        }
        if self.passed() {
            s.push_str("RESULT: PASS\n");
        } else {
            s.push_str(&format!(
                "RESULT: FAIL, {} violation(s), seed {}\n",
                self.violations.len(),
                self.seed
            ));
            for v in &self.violations {
                s.push_str(&format!(
                    "  [{:>7.1}s] {}: {}\n",
                    v.t_ms as f64 / 1000.0,
                    v.kind,
                    v.detail
                ));
            }
            s.push_str(&format!("reproduce the fault sequence: {cmd}\n"));
            s.push_str(&format!(
                "artifacts (node logs, ledger): {}\n",
                self.workdir.display()
            ));
        }
        s
    }
}

/// Build `ochna-server` (or use `OCHNA_SERVER_BIN`) and return its path.
pub fn server_binary() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("OCHNA_SERVER_BIN") {
        return Ok(PathBuf::from(p));
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = std::process::Command::new(cargo)
        .args([
            "build",
            "-p",
            "ochna-server",
            "--bin",
            "ochna-server",
            "--message-format=json",
        ])
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|e| format!("cannot run cargo build: {e}"))?;
    if !out.status.success() {
        return Err("cargo build -p ochna-server failed".into());
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["reason"] == "compiler-artifact" && v["target"]["name"] == "ochna-server")
        .filter_map(|v| v["executable"].as_str().map(PathBuf::from))
        .next_back()
        .ok_or_else(|| "cargo did not report the ochna-server executable".into())
}

struct Env {
    shared: Arc<Shared>,
    ctl: Arc<SchemaCtl>,
    cluster: Cluster,
    pg: PgCluster,
    flex: PgCluster,
    main_url: String,
    windows: Vec<Window>,
    summary: Vec<String>,
}

fn temp_workdir(seed: u64) -> PathBuf {
    std::env::temp_dir().join(format!("ochna-chaos-{}-{seed}", std::process::id()))
}

/// Run the whole thing. `Err` only when the harness itself cannot run (no
/// PostgreSQL binaries, the cluster does not start); a server that misbehaves
/// is a [`Report`] with violations.
pub async fn run(cfg: Config) -> Result<Report, String> {
    let server_bin = match &cfg.server_bin {
        Some(p) => p.clone(),
        None => server_binary()?,
    };
    let pg_bin = match &cfg.pg_bin {
        Some(p) => p.clone(),
        None => pg::find_pg_bin()?,
    };
    let workdir = cfg
        .workdir
        .clone()
        .unwrap_or_else(|| temp_workdir(cfg.seed));
    let _ = std::fs::remove_dir_all(&workdir);
    std::fs::create_dir_all(workdir.join("logs")).map_err(|e| e.to_string())?;
    // postgres (a different OS user when we are root) must reach its directories
    let _ = std::process::Command::new("chmod")
        .arg("755")
        .arg(&workdir)
        .status();

    let (main_port, flex_port) = cfg
        .pg_ports
        .unwrap_or_else(|| (pg::free_port(), pg::free_port()));
    let pg = PgCluster::new(&workdir, "main", main_port, &pg_bin);
    let flex = PgCluster::new(&workdir, "flex", flex_port, &pg_bin);
    eprintln!(
        "chaos: seed {} - starting PostgreSQL on ports {main_port} (main) and {flex_port} (flex)",
        cfg.seed
    );
    pg.create_and_start().await?;
    flex.create_and_start().await?;

    let ports: Vec<u16> = (0..NODES).map(|_| pg::free_port()).collect();
    let mut cluster = Cluster::new(
        &server_bin,
        &workdir.join("logs"),
        NODES,
        &ports,
        &pg.url(),
        &flex.url(),
    );
    let result = run_inner(&cfg, &workdir, &mut cluster, &pg, &flex).await;
    cluster.stop_all().await;
    let keep = cfg.keep || result.as_ref().map(|r| !r.passed()).unwrap_or(true);
    if keep {
        // leave the logs and the ledger, drop the (large) data directories
        pg.destroy().await;
        flex.destroy().await;
    } else {
        pg.destroy().await;
        flex.destroy().await;
        let _ = std::fs::remove_dir_all(&workdir);
    }
    result
}

async fn run_inner(
    cfg: &Config,
    workdir: &Path,
    cluster: &mut Cluster,
    pg: &PgCluster,
    flex: &PgCluster,
) -> Result<Report, String> {
    // --- bring the cluster up -------------------------------------------
    cluster.spawn(0).await?;
    cluster.wait_ready(0, Duration::from_secs(60)).await?;
    for i in 1..NODES {
        cluster.spawn(i).await?;
    }
    for i in 1..NODES {
        cluster.wait_ready(i, Duration::from_secs(60)).await?;
    }
    let api = cluster::login(&cluster.addrs(), 0).await?;
    let shared = Arc::new(Shared::new(api.clone()));
    shared.log("three nodes up, administrator logged in");
    setup_collections(&shared, &api, &pg.url()).await?;

    let mut plan = make_plan(
        cfg.seed,
        cfg.profile,
        cfg.duration,
        cfg.freeze,
        &cfg.kinds,
        NODES,
    );
    if let Some(h) = cfg.hold {
        for p in &mut plan {
            if p.kind != FaultKind::Freeze && !(p.kind == FaultKind::PgRestart && p.variant < 3) {
                p.hold = h;
            }
        }
    }
    shared.log(format!("fault plan for seed {}:", cfg.seed));
    for (i, p) in plan.iter().enumerate() {
        shared.log(format!("  #{i} {p}"));
    }

    let ctl = Arc::new(SchemaCtl::new(NODES));
    let rng = Rng::new(cfg.seed);
    let load_task = tokio::spawn(load::run(
        shared.clone(),
        cfg.rps,
        rng.fork("load"),
        format!("t{:x}", cfg.seed),
    ));
    let schema_task = tokio::spawn(schema::run(shared.clone(), ctl.clone(), rng.fork("schema")));
    let checker = tokio::spawn(consistency_checker(shared.clone(), pg.url()));

    let mut env = Env {
        shared: shared.clone(),
        ctl: ctl.clone(),
        cluster: std::mem::replace(
            cluster,
            Cluster::new(Path::new(""), Path::new(""), 0, &[], "", ""),
        ),
        pg: pg.clone(),
        flex: flex.clone(),
        main_url: pg.url(),
        windows: Vec::new(),
        summary: Vec::new(),
    };

    // warm up: some load and schema changes before the first fault
    tokio::time::sleep(Duration::from_secs(3)).await;

    for (i, p) in plan.iter().enumerate() {
        shared.log(format!("=== fault #{i}: {p}"));
        tokio::time::sleep(p.quiet).await;
        exec_fault(&mut env, p).await;
        for (idx, msg) in env.cluster.unexpected_exits() {
            shared.violation("node_died", format!("node {}: {msg}", idx + 1));
            // keep the run going: bring it back
            let _ = env.cluster.spawn(idx).await;
            let _ = env.cluster.wait_ready(idx, Duration::from_secs(30)).await;
        }
    }

    // --- stop, settle, verify -------------------------------------------
    shared.log("faults done; stopping the load");
    shared.stop.store(true, Ordering::Relaxed);
    let started = load_task.await.unwrap_or(0);
    let _ = schema_task.await;
    let _ = checker.await;
    shared.log(format!("load stopped after {started} requests"));
    for (idx, msg) in env.cluster.unexpected_exits() {
        shared.violation("node_died", format!("node {}: {msg}", idx + 1));
    }

    match verify::wait_converged(&api, &env.main_url, CONVERGENCE_BOUND).await {
        Ok(d) => shared.log(format!("final convergence after {} ms", d.as_millis())),
        Err((d, why)) => shared.violation(
            "final_convergence",
            format!(
                "no convergence {} ms after the end of the load: {why}",
                d.as_millis()
            ),
        ),
    }
    verify::check_ledger(&shared, &env.main_url).await;
    verify::check_schema_ledger(&shared, &ctl.events(), &api).await;
    match verify::registry_vs_physical(&env.main_url).await {
        Ok(d) if d.is_empty() => shared.log("registry and physical tables agree"),
        Ok(d) => shared.violation("registry_physical_disagree", d.join("; ")),
        Err(e) => shared.violation("verify_failed", format!("registry check: {e}")),
    }
    analyse_windows(&env, cfg);
    scan_logs(&env);

    // --- artifacts -------------------------------------------------------
    let lines: Vec<String> = shared
        .ledger
        .snapshot()
        .iter()
        .map(|e| e.to_json().to_string())
        .collect();
    let _ = std::fs::write(workdir.join("ledger.jsonl"), lines.join("\n"));
    let sch: Vec<String> = ctl
        .events()
        .iter()
        .map(|e| {
            json!({"t_ms": e.t_ms, "node": e.node, "op": e.op, "coll": e.coll, "field": e.field,
                   "outcome": e.outcome.name(), "version": e.version, "detail": e.detail})
            .to_string()
        })
        .collect();
    let _ = std::fs::write(workdir.join("schema-ledger.jsonl"), sch.join("\n"));

    let (acked, refused, unknown) = shared.ledger.counts();
    env.summary.push(format!(
        "writes: {acked} acknowledged, {refused} refused, {unknown} unknown outcome; schema changes acknowledged: {}",
        ctl.acked_count()
    ));
    let report = Report {
        seed: cfg.seed,
        plan,
        violations: shared.violations(),
        workdir: workdir.to_path_buf(),
        summary: env.summary.clone(),
    };
    let _ = std::fs::write(
        workdir.join("report.txt"),
        report.render(&format!(
            "cargo run -p ochna-chaos -- --seed {} --duration {} --profile {}",
            cfg.seed,
            cfg.duration.as_secs(),
            if cfg.profile == Profile::Smoke {
                "smoke"
            } else {
                "full"
            }
        )),
    );
    *cluster = env.cluster;
    Ok(report)
}

async fn setup_collections(shared: &Shared, api: &Api, main_url: &str) -> Result<(), String> {
    let typed_fields = |unique: bool| {
        json!([
            {"name": "tok", "type": "string", "nullable": false, "unique": unique},
            {"name": "n", "type": "integer", "nullable": false},
            {"name": "body", "type": "text"},
            {"name": "chk", "type": "string", "nullable": false},
        ])
    };
    for name in TYPED.iter().chain([&EVOLVING]) {
        let r = api
            .json(
                0,
                "POST",
                "/schema/collections",
                Some(&json!({"name": name, "fields": typed_fields(true)})),
            )
            .await;
        if !matches!(r, Res::Ok(_)) {
            return Err(format!("cannot create collection {name}: {}", r.describe()));
        }
    }
    let r = api
        .json(
            0,
            "POST",
            "/schema/collections",
            Some(&json!({"name": FLEX, "mode": "flex", "fields": typed_fields(false)})),
        )
        .await;
    if !matches!(r, Res::Ok(_)) {
        return Err(format!(
            "cannot create the flex collection: {}",
            r.describe()
        ));
    }
    verify::wait_converged(api, main_url, Duration::from_secs(10))
        .await
        .map_err(|(_, why)| format!("the nodes do not converge after the setup: {why}"))?;
    // every node must serve a write to each collection before the run starts
    for node in 0..NODES {
        for coll in model::ALL_DATA {
            let tok = format!("warm-{node}-{coll}");
            let doc = Doc::make(&tok, 1);
            let r = api.create(node, Proto::Rest, coll, &doc).await;
            shared.record_probe(
                coll,
                &tok,
                1,
                node,
                if matches!(r, Res::Ok(_)) {
                    Outcome::Acked
                } else {
                    Outcome::Unknown
                },
            );
            if !matches!(r, Res::Ok(_)) {
                return Err(format!(
                    "warm-up write to {coll} via node {} failed: {}",
                    node + 1,
                    r.describe()
                ));
            }
        }
    }
    Ok(())
}

/// Registry against physical tables, in a loop, while everything is going on.
async fn consistency_checker(shared: Arc<Shared>, url: String) {
    let (mut checks, mut skipped) = (0u64, 0u64);
    while !shared.stop.load(Ordering::Relaxed) {
        match verify::registry_vs_physical(&url).await {
            Ok(d) if d.is_empty() => checks += 1,
            Ok(d) => {
                // a second, independent snapshot must agree before it is reported
                tokio::time::sleep(Duration::from_millis(150)).await;
                match verify::registry_vs_physical(&url).await {
                    Ok(d2) if !d2.is_empty() => shared.violation(
                        "registry_physical_disagree",
                        format!("{} (again: {})", d.join("; "), d2.join("; ")),
                    ),
                    _ => checks += 1,
                }
            }
            Err(_) => skipped += 1,
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    shared.log(format!(
        "consistency checker: {checks} consistent snapshots of registry and tables, {skipped} skipped (database unreachable)"
    ));
}

// ----------------------------------------------------------------------
// faults
// ----------------------------------------------------------------------

async fn exec_fault(env: &mut Env, p: &Planned) {
    let start_ms = env.shared.now_ms();
    let t_recover = match p.kind {
        FaultKind::Kill | FaultKind::Term => fault_node_down(env, p).await,
        FaultKind::PgRestart => fault_pg_restart(env, p).await,
        FaultKind::Freeze => fault_freeze(env, p).await,
        FaultKind::SchemaWhileDown => fault_schema_while_down(env, p).await,
        FaultKind::FlexDown => fault_flex_down(env, p).await,
    };
    let end_ms = env.shared.now_ms();
    if p.kind != FaultKind::FlexDown {
        env.windows.push(Window {
            kind: p.kind,
            start_ms,
            end_ms: t_recover.0,
            node: p.node,
            skip_node: None,
        });
    }
    // recovered: every node ready, one schema version, within the bound
    // Convergence is judged while the schema worker keeps going: a commit
    // between two looks only delays the next look by 50 ms.
    let since = t_recover.1.elapsed();
    let budget = CONVERGENCE_BOUND.saturating_sub(since);
    match verify::wait_converged(&env.shared.api, &env.main_url, budget).await {
        Ok(d) => env.shared.log(format!(
            "converged {} ms after the recovery (bound {} ms)",
            (since + d).as_millis(),
            CONVERGENCE_BOUND.as_millis()
        )),
        Err((_, why)) => {
            // keep waiting to see whether it converges at all
            let late =
                verify::wait_converged(&env.shared.api, &env.main_url, Duration::from_secs(40))
                    .await;
            let total = t_recover.1.elapsed();
            match late {
                Ok(_) => env.shared.violation(
                    "convergence_slow",
                    format!(
                        "after ({}) {}: converged after {} ms, bound {} ms; first obstacle: {why}",
                        p.kind.letter(),
                        p.kind.name(),
                        total.as_millis(),
                        CONVERGENCE_BOUND.as_millis()
                    ),
                ),
                Err((_, why2)) => env.shared.violation(
                    "never_converged",
                    format!(
                        "after ({}) {}: still not converged after {} ms: {why2}",
                        p.kind.letter(),
                        p.kind.name(),
                        total.as_millis()
                    ),
                ),
            }
        }
    }
    let _ = end_ms;
}

/// (a) and (f): take a node down, bring it back. Returns (window end, recovery instant).
async fn fault_node_down(env: &mut Env, p: &Planned) -> (u64, Instant) {
    let sh = env.shared.clone();
    let node = p.node;
    env.ctl.set_down(node, true);
    if p.kind == FaultKind::Kill {
        sh.log(format!("kill -9 node {}", node + 1));
        env.cluster.kill9(node).await;
    } else {
        sh.log(format!("SIGTERM node {}", node + 1));
        match env.cluster.term_and_wait(node, SHUTDOWN_BOUND).await {
            Some(d) => sh.log(format!(
                "node {} exited {} ms after SIGTERM",
                node + 1,
                d.as_millis()
            )),
            None => sh.violation(
                "shutdown_hang",
                format!(
                    "node {} did not exit within {} s of SIGTERM (killed)",
                    node + 1,
                    SHUTDOWN_BOUND.as_secs()
                ),
            ),
        }
    }
    tokio::time::sleep(p.hold).await;
    rejoin(env, node, "restart").await
}

/// Start a node process again and check what it serves from the first answer on.
async fn rejoin(env: &mut Env, node: usize, how: &str) -> (u64, Instant) {
    let sh = env.shared.clone();
    let floor = verify::db_version(&env.main_url).await.unwrap_or(0);
    let t_recover = Instant::now();
    let end_ms = sh.now_ms();
    if let Err(e) = env.cluster.spawn(node).await {
        sh.violation("restart_failed", e);
        return (end_ms, t_recover);
    }
    env.ctl.set_down(node, false);
    watch_rejoin(env, node, floor, how, t_recover, Vec::new()).await;
    (end_ms, t_recover)
}

/// Requests for the schema that are already waiting in the node's socket when
/// it is resumed, so that they are the first thing it serves.
fn queued_schema_probes(
    api: &Api,
    node: usize,
    count: usize,
) -> Vec<tokio::task::JoinHandle<Option<i64>>> {
    (0..count)
        .map(|_| {
            let api = api.clone();
            tokio::spawn(async move { verify::node_schema(&api, node).await.ok().map(|(v, _)| v) })
        })
        .collect()
}

/// From the moment the node can be asked: every /schema answer and the first
/// /ready=200 must show at least the version the database had before.
async fn watch_rejoin(
    env: &mut Env,
    node: usize,
    floor: i64,
    how: &str,
    t0: Instant,
    pre: Vec<tokio::task::JoinHandle<Option<i64>>>,
) {
    let sh = env.shared.clone();
    let addr = env.cluster.nodes[node].addr;
    let deadline = Duration::from_secs(30);
    let (mut answers, mut stale) = (0u32, 0u32);
    let mut first_ready: Option<Duration> = None;
    let mut worst_stale: i64 = 0;
    for h in pre {
        if let Ok(Some(v)) = h.await {
            answers += 1;
            if v < floor {
                stale += 1;
                worst_stale = worst_stale.max(floor - v);
            }
        }
    }
    while t0.elapsed() < deadline {
        // /schema first: serving a stale schema at all is the strict failure
        if let Ok((v, _)) = verify::node_schema(&sh.api, node).await {
            answers += 1;
            if v < floor {
                stale += 1;
                worst_stale = worst_stale.max(floor - v);
            }
        }
        match cluster::ready(addr, Duration::from_secs(2)).await {
            Some((200, body)) => {
                let served = body["version"].as_i64().unwrap_or(-1);
                if served < floor {
                    sh.violation(
                        "ready_but_stale",
                        format!("node {} answered /ready 200 after the {how} serving schema v{served} while the database was at v{floor} already", node + 1),
                    );
                }
                first_ready = Some(t0.elapsed());
                break;
            }
            _ => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
    if stale > 0 {
        sh.violation(
            "stale_schema_served",
            format!(
                "node {} served an older schema after the {how}: {stale} of {answers} answers to GET /schema were behind the database's v{floor} (up to {worst_stale} versions)",
                node + 1
            ),
        );
    }
    match first_ready {
        Some(d) => sh.log(format!(
            "node {} /ready green {} ms after the {how}",
            node + 1,
            d.as_millis()
        )),
        None => sh.violation(
            "not_ready",
            format!("node {} never became ready after the {how}", node + 1),
        ),
    }
}

/// (b)
async fn fault_pg_restart(env: &mut Env, p: &Planned) -> (u64, Instant) {
    let sh = env.shared.clone();
    let how = match p.variant {
        0 => "pg_ctl restart -m fast",
        1 => "pg_ctl restart -m immediate (crash recovery)",
        3 => "stop, stay down for the hold time, start",
        4 => "stop, start a node while it is down, start",
        _ => "terminate every backend (server stays up)",
    };
    sh.log(format!("PostgreSQL: {how}"));
    let r = match p.variant {
        0 => env.pg.restart(StopMode::Fast).await,
        1 => env.pg.restart(StopMode::Immediate).await,
        3 => async {
            env.pg.stop(StopMode::Fast).await?;
            tokio::time::sleep(p.hold).await;
            env.pg.start().await
        }
        .await,
        4 => async {
            env.pg.stop(StopMode::Fast).await?;
            // a node that is started while the database is down must wait for it
            env.ctl.set_down(p.node, true);
            env.cluster.kill9(p.node).await;
            env.cluster.spawn(p.node).await?;
            tokio::time::sleep(p.hold).await;
            let exited = env.cluster.unexpected_exits();
            for (idx, msg) in &exited {
                sh.violation(
                    "startup_without_database",
                    format!("node {}: {msg}; a node started while PostgreSQL is down should wait for it", idx + 1),
                );
            }
            env.pg.start().await
        }
        .await,
        _ => terminate_backends(&env.main_url).await,
    };
    if let Err(e) = r {
        sh.violation("harness_error", format!("PostgreSQL restart failed: {e}"));
    }
    let t = Instant::now();
    let end = sh.now_ms();
    if p.variant == 4 {
        env.ctl.set_down(p.node, false);
        if !env.cluster.is_running(p.node) {
            let _ = env.cluster.spawn(p.node).await;
        }
        match env
            .cluster
            .wait_ready(p.node, Duration::from_secs(40))
            .await
        {
            Ok(d) => {
                sh.log(format!(
                    "node {} ready {} ms after PostgreSQL was back",
                    p.node + 1,
                    d.as_millis()
                ));
                if d > CONVERGENCE_BOUND {
                    sh.violation(
                        "startup_slow_after_database",
                        format!(
                            "node {} needed {} ms after PostgreSQL was back (bound {} ms)",
                            p.node + 1,
                            d.as_millis(),
                            CONVERGENCE_BOUND.as_millis()
                        ),
                    );
                }
            }
            Err(e) => sh.violation("restart_failed", e),
        }
    }
    // pool recovery: every node must serve a typed read again
    for node in 0..NODES {
        let mut ok = None;
        while t.elapsed() < Duration::from_secs(30) {
            if let Res::Ok(_) = sh.api.list(node, Proto::Rest, TYPED[0], 1, 0).await {
                ok = Some(t.elapsed());
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        match ok {
            Some(d) => sh.log(format!(
                "node {} serves a read {} ms after the PostgreSQL restart",
                node + 1,
                d.as_millis()
            )),
            None => sh.violation(
                "pool_not_recovered",
                format!(
                    "node {} still cannot read 30 s after PostgreSQL was back",
                    node + 1
                ),
            ),
        }
    }
    (end, t)
}

async fn terminate_backends(url: &str) -> Result<(), String> {
    use sqlx::Executor;
    let mut c = verify::connect(url).await?;
    c.execute("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE pid <> pg_backend_pid() AND datname = current_database()")
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// (c)
async fn fault_freeze(env: &mut Env, p: &Planned) -> (u64, Instant) {
    let sh = env.shared.clone();
    let node = p.node;
    sh.log(format!(
        "SIGSTOP node {} for {} ms",
        node + 1,
        p.hold.as_millis()
    ));
    env.ctl.set_down(node, true);
    if let Err(e) = env.cluster.signal(node, "STOP").await {
        sh.violation("harness_error", e);
    }
    tokio::time::sleep(p.hold).await;
    let floor = verify::db_version(&env.main_url).await.unwrap_or(0);
    let end_ms = sh.now_ms();
    let pre = queued_schema_probes(&sh.api, node, 4);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let t = Instant::now();
    if let Err(e) = env.cluster.signal(node, "CONT").await {
        sh.violation("harness_error", e);
    }
    env.ctl.set_down(node, false);
    sh.log(format!("SIGCONT node {}", node + 1));
    watch_rejoin(env, node, floor, "SIGCONT", t, pre).await;
    (end_ms, t)
}

/// (d)
async fn fault_schema_while_down(env: &mut Env, p: &Planned) -> (u64, Instant) {
    let sh = env.shared.clone();
    let node = p.node;
    let how = if p.variant == 0 { "kill -9" } else { "SIGSTOP" };
    sh.log(format!(
        "{how} node {}, then schema changes through the others",
        node + 1
    ));
    env.ctl.set_down(node, true);
    if p.variant == 0 {
        env.cluster.kill9(node).await;
    } else if let Err(e) = env.cluster.signal(node, "STOP").await {
        sh.violation("harness_error", e);
    }
    // the schema worker goes on, faster, on the nodes that are up
    env.ctl.clear_burst_versions();
    env.ctl.burst.store(true, Ordering::Relaxed);
    let t = Instant::now();
    while (env.ctl.burst_versions().len() < 4 || t.elapsed() < p.hold)
        && t.elapsed() < Duration::from_secs(15)
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // and one deterministic change the rejoining node must serve at once
    env.ctl.pause().await;
    let up: Vec<usize> = (0..NODES).filter(|n| *n != node).collect();
    let field = format!("d{}", env.shared.now_ms());
    let ev = schema::perform(
        &sh,
        &env.ctl,
        up[0],
        &Change::add_field(EVOLVING, &field, "string"),
    )
    .await;
    env.ctl.burst.store(false, Ordering::Relaxed);
    let burst = env.ctl.burst_versions();
    if burst.is_empty() {
        sh.violation(
            "no_schema_change_while_down",
            format!(
                "no schema change could be made while node {} was down",
                node + 1
            ),
        );
    }
    let want = burst.iter().copied().max().unwrap_or(0);
    env.ctl.resume();

    let floor = verify::db_version(&env.main_url).await.unwrap_or(0);
    let t_recover = Instant::now();
    let end_ms = sh.now_ms();
    if p.variant == 0 {
        if let Err(e) = env.cluster.spawn(node).await {
            sh.violation("restart_failed", e);
            return (end_ms, t_recover);
        }
        env.ctl.set_down(node, false);
        watch_rejoin(env, node, floor.max(want), "rejoin", t_recover, Vec::new()).await;
    } else {
        let pre = queued_schema_probes(&sh.api, node, 4);
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Err(e) = env.cluster.signal(node, "CONT").await {
            sh.violation("harness_error", e);
        }
        env.ctl.set_down(node, false);
        watch_rejoin(env, node, floor.max(want), "rejoin", t_recover, pre).await;
    }

    // it must use the new field, not just report it
    if ev.outcome == Outcome::Acked {
        let tok = format!("d-{}-{}", node, sh.now_ms());
        let mut body = Doc::make(&tok, 1).to_json();
        body[&field] = json!("served");
        let r = sh
            .api
            .json(node, "POST", &format!("/items/{EVOLVING}"), Some(&body))
            .await;
        sh.record_probe(
            EVOLVING,
            &tok,
            1,
            node,
            match &r {
                Res::Ok(_) => Outcome::Acked,
                Res::Rejected { .. } | Res::NotSent(_) => Outcome::NotApplied,
                Res::Unknown(_) => Outcome::Unknown,
            },
        );
        match r {
            Res::Ok(_) => {}
            other => sh.violation(
                "rejoined_node_rejects_new_field",
                format!(
                    "node {} refuses a write using {EVOLVING}.{field}, added while it was down: {}",
                    node + 1,
                    other.describe()
                ),
            ),
        }
    }
    (end_ms, t_recover)
}

/// (e)
async fn fault_flex_down(env: &mut Env, p: &Planned) -> (u64, Instant) {
    let sh = env.shared.clone();
    let mode = if p.variant == 1 {
        StopMode::Immediate
    } else {
        StopMode::Fast
    };
    sh.log("stopping the Flex database");
    if let Err(e) = env.flex.stop(mode).await {
        sh.violation(
            "harness_error",
            format!("cannot stop the flex database: {e}"),
        );
    }
    let start_ms = sh.now_ms();
    // what do the nodes say about themselves meanwhile?
    let hold = Instant::now();
    let mut ready_codes = std::collections::BTreeMap::<u16, u32>::new();
    while hold.elapsed() < p.hold {
        for n in 0..NODES {
            if let Some((s, _)) =
                cluster::ready(env.cluster.nodes[n].addr, Duration::from_secs(5)).await
            {
                *ready_codes.entry(s).or_default() += 1;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if p.variant == 2 {
        // a node that starts while the flex database is down must still come up (typed collections work)
        env.ctl.set_down(p.node, true);
        env.cluster.kill9(p.node).await;
        sh.log(format!(
            "node {} restarted while the flex database is down",
            p.node + 1
        ));
        let t0 = Instant::now();
        let started = env.cluster.spawn(p.node).await;
        let ready = match started {
            Ok(()) => {
                env.cluster
                    .wait_ready(p.node, Duration::from_secs(20))
                    .await
            }
            Err(e) => Err(e),
        };
        match ready {
            Ok(d) => sh.log(format!(
                "node {} ready {} ms after its start, flex still down",
                p.node + 1,
                d.as_millis()
            )),
            Err(e) => {
                sh.violation(
                    "start_without_flex",
                    format!("node {} cannot start while the flex database is down (typed collections should not depend on it): {e} after {} ms", p.node + 1, t0.elapsed().as_millis()),
                );
                let _ = env.cluster.unexpected_exits();
            }
        }
        env.ctl.set_down(p.node, false);
    }
    sh.log(format!("/ready during the flex outage: {ready_codes:?}"));
    env.summary.push(format!(
        "(e) /ready answers during the flex outage: {ready_codes:?}"
    ));
    sh.log("starting the Flex database");
    if let Err(e) = env.flex.start().await {
        sh.violation(
            "harness_error",
            format!("cannot start the flex database: {e}"),
        );
    }
    let t = Instant::now();
    let end_ms = sh.now_ms();
    if !env.cluster.is_running(p.node) {
        // the node that could not start: bring it up now, so the run goes on
        let _ = env.cluster.spawn(p.node).await;
        let _ = env
            .cluster
            .wait_ready(p.node, Duration::from_secs(30))
            .await;
    }
    env.windows.push(Window {
        kind: FaultKind::FlexDown,
        start_ms,
        end_ms,
        node: usize::MAX,
        skip_node: (p.variant == 2).then_some(p.node),
    });
    // flex must serve again on every node
    for node in 0..NODES {
        let mut ok = None;
        while t.elapsed() < Duration::from_secs(30) {
            if let Res::Ok(_) = sh.api.list(node, Proto::Rest, FLEX, 1, 0).await {
                ok = Some(t.elapsed());
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        match ok {
            Some(d) => {
                sh.log(format!("node {} serves flex {} ms after the flex database is back", node + 1, d.as_millis()));
                if d > CONVERGENCE_BOUND {
                    sh.violation(
                        "flex_recovery_slow",
                        format!("node {} needed {} ms to serve the flex collection again (bound {} ms)", node + 1, d.as_millis(), CONVERGENCE_BOUND.as_millis()),
                    );
                }
            }
            None => sh.violation(
                "flex_not_recovered",
                format!("node {} still cannot serve the flex collection 30 s after the flex database is back", node + 1),
            ),
        }
    }
    // the window recorded above is the one the budget uses; do not record twice
    (u64::MAX, t)
}

// ----------------------------------------------------------------------
// analysis
// ----------------------------------------------------------------------

fn analyse_windows(env: &Env, cfg: &Config) {
    let sh = &env.shared;
    let samples = sh.samples();
    let total_all = samples.len();
    let errors_all = samples.iter().filter(|s| s.error).count();
    sh.log(format!(
        "{total_all} requests in total, {errors_all} failed ({:.2} %)",
        100.0 * errors_all as f64 / total_all.max(1) as f64
    ));
    for w in &env.windows {
        let in_window = |s: &&crate::state::Sample| s.t_ms >= w.start_ms && s.t_ms < w.end_ms;
        match w.kind {
            FaultKind::Freeze => {
                let pool: Vec<_> = samples
                    .iter()
                    .filter(in_window)
                    .filter(|s| s.node != w.node && model::is_unaffected(s.coll))
                    .collect();
                budget(env, "(c) frozen node", &pool, cfg);
            }
            FaultKind::FlexDown if w.node == usize::MAX => {
                let pool: Vec<_> = samples
                    .iter()
                    .filter(in_window)
                    .filter(|s| model::is_unaffected(s.coll) && Some(s.node) != w.skip_node)
                    .collect();
                budget(env, "(e) flex database down", &pool, cfg);
                let flex: Vec<_> = samples
                    .iter()
                    .filter(in_window)
                    .filter(|s| s.coll == FLEX)
                    .collect();
                let failed = flex.iter().filter(|s| s.error).count();
                let slowest = flex
                    .iter()
                    .filter(|s| s.error)
                    .map(|s| s.latency_ms)
                    .max()
                    .unwrap_or(0);
                let slowest_any = flex.iter().map(|s| s.latency_ms).max().unwrap_or(0);
                let line = format!(
                    "(e) flex requests during the outage: {} sent, {failed} failed, slowest failure {slowest} ms, slowest of all {slowest_any} ms",
                    flex.len()
                );
                if slowest_any > 3000 {
                    sh.violation(
                        "slow_request_during_outage",
                        format!("a flex request sent while the flex database was down took {slowest_any} ms (it should fail fast, or at least answer within a few seconds)"),
                    );
                }
                sh.log(&line);
                if slowest > 5000 {
                    sh.violation(
                        "slow_failure",
                        format!("a flex request took {slowest} ms to fail while the flex database was down (should fail fast)"),
                    );
                }
            }
            _ => {
                let pool: Vec<_> = samples.iter().filter(in_window).collect();
                let errors = pool.iter().filter(|s| s.error).count();
                sh.log(format!(
                    "({}) {}: {} requests during the fault, {errors} failed (informational)",
                    w.kind.letter(),
                    w.kind.name(),
                    pool.len()
                ));
            }
        }
    }
}

fn budget(env: &Env, label: &str, pool: &[&crate::state::Sample], _cfg: &Config) {
    let total = pool.len() as u64;
    let errors = pool.iter().filter(|s| s.error).count() as u64;
    let line = format!(
        "{label}: {total} requests to unaffected collections, {errors} failed ({:.2} %, budget {ERROR_BUDGET_PERCENT} %)",
        100.0 * errors as f64 / total.max(1) as f64
    );
    env.shared.log(&line);
    if total < 30 {
        env.shared.violation(
            "too_few_samples",
            format!("{label}: only {total} requests in the window, the budget cannot be judged"),
        );
    } else if errors * 100 > total * ERROR_BUDGET_PERCENT {
        env.shared.violation("availability_budget", line);
    }
}

fn scan_logs(env: &Env) {
    for n in &env.cluster.nodes {
        let text = std::fs::read_to_string(&n.log).unwrap_or_default();
        let panics = text.lines().filter(|l| l.contains("panicked at")).count();
        let errors = text.lines().filter(|l| l.contains(" ERROR ")).count();
        let warns = text.lines().filter(|l| l.contains(" WARN ")).count();
        env.shared.log(format!(
            "{} log: {} starts, {errors} ERROR, {warns} WARN, {panics} panics ({})",
            n.id,
            n.spawns,
            n.log.display()
        ));
        if panics > 0 {
            env.shared.violation(
                "node_panicked",
                format!("{} logged {panics} panic(s): {}", n.id, n.log.display()),
            );
        }
    }
}
