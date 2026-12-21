//! A worker's secrets: their names in its manifest, their values sealed in
//! `secrets/<worker>/<id>.json` (`kms.rs`).

use super::*;

/// The largest secret value, as on Cloudflare.
const MAX_SECRET_BYTES: usize = 5 * 1024;

fn secrets_key(worker: &str, id: &str) -> String {
    format!("secrets/{worker}/{id}.json")
}

impl Store {
    /// The values of a worker's secrets, by name, unsealed with the
    /// cluster's key (`kms.rs`). Values written before secrets were sealed
    /// are read as they are, with a warning, until the next change seals them.
    pub async fn secret_values(&self, manifest: &WorkerManifest) -> Result<BTreeMap<String, String>> {
        let Some(r) = &manifest.secrets else {
            return Ok(BTreeMap::new());
        };
        let key = secrets_key(&manifest.name, &r.id);
        let raw = self
            .get(&key)
            .await?
            .with_context(|| format!("secrets of {} are missing", manifest.name))?;
        match crate::kms::Sealed::parse(&raw) {
            Some(s) => Ok(serde_json::from_slice(&self.open(&key, &s).await?)?),
            None => {
                tracing::warn!(worker = %manifest.name, "secrets in clear text: `celeirod secret put` seals them");
                Ok(serde_json::from_slice(&raw)?)
            }
        }
    }

    /// Sets (`Some`) or deletes (`None`) one of a live worker's secrets. The
    /// values are rewritten under a new id and the live manifest pointed at
    /// them, so every node starts a new generation with them. Returns the
    /// names the worker now has.
    pub async fn set_secret(&self, worker: &str, name: &str, value: Option<&str>) -> Result<Vec<String>> {
        validate_worker_name(worker)?;
        validate_binding_name(name)?;
        if value.is_some_and(|v| v.len() > MAX_SECRET_BYTES) {
            bail!("invalid secret {name}: at most {MAX_SECRET_BYTES} bytes");
        }
        let key = format!("workers/{worker}/manifest.json");
        // A deploy may replace the manifest meanwhile: start again on its copy.
        for _ in 0..5 {
            let (raw, etag) = self
                .get_with_version(&key)
                .await?
                .ok_or_else(|| anyhow::anyhow!("worker {worker} is not deployed"))?;
            let etag = etag.context("store returned no etag")?;
            let mut manifest: WorkerManifest = serde_json::from_slice(&raw)?;
            let mut values = match self.secret_values(&manifest).await {
                Ok(v) => v,
                // Damaged values cannot be read, only replaced.
                Err(e) if e.downcast_ref::<crate::kms::DoesNotOpen>().is_some() => {
                    let lost: Vec<&str> = manifest.secrets.iter().flat_map(|r| &r.names).map(String::as_str).collect();
                    tracing::warn!(worker, lost = %lost.join(","), "the worker's secrets do not open; starting them over");
                    BTreeMap::new()
                }
                Err(e) => return Err(e),
            };
            let old = manifest.secrets.as_ref().map(|r| r.id.clone());
            match value {
                Some(v) => values.insert(name.to_string(), v.to_string()),
                None => {
                    if values.remove(name).is_none() {
                        bail!("invalid secret {name}: worker {worker} has none of that name");
                    }
                    None
                }
            };
            manifest.secrets = (!values.is_empty()).then(|| SecretsRef {
                id: uuid::Uuid::now_v7().to_string(),
                names: values.keys().cloned().collect(),
            });
            validate_manifest(&manifest)?;
            if let Some(r) = &manifest.secrets {
                let key = secrets_key(worker, &r.id);
                let sealed = self.seal(&key, &serde_json::to_vec(&values)?).await?;
                self.put(&key, sealed).await?;
            }
            let json = serde_json::to_vec_pretty(&manifest)?;
            match self.put_if_match(&key, json.into(), &etag).await? {
                crate::CondPut::Written { .. } => {
                    self.bump_generation().await;
                    // Keep the values just replaced: a deploy that read the
                    // manifest before this change still points at them.
                    let keep: Vec<String> = [old, manifest.secrets.map(|r| r.id)]
                        .into_iter()
                        .flatten()
                        .map(|id| secrets_key(worker, &id))
                        .collect();
                    for k in self.list(&format!("secrets/{worker}/")).await? {
                        if !keep.contains(&k) {
                            self.delete(&k).await?;
                        }
                    }
                    return Ok(values.into_keys().collect());
                }
                crate::CondPut::PreconditionFailed => {
                    if let Some(r) = &manifest.secrets {
                        self.delete(&secrets_key(worker, &r.id)).await?;
                    }
                }
            }
        }
        Err(Conflict(format!("worker {worker} kept changing; try again")).into())
    }
}
