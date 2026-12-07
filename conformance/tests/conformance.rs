//! The conformance suite: every scenario through REST, GraphQL and SOAP 1.1 and 1.2.
//!
//! Needs PostgreSQL (`TEST_DATABASE_URL`, see `crates/scripts/test-pg.sh`). Writes
//! `conformance/REPORT.md`. Environment: `CONFORMANCE_FILTER=<substring of a
//! scenario id>` runs a subset (the report is then not written), and
//! `CONFORMANCE_JOBS=<n>` sets how many runs share the database server (default 3).

use ochna_conformance::{catalog, report, run, scenario::Proto};

/// `CONFORMANCE_TRACE=<scenario id>`: print what every protocol answered, step by step.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trace_one_scenario_when_asked() {
    let Ok(id) = std::env::var("CONFORMANCE_TRACE") else {
        return;
    };
    let s = catalog::all()
        .into_iter()
        .find(|s| s.id == id)
        .unwrap_or_else(|| panic!("no scenario '{id}'"));
    for proto in Proto::ALL {
        let t = run::play(&s, proto).await;
        println!("=== {} / {}", s.id, proto.label());
        for st in &t.steps {
            println!("  {}: {:?}", st.label, st.outcome);
            if let Some(state) = &st.state {
                println!("    state: {state}");
            }
        }
        println!("  final: {}", t.final_state);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_three_protocols_agree() {
    let filter = std::env::var("CONFORMANCE_FILTER").ok();
    let jobs = std::env::var("CONFORMANCE_JOBS")
        .ok()
        .and_then(|j| j.parse().ok())
        .unwrap_or(3);
    let all = catalog::all();
    let scenarios: Vec<_> = all
        .into_iter()
        .filter(|s| filter.as_deref().is_none_or(|f| s.id.contains(f)))
        .collect();
    assert!(!scenarios.is_empty(), "no scenario matches the filter");
    let results = run::run_all(scenarios.clone(), jobs).await;
    let markdown = report::render(&scenarios, &results);
    if filter.is_none() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/REPORT.md");
        std::fs::write(path, &markdown).expect("write conformance/REPORT.md");
    }
    let failed: Vec<_> = results.iter().filter(|r| r.failed()).collect();
    if !failed.is_empty() {
        let mut msg = format!("{} scenario(s) disagree:\n", failed.len());
        for r in failed {
            msg.push_str(&format!("\n== {} ({})\n", r.id, r.title));
            for (p, v) in &r.verdicts {
                if let run::Verdict::Fail(lines) = v {
                    for l in lines {
                        msg.push_str(&format!("[{}] {l}\n", p.label()));
                    }
                }
            }
        }
        panic!("{msg}");
    }
}
