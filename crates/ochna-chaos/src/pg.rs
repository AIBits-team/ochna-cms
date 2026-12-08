//! Throw-away PostgreSQL clusters the harness starts, stops and restarts
//! itself (`initdb` / `pg_ctl`; no docker). postgres refuses to run as root,
//! so as root every command goes through `su postgres`.

use std::path::{Path, PathBuf};

use tokio::process::Command;

/// How `pg_ctl` stops the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopMode {
    /// Clean shutdown, all sessions are terminated first.
    Fast,
    /// Like a crash of the postmaster: no checkpoint, crash recovery on start.
    Immediate,
}

impl StopMode {
    fn flag(self) -> &'static str {
        match self {
            StopMode::Fast => "fast",
            StopMode::Immediate => "immediate",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PgCluster {
    pub name: String,
    bin: PathBuf,
    data: PathBuf,
    sock: PathBuf,
    pub port: u16,
    pub db: String,
}

/// Where the PostgreSQL binaries are: `PGBIN`, `pg_config --bindir`, the
/// Debian layout, or `initdb` on the `PATH`.
pub fn find_pg_bin() -> Result<PathBuf, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("PGBIN") {
        candidates.push(PathBuf::from(p));
    }
    if let Ok(out) = std::process::Command::new("pg_config")
        .arg("--bindir")
        .output()
        && out.status.success()
    {
        candidates.push(PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()));
    }
    for v in ["17", "16", "15"] {
        candidates.push(PathBuf::from(format!("/usr/lib/postgresql/{v}/bin")));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path));
    }
    candidates
        .into_iter()
        .find(|d| d.join("initdb").exists() && d.join("pg_ctl").exists())
        .ok_or_else(|| {
            "PostgreSQL binaries (initdb, pg_ctl) not found: install PostgreSQL 16 or set PGBIN"
                .into()
        })
}

fn is_root() -> bool {
    // No libc (unsafe is forbidden in this workspace): ask `id`.
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
        .unwrap_or(false)
}

impl PgCluster {
    /// A cluster that lives in `root/<name>`; nothing is created yet.
    pub fn new(root: &Path, name: &str, port: u16, bin: &Path) -> Self {
        PgCluster {
            name: name.to_string(),
            bin: bin.to_path_buf(),
            data: root.join(format!("pg-{name}")),
            sock: root.join(format!("sock-{name}")),
            port,
            db: "chaos".to_string(),
        }
    }

    pub fn url(&self) -> String {
        format!("postgres://postgres@127.0.0.1:{}/{}", self.port, self.db)
    }

    pub fn log_path(&self) -> PathBuf {
        self.data.join("server.log")
    }

    async fn sh(&self, script: &str) -> Result<String, String> {
        let mut cmd = if is_root() {
            let mut c = Command::new("su");
            c.args(["postgres", "-s", "/bin/bash", "-c", script]);
            c
        } else {
            let mut c = Command::new("bash");
            c.args(["-c", script]);
            c
        };
        let out = cmd
            .output()
            .await
            .map_err(|e| format!("cannot run `{script}`: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(format!(
                "`{script}` failed ({}): {}{}",
                out.status,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ))
        }
    }

    fn pg_ctl_start_script(&self) -> String {
        let bin = self.bin.display();
        format!(
            "{bin}/pg_ctl -D '{data}' -l '{data}/server.log' -w -t 60 \
             -o '-p {port} -k {sock} -c listen_addresses=127.0.0.1 -c max_connections=300' start",
            data = self.data.display(),
            port = self.port,
            sock = self.sock.display(),
        )
    }

    /// `initdb` (once), start, and create the database.
    pub async fn create_and_start(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.data).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&self.sock).map_err(|e| e.to_string())?;
        if is_root() {
            for d in [&self.data, &self.sock] {
                let status = Command::new("chown")
                    .arg("postgres")
                    .arg(d)
                    .status()
                    .await
                    .map_err(|e| e.to_string())?;
                if !status.success() {
                    return Err(format!("chown postgres {} failed", d.display()));
                }
            }
        }
        let bin = self.bin.display();
        self.sh(&format!(
            "{bin}/initdb -D '{}' -U postgres --auth=trust >/dev/null",
            self.data.display()
        ))
        .await?;
        self.sh(&self.pg_ctl_start_script()).await?;
        self.sh(&format!(
            "{bin}/createdb -h '{}' -p {} -U postgres '{}'",
            self.sock.display(),
            self.port,
            self.db
        ))
        .await?;
        Ok(())
    }

    pub async fn start(&self) -> Result<(), String> {
        self.sh(&self.pg_ctl_start_script()).await.map(|_| ())
    }

    pub async fn stop(&self, mode: StopMode) -> Result<(), String> {
        let bin = self.bin.display();
        self.sh(&format!(
            "{bin}/pg_ctl -D '{}' -m {} -w -t 60 stop",
            self.data.display(),
            mode.flag()
        ))
        .await
        .map(|_| ())
    }

    /// `pg_ctl restart`: stop (all connections dropped), start.
    pub async fn restart(&self, mode: StopMode) -> Result<(), String> {
        self.stop(mode).await?;
        self.start().await
    }

    /// Stop (best effort) and delete the cluster's directories.
    pub async fn destroy(&self) {
        let _ = self.stop(StopMode::Immediate).await;
        let _ = std::fs::remove_dir_all(&self.data);
        let _ = std::fs::remove_dir_all(&self.sock);
    }
}

/// A free TCP port on the loopback interface.
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("a free loopback port")
}
