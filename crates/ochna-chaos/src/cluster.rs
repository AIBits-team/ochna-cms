//! The server nodes: real `ochna-server` OS processes.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use tokio::process::{Child, Command};

use crate::api::Api;

pub const ADMIN_EMAIL: &str = "chaos@example.com";
pub const ADMIN_PASSWORD: &str = "chaos-harness-password-0123";
const JWT_SECRET: &str = "chaos-harness-jwt-secret-0123456789abcdef0123456789";

pub struct NodeProc {
    pub idx: usize,
    pub id: String,
    pub addr: SocketAddr,
    pub log: PathBuf,
    child: Option<Child>,
    pub spawns: u32,
}

pub struct Cluster {
    bin: PathBuf,
    env: Vec<(String, String)>,
    pub nodes: Vec<NodeProc>,
}

impl Cluster {
    pub fn new(
        bin: &Path,
        logs: &Path,
        count: usize,
        ports: &[u16],
        main_url: &str,
        flex_url: &str,
    ) -> Cluster {
        let env = vec![
            ("DATABASE_URL".to_string(), main_url.to_string()),
            ("OCHNA_FLEX_DATABASE_URL".to_string(), flex_url.to_string()),
            ("OCHNA_JWT_SECRET".to_string(), JWT_SECRET.to_string()),
            (
                "OCHNA_ACCESS_TOKEN_TTL_SECS".to_string(),
                "86400".to_string(),
            ),
            ("OCHNA_ADMIN_EMAIL".to_string(), ADMIN_EMAIL.to_string()),
            (
                "OCHNA_ADMIN_PASSWORD".to_string(),
                ADMIN_PASSWORD.to_string(),
            ),
            ("OCHNA_DB_MAX_CONNECTIONS".to_string(), "8".to_string()),
            ("OCHNA_FLEX_DB_MAX_CONNECTIONS".to_string(), "8".to_string()),
            ("RUST_LOG".to_string(), "info,sqlx=warn".to_string()),
        ];
        let nodes = (0..count)
            .map(|i| NodeProc {
                idx: i,
                id: format!("chaos-{}", i + 1),
                addr: SocketAddr::from(([127, 0, 0, 1], ports[i])),
                log: logs.join(format!("node-{}.log", i + 1)),
                child: None,
                spawns: 0,
            })
            .collect();
        Cluster {
            bin: bin.to_path_buf(),
            env,
            nodes,
        }
    }

    pub fn addrs(&self) -> Vec<SocketAddr> {
        self.nodes.iter().map(|n| n.addr).collect()
    }

    pub fn is_running(&self, idx: usize) -> bool {
        self.nodes[idx].child.is_some()
    }

    pub fn pid(&self, idx: usize) -> Option<u32> {
        self.nodes[idx].child.as_ref().and_then(|c| c.id())
    }

    /// Start the process (no wait).
    pub async fn spawn(&mut self, idx: usize) -> Result<(), String> {
        let n = &mut self.nodes[idx];
        if n.child.is_some() {
            return Err(format!("{} is already running", n.id));
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&n.log)
            .map_err(|e| format!("{}: {e}", n.log.display()))?;
        let err = log.try_clone().map_err(|e| e.to_string())?;
        let child = Command::new(&self.bin)
            .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .env("OCHNA_NODE_ID", &n.id)
            .env("OCHNA_BIND", n.addr.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(err))
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", self.bin.display()))?;
        n.child = Some(child);
        n.spawns += 1;
        Ok(())
    }

    /// `kill -9` and reap.
    pub async fn kill9(&mut self, idx: usize) {
        if let Some(mut c) = self.nodes[idx].child.take() {
            let _ = c.kill().await;
        }
    }

    /// Send a signal with the `kill` command (no libc: `unsafe` is forbidden).
    pub async fn signal(&self, idx: usize, sig: &str) -> Result<(), String> {
        let Some(pid) = self.pid(idx) else {
            return Err(format!("{} is not running", self.nodes[idx].id));
        };
        let status = Command::new("kill")
            .arg(format!("-{sig}"))
            .arg(pid.to_string())
            .status()
            .await
            .map_err(|e| format!("kill: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("kill -{sig} {pid} failed"))
        }
    }

    /// SIGTERM, then wait for the process to exit. `None`: it did not exit
    /// in time (it is killed).
    pub async fn term_and_wait(&mut self, idx: usize, max: Duration) -> Option<Duration> {
        let t = Instant::now();
        self.signal(idx, "TERM").await.ok()?;
        let mut child = self.nodes[idx].child.take()?;
        match tokio::time::timeout(max, child.wait()).await {
            Ok(_) => Some(t.elapsed()),
            Err(_) => {
                let _ = child.kill().await;
                None
            }
        }
    }

    /// Nodes believed running that have exited on their own.
    pub fn unexpected_exits(&mut self) -> Vec<(usize, String)> {
        let mut out = Vec::new();
        for n in &mut self.nodes {
            if let Some(c) = n.child.as_mut()
                && let Ok(Some(status)) = c.try_wait()
            {
                out.push((n.idx, format!("{} exited by itself: {status}", n.id)));
                n.child = None;
            }
        }
        out
    }

    /// Poll `/ready` until 200. Returns how long it took.
    pub async fn wait_ready(&mut self, idx: usize, max: Duration) -> Result<Duration, String> {
        let t = Instant::now();
        loop {
            if let Some(c) = self.nodes[idx].child.as_mut()
                && let Ok(Some(status)) = c.try_wait()
            {
                self.nodes[idx].child = None;
                return Err(format!(
                    "{} exited during startup: {status}",
                    self.nodes[idx].id
                ));
            }
            if ready_status(self.nodes[idx].addr).await == Some(200) {
                return Ok(t.elapsed());
            }
            if t.elapsed() > max {
                return Err(format!(
                    "{} not ready after {} ms",
                    self.nodes[idx].id,
                    max.as_millis()
                ));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    pub async fn stop_all(&mut self) {
        for i in 0..self.nodes.len() {
            if self.nodes[i].child.is_some() {
                let _ = self.signal(i, "CONT").await;
                let _ = self.term_and_wait(i, Duration::from_secs(5)).await;
                self.kill9(i).await;
            }
        }
    }
}

/// `GET /ready` status, `None` when nothing answered.
pub async fn ready_status(addr: SocketAddr) -> Option<u16> {
    ready(addr, Duration::from_secs(2)).await.map(|(s, _)| s)
}

/// `GET /ready` status and body.
pub async fn ready(addr: SocketAddr, timeout: Duration) -> Option<(u16, serde_json::Value)> {
    let r = crate::http::send(
        addr,
        &crate::http::Request {
            method: "GET",
            path: "/ready",
            headers: &[],
            body: &[],
        },
        timeout,
    )
    .await
    .ok()?;
    Some((r.status, r.json()))
}

/// Log in as the bootstrap administrator and build the API handle.
pub async fn login(addrs: &[SocketAddr], via: usize) -> Result<Api, String> {
    let probe = Api::new(addrs.to_vec(), String::new(), Duration::from_secs(60));
    let body = serde_json::json!({ "email": ADMIN_EMAIL, "password": ADMIN_PASSWORD });
    let r = probe
        .raw(
            via,
            "POST",
            "/auth/login",
            Some(&body),
            false,
            Duration::from_secs(60),
        )
        .await
        .map_err(|e| format!("login: {e}"))?;
    let token = r.json()["data"]["access_token"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("login answered {}: {}", r.status, r.text()))?;
    Ok(Api::new(addrs.to_vec(), token, Duration::from_secs(30)))
}
