//! workerd updates, apart from celeiro's releases: workerd ships almost
//! daily, V8's security fixes with it, so the cluster follows its releases.
//!
//! Each node, every `interval`:
//! 1. reads the cluster's choice (`ClusterSettings::updates`): the latest
//!    release on GitHub (where Cloudflare publishes workerd; or a mirror of
//!    github.com), a pinned version, or off (the workerd the node was
//!    installed with);
//! 2. the first node (by name) asks GitHub for the latest release and
//!    records the version the cluster moves to in `cluster/workerd.json`;
//! 3. takes it at `since + i × soak`, `i` its place among the live nodes by
//!    name, so the first node is a canary for the rest;
//! 4. downloads it over HTTPS and checks that it is the binary the first
//!    node found (which records its SHA-256), and that it has every
//!    coupling celeiro needs (`couplings.rs`);
//! 5. hands it to the runtime, which starts a generation with it beside the
//!    live one, as on a deploy: no downtime. If that generation does not
//!    start, or workerd exits within `soak`, the node goes back to the
//!    previous workerd and marks the version failed, so no node takes it.
//!
//! The helpers below (`Releases`, `peers`) serve celeiro's own updates too.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use celeiro_storage::{Store, UpdateTarget, WORKERD_TARGET_KEY, WorkerdMode, WorkerdVersion};
use serde::Deserialize;

/// The workerd celeiro is released with and tested against: what
/// `scripts/fetch-workerd.sh` and the Dockerfile install.
pub const PINNED_WORKERD: &str = "1.20261209.1";
pub const GITHUB: &str = "https://github.com";
const WORKERD_REPO: &str = "cloudflare/workerd";
/// How long a node waits for a generation on a new workerd to go live.
const GO_LIVE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Versions kept on disk besides the one in use: one to go back to.
const KEEP: usize = 2;

/// A workerd binary and its version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerdBinary {
    pub path: PathBuf,
    pub version: String,
}

/// What the updater and the runtime share: the workerd to run, and what
/// became of it.
#[derive(Debug)]
pub struct WorkerdState {
    want: Mutex<WorkerdBinary>,
    live: Mutex<Option<String>>,
    probation: Mutex<Option<String>>,
    failure: Mutex<Option<(String, String)>>,
}

impl WorkerdState {
    pub fn new(builtin: WorkerdBinary) -> Arc<Self> {
        Arc::new(Self { want: Mutex::new(builtin), live: Mutex::new(None), probation: Mutex::new(None), failure: Mutex::new(None) })
    }
    /// The workerd the next generation runs.
    pub fn want(&self) -> WorkerdBinary {
        self.want.lock().unwrap().clone()
    }
    fn set_want(&self, b: WorkerdBinary) {
        *self.want.lock().unwrap() = b;
    }
    /// The version the live generation runs.
    pub fn live(&self) -> Option<String> {
        self.live.lock().unwrap().clone()
    }
    pub(crate) fn set_live(&self, version: &str) {
        *self.live.lock().unwrap() = Some(version.to_string());
    }
    /// Whether `version` is new here, so its failures are workerd's.
    pub(crate) fn on_probation(&self, version: &str) -> bool {
        self.probation.lock().unwrap().as_deref() == Some(version)
    }
    pub(crate) fn report_failure(&self, version: &str, error: String) {
        *self.failure.lock().unwrap() = Some((version.to_string(), error));
    }
    fn take_failure(&self, version: &str) -> Option<String> {
        let mut f = self.failure.lock().unwrap();
        match f.take() {
            Some((v, e)) if v == version => Some(e),
            other => {
                *f = other;
                None
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct UpdateConfig {
    pub node: String,
    /// Versions go to `<dir>/<version>/workerd`.
    pub dir: PathBuf,
    /// The workerd the node was installed with.
    pub builtin: WorkerdBinary,
    /// Between checks of upstream and of the cluster's record.
    pub interval: Duration,
    /// Between one node taking a version and the next; how long a node
    /// watches a new workerd before it counts as good.
    pub soak: Duration,
}

/// The name of this CPU's workerd binary in workerd's releases.
pub fn workerd_asset() -> Option<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Some("workerd-linux-64"),
        "aarch64" => Some("workerd-linux-arm64"),
        _ => None,
    }
}

/// GitHub releases, or a mirror of github.com.
#[derive(Clone)]
pub struct Releases {
    base: String,
    client: reqwest::Client,
    no_redirect: reqwest::Client,
}

impl Releases {
    pub fn new(mirror: Option<&str>) -> Result<Self> {
        let b = || reqwest::Client::builder().user_agent(concat!("celeiro/", env!("CARGO_PKG_VERSION"))).timeout(Duration::from_secs(600));
        Ok(Self {
            base: mirror.unwrap_or(GITHUB).trim_end_matches('/').to_string(),
            client: b().build()?,
            no_redirect: b().redirect(reqwest::redirect::Policy::none()).build()?,
        })
    }

    /// The latest release of `repo` (`owner/name`), without its `v`: from
    /// where `/releases/latest` redirects, which GitHub does not rate-limit
    /// as it does its API.
    pub async fn latest(&self, repo: &str) -> Result<String> {
        let url = format!("{}/{repo}/releases/latest", self.base);
        let r = self.no_redirect.get(&url).send().await.with_context(|| format!("GET {url}"))?;
        let to = r.headers().get(reqwest::header::LOCATION).and_then(|l| l.to_str().ok()).ok_or_else(|| anyhow!("GET {url}: {} without a redirect to the release", r.status()))?;
        let tag = to.rsplit_once("/tag/").map(|(_, t)| t).ok_or_else(|| anyhow!("GET {url}: redirects to {to}, not to a release"))?;
        Ok(tag.trim_start_matches('v').to_string())
    }

    /// An asset of the release `v<version>` of `repo`.
    pub async fn download(&self, repo: &str, version: &str, asset: &str) -> Result<Vec<u8>> {
        let url = format!("{}/{repo}/releases/download/v{version}/{asset}", self.base);
        let r = self.client.get(&url).send().await.with_context(|| format!("GET {url}"))?;
        if !r.status().is_success() {
            bail!("GET {url}: {}", r.status());
        }
        Ok(r.bytes().await.with_context(|| format!("reading {url}"))?.to_vec())
    }
}

/// A live node, from its heartbeat.
#[derive(Debug, Clone, Deserialize)]
pub struct Peer {
    pub node: String,
    #[serde(default)]
    pub celeiro_version: String,
    #[serde(default)]
    pub workerd_version: String,
    pub started_ms: u64,
    updated_ms: u64,
    interval_s: u64,
    /// Workers whose deployed version workerd refused here, by name.
    #[serde(default)]
    pub refused: std::collections::BTreeMap<String, PeerRefusal>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PeerRefusal {
    pub version: String,
    pub error: String,
}

/// The live nodes, by name.
pub async fn peers(store: &Store) -> Result<Vec<Peer>> {
    let now = now_ms();
    let mut out = Vec::new();
    for key in store.list("nodes/").await? {
        let Some(raw) = store.get(&key).await? else { continue };
        let Ok(p) = serde_json::from_slice::<Peer>(&raw) else { continue };
        if now.saturating_sub(p.updated_ms) <= p.interval_s.max(1) * 3000 {
            out.push(p);
        }
    }
    out.sort_by(|a, b| a.node.cmp(&b.node));
    Ok(out)
}

/// This node's place among the live nodes, by name.
pub fn place(peers: &[Peer], node: &str) -> usize {
    peers.iter().filter(|p| p.node.as_str() < node).count()
}

/// Before the first generation: the version this node took before, if the
/// cluster still runs it, so a restart does not go back and forth.
pub async fn boot(cfg: &UpdateConfig, store: &Store, state: &WorkerdState) {
    let found = async {
        let settings = store.cluster_settings().await?.updates.unwrap_or_default().workerd;
        if settings.mode == WorkerdMode::Off {
            return Ok(None);
        }
        let Some(t) = store.update_target(WORKERD_TARGET_KEY).await? else { return Ok(None) };
        let Some(sha) = workerd_asset().and_then(|p| t.binaries.get(p)) else { return Ok(None) };
        if t.has_failed(&t.version) || older(&t.version, &cfg.builtin.version) && settings.mode == WorkerdMode::Auto {
            return Ok(None);
        }
        let path = cfg.dir.join(&t.version).join("workerd");
        let Ok(bytes) = tokio::fs::read(&path).await else { return Ok(None) };
        anyhow::Ok((sha256_hex(&bytes) == *sha).then_some(WorkerdBinary { path, version: t.version }))
    };
    match tokio::time::timeout(Duration::from_secs(10), found).await {
        Ok(Ok(Some(b))) => {
            tracing::info!(version = %b.version, "running the workerd the cluster moved to");
            state.set_want(b);
        }
        Ok(Err(e)) => tracing::warn!(error = %format!("{e:#}"), "could not read the cluster's workerd; starting with the installed one"),
        _ => {}
    }
}

/// Checks for and takes workerd updates until `shutdown` resolves.
pub async fn run(cfg: UpdateConfig, store: Store, state: Arc<WorkerdState>, shutdown: impl std::future::Future<Output = ()>) {
    tokio::pin!(shutdown);
    // Let the first generation settle before the first check.
    let mut wait = Duration::from_secs(30);
    loop {
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = &mut shutdown => return,
        }
        wait = cfg.interval;
        tokio::select! {
            r = step(&cfg, &store, &state) => if let Err(e) = r {
                tracing::warn!(error = %format!("{e:#}"), "workerd update check failed; trying again later");
            },
            _ = &mut shutdown => return,
        }
    }
}

fn older(a: &str, b: &str) -> bool {
    matches!((WorkerdVersion::parse(a), WorkerdVersion::parse(b)), (Some(a), Some(b)) if a < b)
}

async fn step(cfg: &UpdateConfig, store: &Store, state: &WorkerdState) -> Result<()> {
    let updates = store.cluster_settings().await?.updates.unwrap_or_default();
    let settings = updates.workerd;
    if settings.mode == WorkerdMode::Off {
        if state.want() != cfg.builtin {
            tracing::info!(version = %cfg.builtin.version, "workerd updates are off; going back to the installed workerd");
            state.set_want(cfg.builtin.clone());
        }
        return Ok(());
    }
    let asset = workerd_asset().context("Cloudflare builds no workerd for this CPU")?;
    let releases = Releases::new(updates.mirror.as_deref())?;
    let peers = peers(store).await?;
    let place = place(&peers, &cfg.node);
    let auto = settings.mode == WorkerdMode::Auto;
    // The first node asks upstream; the others follow the record.
    let wanted = match settings.mode {
        WorkerdMode::Pinned => Some(settings.version.clone().context("a pinned workerd needs a version")?),
        _ if place == 0 => {
            let v = releases.latest(WORKERD_REPO).await?;
            if WorkerdVersion::parse(&v).is_none() {
                bail!("workerd's latest release {v:?} is not 1.YYYYMMDD.N");
            }
            Some(v)
        }
        _ => None,
    };

    let now = now_ms();
    let target = store
        .change_update_target(WORKERD_TARGET_KEY, |t| {
            let Some(wanted) = &wanted else { return false };
            let mut changed = false;
            if auto && t.latest.as_ref() != Some(wanted) {
                t.latest = Some(wanted.clone());
                changed = true;
            }
            // A failed version is not chosen again; upstream moves on.
            if t.version == *wanted || t.has_failed(wanted) || (auto && older(wanted, &t.version)) {
                return changed;
            }
            let from = (!t.version.is_empty()).then(|| t.version.clone());
            *t = UpdateTarget { version: wanted.clone(), since_ms: now, from, latest: t.latest.take(), binaries: Default::default(), worker: None, failed: std::mem::take(&mut t.failed) };
            true
        })
        .await?;
    let version = target.version.clone();
    if version.is_empty() || target.has_failed(&version) {
        return Ok(());
    }
    let want = state.want();
    if want.version == version {
        // Already runs it (verified when it took it); the record may have
        // moved away and back since, losing the binary's SHA-256.
        if !target.binaries.contains_key(asset)
            && want != cfg.builtin
            && let Ok(bytes) = tokio::fs::read(&want.path).await
        {
            let sha = sha256_hex(&bytes);
            store.change_update_target(WORKERD_TARGET_KEY, |t| t.version == version && t.binaries.insert(asset.to_string(), sha.clone()).is_none()).await?;
        }
        return Ok(());
    }
    if auto && older(&version, &cfg.builtin.version) {
        if want != cfg.builtin {
            state.set_want(cfg.builtin.clone());
        }
        return Ok(());
    }

    let due = target.since_ms + place as u64 * cfg.soak.as_millis() as u64;
    if now < due {
        tracing::info!(%version, place, in_s = (due - now) / 1000, "workerd update waits for this node's turn");
        return Ok(());
    }

    let bin = match install(cfg, store, &releases, asset, &version).await {
        Ok(b) => b,
        Err(Install::Retry(e)) => return Err(e),
        Err(Install::Bad(e)) => {
            tracing::error!(%version, error = %e, "workerd version refused; no node will take it");
            store.fail_update(WORKERD_TARGET_KEY, &version, &cfg.node, &e, now_ms()).await?;
            return Ok(());
        }
    };
    adopt(cfg, store, state, bin).await
}

/// Hands `bin` to the runtime and watches it; goes back on failure.
async fn adopt(cfg: &UpdateConfig, store: &Store, state: &WorkerdState, bin: WorkerdBinary) -> Result<()> {
    let version = bin.version.clone();
    let previous = state.want();
    tracing::info!(%version, from = %previous.version, "taking a new workerd");
    *state.probation.lock().unwrap() = Some(version.clone());
    let _ = state.take_failure(&version);
    state.set_want(bin);

    let outcome = async {
        let deadline = tokio::time::Instant::now() + GO_LIVE_TIMEOUT;
        loop {
            if let Some(e) = state.take_failure(&version) {
                return Err(e);
            }
            if state.live().as_deref() == Some(version.as_str()) {
                break;
            }
            if tokio::time::Instant::now() > deadline {
                return Err(format!("no generation went live on it in {} minutes", GO_LIVE_TIMEOUT.as_secs() / 60));
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let end = tokio::time::Instant::now() + cfg.soak;
        while tokio::time::Instant::now() < end {
            if let Some(e) = state.take_failure(&version) {
                return Err(e);
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        Ok(())
    }
    .await;
    *state.probation.lock().unwrap() = None;
    match outcome {
        Ok(()) => {
            tracing::info!(%version, "new workerd is good");
            prune(&cfg.dir, &[&version, &previous.version]).await;
            Ok(())
        }
        Err(e) => {
            tracing::error!(%version, error = %e, back_to = %previous.version, "new workerd failed; going back");
            state.set_want(previous);
            store.fail_update(WORKERD_TARGET_KEY, &version, &cfg.node, &e, now_ms()).await
        }
    }
}

pub enum Install {
    /// Try again later: the network, the disk.
    Retry(anyhow::Error),
    /// No node should take this version.
    Bad(String),
}

impl From<anyhow::Error> for Install {
    fn from(e: anyhow::Error) -> Self {
        Install::Retry(e)
    }
}

pub fn sha256_hex(b: &[u8]) -> String {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, b).as_ref().iter().map(|x| format!("{x:02x}")).collect()
}

pub fn gunzip(gz: &[u8]) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(gz).read_to_end(&mut out)?;
    Ok(out)
}

/// The first node to install `version` records the SHA-256 of `name`; every
/// other node must have the same. Returns the error a mismatch is.
pub async fn agree_on_sha(store: &Store, key: &str, version: &str, name: &str, sha: &str) -> Result<(), Install> {
    let t = store
        .change_update_target(key, |t| {
            if t.version != version || t.binaries.contains_key(name) {
                return false;
            }
            t.binaries.insert(name.to_string(), sha.to_string());
            true
        })
        .await?;
    // The record keeps the hashes of its own version only: one taken from
    // `from` (a new node joining) is not checked against another node's.
    match t.binaries.get(name) {
        Some(k) if t.version == version && k != sha => Err(Install::Bad(format!("this {name} (SHA-256 {sha}) is not the one the first node downloaded ({k})"))),
        _ => Ok(()),
    }
}

/// Writes `data` to `path` (0755) atomically.
pub async fn write_executable(path: &Path, data: &[u8]) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = path.parent().context("no parent")?;
    tokio::fs::create_dir_all(dir).await?;
    let tmp = path.with_extension("tmp");
    tokio::fs::write(&tmp, data).await?;
    tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).await?;
    tokio::fs::rename(&tmp, path).await?;
    Ok(())
}

/// Runs `<bin> --version`: Ok with its output, or why it does not run here.
pub async fn runs(bin: &Path) -> Result<String, String> {
    let out = tokio::time::timeout(Duration::from_secs(20), tokio::process::Command::new(bin).arg("--version").output()).await;
    match out {
        Ok(Ok(o)) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).trim().to_string()),
        Ok(Ok(o)) => Err(format!("--version failed: {}", String::from_utf8_lossy(&o.stderr).trim())),
        Ok(Err(e)) => Err(format!("it does not run here: {e}")),
        Err(_) => Err("--version did not answer in 20 s".into()),
    }
}

/// Downloads and checks `version`, into `<dir>/<version>/workerd`.
async fn install(cfg: &UpdateConfig, store: &Store, releases: &Releases, asset: &str, version: &str) -> Result<WorkerdBinary, Install> {
    let path = cfg.dir.join(version).join("workerd");
    let known = store.update_target(WORKERD_TARGET_KEY).await?.filter(|t| t.version == version).and_then(|t| t.binaries.get(asset).cloned());
    if let (Some(sha), Ok(bytes)) = (&known, tokio::fs::read(&path).await)
        && sha256_hex(&bytes) == *sha
    {
        return Ok(WorkerdBinary { path, version: version.into() });
    }

    let gz = releases.download(WORKERD_REPO, version, &format!("{asset}.gz")).await?;
    let binary = gunzip(&gz).map_err(|e| Install::Bad(format!("the release's {asset}.gz: {e:#}")))?;
    agree_on_sha(store, WORKERD_TARGET_KEY, version, asset, &sha256_hex(&binary)).await?;

    let missing = crate::couplings::missing(&binary);
    if !missing.is_empty() {
        let list: Vec<String> = missing.iter().map(|(w, t)| format!("{t:?} ({w})")).collect();
        return Err(Install::Bad(format!("it lacks {} of the {} things celeiro relies on: {}", missing.len(), crate::couplings::NEEDED.len(), list.join(", "))));
    }
    write_executable(&path, &binary).await?;
    runs(&path).await.map_err(|e| Install::Bad(format!("workerd {e}")))?;
    Ok(WorkerdBinary { path, version: version.into() })
}

/// Removes versions on disk but `keep`, newest first, up to [`KEEP`].
async fn prune(dir: &Path, keep: &[&str]) {
    let Ok(mut rd) = tokio::fs::read_dir(dir).await else { return };
    let mut found = Vec::new();
    while let Ok(Some(e)) = rd.next_entry().await {
        if let Some(name) = e.file_name().to_str()
            && WorkerdVersion::parse(name).is_some()
        {
            found.push(name.to_string());
        }
    }
    found.sort_by_key(|v| std::cmp::Reverse(WorkerdVersion::parse(v)));
    let mut kept = 0;
    for v in found {
        if keep.contains(&v.as_str()) || kept < KEEP {
            kept += 1;
            continue;
        }
        let _ = tokio::fs::remove_dir_all(dir.join(&v)).await;
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pin_is_the_one_installed() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for f in ["scripts/fetch-workerd.sh", "Dockerfile"] {
            let text = std::fs::read_to_string(root.join(f)).unwrap();
            assert!(text.contains(PINNED_WORKERD), "{f} installs another workerd than PINNED_WORKERD");
        }
    }

    #[test]
    fn orders_versions() {
        assert!(older("1.20261209.1", "1.20261216.1"));
        assert!(!older("1.20261216.1", "1.20261216.1"));
        assert!(!older("x", "1.20261216.1"));
    }

    #[test]
    fn places_nodes_by_name() {
        let p = |n: &str| Peer { node: n.into(), celeiro_version: String::new(), workerd_version: String::new(), started_ms: 0, updated_ms: 0, interval_s: 10, refused: Default::default() };
        let peers = [p("a"), p("b"), p("c")];
        assert_eq!(place(&peers, "a"), 0);
        assert_eq!(place(&peers, "c"), 2);
        assert_eq!(place(&peers, "bb"), 2);
    }

    #[test]
    fn state_reports_failures_of_one_version() {
        let s = WorkerdState::new(WorkerdBinary { path: "workerd".into(), version: "1.20261209.1".into() });
        s.report_failure("1.20261216.1", "boom".into());
        assert_eq!(s.take_failure("1.20261209.1"), None);
        assert_eq!(s.take_failure("1.20261216.1").as_deref(), Some("boom"));
        assert_eq!(s.take_failure("1.20261216.1"), None);
    }
}
