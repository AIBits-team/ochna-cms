//! `cargo run -p ochna-chaos -- --seed N --duration 120`

use std::{path::PathBuf, process::ExitCode, time::Duration};

use ochna_chaos::{Config, FaultKind, Profile, run};

const USAGE: &str = "\
ochna-chaos: chaos test of three ochna-server processes (docs/resilience.md)

  cargo run -p ochna-chaos -- [options]

  --seed N          seed of the fault plan and the load (default: derived from the clock; printed)
  --duration SECS   time budget of the fault sequence (default 120)
  --profile P       full (default): every fault once, then a random sequence; smoke: every gate fault once, short
  --faults LIST     comma separated: a,b,c,d,e,f (kill, pg, freeze, schema, flex, term); default all (smoke: a-e)
  --freeze SECS     how long fault (c) freezes a node (default 10; smoke 4)
  --hold SECS       override how long the node-down / outage faults last
  --rps N           requests per second of the load (default 80)
  --workdir DIR     where logs and the ledger go (default: a temp directory)
  --keep            keep the work directory also when the run passes
  --server-bin P    ochna-server binary (default: cargo build -p ochna-server; or OCHNA_SERVER_BIN)
  --pg-bin DIR      PostgreSQL bin directory (default: PGBIN, pg_config, /usr/lib/postgresql/*)
  --pg-ports A,B    ports of the main and the flex PostgreSQL (default: free ports)
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cfg = Config::full(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() % 1_000_000)
            .unwrap_or(1),
        Duration::from_secs(120),
    );
    let mut freeze_set = false;
    let mut kinds_set = false;
    let mut profile = Profile::Full;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let mut val = || {
            i += 1;
            args.get(i).cloned().unwrap_or_default()
        };
        match a {
            "-h" | "--help" => {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "--seed" => cfg.seed = val().parse().unwrap_or(1),
            "--duration" => cfg.duration = Duration::from_secs(val().parse().unwrap_or(120)),
            "--profile" => {
                profile = if val() == "smoke" {
                    Profile::Smoke
                } else {
                    Profile::Full
                };
            }
            "--faults" => {
                let v = val();
                let parsed: Option<Vec<FaultKind>> = v.split(',').map(FaultKind::parse).collect();
                match parsed {
                    Some(k) if !k.is_empty() => {
                        cfg.kinds = k;
                        kinds_set = true;
                    }
                    _ => {
                        eprintln!("bad --faults '{v}'");
                        return ExitCode::from(2);
                    }
                }
            }
            "--freeze" => {
                cfg.freeze = Duration::from_secs(val().parse().unwrap_or(10));
                freeze_set = true;
            }
            "--hold" => cfg.hold = Some(Duration::from_secs(val().parse().unwrap_or(3))),
            "--rps" => cfg.rps = val().parse().unwrap_or(80),
            "--workdir" => cfg.workdir = Some(PathBuf::from(val())),
            "--keep" => cfg.keep = true,
            "--server-bin" => cfg.server_bin = Some(PathBuf::from(val())),
            "--pg-bin" => cfg.pg_bin = Some(PathBuf::from(val())),
            "--pg-ports" => {
                let v = val();
                let p: Vec<u16> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                if p.len() == 2 {
                    cfg.pg_ports = Some((p[0], p[1]));
                } else {
                    eprintln!("--pg-ports needs two ports, e.g. 5484,5485");
                    return ExitCode::from(2);
                }
            }
            other => {
                eprintln!("unknown option {other}\n\n{USAGE}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    cfg.profile = profile;
    if profile == Profile::Smoke {
        if !freeze_set {
            cfg.freeze = Duration::from_secs(4);
        }
        if !kinds_set {
            cfg.kinds = FaultKind::GATE.to_vec();
        }
    }
    let profile_name = if profile == Profile::Smoke {
        "smoke"
    } else {
        "full"
    };
    let cmd = format!(
        "cargo run -p ochna-chaos -- --seed {} --duration {} --profile {profile_name} --freeze {}",
        cfg.seed,
        cfg.duration.as_secs(),
        cfg.freeze.as_secs()
    );

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    match rt.block_on(run(cfg)) {
        Ok(report) => {
            println!("{}", report.render(&cmd));
            if report.passed() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(e) => {
            eprintln!("chaos harness error: {e}");
            ExitCode::from(3)
        }
    }
}
