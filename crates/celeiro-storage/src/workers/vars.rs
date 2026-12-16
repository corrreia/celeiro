//! Changing a worker's vars outside a deploy, as Cloudflare's dashboard does:
//! vars are part of a version, so each change is a new version, the live one
//! with that var changed, made live like a deploy.

use super::*;

impl Store {
    /// Sets (`Some`) or deletes (`None`) one var of a live worker by
    /// deploying a copy of its live version with the change. Returns the new
    /// live manifest; `None` when the worker isn't deployed.
    pub async fn set_var(&self, worker: &str, key: &str, value: Option<serde_json::Value>) -> Result<Option<WorkerManifest>> {
        validate_worker_name(worker)?;
        validate_binding_name(key).map_err(|_| anyhow::anyhow!("invalid var name {key:?}: use a JS identifier (letters, digits, _)"))?;
        let Some(live) = self.get_worker(worker).await? else {
            return Ok(None);
        };
        if value.is_some() && live.secrets.as_ref().is_some_and(|s| s.names.iter().any(|n| n == key)) {
            bail!("invalid var {key}: the worker has a secret of that name");
        }
        let mut next = live.clone();
        match value {
            Some(v) => {
                next.vars.insert(key.to_string(), v);
            }
            None => {
                if next.vars.remove(key).is_none() {
                    bail!("invalid var {key}: the live version has no such var");
                }
            }
        }
        let upload = Upload {
            code: self.worker_code(&live).await?,
            modules: self.version_modules(&live).await?,
            assets: self.version_assets(&live).await?,
        };
        next.version = uuid::Uuid::now_v7().to_string();
        self.deploy_upload(&next, upload, DeployMode::Upsert).await.map(Some)
    }

    /// `keep_vars`: the vars of the live version that `m` doesn't set are
    /// kept, so a deploy doesn't drop those set from the dashboard.
    pub async fn keep_live_vars(&self, m: &mut WorkerManifest) -> Result<()> {
        if let Some(live) = self.get_worker(&m.name).await? {
            for (k, v) in live.vars {
                m.vars.entry(k).or_insert(v);
            }
        }
        Ok(())
    }
}
