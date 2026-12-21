//! Keeps a local workerd process in sync with the workers in S3.
//!
//! Every node runs the same loop: poll S3, and when the set of workers
//! changes, build a new "generation" (code + config on disk, fresh workerd
//! process), wait until it is ready, swap the router over to it, then stop
//! the previous one. No node coordinates with another directly. A node that
//! serves waits its turn first (`turn`), so nodes swap one after another.
//!
//! Each workerd process is an instance of workerd's own cluster: it keeps
//! Durable Objects (and so KV, D1, Queues and Cron, which workerd builds on
//! them) in the bucket under `workerd/`, and forwards requests for an object
//! to the instance leading it. A retiring generation gets SIGTERM, so it
//! hands its objects to its peers (the new generation among them) first.
//!
//! One Worker that fails to start (a missing module, a top-level throw)
//! makes workerd refuse the whole config. So when a generation fails, the
//! node starts its workers once more outside the cluster, with workerd's
//! structured logging, to learn which ones workerd refuses (it names each
//! as `service <name>: ...`), and starts the generation again without them:
//! a refused version is replaced by the one the live generation serves, if
//! any, and is otherwise left out until a new version is deployed. The
//! heartbeat reports what is refused.

mod config;
mod couplings;
mod docker;
mod outbound;
pub mod updates;

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use std::sync::atomic::Ordering;

use std::collections::{BTreeMap, BTreeSet};

use celeiro_node::ops::cluster_ready;
use celeiro_node::router::{RouteTable, SharedRoutes};
use celeiro_node::stats::{Refused, Stats};
use celeiro_storage::{Store, WorkerManifest};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

pub use outbound::Outbound;
pub use couplings::{NEEDED as WORKERD_COUPLINGS, missing as missing_couplings};
pub use updates::{PINNED_WORKERD, UpdateConfig, WorkerdBinary, WorkerdState};
pub use config::{
    DEFAULT_BROWSER_WORKER, DEFAULT_EGRESS_IMAGE, DO_STORAGE, Docker, LocalWorker, RenderOptions, Resources, SYS_MODULE_FILE, SYS_MODULE_SOURCE, render,
    secret_env,
};

/// Max unix socket path length on Linux, minus the NUL.
const MAX_SOCKET_PATH: usize = 107;

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub workerd_bin: PathBuf,
    pub data_dir: PathBuf,
    pub poll_interval: Duration,
    /// Nodes that serve start the generation for a change in turn, by name,
    /// over this long, so Durable Objects move off one node at a time.
    pub swap_spread: Duration,
    /// This node's name, which gives it its turn.
    pub node: String,
    pub cluster: ClusterConfig,
    /// celeiro's SYS API sockets (read-only and admin), used for `sys` grants.
    pub sys_read_socket: Option<PathBuf>,
    pub sys_admin_socket: Option<PathBuf>,
    /// celeiro's trace collector socket; None leaves workerd's tracing off.
    pub telemetry_socket: Option<PathBuf>,
    /// What workers reach with `fetch()`: workerd's `internet` service.
    pub outbound: Outbound,
    /// The node's Docker, for Durable Objects' containers; None runs none.
    pub docker: Option<Docker>,
    /// The workerd each generation runs, as `updates.rs` picks it; None
    /// runs `workerd_bin`.
    pub workerd: Option<Arc<WorkerdState>>,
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

/// How many generations a node starts, leaving out more refused workers
/// each time, before it keeps the live one.
const MAX_ATTEMPTS: usize = 4;

/// How often a node lists the workers whatever `cluster/generation` says:
/// a write that did not move it on (its writer stopped in between, or ran
/// an older celeiro) still shows within this long.
const RELIST: Duration = Duration::from_secs(60);

/// What the cluster serves, as a node last listed it.
struct Listed {
    /// `cluster/generation` when it was listed.
    generation: celeiro_storage::ClusterGeneration,
    at: tokio::time::Instant,
    workers: Vec<WorkerManifest>,
    res: Resources,
    /// Of the workers and the resources they bind.
    fingerprint: String,
}

impl Listed {
    async fn read(store: &Store, cfg: &RuntimeConfig, generation: celeiro_storage::ClusterGeneration) -> Result<Self> {
        let workers = store.list_workers().await.context("listing workers")?;
        let (res, stamp) = load_resources(store, &workers, cfg).await.context("reading the cluster's resources")?;
        Ok(Self { generation, at: tokio::time::Instant::now(), fingerprint: fingerprint(&workers) + &stamp, workers, res })
    }
}

/// Versions workerd refused to start, by `(worker, version)`, with its error.
type RefusedVersions = BTreeMap<(String, String), String>;

struct Generation {
    /// Of the workers deployed when it started.
    fingerprint: String,
    /// The manifests it serves.
    workers: Vec<WorkerManifest>,
    /// The `(worker, version)` whose asset files this generation serves.
    assets: Vec<(String, String)>,
    /// The workerd version it runs.
    workerd: String,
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
    let mut listed: Option<Listed> = None;
    // When this node's turn comes, for a change it waits to serve.
    let mut turn_at: Option<tokio::time::Instant> = None;
    let mut failed_fingerprint: Option<String> = None;
    let mut refused = RefusedVersions::new();
    let mut counter: u64 = 0;
    let mut retiring: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let mut tick = tokio::time::interval(cfg.poll_interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = tokio::time::sleep_until(turn_at.unwrap_or_else(tokio::time::Instant::now)), if turn_at.is_some() => {}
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

        let crashed = match current.as_mut().map(|g| (g.child.try_wait(), g.workerd.clone())) {
            Some((Ok(Some(status)), version)) => {
                tracing::error!(%status, "workerd exited unexpectedly; restarting");
                stats.workerd_restarts.fetch_add(1, Ordering::Relaxed);
                if let Some(s) = cfg.workerd.as_ref().filter(|s| s.on_probation(&version)) {
                    s.report_failure(&version, format!("workerd {version} exited: {status}"));
                }
                true
            }
            _ => false,
        };

        // One conditional GET while nothing changes; a listing when the
        // generation moves on, and every RELIST regardless.
        let seen = listed.as_ref().filter(|l| l.at.elapsed() < RELIST).map(|l| &l.generation);
        match store.generation_since(seen).await {
            Ok(None) => {}
            Ok(Some(generation)) => match Listed::read(&store, &cfg, generation).await {
                Ok(l) => listed = Some(l),
                Err(e) => tracing::warn!(error = %format!("{e:#}"), "keeping what was listed before"),
            },
            Err(e) => tracing::warn!(error = %format!("{e:#}"), "keeping what was listed before"),
        }
        let Some(Listed { workers, res, fingerprint: listed_fp, .. }) = &listed else {
            continue;
        };
        stats
            .workers_deployed
            .store(workers.len() as u64, Ordering::Relaxed);
        // The workerd to run: a new one starts a generation, as a deploy does.
        let bin = cfg.workerd.as_ref().map(|s| s.want()).unwrap_or_else(|| WorkerdBinary { path: cfg.workerd_bin.clone(), version: String::new() });
        let fp = format!("{listed_fp}\nworkerd={}", bin.version);
        let gcfg = RuntimeConfig { workerd_bin: bin.path.clone(), ..cfg.clone() };
        // A generation on another workerd than the live one's: its failures
        // are the new workerd's, not the workers'.
        let upgrading = current.as_ref().is_some_and(|g| g.workerd != bin.version);
        if workers.is_empty()
            && let Some(s) = &cfg.workerd
        {
            s.set_live(&bin.version);
        }

        // Nothing to serve: the router may open.
        if current.is_none() && workers.is_empty() {
            ready.send_replace(true);
        }
        let unchanged = current.as_ref().is_some_and(|g| g.fingerprint == fp)
            || (current.is_none() && workers.is_empty());
        if (unchanged && !crashed) || failed_fingerprint.as_deref() == Some(fp.as_str()) && !crashed
        {
            turn_at = None;
            continue;
        }
        let at_once = current.is_none() || crashed || upgrading;
        if !due(&mut turn_at, tokio::time::Instant::now(), at_once, read_turn(&store, &cfg)).await {
            continue;
        }

        if workers.is_empty() {
            tracing::info!("no workers deployed");
            routes.store(Arc::new(RouteTable::default()));
            stats.set_refused(BTreeMap::new());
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
        refused.retain(|(n, v), _| workers.iter().any(|w| w.name == *n && w.version == *v));
        for _ in 0..MAX_ATTEMPTS {
            let (serve, left_out) = select(workers, &refused, current.as_ref().map(|g| g.workers.as_slice()));
            if serve.is_empty() {
                tracing::error!("every deployed worker is refused; serving none");
                routes.store(Arc::new(RouteTable::default()));
                stats.workers_loaded.store(0, Ordering::Relaxed);
                stats.live_port.store(0, Ordering::Relaxed);
                stats.set_refused(left_out);
                if let Some(old) = current.take() {
                    retiring.push(retire(old, cfg.cluster.stop_timeout));
                }
                failed_fingerprint = Some(fp.clone());
                break;
            }
            counter += 1;
            let dir = gen_root.join(counter.to_string());
            let keep = current.as_ref().map(|g| g.assets.clone()).unwrap_or_default();
            match start_generation(&gcfg, &store, &serve, &dir, port, &keep, res).await {
                Ok((child, table)) => {
                    tracing::info!(
                        generation = counter,
                        workers = serve.len(),
                        refused = left_out.len(),
                        hosts = table.len(),
                        "generation live"
                    );
                    routes.store(Arc::new(table));
                    stats.generation.store(counter, Ordering::Relaxed);
                    stats.live_port.store(u64::from(port), Ordering::Relaxed);
                    stats.workers_loaded.store(serve.len() as u64, Ordering::Relaxed);
                    stats.set_refused(left_out);
                    stats.set_workerd_version(&bin.version);
                    if let Some(s) = &cfg.workerd {
                        s.set_live(&bin.version);
                    }
                    failed_fingerprint = None;
                    let new = Generation {
                        workerd: bin.version.clone(),
                        fingerprint: fp.clone(),
                        assets: asset_versions(&serve),
                        workers: serve,
                        child,
                        dir,
                        port,
                    };
                    if let Some(old) = current.replace(new) {
                        retiring.push(retire(old, cfg.cluster.stop_timeout));
                    }
                    break;
                }
                Err(Failure { error, refused: named }) => {
                    stats.generation_failures.fetch_add(1, Ordering::Relaxed);
                    let _ = tokio::fs::remove_dir_all(&dir).await;
                    if upgrading && let Some(s) = &cfg.workerd {
                        let mut e = format!("{error:#}");
                        for (w, why) in &named {
                            e.push_str(&format!("; it refuses worker {w}: {why}"));
                        }
                        tracing::error!(workerd = %bin.version, error = %e, "the new workerd did not start the workers the live one serves; keeping the live one");
                        s.report_failure(&bin.version, e);
                        failed_fingerprint = Some(fp.clone());
                        break;
                    }
                    let mut more = false;
                    for w in &serve {
                        let Some(e) = named.get(&w.name) else { continue };
                        tracing::error!(worker = %w.name, version = %w.version, error = %e, "workerd refused the worker; starting the generation without it");
                        more |= refused.insert((w.name.clone(), w.version.clone()), e.clone()).is_none();
                    }
                    if !more {
                        tracing::error!(generation = counter, error = %format!("{error:#}"), "failed to start generation; keeping previous");
                        failed_fingerprint = Some(fp.clone());
                        break;
                    }
                }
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

/// Whether a node starts a generation `now` for a change it listed. One that
/// serves nothing (it just started, its workerd crashed) or takes a new
/// workerd (`at_once`) starts now. One that serves waits `turn` from the
/// first change it sees, kept in `at`, and then serves every change seen
/// meanwhile in one generation. `turn` is read only when a wait begins.
async fn due(at: &mut Option<tokio::time::Instant>, now: tokio::time::Instant, at_once: bool, turn: impl Future<Output = Duration>) -> bool {
    if !at_once {
        let due = match *at {
            Some(due) => due,
            None => *at.insert(now + turn.await),
        };
        if now < due {
            return false;
        }
    }
    *at = None;
    true
}

/// How long after it sees a change `node` starts its next generation: its
/// place by name among the `live` nodes, itself included, spread evenly
/// over `spread`. A hash of the name would spread a few nodes unevenly, two
/// of four often within a second of each other.
fn turn(spread: Duration, live: &[&str], node: &str) -> Duration {
    let place = live.iter().filter(|n| **n < node).count() as u32;
    let nodes = live.iter().filter(|n| **n != node).count() as u32 + 1;
    spread * place / nodes
}

/// This node's turn among the nodes its heartbeats list as live; none if
/// they cannot be read, or with no spread.
async fn read_turn(store: &Store, cfg: &RuntimeConfig) -> Duration {
    if cfg.swap_spread.is_zero() {
        return Duration::ZERO;
    }
    match updates::peers(store).await {
        Ok(peers) => {
            let live: Vec<&str> = peers.iter().map(|p| p.node.as_str()).collect();
            let wait = turn(cfg.swap_spread, &live, &cfg.node);
            tracing::info!(wait_ms = wait.as_millis() as u64, nodes = live.len(), "the cluster changed; starting a generation in this node's turn");
            wait
        }
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "could not read the live nodes; starting a generation now");
            Duration::ZERO
        }
    }
}

/// What a generation serves of the `deployed` workers, and what it leaves
/// out, by name. A version workerd refused is replaced by the version the
/// `live` generation serves, unless that one was refused too, and otherwise
/// left out. So is a worker whose Durable Object bindings need a worker that
/// is not served: workerd binds a class only in its worker's config.
fn select(
    deployed: &[WorkerManifest],
    refused: &RefusedVersions,
    live: Option<&[WorkerManifest]>,
) -> (Vec<WorkerManifest>, BTreeMap<String, Refused>) {
    let is_refused = |w: &WorkerManifest| refused.contains_key(&(w.name.clone(), w.version.clone()));
    let mut serve = Vec::new();
    let mut out = BTreeMap::new();
    for w in deployed {
        let Some(error) = refused.get(&(w.name.clone(), w.version.clone())) else {
            serve.push(w.clone());
            continue;
        };
        let previous = live
            .into_iter()
            .flatten()
            .find(|l| l.name == w.name && l.version != w.version && !is_refused(l));
        out.insert(
            w.name.clone(),
            Refused { version: w.version.clone(), error: error.clone(), serving: previous.map(|p| p.version.clone()) },
        );
        serve.extend(previous.cloned());
    }
    loop {
        let names: BTreeSet<&str> = serve.iter().map(|w| w.name.as_str()).collect();
        let missing = serve.iter().enumerate().find_map(|(i, w)| {
            let owner = w.durable_objects.iter().map(|b| b.owner(&w.name)).find(|o| !names.contains(o))?;
            Some((i, owner.to_string()))
        });
        let Some((i, owner)) = missing else { break };
        let w = serve.remove(i);
        let error = format!("needs worker {owner}, which is not served");
        out.entry(w.name.clone())
            .and_modify(|r: &mut Refused| {
                r.serving = None;
                r.error = format!("{}; and {error}", r.error);
            })
            .or_insert(Refused { version: w.version.clone(), error, serving: None });
    }
    (serve, out)
}

/// A generation that did not start, and the workers workerd refused in it,
/// by name, with its errors.
struct Failure {
    error: anyhow::Error,
    refused: BTreeMap<String, String>,
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self { error, refused: BTreeMap::new() }
    }
}

async fn start_generation(
    cfg: &RuntimeConfig,
    store: &Store,
    workers: &[WorkerManifest],
    dir: &Path,
    port: u16,
    keep_assets: &[(String, String)],
    res: &Resources,
) -> Result<(Child, RouteTable), Failure> {
    let sock_dir = dir.join("s");
    tokio::fs::create_dir_all(&sock_dir).await.map_err(anyhow::Error::from)?;

    let secret_env = secret_environment(store, workers).await;
    let files = materialize(cfg, store, workers, dir, keep_assets).await?;
    let res = &write_resources(cfg, store, workers, dir, &sock_dir, res).await?;
    let config_path = dir.join("config.capnp");
    let sockets = write_config(cfg, workers, &files, &config_path, &sock_dir, false, res).await?;
    // This instance's own copy of the Durable Objects it leads; the bucket's
    // copy is the real one, so every generation starts empty.
    let do_dir = dir.join("do");
    tokio::fs::create_dir_all(&do_dir).await.map_err(anyhow::Error::from)?;
    let mut child = spawn_workerd(cfg, dir, port, &config_path, &do_dir, &secret_env)?;
    if let Err(error) = wait_ready(&mut child, cfg.cluster.probe_ip(), port, &sockets).await {
        let _ = child.kill().await;
        let refused = match check(cfg, workers, &files, dir, &secret_env, res).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "could not learn which workers workerd refuses");
                BTreeMap::new()
            }
        };
        return Err(Failure { error, refused });
    }
    let mut table = RouteTable::default();
    for (w, socket) in workers.iter().zip(&sockets) {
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

/// How long a check of a failed generation's workers may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a check waits for workerd to refuse once its sockets are open.
const CHECK_GRACE: Duration = Duration::from_secs(3);

/// Starts a failed generation's workers once more, outside the cluster, with
/// workerd's structured logging, and returns the ones workerd refuses, by
/// name, with its errors. workerd reports every error in a service's config
/// or startup as `service <name>: ...` before it refuses to serve; services
/// that start are not named. The check stops when workerd exits, or a while
/// after it opens every socket: then it refuses nothing outside the cluster.
async fn check(
    cfg: &RuntimeConfig,
    workers: &[WorkerManifest],
    files: &Files,
    dir: &Path,
    secret_env: &[(String, String)],
    res: &Resources,
) -> Result<BTreeMap<String, String>> {
    let sock_dir = dir.join("c");
    let do_dir = dir.join("check-do");
    tokio::fs::create_dir_all(&sock_dir).await?;
    tokio::fs::create_dir_all(&do_dir).await?;
    let config_path = dir.join("check.capnp");
    let res = Resources { analytics_socket: res.analytics_socket.as_ref().map(|_| sock_dir.join("ae.sock")), ..res.clone() };
    let sockets = write_config(cfg, workers, files, &config_path, &sock_dir, true, &res).await?;
    let mut child = Command::new(&cfg.workerd_bin)
        .arg("serve")
        .arg("--experimental")
        .arg(&config_path)
        .arg("--directory-path")
        .arg(format!("{DO_STORAGE}={}", do_dir.display()))
        .envs(secret_env.iter().map(|(k, v)| (k, v)))
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("spawning {}", cfg.workerd_bin.display()))?;
    let stderr = child.stderr.take().context("no stderr")?;
    let names: BTreeSet<String> = workers.iter().map(|w| w.name.clone()).collect();
    let reading = tokio::spawn(async move {
        use tokio::io::AsyncBufReadExt;
        let mut refused: BTreeMap<String, String> = BTreeMap::new();
        let mut lines = tokio::io::BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Some((worker, error)) = refused_service(&line, &names) else {
                let v: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                if matches!(v["level"].as_str(), Some("error" | "fatal")) || v.is_null() {
                    let message = v["message"].as_str().unwrap_or(&line);
                    tracing::warn!(%message, "workerd error in the check, about no worker");
                }
                continue;
            };
            let e = refused.entry(worker).or_default();
            if e.len() < 2000 {
                if !e.is_empty() {
                    e.push('\n');
                }
                e.push_str(&error);
            }
        }
        refused
    });
    // workerd binds its sockets before it starts the workers, and refuses
    // after: once every socket is open, it gets a while to exit.
    let deadline = tokio::time::Instant::now() + CHECK_TIMEOUT;
    let mut open_since = None;
    loop {
        let now = tokio::time::Instant::now();
        if child.try_wait()?.is_some() || now > deadline || open_since.is_some_and(|t| now > t + CHECK_GRACE) {
            break;
        }
        if open_since.is_none() {
            let mut open = true;
            for s in &sockets {
                open &= UnixStream::connect(s).await.is_ok();
            }
            open_since = open.then_some(now);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let status = child.try_wait()?;
    let _ = child.kill().await;
    let refused = reading.await?;
    tracing::info!(
        exited = ?status,
        refused = %refused.keys().cloned().collect::<Vec<_>>().join(","),
        "checked the generation's workers outside the cluster"
    );
    Ok(refused)
}

/// The worker a line of workerd's structured log refuses, and the error: an
/// error-level `service <name>: <error>` naming one of `workers`, or one of
/// its own services (`celeiro-assets:<name>`, `celeiro-workflows:<name>`).
fn refused_service(line: &str, workers: &BTreeSet<String>) -> Option<(String, String)> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if !matches!(v["level"].as_str(), Some("error" | "fatal")) {
        return None;
    }
    let (service, error) = v["message"].as_str()?.strip_prefix("service ")?.split_once(": ")?;
    let worker = service.rsplit_once(':').map_or(service, |(_, w)| w);
    workers.contains(worker).then(|| (worker.to_string(), error.to_string()))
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

/// The cluster's resources the workers bind, without their secrets, and a
/// stamp of them: a generation restarts when one changes.
async fn load_resources(store: &Store, workers: &[WorkerManifest], cfg: &RuntimeConfig) -> Result<(Resources, String)> {
    let mut res = Resources { docker: cfg.docker.clone(), browser_worker: config::DEFAULT_BROWSER_WORKER.into(), ..Default::default() };
    let mut stamp = String::new();
    let ids: BTreeSet<&str> = workers.iter().flat_map(|w| &w.hyperdrive).map(|b| b.id.as_str()).collect();
    for id in ids {
        if let Some(c) = store.get_hyperdrive(id).await? {
            stamp += &format!("|hd:{id}:{}", c.modified_ms);
            res.hyperdrive.insert(id.into(), c.origin);
        }
    }
    let ids: BTreeSet<&str> = workers.iter().flat_map(|w| &w.mtls_certificates).map(|b| b.certificate.as_str()).collect();
    for id in ids {
        if let Some(c) = store.get_mtls(id).await? {
            stamp += &format!("|mtls:{id}:{}", c.created_ms);
            res.mtls.insert(id.into());
        }
    }
    if workers.iter().any(|w| w.browser.is_some()) {
        if let Some(b) = store.cluster_settings().await?.browser {
            res.browser_worker = b.worker;
        }
        stamp += &format!("|browser:{}", res.browser_worker);
    }
    Ok((res, stamp))
}

/// Writes what the resources need beside the config: Hyperdrive passwords
/// and mTLS keys (readable by the node's user only), celeiro's own Workers,
/// and the containers' images, pulled. A resource whose secret cannot be
/// read is left out, so its bindings are, rather than keep every worker down.
async fn write_resources(
    cfg: &RuntimeConfig,
    store: &Store,
    workers: &[WorkerManifest],
    dir: &Path,
    sock_dir: &Path,
    res: &Resources,
) -> Result<Resources> {
    let mut res = res.clone();
    let secrets = dir.join("secrets");
    if !res.hyperdrive.is_empty() || !res.mtls.is_empty() {
        tokio::fs::create_dir_all(&secrets).await?;
        set_mode(&secrets, 0o700).await?;
    }
    let mut keep = BTreeMap::new();
    for (id, origin) in std::mem::take(&mut res.hyperdrive) {
        match store.hyperdrive_password(&id).await {
            Ok(p) => {
                write_private(&dir.join(config::hyperdrive_password_file(&id)), p.as_bytes()).await?;
                keep.insert(id, origin);
            }
            Err(e) => tracing::error!(hyperdrive = %id, error = %format!("{e:#}"), "Hyperdrive password unreadable; leaving its bindings out"),
        }
    }
    res.hyperdrive = keep;
    let mut keep = BTreeSet::new();
    for id in std::mem::take(&mut res.mtls) {
        let read = async {
            let c = store.get_mtls(&id).await?.context("deleted")?;
            Ok::<_, anyhow::Error>((c.certificate_chain, store.mtls_private_key(&id).await?))
        };
        match read.await {
            Ok((chain, key)) => {
                write_private(&dir.join(config::mtls_chain_file(&id)), chain.as_bytes()).await?;
                write_private(&dir.join(config::mtls_key_file(&id)), key.as_bytes()).await?;
                keep.insert(id);
            }
            Err(e) => tracing::error!(certificate = %id, error = %format!("{e:#}"), "mTLS certificate unreadable; leaving its bindings out"),
        }
    }
    res.mtls = keep;
    if config::uses_analytics(&workers.iter().collect::<Vec<_>>()) {
        tokio::fs::write(dir.join(config::ANALYTICS_MODULE_FILE), config::ANALYTICS_MODULE_SOURCE).await?;
        tokio::fs::write(dir.join(config::ANALYTICS_SQL_FILE), config::ANALYTICS_SQL_SOURCE).await?;
    }
    if workers.iter().any(|w| !w.analytics_engine_datasets.is_empty()) {
        res.analytics_socket = Some(sock_dir.join("ae.sock"));
    }
    if workers.iter().any(|w| w.browser.is_some()) {
        tokio::fs::write(dir.join(config::BROWSER_MODULE_FILE), config::BROWSER_MODULE_SOURCE).await?;
    }
    if let Some(d) = &cfg.docker {
        let socket = d.socket.strip_prefix("unix:").unwrap_or(&d.socket);
        let mut images: BTreeSet<&str> = workers.iter().flat_map(|w| &w.containers).map(|c| c.image.as_str()).collect();
        if !images.is_empty() {
            images.insert(&d.egress_image);
        }
        for image in images {
            if let Err(e) = docker::ensure_image(socket, image).await {
                tracing::error!(%image, error = %format!("{e:#}"), "container image unavailable; its objects' containers will not start");
            }
        }
    }
    Ok(res)
}

async fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).await?;
    Ok(())
}

async fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    std::io::Write::write_all(&mut f, bytes)?;
    Ok(())
}

/// A generation's files on disk, by worker: its main module's path from the
/// generation's directory, and its assets' directory.
struct Files {
    modules: Vec<String>,
    assets: Vec<Option<PathBuf>>,
}

/// Writes each worker's modules and assets to disk.
async fn materialize(
    cfg: &RuntimeConfig,
    store: &Store,
    workers: &[WorkerManifest],
    dir: &Path,
    keep_assets: &[(String, String)],
) -> Result<Files> {
    let mut files = Files { modules: Vec::with_capacity(workers.len()), assets: Vec::with_capacity(workers.len()) };
    for w in workers {
        let rel = format!("workers/{}/{}", w.name, w.main_module);
        if !w.is_assets_only() {
            let code = store.worker_code(w).await?;
            let path = dir.join(&rel);
            tokio::fs::create_dir_all(path.parent().unwrap()).await?;
            tokio::fs::write(&path, &code).await?;
        }
        for (name, bytes) in store.version_modules(w).await? {
            let p = dir.join(format!("workers/{}/{name}", w.name));
            tokio::fs::create_dir_all(p.parent().unwrap()).await?;
            tokio::fs::write(&p, &bytes).await?;
        }
        files.assets.push(match &w.assets {
            Some(_) => Some(materialize_assets(&cfg.data_dir, store, w).await?),
            None => None,
        });
        files.modules.push(rel);
    }
    let mut keep = asset_versions(workers);
    keep.extend_from_slice(keep_assets);
    prune_assets(&cfg.data_dir, &keep).await;
    if workers.iter().any(|w| w.sys.is_some()) {
        tokio::fs::write(dir.join(SYS_MODULE_FILE), SYS_MODULE_SOURCE).await?;
    }
    Ok(files)
}

/// Writes the config naming the generation's files, at `config_path` in the
/// generation's directory, with each worker's socket in `sock_dir`. Returns
/// the sockets, in order.
async fn write_config(
    cfg: &RuntimeConfig,
    workers: &[WorkerManifest],
    files: &Files,
    config_path: &Path,
    sock_dir: &Path,
    check: bool,
    res: &Resources,
) -> Result<Vec<PathBuf>> {
    // Each worker's Cache API entries, beside the config: workerd's current
    // directory. A generation starts with an empty cache, as workerd empties
    // an instance's share of a cluster's cache when it starts.
    let dir = config_path.parent().context("config path has no directory")?;
    for w in workers.iter().filter(|w| !w.is_assets_only()) {
        tokio::fs::create_dir_all(dir.join(config::cache_dir(&w.name))).await?;
    }
    let mut sockets = Vec::with_capacity(workers.len());
    for i in 0..workers.len() {
        let socket = sock_dir.join(format!("{i}.sock"));
        if socket.as_os_str().len() > MAX_SOCKET_PATH {
            bail!(
                "socket path {} is too long; use a shorter --data-dir",
                socket.display()
            );
        }
        sockets.push(socket);
    }
    let locals: Vec<LocalWorker<'_>> = workers
        .iter()
        .zip(&sockets)
        .zip(files.modules.iter().zip(&files.assets))
        .map(|((m, socket), (rel, assets))| LocalWorker {
            manifest: m,
            module_path: rel.clone(),
            socket,
            assets_dir: assets.as_deref(),
        })
        .collect();
    let paths = RenderOptions {
        sys_read: cfg.sys_read_socket.as_deref(),
        sys_admin: cfg.sys_admin_socket.as_deref(),
        telemetry: cfg.telemetry_socket.as_deref(),
        outbound: Some(&cfg.outbound),
        check,
        resources: Some(res),
    };
    tokio::fs::write(config_path, render(&locals, paths)?).await?;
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
async fn wait_ready(child: &mut Child, ip: IpAddr, port: u16, sockets: &[PathBuf]) -> Result<()> {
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
    for socket in sockets {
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

#[cfg(test)]
mod tests {
    use super::*;
    use celeiro_storage::DurableObjectBinding;

    fn w(name: &str, version: &str) -> WorkerManifest {
        WorkerManifest { name: name.into(), version: version.into(), main_module: "w.js".into(), ..Default::default() }
    }

    fn names(ws: &[WorkerManifest]) -> Vec<String> {
        ws.iter().map(|w| format!("{}@{}", w.name, w.version)).collect()
    }

    #[test]
    fn a_refused_version_gives_way() {
        let mut uses = w("uses", "1");
        uses.durable_objects.push(DurableObjectBinding { binding: "R".into(), class: "Room".into(), worker: Some("bad".into()) });
        let deployed = [w("bad", "2"), w("good", "1"), uses];
        let refused = RefusedVersions::from([(("bad".into(), "2".into()), "Uncaught Error: No such module".into())]);

        // A node that served version 1 keeps serving it.
        let live = [w("bad", "1"), w("good", "1")];
        let (serve, out) = select(&deployed, &refused, Some(&live));
        assert_eq!(names(&serve), ["bad@1", "good@1", "uses@1"]);
        assert_eq!(out["bad"], Refused { version: "2".into(), error: "Uncaught Error: No such module".into(), serving: Some("1".into()) });

        // A fresh node serves the rest; what binds its classes goes too.
        let (serve, out) = select(&deployed, &refused, None);
        assert_eq!(names(&serve), ["good@1"]);
        assert_eq!(out["bad"].serving, None);
        assert_eq!(out["uses"].error, "needs worker bad, which is not served");
    }

    #[test]
    fn nodes_take_turns_by_name_within_the_spread() {
        let spread = Duration::from_secs(10);
        let live = ["sff-3", "sff-1", "sff-4", "sff-2"];
        let turns: Vec<Duration> = ["sff-1", "sff-2", "sff-3", "sff-4"].iter().map(|n| turn(spread, &live, n)).collect();
        assert_eq!(turns, [0, 2500, 5000, 7500].map(Duration::from_millis));

        // The same name and nodes give the same turn, in any order.
        let mut reversed = live;
        reversed.reverse();
        assert_eq!(turn(spread, &reversed, "sff-3"), turns[2]);
        // A node before its first heartbeat counts itself.
        assert_eq!(turn(spread, &["sff-1", "sff-2", "sff-3"], "sff-4"), turns[3]);
        // Alone, or with no spread, a node does not wait.
        assert_eq!(turn(spread, &[], "sff-1"), Duration::ZERO);
        assert_eq!(turn(Duration::ZERO, &live, "sff-4"), Duration::ZERO);
    }

    #[tokio::test]
    async fn changes_while_a_node_waits_its_turn_make_one_generation() {
        let reads = std::cell::Cell::new(0);
        let turn = || async {
            reads.set(reads.get() + 1);
            Duration::from_secs(5)
        };
        let t0 = tokio::time::Instant::now();
        let mut at = None;
        let mut starts = Vec::new();
        // Changes seen at 0, 2 and 4 s, each pending until the node starts:
        // the turn counts from the first.
        for s in [0, 2, 4, 5] {
            if due(&mut at, t0 + Duration::from_secs(s), false, turn()).await {
                starts.push(s);
            }
        }
        assert_eq!(starts, [5], "one generation, at the turn");
        assert_eq!(reads.get(), 1, "the live nodes are read once per wait");

        // A change after it started waits a turn of its own.
        assert!(!due(&mut at, t0 + Duration::from_secs(7), false, turn()).await);
        assert!(due(&mut at, t0 + Duration::from_secs(12), false, turn()).await);
        assert_eq!(reads.get(), 2);
    }

    #[tokio::test]
    async fn a_node_that_serves_nothing_does_not_wait() {
        let t0 = tokio::time::Instant::now();
        let never = async { panic!("a node that serves nothing has no turn") };
        let mut at = None;
        assert!(due(&mut at, t0, true, never).await, "first start");

        // A crash while it waits: the generation starts at once.
        assert!(!due(&mut at, t0, false, async { Duration::from_secs(5) }).await);
        assert!(due(&mut at, t0 + Duration::from_secs(1), true, async { Duration::from_secs(5) }).await);
        assert_eq!(at, None, "the wait is over");
    }

    #[test]
    fn reads_workerds_refusals() {
        let workers = BTreeSet::from(["app".to_string(), "site".to_string()]);
        let line = |level: &str, message: &str| serde_json::json!({ "timestamp": 1, "level": level, "source": "x", "message": message }).to_string();
        assert_eq!(
            refused_service(&line("error", "service app: Uncaught Error: No such module \"node:http\"."), &workers),
            Some(("app".into(), "Uncaught Error: No such module \"node:http\".".into()))
        );
        assert_eq!(
            refused_service(&line("error", "service celeiro-assets:site: bad config"), &workers).map(|r| r.0),
            Some("site".into())
        );
        let flag = "service app: The compatibility flag nodejs_compat became the default";
        assert_eq!(refused_service(&line("warn", flag), &workers), None, "a warning refuses nothing");
        assert_eq!(refused_service(&line("error", "service celeiro-kv: x"), &workers), None, "not a worker");
        assert_eq!(refused_service("service app: Uncaught Error", &workers), None, "not structured");
    }
}
