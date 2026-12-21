//! celeiro's own updates, from its GitHub releases (or a mirror of
//! github.com), on nodes installed so they can take them: systemd's unit
//! (deploy/celeiro.service) runs `<dir>/current/celeirod`, and
//! CELEIRO_INSTALL_DIR names `<dir>`:
//!
//!   <dir>/<version>/      a release: celeirod, workerd, their licenses
//!   <dir>/current         → the version this node runs
//!   <dir>/previous        → the version before, whose `update-guard` runs
//!                           before each start (ExecStartPre)
//!   <dir>/pending.json    a new version on probation, until it has served
//!                           for `soak`
//!   <dir>/failed.json     a new version the guard gave up on
//!
//! The cluster moves to the version in `cluster/celeiro.json`: each release
//! (`auto`) or one an admin picks (`manual`). Nodes take it in turn, by name,
//! `soak` apart: each drains, hands its Durable Objects over and restarts on
//! it. A version that does not start, or does not become ready, is undone
//! by the guard of the one before after [`MAX_STARTS`] starts; the node then
//! marks it failed, and no node takes it.
//!
//! Only forwards: a release can change what is in the bucket, so going back
//! a version is not safe. A node installed anew (no `previous` yet) is the
//! exception: it goes to the version the cluster runs before it serves.
//!
//! The node binary was `celeiro` before the rename and is [`BIN`] now, so
//! that `celeiro` names only the CLI that speaks the API. An updater from
//! before it extracts regular files named `celeiro`, `workerd` or a license
//! and nothing else, and its unit file runs `current/celeiro`, so for one
//! release the tarball carries the binary under both names and [`unpack`]
//! fills in whichever name a release is missing.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use celeiro_runtime::updates::{Install, Releases, agree_on_sha, now_ms, peers, place, runs, sha256_hex};
use celeiro_storage::{CELEIRO_TARGET_KEY, CeleiroMode, CeleiroVersion, Store, UpdateTarget};
use serde::{Deserialize, Serialize};

pub const REPO: &str = "corrreia/celeiro";
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The node binary in a release, and what the unit file runs.
const BIN: &str = "celeirod";
/// Its name before the rename, kept while unit files still run it.
const OLD_BIN: &str = "celeiro";
/// Starts a new version gets to become ready before the guard undoes it.
const MAX_STARTS: u32 = 3;
/// How long a new version gets to become ready, each start.
const READY_TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Serialize, Deserialize)]
struct Pending {
    from: String,
    to: String,
    #[serde(default)]
    starts: u32,
}

#[derive(Debug, Serialize, Deserialize)]
struct Failed {
    version: String,
    error: String,
}

/// The release file for this CPU.
pub fn asset() -> Option<String> {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        _ => return None,
    };
    Some(format!("celeiro-linux-{arch}.tar.gz"))
}

fn newer(a: &str, b: &str) -> bool {
    matches!((CeleiroVersion::parse(a), CeleiroVersion::parse(b)), (Some(a), Some(b)) if a > b)
}

fn read_json<T: for<'a> Deserialize<'a>>(p: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

fn write_json(p: &Path, v: &impl Serialize) -> Result<()> {
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    std::fs::rename(&tmp, p)?;
    Ok(())
}

/// Points `<dir>/<link>` at `<dir>/<version>`, atomically.
fn link(dir: &Path, name: &str, version: &str) -> Result<()> {
    let tmp = dir.join(format!(".{name}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(version, &tmp)?;
    std::fs::rename(&tmp, dir.join(name))?;
    Ok(())
}

fn linked(dir: &Path, name: &str) -> Option<String> {
    Some(std::fs::read_link(dir.join(name)).ok()?.file_name()?.to_str()?.to_string())
}

/// `celeirod update-guard`, before each start: counts the starts of a version
/// on probation, and after [`MAX_STARTS`] points `current` back.
pub fn guard(dir: &Path) -> Result<()> {
    let p = dir.join("pending.json");
    let Some(mut pending) = read_json::<Pending>(&p) else { return Ok(()) };
    if linked(dir, "current").as_deref() != Some(pending.to.as_str()) {
        std::fs::remove_file(&p)?;
        return Ok(());
    }
    pending.starts += 1;
    if pending.starts <= MAX_STARTS {
        return write_json(&p, &pending);
    }
    eprintln!("celeiro {} did not become ready in {MAX_STARTS} starts; going back to {}", pending.to, pending.from);
    link(dir, "current", &pending.from)?;
    write_json(&dir.join("failed.json"), &Failed { version: pending.to.clone(), error: format!("did not become ready in {MAX_STARTS} starts") })?;
    std::fs::remove_file(&p)?;
    Ok(())
}

pub struct Updater {
    pub node: String,
    /// CELEIRO_INSTALL_DIR: None on nodes something else installs (Docker).
    pub dir: Option<PathBuf>,
    pub interval: Duration,
    pub soak: Duration,
    /// Asks the node to stop gracefully, for its supervisor to start it again.
    pub restart: Arc<tokio::sync::Notify>,
}

impl Updater {
    /// Before serving. Records a version the guard undid; on a node
    /// installed anew, goes to the version the cluster runs (and returns
    /// true: stop, to start again on it).
    pub async fn boot(&self, store: &Store) -> Result<bool> {
        let Some(dir) = &self.dir else { return Ok(false) };
        if let Some(f) = read_json::<Failed>(&dir.join("failed.json")) {
            tracing::error!(version = %f.version, error = %f.error, "the new celeiro failed; this node went back");
            store.fail_update(CELEIRO_TARGET_KEY, &f.version, &self.node, &f.error, now_ms()).await?;
            std::fs::remove_file(dir.join("failed.json"))?;
        }
        if linked(dir, "previous").is_some() {
            return Ok(false);
        }
        let settings = store.cluster_settings().await?.updates.unwrap_or_default();
        let target = store.update_target(CELEIRO_TARGET_KEY).await?;
        let want = target.as_ref().and_then(|t| if t.has_failed(&t.version) { t.from.clone() } else { Some(t.version.clone()) });
        link(dir, "previous", VERSION)?;
        match want {
            Some(v) if v != VERSION && settings.celeiro.mode != CeleiroMode::Off => {
                tracing::info!(version = %v, "a new node: going to the celeiro the cluster runs");
                let releases = Releases::new(settings.mirror.as_deref())?;
                match self.install(store, &releases, &v).await {
                    Ok(()) => Ok(true),
                    Err(Install::Retry(e)) => Err(e),
                    Err(Install::Bad(e)) => bail!("celeiro {v}, which the cluster runs, cannot be installed: {e}"),
                }
            }
            _ => Ok(false),
        }
    }

    /// While serving: watches a version on probation, and checks for and
    /// takes updates.
    pub async fn run(self, store: Store, mut ready: tokio::sync::watch::Receiver<bool>) {
        if let Some(dir) = &self.dir
            && let Some(p) = read_json::<Pending>(&dir.join("pending.json")).filter(|p| p.to == VERSION)
        {
            match tokio::time::timeout(READY_TIMEOUT, ready.wait_for(|r| *r)).await {
                Ok(Ok(_)) => {}
                _ => {
                    tracing::error!(from = %p.from, "the new celeiro did not become ready; stopping, for the guard to count it");
                    std::process::exit(1);
                }
            }
            tokio::time::sleep(self.soak).await;
            tracing::info!(from = %p.from, "the new celeiro is good");
            let _ = std::fs::remove_file(dir.join("pending.json"));
            prune(dir);
        }
        let mut told = false;
        loop {
            tokio::time::sleep(self.interval).await;
            match self.step(&store, &mut told).await {
                Ok(true) => {
                    self.restart.notify_one();
                    return;
                }
                Ok(false) => {}
                Err(e) => tracing::warn!(error = %format!("{e:#}"), "celeiro update check failed; trying again later"),
            }
        }
    }

    /// Returns true when this node installed a new version and should restart.
    async fn step(&self, store: &Store, told: &mut bool) -> Result<bool> {
        let settings = store.cluster_settings().await?.updates.unwrap_or_default();
        let mode = settings.celeiro.mode;
        if mode == CeleiroMode::Off {
            return Ok(false);
        }
        let releases = Releases::new(settings.mirror.as_deref())?;
        let peers = peers(store).await?;
        let place = place(&peers, &self.node);
        let latest = if place == 0 { Some(releases.latest(REPO).await?).filter(|v| CeleiroVersion::parse(v).is_some()) } else { None };
        let wanted = match mode {
            CeleiroMode::Auto => latest.clone(),
            _ => settings.celeiro.version.clone(),
        };
        let now = now_ms();
        let target = store
            .change_update_target(CELEIRO_TARGET_KEY, |t| {
                let mut changed = false;
                if t.version.is_empty() {
                    *t = UpdateTarget { version: VERSION.into(), since_ms: now, ..Default::default() };
                    changed = true;
                }
                if latest.is_some() && t.latest != latest {
                    t.latest = latest.clone();
                    changed = true;
                }
                // Only forwards; a failed version is not chosen again.
                if let Some(w) = &wanted
                    && newer(w, &t.version)
                    && !t.has_failed(w)
                {
                    *t = UpdateTarget { version: w.clone(), since_ms: now, from: Some(t.version.clone()), latest: t.latest.take(), binaries: Default::default(), worker: None, failed: std::mem::take(&mut t.failed) };
                    changed = true;
                }
                changed
            })
            .await?;
        let version = target.version.clone();
        if !newer(&version, VERSION) || target.has_failed(&version) {
            return Ok(false);
        }
        if self.dir.is_none() {
            if !*told {
                tracing::warn!(%version, "the cluster moves to a new celeiro; this node does not update itself (CELEIRO_INSTALL_DIR is unset): install it");
                *told = true;
            }
            return Ok(false);
        }
        // In turn: `soak` apart, and after the node before has served `soak` on it.
        let due = target.since_ms + place as u64 * self.soak.as_millis() as u64;
        let settling = peers.iter().any(|p| p.node < self.node && p.celeiro_version == version && now.saturating_sub(p.started_ms) < self.soak.as_millis() as u64);
        if now < due || settling {
            tracing::info!(%version, place, "celeiro update waits for this node's turn");
            return Ok(false);
        }
        match self.install(store, &releases, &version).await {
            Ok(()) => Ok(true),
            Err(Install::Retry(e)) => Err(e),
            Err(Install::Bad(e)) => {
                tracing::error!(%version, error = %e, "celeiro version refused; no node will take it");
                store.fail_update(CELEIRO_TARGET_KEY, &version, &self.node, &e, now_ms()).await?;
                Ok(false)
            }
        }
    }

    /// Downloads and checks `version` into `<dir>/<version>`, and makes it
    /// `current`, on probation; the one running now becomes `previous`.
    async fn install(&self, store: &Store, releases: &Releases, version: &str) -> Result<(), Install> {
        let dir = self.dir.as_ref().expect("an install dir");
        let asset = asset().ok_or_else(|| Install::Bad("no celeiro release for this CPU".into()))?;
        let tgz = releases.download(REPO, version, &asset).await?;
        let sums = releases.download(REPO, version, &format!("{asset}.sha256")).await?;
        let sha = sha256_hex(&tgz);
        let listed = String::from_utf8_lossy(&sums).split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
        if listed != sha {
            return Err(Install::Retry(anyhow::anyhow!("{asset} does not match its .sha256")));
        }
        agree_on_sha(store, CELEIRO_TARGET_KEY, version, &asset, &sha).await?;

        let into = dir.join(version);
        let tmp = dir.join(format!(".{version}.tmp"));
        let _ = std::fs::remove_dir_all(&tmp);
        unpack(&tgz, &tmp).map_err(|e| Install::Bad(format!("{asset}: {e:#}")))?;
        let out = runs(&tmp.join(BIN)).await.map_err(|e| Install::Bad(format!("{BIN} {e}")))?;
        if out.split_whitespace().nth(1) != Some(version) {
            return Err(Install::Bad(format!("the release's {BIN} says {out:?}, not {version}")));
        }
        runs(&tmp.join("workerd")).await.map_err(|e| Install::Bad(format!("its workerd {e}")))?;
        let _ = std::fs::remove_dir_all(&into);
        std::fs::rename(&tmp, &into).map_err(anyhow::Error::from)?;

        write_json(&dir.join("pending.json"), &Pending { from: VERSION.into(), to: version.into(), starts: 0 })?;
        link(dir, "previous", VERSION)?;
        link(dir, "current", version)?;
        tracing::info!(%version, "installed a new celeiro; restarting on it");
        Ok(())
    }
}

/// The release's files, into `to`. A release carries the node binary as
/// [`BIN`], as [`OLD_BIN`], or both; whichever name it leaves out becomes a
/// symlink to the other, so a unit file running either one works.
fn unpack(tgz: &[u8], to: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(to)?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(tgz));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
        if !entry.header().entry_type().is_file() || !matches!(name.as_str(), BIN | OLD_BIN | "workerd" | "LICENSE" | "workerd.LICENSE") {
            continue;
        }
        let dest = to.join(&name);
        entry.unpack(&dest)?;
        let mode = if name.ends_with("LICENSE") { 0o644 } else { 0o755 };
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(mode))?;
    }
    for (name, other) in [(BIN, OLD_BIN), (OLD_BIN, BIN)] {
        if !to.join(name).is_file() && to.join(other).is_file() {
            std::os::unix::fs::symlink(other, to.join(name))?;
        }
    }
    for f in [BIN, OLD_BIN, "workerd"] {
        if !to.join(f).is_file() {
            bail!("the release has no {f}");
        }
    }
    Ok(())
}

/// Removes releases but `current` and `previous`.
fn prune(dir: &Path) {
    let keep = [linked(dir, "current"), linked(dir, "previous")];
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Some(name) = e.file_name().to_str().map(str::to_string) else { continue };
        if CeleiroVersion::parse(&name).is_some() && !keep.iter().any(|k| k.as_deref() == Some(name.as_str())) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_goes_back_after_max_starts() {
        let dir = std::env::temp_dir().join(format!("celeiro-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("0.5.1")).unwrap();
        std::fs::create_dir_all(dir.join("0.6.0")).unwrap();
        link(&dir, "previous", "0.5.1").unwrap();
        link(&dir, "current", "0.6.0").unwrap();
        write_json(&dir.join("pending.json"), &Pending { from: "0.5.1".into(), to: "0.6.0".into(), starts: 0 }).unwrap();
        for _ in 0..MAX_STARTS {
            guard(&dir).unwrap();
            assert_eq!(linked(&dir, "current").as_deref(), Some("0.6.0"));
        }
        guard(&dir).unwrap();
        assert_eq!(linked(&dir, "current").as_deref(), Some("0.5.1"));
        assert!(!dir.join("pending.json").exists());
        assert_eq!(read_json::<Failed>(&dir.join("failed.json")).unwrap().version, "0.6.0");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A release tarball holding `names`, each file a regular file.
    fn tarball(names: &[&str]) -> Vec<u8> {
        let mut tgz = Vec::new();
        let gz = flate2::write::GzEncoder::new(&mut tgz, flate2::Compression::fast());
        let mut b = tar::Builder::new(gz);
        for name in names {
            let body = b"#!/bin/true\n";
            let mut h = tar::Header::new_gnu();
            h.set_size(body.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            b.append_data(&mut h, name, &body[..]).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap();
        tgz
    }

    fn scratch(what: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("celeiro-{what}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn unpacks_only_the_release_files() {
        let tgz = tarball(&["./celeirod", "./workerd", "./LICENSE", "./other"]);
        let dir = scratch("unpack");
        unpack(&tgz, &dir).unwrap();
        assert!(dir.join("celeirod").is_file() && dir.join("workerd").is_file() && dir.join("LICENSE").is_file());
        assert!(!dir.join("other").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Up to 0.6 the node binary was `celeiro`, and unit files of that age
    /// still run `current/celeiro`; from 0.7 it is `celeirod`. A release
    /// under either name must leave both, runnable.
    #[test]
    fn a_release_under_either_name_leaves_both_runnable() {
        use std::os::unix::fs::PermissionsExt;
        for (what, names) in [
            ("old", &["./celeiro", "./workerd"][..]),
            ("new", &["./celeirod", "./workerd"][..]),
            ("both", &["./celeiro", "./celeirod", "./workerd"][..]),
        ] {
            let dir = scratch(&format!("release-{what}"));
            unpack(&tarball(names), &dir).unwrap();
            for bin in [BIN, OLD_BIN] {
                let p = dir.join(bin);
                assert!(p.is_file(), "{what}: {bin} is not a file");
                assert_eq!(std::fs::read(&p).unwrap(), b"#!/bin/true\n", "{what}: {bin} is not the binary");
                let mode = std::fs::metadata(&p).unwrap().permissions().mode();
                assert!(mode & 0o111 != 0, "{what}: {bin} is not executable ({mode:o})");
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn a_release_without_the_node_binary_is_refused() {
        let dir = scratch("release-none");
        let e = unpack(&tarball(&["./workerd", "./LICENSE"]), &dir).unwrap_err();
        assert!(e.to_string().contains("celeirod"), "{e}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_forwards() {
        assert!(newer("0.6.0", "0.5.1"));
        assert!(!newer("0.5.1", "0.6.0"));
        assert!(!newer("0.6.0", "0.6.0"));
    }
}
