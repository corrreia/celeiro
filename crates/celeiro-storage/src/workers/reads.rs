//! Reading workers back: live manifests, versions, their code, modules and assets.

use super::*;

/// When a version was created, from its UUIDv7 id, in RFC 3339, as
/// Cloudflare's version metadata gives it.
pub fn version_timestamp(id: &str) -> Option<String> {
    let ms = i64::try_from(uuid_v7_ms(id)?).ok()?;
    let t = chrono::DateTime::from_timestamp_millis(ms)?;
    Some(t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// Milliseconds since the epoch encoded in a UUIDv7.
pub(super) fn uuid_v7_ms(id: &str) -> Option<u64> {
    let hex: String = id.chars().filter(|c| *c != '-').take(12).collect();
    let u = uuid::Uuid::parse_str(id).ok()?;
    (u.get_version_num() == 7)
        .then(|| u64::from_str_radix(&hex, 16).ok())
        .flatten()
}

impl Store {
    pub async fn get_worker(&self, name: &str) -> Result<Option<WorkerManifest>> {
        validate_worker_name(name)?;
        self.get_json(&format!("workers/{name}/manifest.json")).await
    }

    /// Stored versions, newest first.
    pub async fn list_versions(&self, name: &str) -> Result<Vec<WorkerVersion>> {
        validate_worker_name(name)?;
        let base = format!("workers/{name}/versions/");
        let mut by_id: std::collections::BTreeMap<String, Option<String>> = Default::default();
        for key in self.list(&base).await? {
            let Some((id, file)) = key.strip_prefix(&base).and_then(|r| r.split_once('/')) else {
                continue;
            };
            if file.contains('/') {
                // modules/ and assets/: not the main module.
                by_id.entry(id.to_string()).or_default();
                continue;
            }
            let entry = by_id.entry(id.to_string()).or_default();
            if file != "manifest.json" {
                *entry = Some(file.to_string());
            }
        }
        let mut out: Vec<WorkerVersion> = by_id
            .into_iter()
            .map(|(id, main_module)| WorkerVersion {
                created_ms: uuid_v7_ms(&id),
                id,
                main_module,
            })
            .collect();
        out.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(out)
    }

    /// The manifest a version was deployed with.
    pub async fn version_manifest(
        &self,
        name: &str,
        version: &str,
    ) -> Result<Option<WorkerManifest>> {
        validate_worker_name(name)?;
        if version.is_empty() || !version.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            bail!("invalid version id {version:?}");
        }
        self.get_json(&format!("workers/{name}/versions/{version}/manifest.json")).await
    }

    /// A version's modules besides the main one, by name.
    pub async fn version_modules(&self, manifest: &WorkerManifest) -> Result<Vec<(String, Bytes)>> {
        use futures::{StreamExt, TryStreamExt};
        // Owned keys: a stream over borrowed modules isn't `Send` for every lifetime.
        let keys: Vec<(String, String)> = manifest.modules.iter().map(|m| (m.name.clone(), manifest.extra_module_key(&m.name))).collect();
        futures::stream::iter(keys)
            .map(|(name, key)| async move {
                let b = self.get(&key).await?.with_context(|| format!("{key} is missing"))?;
                Ok::<_, anyhow::Error>((name, b))
            })
            .buffered(16)
            .try_collect()
            .await
    }

    /// A version's asset files, by path.
    pub async fn version_assets(&self, manifest: &WorkerManifest) -> Result<Vec<(String, Bytes)>> {
        use futures::{StreamExt, TryStreamExt};
        if manifest.assets.is_none() {
            return Ok(Vec::new());
        }
        let prefix = manifest.assets_prefix();
        let keys = self.list(&prefix).await?;
        let prefix = &prefix;
        futures::stream::iter(keys)
            .map(|key| async move {
                let b = self.get(&key).await?.with_context(|| format!("{key} is missing"))?;
                let path = key.strip_prefix(prefix.as_str()).unwrap_or(&key).to_string();
                validate_file_path("asset path", &path)?;
                Ok::<_, anyhow::Error>((path, b))
            })
            .buffer_unordered(16)
            .try_collect()
            .await
    }

    pub async fn version_code(&self, name: &str, version: &str) -> Result<Option<Bytes>> {
        let Some(m) = self.version_manifest(name, version).await? else {
            return Ok(None);
        };
        if m.is_assets_only() {
            return Ok(Some(Bytes::new()));
        }
        self.get(&m.module_key()).await
    }

    /// The names under `workers/`: every deployed worker's, and any whose
    /// files outlived its manifest. One request per thousand names, however
    /// many versions each has.
    pub async fn worker_names(&self) -> Result<Vec<String>> {
        let mut names = self.list_dirs("workers/").await?;
        names.retain(|n| validate_worker_name(n).is_ok());
        Ok(names)
    }

    /// The live manifests, by name: [`Store::worker_names`], then a GET of
    /// each manifest, 16 at a time.
    pub async fn list_workers(&self) -> Result<Vec<WorkerManifest>> {
        use futures::{StreamExt, TryStreamExt};
        let read: Vec<Option<WorkerManifest>> = futures::stream::iter(self.worker_names().await?)
            .map(|name| async move {
                let key = format!("workers/{name}/manifest.json");
                let Some(raw) = self.get(&key).await? else {
                    return Ok(None);
                };
                Ok::<_, anyhow::Error>(match serde_json::from_slice::<WorkerManifest>(&raw) {
                    Ok(m) if m.name == name && super::validate::validate_main(&m).is_ok() && validate_bindings(&m).is_ok() => Some(m),
                    Ok(_) => {
                        tracing::warn!(%key, "skipping manifest with mismatched or invalid name");
                        None
                    }
                    Err(e) => {
                        tracing::warn!(%key, error = %e, "skipping unreadable manifest");
                        None
                    }
                })
            })
            .buffer_unordered(16)
            .try_collect()
            .await?;
        let mut out: Vec<WorkerManifest> = read.into_iter().flatten().collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// The main module's code: empty for an assets-only worker.
    pub async fn worker_code(&self, manifest: &WorkerManifest) -> Result<Bytes> {
        if manifest.is_assets_only() {
            return Ok(Bytes::new());
        }
        self.get(&manifest.module_key()).await?.with_context(|| {
            format!(
                "code for {} version {} is missing",
                manifest.name, manifest.version
            )
        })
    }
}
