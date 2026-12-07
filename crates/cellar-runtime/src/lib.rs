//! Keeps a local workerd process in sync with the workers in S3.
//!
//! Every node runs the same loop: poll S3, and when the set of workers
//! changes, build a new "generation" (code + config on disk, fresh workerd
//! process), wait until it is ready, swap the router over to it, then stop
//! the previous one after a grace period. No node coordinates with another.

mod config;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use std::sync::atomic::Ordering;

use cellar_router::{RouteTable, SharedRoutes, Stats};
use cellar_storage::{Store, WorkerManifest};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

pub use config::{
    BindingSockets, KV_NAMESPACE_HEADER, LocalWorker, R2_BUCKET_HEADER, SYS_MODULE_FILE,
    SYS_MODULE_SOURCE, render,
};

/// workerd release cellar is tested against; workerd rejects compatibility
/// dates newer than its own build.
pub const DEFAULT_COMPATIBILITY_DATE: &str = "2026-12-01";

/// Max unix socket path length on Linux, minus the NUL.
const MAX_SOCKET_PATH: usize = 107;

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub workerd_bin: PathBuf,
    pub data_dir: PathBuf,
    pub poll_interval: Duration,
    pub drain_grace: Duration,
    /// cellar's R2 service socket, used for `r2Bucket` bindings.
    pub r2_socket: Option<PathBuf>,
    /// cellar's KV service socket, used for `kvNamespace` bindings.
    pub kv_socket: Option<PathBuf>,
    /// cellar's SYS API sockets (read-only and admin), used for `sys` grants.
    pub sys_read_socket: Option<PathBuf>,
    pub sys_admin_socket: Option<PathBuf>,
}

struct Generation {
    fingerprint: String,
    child: Child,
    dir: PathBuf,
}

pub async fn run(
    mut cfg: RuntimeConfig,
    store: Store,
    routes: SharedRoutes,
    stats: Arc<Stats>,
) -> Result<()> {
    // workerd is spawned inside each generation dir, so a relative path like
    // ./bin/workerd must be resolved now. Bare names still go through $PATH.
    if cfg.workerd_bin.components().count() > 1 {
        cfg.workerd_bin = std::path::absolute(&cfg.workerd_bin)?;
    }
    let data_dir = std::path::absolute(&cfg.data_dir)?;
    let gen_root = data_dir.join("gen");
    // Generations are disposable: everything is rebuilt from S3 on boot.
    let _ = tokio::fs::remove_dir_all(&gen_root).await;
    tokio::fs::create_dir_all(&gen_root).await?;

    let mut current: Option<Generation> = None;
    let mut failed_fingerprint: Option<String> = None;
    let mut counter: u64 = 0;
    let mut tick = tokio::time::interval(cfg.poll_interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tick.tick().await;

        let crashed = match current.as_mut().map(|g| g.child.try_wait()) {
            Some(Ok(Some(status))) => {
                tracing::error!(%status, "workerd exited unexpectedly; restarting");
                stats.workerd_restarts.fetch_add(1, Ordering::Relaxed);
                true
            }
            _ => false,
        };

        let workers = match store.list_workers().await {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "listing workers failed; keeping current generation");
                continue;
            }
        };
        let fp = fingerprint(&workers);

        let unchanged = current.as_ref().is_some_and(|g| g.fingerprint == fp)
            || (current.is_none() && workers.is_empty());
        if (unchanged && !crashed) || failed_fingerprint.as_deref() == Some(fp.as_str()) && !crashed
        {
            continue;
        }

        if workers.is_empty() {
            tracing::info!("no workers deployed");
            routes.store(Arc::new(RouteTable::default()));
            stats.workers_loaded.store(0, Ordering::Relaxed);
            if let Some(old) = current.take() {
                retire(old, Duration::ZERO);
            }
            continue;
        }

        counter += 1;
        let dir = gen_root.join(counter.to_string());
        match start_generation(&cfg, &store, &workers, &dir).await {
            Ok((child, table)) => {
                tracing::info!(
                    generation = counter,
                    workers = workers.len(),
                    hosts = table.len(),
                    "generation live"
                );
                routes.store(Arc::new(table));
                stats.generation.store(counter, Ordering::Relaxed);
                stats
                    .workers_loaded
                    .store(workers.len() as u64, Ordering::Relaxed);
                failed_fingerprint = None;
                let new = Generation {
                    fingerprint: fp,
                    child,
                    dir,
                };
                if let Some(old) = current.replace(new) {
                    retire(old, cfg.drain_grace);
                }
            }
            Err(e) => {
                tracing::error!(generation = counter, error = %format!("{e:#}"), "failed to start generation; keeping previous");
                failed_fingerprint = Some(fp);
                stats.generation_failures.fetch_add(1, Ordering::Relaxed);
                let _ = tokio::fs::remove_dir_all(&dir).await;
            }
        }
    }
}

fn fingerprint(workers: &[WorkerManifest]) -> String {
    workers
        .iter()
        .map(|w| {
            let r2: Vec<String> = w
                .r2_buckets
                .iter()
                .map(|b| format!("{}={}", b.binding, b.bucket))
                .collect();
            let kv: Vec<String> = w
                .kv_namespaces
                .iter()
                .map(|b| format!("{}={}", b.binding, b.namespace))
                .collect();
            let sys = w.sys.map(|a| a.as_str()).unwrap_or("-");
            format!(
                "{}@{}:{}:{}:{}:{sys}",
                w.name,
                w.version,
                w.hosts.join(","),
                r2.join(","),
                kv.join(",")
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

async fn start_generation(
    cfg: &RuntimeConfig,
    store: &Store,
    workers: &[WorkerManifest],
    dir: &Path,
) -> Result<(Child, RouteTable)> {
    let sock_dir = dir.join("s");
    tokio::fs::create_dir_all(&sock_dir).await?;

    let mut sockets = Vec::with_capacity(workers.len());
    for (i, w) in workers.iter().enumerate() {
        let code = store.worker_code(w).await?;
        let rel = format!("workers/{}/{}", w.name, w.main_module);
        let path = dir.join(&rel);
        tokio::fs::create_dir_all(path.parent().unwrap()).await?;
        tokio::fs::write(&path, &code).await?;

        let socket = sock_dir.join(format!("{i}.sock"));
        if socket.as_os_str().len() > MAX_SOCKET_PATH {
            bail!(
                "socket path {} is too long; use a shorter --data-dir",
                socket.display()
            );
        }
        sockets.push((rel, socket));
    }

    let locals: Vec<LocalWorker<'_>> = workers
        .iter()
        .zip(&sockets)
        .map(|(m, (rel, socket))| LocalWorker {
            manifest: m,
            module_path: rel.clone(),
            socket,
        })
        .collect();
    if workers.iter().any(|w| w.sys.is_some()) {
        tokio::fs::write(dir.join(SYS_MODULE_FILE), SYS_MODULE_SOURCE).await?;
    }
    let config_path = dir.join("config.capnp");
    let binding_sockets = BindingSockets {
        r2: cfg.r2_socket.as_deref(),
        kv: cfg.kv_socket.as_deref(),
        sys_read: cfg.sys_read_socket.as_deref(),
        sys_admin: cfg.sys_admin_socket.as_deref(),
    };
    tokio::fs::write(&config_path, render(&locals, binding_sockets)?).await?;

    let mut cmd = Command::new(&cfg.workerd_bin);
    cmd.arg("serve")
        .arg(&config_path)
        .current_dir(dir)
        .kill_on_drop(true);
    // If cellar dies hard (SIGKILL, panic=abort), take workerd down with it.
    #[cfg(target_os = "linux")]
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawning {}", cfg.workerd_bin.display()))?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    for (_, socket) in &sockets {
        loop {
            if let Some(status) = child.try_wait()? {
                bail!("workerd exited during startup ({status}); see its output above");
            }
            if UnixStream::connect(socket).await.is_ok() {
                break;
            }
            if tokio::time::Instant::now() > deadline {
                let _ = child.kill().await;
                bail!("workerd did not open {} in time", socket.display());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    let mut table = RouteTable::default();
    for (w, (_, socket)) in workers.iter().zip(&sockets) {
        for host in &w.hosts {
            if table.lookup(host).is_some() {
                tracing::warn!(%host, worker = %w.name, "host already claimed by another worker; ignoring");
                continue;
            }
            table.insert(host, &w.name, socket.clone());
        }
    }
    Ok((child, table))
}

/// Let in-flight requests finish on the old process, then stop it.
fn retire(mut old: Generation, grace: Duration) {
    tokio::spawn(async move {
        tokio::time::sleep(grace).await;
        let _ = old.child.kill().await;
        let _ = tokio::fs::remove_dir_all(&old.dir).await;
    });
}
