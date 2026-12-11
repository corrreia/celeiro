//! Keeps a local workerd process in sync with the workers in S3.
//!
//! Every node runs the same loop: poll S3, and when the set of workers
//! changes, build a new "generation" (code + config on disk, fresh workerd
//! process), wait until it is ready, swap the router over to it, then stop
//! the previous one. No node coordinates with another directly.
//!
//! Each workerd process is an instance of workerd's own cluster: it keeps
//! Durable Objects (and so KV, D1, Queues and Cron, which workerd builds on
//! them) in the bucket under `workerd/`, and forwards requests for an object
//! to the instance leading it. A retiring generation gets SIGTERM, so it
//! hands its objects to its peers (the new generation among them) first.

mod config;
mod outbound;

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use std::sync::atomic::Ordering;

use celeiro_router::{RouteTable, SharedRoutes, Stats};
use celeiro_storage::{Store, WorkerManifest};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UnixStream};
use tokio::process::{Child, Command};

pub use outbound::Outbound;
pub use config::{
    DO_STORAGE, LocalWorker, RenderOptions, SYS_MODULE_FILE, SYS_MODULE_SOURCE, render, secret_env,
};

/// Max unix socket path length on Linux, minus the NUL.
const MAX_SOCKET_PATH: usize = 107;

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub workerd_bin: PathBuf,
    pub data_dir: PathBuf,
    pub poll_interval: Duration,
    pub cluster: ClusterConfig,
    /// celeiro's SYS API sockets (read-only and admin), used for `sys` grants.
    pub sys_read_socket: Option<PathBuf>,
    pub sys_admin_socket: Option<PathBuf>,
    /// celeiro's trace collector socket; None leaves workerd's tracing off.
    pub telemetry_socket: Option<PathBuf>,
    /// What workers reach with `fetch()`: workerd's `internet` service.
    pub outbound: Outbound,
}

/// How each generation joins workerd's cluster.
#[derive(Debug, Clone)]
pub struct ClusterConfig {
    /// `s3://bucket/prefix`: where workerd keeps its state.
    pub bucket_url: String,
    /// Environment for workerd: bucket endpoint and credentials, cluster key.
    pub env: Vec<(String, String)>,
    /// The address workerd's cluster ports listen on.
    pub bind_ip: IpAddr,
    /// The address peers reach this node at.
    pub advertise_ip: IpAddr,
    /// Generations alternate between this port and the next one.
    pub port: u16,
    /// How long a retiring generation gets to hand off its Durable Objects.
    pub stop_timeout: Duration,
}

impl ClusterConfig {
    /// Where this node's own probes reach its cluster port.
    pub fn probe_ip(&self) -> IpAddr {
        probe_ip(self.bind_ip)
    }
}

/// The address a local probe reaches a listener bound to `bind` at.
pub fn probe_ip(bind: IpAddr) -> IpAddr {
    match bind {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::from([127, 0, 0, 1]),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
        ip => ip,
    }
}

struct Generation {
    fingerprint: String,
    /// The `(worker, version)` whose asset files this generation serves.
    assets: Vec<(String, String)>,
    child: Child,
    dir: PathBuf,
    port: u16,
}

/// Runs until `shutdown` resolves, then stops workerd gracefully.
pub async fn run(
    mut cfg: RuntimeConfig,
    store: Store,
    routes: SharedRoutes,
    stats: Arc<Stats>,
    ready: tokio::sync::watch::Sender<bool>,
    shutdown: impl Future<Output = ()>,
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
    let mut retiring: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let mut tick = tokio::time::interval(cfg.poll_interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = &mut shutdown => {
                tracing::info!("stopping workerd, handing off Durable Objects");
                if let Some(old) = current.take() {
                    retiring.push(retire(old, cfg.cluster.stop_timeout));
                }
                for r in retiring {
                    let _ = r.await;
                }
                return Ok(());
            }
        }
        retiring.retain(|r| !r.is_finished());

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
        stats
            .workers_deployed
            .store(workers.len() as u64, Ordering::Relaxed);
        let fp = fingerprint(&workers);

        // Nothing to serve: the router may open.
        if current.is_none() && workers.is_empty() {
            ready.send_replace(true);
        }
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
            stats.live_port.store(0, Ordering::Relaxed);
            if let Some(old) = current.take() {
                retiring.push(retire(old, cfg.cluster.stop_timeout));
            }
            continue;
        }

        // Two cluster ports: one for the live generation, one for the next.
        // A generation still handing off holds the other, so wait for it.
        for r in retiring.drain(..) {
            let _ = r.await;
        }
        let port = match &current {
            Some(g) if g.port == cfg.cluster.port => cfg.cluster.port + 1,
            _ => cfg.cluster.port,
        };
        counter += 1;
        let dir = gen_root.join(counter.to_string());
        let keep = current.as_ref().map(|g| g.assets.clone()).unwrap_or_default();
        match start_generation(&cfg, &store, &workers, &dir, port, &keep).await {
            Ok((child, table)) => {
                tracing::info!(
                    generation = counter,
                    workers = workers.len(),
                    hosts = table.len(),
                    "generation live"
                );
                routes.store(Arc::new(table));
                stats.generation.store(counter, Ordering::Relaxed);
                stats.live_port.store(u64::from(port), Ordering::Relaxed);
                stats
                    .workers_loaded
                    .store(workers.len() as u64, Ordering::Relaxed);
                failed_fingerprint = None;
                let new = Generation {
                    fingerprint: fp,
                    assets: asset_versions(&workers),
                    child,
                    dir,
                    port,
                };
                if let Some(old) = current.replace(new) {
                    retiring.push(retire(old, cfg.cluster.stop_timeout));
                }
            }
            Err(e) => {
                tracing::error!(generation = counter, error = %format!("{e:#}"), "failed to start generation; keeping previous");
                failed_fingerprint = Some(fp);
                stats.generation_failures.fetch_add(1, Ordering::Relaxed);
                let _ = tokio::fs::remove_dir_all(&dir).await;
            }
        }
        // The first attempt is decided either way: open the router, which
        // until now refused connections so clients went to other nodes.
        ready.send_replace(true);
    }
}

fn fingerprint(workers: &[WorkerManifest]) -> String {
    serde_json::to_string(workers).unwrap_or_default()
}

async fn start_generation(
    cfg: &RuntimeConfig,
    store: &Store,
    workers: &[WorkerManifest],
    dir: &Path,
    port: u16,
    keep_assets: &[(String, String)],
) -> Result<(Child, RouteTable)> {
    let sock_dir = dir.join("s");
    tokio::fs::create_dir_all(&sock_dir).await?;

    let secret_env = secret_environment(store, workers).await;
    let sockets = write_workers(cfg, store, workers, dir, &sock_dir, keep_assets).await?;
    let config_path = dir.join("config.capnp");
    // This instance's own copy of the Durable Objects it leads; the bucket's
    // copy is the real one, so every generation starts empty.
    let do_dir = dir.join("do");
    tokio::fs::create_dir_all(&do_dir).await?;
    let mut child = spawn_workerd(cfg, dir, port, &config_path, &do_dir, &secret_env)?;
    wait_ready(&mut child, cfg.cluster.probe_ip(), port, &sockets).await?;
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

/// Secret values go to workerd's environment, never to disk. A worker whose
/// secrets cannot be read or unsealed runs with them null (workerd's value
/// for an unset variable) rather than keep every worker down.
async fn secret_environment(store: &Store, workers: &[WorkerManifest]) -> Vec<(String, String)> {
    let mut secret_env = Vec::new();
    for w in workers.iter().filter(|w| w.secrets.is_some()) {
        match store.secret_values(w).await {
            Ok(values) => {
                for (name, value) in values {
                    secret_env.push((config::secret_env(&w.name, &name), value));
                }
            }
            Err(e) => tracing::error!(worker = %w.name, error = %format!("{e:#}"), "secrets unreadable; the worker runs with them null"),
        }
    }
    secret_env
}

/// Writes each worker's modules and assets to disk, and the config naming
/// them. Returns each worker's module path and socket, in order.
async fn write_workers(
    cfg: &RuntimeConfig,
    store: &Store,
    workers: &[WorkerManifest],
    dir: &Path,
    sock_dir: &Path,
    keep_assets: &[(String, String)],
) -> Result<Vec<(String, PathBuf)>> {
    let mut sockets = Vec::with_capacity(workers.len());
    let mut assets_dirs = Vec::with_capacity(workers.len());
    for (i, w) in workers.iter().enumerate() {
        let code = store.worker_code(w).await?;
        let rel = format!("workers/{}/{}", w.name, w.main_module);
        let path = dir.join(&rel);
        tokio::fs::create_dir_all(path.parent().unwrap()).await?;
        tokio::fs::write(&path, &code).await?;
        for (name, bytes) in store.version_modules(w).await? {
            let p = dir.join(format!("workers/{}/{name}", w.name));
            tokio::fs::create_dir_all(p.parent().unwrap()).await?;
            tokio::fs::write(&p, &bytes).await?;
        }
        assets_dirs.push(match &w.assets {
            Some(_) => Some(materialize_assets(&cfg.data_dir, store, w).await?),
            None => None,
        });

        let socket = sock_dir.join(format!("{i}.sock"));
        if socket.as_os_str().len() > MAX_SOCKET_PATH {
            bail!(
                "socket path {} is too long; use a shorter --data-dir",
                socket.display()
            );
        }
        sockets.push((rel, socket));
    }

    let mut keep = asset_versions(workers);
    keep.extend_from_slice(keep_assets);
    prune_assets(&cfg.data_dir, &keep).await;
    let locals: Vec<LocalWorker<'_>> = workers
        .iter()
        .zip(&sockets)
        .zip(&assets_dirs)
        .map(|((m, (rel, socket)), assets)| LocalWorker {
            manifest: m,
            module_path: rel.clone(),
            socket,
            assets_dir: assets.as_deref(),
        })
        .collect();
    if workers.iter().any(|w| w.sys.is_some()) {
        tokio::fs::write(dir.join(SYS_MODULE_FILE), SYS_MODULE_SOURCE).await?;
    }
    let config_path = dir.join("config.capnp");
    let paths = RenderOptions {
        sys_read: cfg.sys_read_socket.as_deref(),
        sys_admin: cfg.sys_admin_socket.as_deref(),
        telemetry: cfg.telemetry_socket.as_deref(),
        outbound: Some(&cfg.outbound),
    };
    tokio::fs::write(&config_path, render(&locals, paths)?).await?;
    Ok(sockets)
}

fn spawn_workerd(
    cfg: &RuntimeConfig,
    dir: &Path,
    port: u16,
    config_path: &Path,
    do_dir: &Path,
    secret_env: &[(String, String)],
) -> Result<Child> {
    let c = &cfg.cluster;
    let mut cmd = Command::new(&cfg.workerd_bin);
    cmd.arg("serve")
        .arg("--experimental")
        .arg(config_path)
        .arg("--cluster-addr")
        .arg(SocketAddr::new(c.bind_ip, port).to_string())
        .arg("--cluster-advertise")
        .arg(SocketAddr::new(c.advertise_ip, port).to_string())
        .arg("--directory-path")
        .arg(format!("{DO_STORAGE}={}", do_dir.display()))
        .env("WORKERD_CLUSTER_BUCKET", &c.bucket_url)
        .env(
            "WORKERD_CLUSTER_STOP_TIMEOUT_MS",
            c.stop_timeout.as_millis().to_string(),
        )
        .envs(c.env.iter().map(|(k, v)| (k, v)))
        .envs(secret_env.iter().map(|(k, v)| (k, v)))
        .current_dir(dir)
        .kill_on_drop(true);
    // If celeiro dies hard (SIGKILL, panic=abort), take workerd down with it.
    #[cfg(target_os = "linux")]
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn()
        .with_context(|| format!("spawning {}", cfg.workerd_bin.display()))
}

/// Waits for workerd to join the cluster and open every worker's socket.
async fn wait_ready(child: &mut Child, ip: IpAddr, port: u16, sockets: &[(String, PathBuf)]) -> Result<()> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let ready = SocketAddr::new(ip, port);
    loop {
        if let Some(status) = child.try_wait()? {
            bail!("workerd exited during startup ({status}); see its output above");
        }
        if cluster_ready(ready).await {
            break;
        }
        if tokio::time::Instant::now() > deadline {
            let _ = child.kill().await;
            bail!("workerd did not join the cluster in time");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for (_, socket) in sockets {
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
    Ok(())
}

/// A version's asset files on local disk, in `<data dir>/assets/<worker>/<version>/`.
/// A version's files never change, so they are fetched once and kept for
/// later generations; the directory is complete once it holds `.celeiro-complete`.
async fn materialize_assets(data_dir: &Path, store: &Store, w: &WorkerManifest) -> Result<PathBuf> {
    let root = std::path::absolute(data_dir)?.join("assets").join(&w.name);
    let dir = root.join(&w.version);
    let done = root.join(format!("{}.complete", w.version));
    if tokio::fs::try_exists(&done).await? {
        return Ok(dir);
    }
    let _ = tokio::fs::remove_dir_all(&dir).await;
    for (path, bytes) in store.version_assets(w).await? {
        let p = dir.join(&path);
        tokio::fs::create_dir_all(p.parent().unwrap()).await?;
        tokio::fs::write(&p, &bytes).await?;
    }
    tokio::fs::create_dir_all(&dir).await?;
    tokio::fs::write(&done, b"").await?;
    Ok(dir)
}

fn asset_versions(workers: &[WorkerManifest]) -> Vec<(String, String)> {
    workers
        .iter()
        .filter(|w| w.assets.is_some())
        .map(|w| (w.name.clone(), w.version.clone()))
        .collect()
}

/// Drops the local asset files of every version but those in `keep`: the
/// new generation's and the live one's, which serves until it retires.
async fn prune_assets(data_dir: &Path, keep: &[(String, String)]) {
    let Ok(root) = std::path::absolute(data_dir).map(|d| d.join("assets")) else { return };
    let Ok(mut names) = tokio::fs::read_dir(&root).await else { return };
    while let Ok(Some(worker)) = names.next_entry().await {
        let name = worker.file_name().to_string_lossy().into_owned();
        let Ok(mut versions) = tokio::fs::read_dir(worker.path()).await else { continue };
        while let Ok(Some(v)) = versions.next_entry().await {
            let file = v.file_name().to_string_lossy().into_owned();
            let version = file.strip_suffix(".complete").unwrap_or(&file);
            if !keep.iter().any(|(w, v)| *w == name && v == version) {
                let p = v.path();
                let _ = if p.is_dir() { tokio::fs::remove_dir_all(&p).await } else { tokio::fs::remove_file(&p).await };
            }
        }
    }
}

/// `GET /ready` on the cluster port: 200 once the instance holds its lease.
pub async fn cluster_ready(addr: SocketAddr) -> bool {
    let probe = async {
        let mut s = TcpStream::connect(addr).await?;
        s.write_all(b"GET /ready HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .await?;
        let mut buf = [0u8; 12];
        s.read_exact(&mut buf).await?;
        Ok::<_, std::io::Error>(buf.ends_with(b" 200"))
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(2), probe).await,
        Ok(Ok(true))
    )
}

/// SIGTERM: workerd finishes its requests and hands its Durable Objects to
/// peers, then exits. Killed if it overruns.
fn retire(mut old: Generation, stop_timeout: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Some(pid) = old.child.id() {
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
        }
        let limit = stop_timeout + Duration::from_secs(4);
        if tokio::time::timeout(limit, old.child.wait()).await.is_err() {
            tracing::warn!(dir = %old.dir.display(), "workerd did not stop in time; killing it");
            let _ = old.child.kill().await;
        }
        let _ = tokio::fs::remove_dir_all(&old.dir).await;
    })
}
