//! Deploys, rollbacks and deletes, and the host claims they take and release.

use super::*;

/// Who holds `hosts/<host>`.
#[derive(Debug, Serialize, Deserialize)]
struct HostClaim {
    worker: String,
    claimed_ms: u64,
}

/// A claim whose worker never went live with the host (a deploy that failed
/// half-way) may be taken over after this long.
const STALE_CLAIM_MS: u64 = 5 * 60 * 1000;

/// Marks a deleted worker's name as used, once its files are gone.
fn deleted_key(name: &str) -> String {
    format!("deleted/{name}")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A host claim's conditional write, as a conflict when another deploy won.
fn taken(host: &str, r: crate::CondPut) -> Result<()> {
    match r {
        crate::CondPut::Written { .. } => Ok(()),
        crate::CondPut::PreconditionFailed => bail!(Conflict(format!("host {host} was just claimed by another deploy"))),
    }
}

impl Store {
    /// Stores the code and makes it the live version. Hostnames are claimed
    /// first, so a deploy never takes a host another worker serves. The
    /// worker's secrets are kept, whatever `manifest` says. Returns the
    /// manifest as it went live.
    pub async fn deploy_worker(
        &self,
        manifest: &WorkerManifest,
        code: Bytes,
        mode: DeployMode,
    ) -> Result<WorkerManifest> {
        self.deploy_upload(manifest, Upload { code, ..Default::default() }, mode).await
    }

    /// Like [`Store::deploy_worker`], with modules and asset files besides
    /// the main module, which `manifest` must list.
    pub async fn deploy_upload(
        &self,
        manifest: &WorkerManifest,
        upload: Upload,
        mode: DeployMode,
    ) -> Result<WorkerManifest> {
        let (manifest, previous) = self.prepare(manifest).await?;
        let name = &manifest.name;
        if mode == DeployMode::Create
            && (self.get(&deleted_key(name)).await?.is_some() || !self.list(&format!("workers/{name}/")).await?.is_empty())
        {
            return Err(Conflict(format!(
                "worker {name} exists or existed: a new worker needs a name never used before"
            ))
            .into());
        }
        check_upload(&manifest, &upload)?;
        self.check_services(&manifest).await?;
        let claimed = self.claim_hosts(name, &manifest.hosts).await?;
        let written = async {
            self.put_files(&manifest, upload).await?;
            let json = serde_json::to_vec_pretty(&manifest)?;
            self.put(
                &format!("workers/{name}/versions/{}/manifest.json", manifest.version),
                json.clone().into(),
            )
            .await?;
            let key = format!("workers/{name}/manifest.json");
            match mode {
                DeployMode::Upsert => self.put(&key, json.into()).await,
                DeployMode::Create => match self.put_if_absent(&key, json.into()).await? {
                    crate::CondPut::Written { .. } => Ok(()),
                    crate::CondPut::PreconditionFailed => {
                        Err(Conflict(format!("worker {name} was created by another deploy")).into())
                    }
                },
            }
        }
        .await;
        if let Err(e) = written {
            self.release_hosts(name, &claimed).await;
            return Err(e);
        }
        self.bump_generation().await;
        self.release_dropped(previous, &manifest).await;
        Ok(manifest)
    }

    /// What a deploy and a rollback both do first: the worker keeps its
    /// secrets, and its manifest and workflow names are checked. Returns the
    /// manifest to write and the live one it replaces.
    async fn prepare(&self, manifest: &WorkerManifest) -> Result<(WorkerManifest, Option<WorkerManifest>)> {
        validate_worker_name(&manifest.name)?;
        let previous = self.get_worker(&manifest.name).await?;
        let mut manifest = manifest.clone();
        manifest.secrets = previous.as_ref().and_then(|p| p.secrets.clone());
        validate_manifest(&manifest)?;
        let others = self.list_workers().await?;
        check_workflow_names(&manifest, &others)?;
        let browser = self.cluster_settings().await?.browser.map(|b| b.worker);
        check_reach(&manifest, &others, browser.as_deref().unwrap_or(crate::DEFAULT_BROWSER_WORKER))?;
        Ok((manifest, previous))
    }

    /// Frees the hosts the replaced manifest had and `now` no longer has.
    async fn release_dropped(&self, previous: Option<WorkerManifest>, now: &WorkerManifest) {
        if let Some(prev) = previous {
            let dropped: Vec<String> = prev.hosts.into_iter().filter(|h| !now.hosts.contains(h)).collect();
            self.release_hosts(&now.name, &dropped).await;
        }
    }

    /// Takes `hosts/<host>` for `worker`, atomically. Returns the hosts newly
    /// claimed, to release if the deploy then fails.
    async fn claim_hosts(&self, worker: &str, hosts: &[String]) -> Result<Vec<String>> {
        let mut newly = Vec::new();
        let result = async {
            for host in hosts {
                let key = format!("hosts/{host}");
                let claim = serde_json::to_vec(&HostClaim {
                    worker: worker.to_string(),
                    claimed_ms: now_ms(),
                })?;
                if let Some((raw, etag)) = self.get_with_version(&key).await? {
                    let held: HostClaim = serde_json::from_slice(&raw)
                        .with_context(|| format!("reading {key}"))?;
                    if held.worker == worker {
                        continue;
                    }
                    let owner_serves = self
                        .get_worker(&held.worker)
                        .await?
                        .is_some_and(|m| m.hosts.contains(host));
                    let stale = now_ms().saturating_sub(held.claimed_ms) > STALE_CLAIM_MS;
                    if owner_serves || !stale {
                        bail!(Conflict(format!("host {host} belongs to worker {}", held.worker)));
                    }
                    let etag = etag.context("store returned no etag")?;
                    taken(host, self.put_if_match(&key, claim.into(), &etag).await?)?;
                } else {
                    taken(host, self.put_if_absent(&key, claim.into()).await?)?;
                }
                newly.push(host.clone());
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => Ok(newly),
            Err(e) => {
                self.release_hosts(worker, &newly).await;
                Err(e)
            }
        }
    }

    /// Drops the claims `worker` holds on `hosts`. Best effort: a claim left
    /// behind goes stale and can be taken over.
    async fn release_hosts(&self, worker: &str, hosts: &[String]) {
        for host in hosts {
            let key = format!("hosts/{host}");
            let held = match self.get(&key).await {
                Ok(Some(raw)) => serde_json::from_slice::<HostClaim>(&raw).ok(),
                _ => None,
            };
            if held.is_some_and(|c| c.worker == worker)
                && let Err(e) = self.delete(&key).await
            {
                tracing::warn!(%host, error = %e, "could not release host claim");
            }
        }
    }

    /// Writes a version's files: the main module last, since its presence is
    /// what marks a version's code as stored. An assets-only worker has none.
    async fn put_files(&self, manifest: &WorkerManifest, upload: Upload) -> Result<()> {
        use futures::{StreamExt, TryStreamExt};
        let files = upload
            .modules
            .into_iter()
            .map(|(n, b)| (manifest.extra_module_key(&n), b))
            .chain(upload.assets.into_iter().map(|(p, b)| (format!("{}{p}", manifest.assets_prefix()), b)));
        futures::stream::iter(files)
            .map(|(key, bytes)| async move { self.put(&key, bytes).await })
            .buffer_unordered(16)
            .try_collect::<Vec<()>>()
            .await?;
        if manifest.is_assets_only() {
            return Ok(());
        }
        self.put(&manifest.module_key(), upload.code).await
    }

    /// Every service binding names this worker or one that is deployed, as
    /// Cloudflare requires.
    async fn check_services(&self, manifest: &WorkerManifest) -> Result<()> {
        for b in &manifest.services {
            if b.service != manifest.name && self.get_worker(&b.service).await?.is_none() {
                bail!("service binding {}: worker {} is not deployed", b.binding, b.service);
            }
        }
        for t in manifest.tail_consumers.iter().chain(&manifest.streaming_tail_consumers) {
            if self.get_worker(t).await?.is_none() {
                bail!("tail consumer {t} is not deployed");
            }
        }
        for b in &manifest.hyperdrive {
            if self.get_hyperdrive(&b.id).await?.is_none() {
                bail!("hyperdrive binding {}: no Hyperdrive config {} (celeirod hyperdrive create)", b.binding, b.id);
            }
        }
        for b in &manifest.mtls_certificates {
            if self.get_mtls(&b.certificate).await?.is_none() {
                bail!("mtls binding {}: no mTLS certificate {} (celeirod mtls-certificate upload)", b.binding, b.certificate);
            }
        }
        Ok(())
    }

    /// Make an existing manifest live again (rollback/forward). Code is
    /// already stored. The worker's secrets are kept, as by a deploy.
    pub async fn activate(&self, manifest: &WorkerManifest) -> Result<WorkerManifest> {
        let (manifest, previous) = self.prepare(manifest).await?;
        let name = &manifest.name;
        self.worker_code(&manifest).await?;
        let claimed = self.claim_hosts(name, &manifest.hosts).await?;
        let json = serde_json::to_vec_pretty(&manifest)?;
        if let Err(e) = self.put(&format!("workers/{name}/manifest.json"), json.into()).await {
            self.release_hosts(name, &claimed).await;
            return Err(e);
        }
        self.bump_generation().await;
        self.release_dropped(previous, &manifest).await;
        Ok(manifest)
    }

    /// Deletes the stored versions of `name` but its live one and the
    /// `keep` newest: what celeiro does for the system workers it updates,
    /// whose versions are large and come often. Returns how many it deleted.
    pub async fn prune_versions(&self, name: &str, keep: usize) -> Result<usize> {
        let live = self.get_worker(name).await?.map(|m| m.version);
        let base = format!("workers/{name}/versions/");
        let keys = self.list(&base).await?;
        let mut ids: Vec<&str> = keys.iter().filter_map(|k| k.strip_prefix(&base)?.split('/').next()).collect();
        ids.sort_unstable();
        ids.dedup();
        // Version ids are UUIDv7: in order of time.
        let gone: std::collections::BTreeSet<&str> = ids.iter().rev().skip(keep).copied().filter(|id| live.as_deref() != Some(*id)).collect();
        for key in keys.iter().filter(|k| k.strip_prefix(&base).and_then(|r| r.split('/').next()).is_some_and(|id| gone.contains(id))) {
            self.delete(key).await?;
        }
        Ok(gone.len())
    }

    /// Takes the worker off every node, frees its hostnames, and deletes its
    /// secrets and every version. Its Durable Objects stay, so its name stays
    /// taken (`deleted/<name>`): a create-only deploy never hands them to a
    /// new worker. Run again, it finishes a delete that stopped half-way.
    pub async fn delete_worker(&self, name: &str) -> Result<()> {
        validate_worker_name(name)?;
        let previous = self.get_worker(name).await?;
        let files = format!("workers/{name}/");
        // Before any file goes: what is left of a delete keeps the name too.
        if previous.is_some() || !self.list_dirs(&files).await?.is_empty() {
            let tombstone = serde_json::to_vec(&serde_json::json!({ "deleted_ms": now_ms() }))?;
            self.put(&deleted_key(name), tombstone.into()).await?;
        }
        self.delete(&format!("{files}manifest.json")).await?;
        self.bump_generation().await;
        if let Some(prev) = previous {
            self.release_hosts(name, &prev.hosts).await;
        }
        for key in self.list(&format!("secrets/{name}/")).await? {
            self.delete(&key).await?;
        }
        self.delete_all(&files).await
    }
}

/// A Workflow's instances live under its name alone, so another worker
/// defining the same name would share them.
fn check_workflow_names(manifest: &WorkerManifest, others: &[WorkerManifest]) -> Result<()> {
    for other in others.iter().filter(|o| o.name != manifest.name) {
        if let Some(w) = other.workflows.iter().find(|w| manifest.workflows.iter().any(|m| m.name == w.name)) {
            return Err(Conflict(format!("workflow {} is defined by worker {}", w.name, other.name)).into());
        }
    }
    Ok(())
}
