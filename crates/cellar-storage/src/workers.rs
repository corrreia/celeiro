//! Worker manifests in S3.
//!
//! Layout:
//!   workers/<name>/manifest.json               current version pointer + config
//!   workers/<name>/versions/<version>/<module> uploaded code
//!
//! Code is written before the manifest, so a node never sees a manifest
//! pointing at missing code.

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::Store;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerManifest {
    pub name: String,
    pub version: String,
    /// Hostnames routed to this worker.
    pub hosts: Vec<String>,
    /// File name of the ES module entrypoint.
    pub main_module: String,
    pub compatibility_date: String,
    #[serde(default)]
    pub compatibility_flags: Vec<String>,
}

impl WorkerManifest {
    pub fn module_key(&self) -> String {
        format!("workers/{}/versions/{}/{}", self.name, self.version, self.main_module)
    }
}

/// Worker names end up in S3 keys, file paths and workerd config, so keep them boring.
pub fn validate_worker_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 63
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-');
    if !ok {
        bail!("invalid worker name {name:?}: use 1-63 chars of a-z, 0-9 and '-'");
    }
    Ok(())
}

fn validate_module_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !name.starts_with('.');
    if !ok {
        bail!("invalid module name {name:?}");
    }
    Ok(())
}

impl Store {
    pub async fn deploy_worker(&self, manifest: &WorkerManifest, code: Bytes) -> Result<()> {
        validate_worker_name(&manifest.name)?;
        validate_module_name(&manifest.main_module)?;
        self.put(&manifest.module_key(), code).await?;
        let json = serde_json::to_vec_pretty(manifest)?;
        self.put(&format!("workers/{}/manifest.json", manifest.name), json.into()).await
    }

    pub async fn list_workers(&self) -> Result<Vec<WorkerManifest>> {
        let mut out = Vec::new();
        for key in self.list("workers/").await? {
            let Some(rest) = key.strip_prefix("workers/") else { continue };
            let Some(name) = rest.strip_suffix("/manifest.json") else { continue };
            if name.contains('/') {
                continue;
            }
            let Some(raw) = self.get(&key).await? else { continue };
            match serde_json::from_slice::<WorkerManifest>(&raw) {
                Ok(m) if m.name == name && validate_worker_name(name).is_ok() && validate_module_name(&m.main_module).is_ok() => out.push(m),
                Ok(_) => tracing::warn!(%key, "skipping manifest with mismatched or invalid name"),
                Err(e) => tracing::warn!(%key, error = %e, "skipping unreadable manifest"),
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub async fn worker_code(&self, manifest: &WorkerManifest) -> Result<Bytes> {
        self.get(&manifest.module_key())
            .await?
            .with_context(|| format!("code for {} version {} is missing", manifest.name, manifest.version))
    }

    pub async fn delete_worker(&self, name: &str) -> Result<()> {
        validate_worker_name(name)?;
        self.delete(&format!("workers/{name}/manifest.json")).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(validate_worker_name("hello-1").is_ok());
        for bad in ["", "-x", "Hello", "a/b", "a.b", &"x".repeat(64)] {
            assert!(validate_worker_name(bad).is_err(), "{bad}");
        }
        assert!(validate_module_name("worker.js").is_ok());
        assert!(validate_module_name("../x.js").is_err());
    }
}
