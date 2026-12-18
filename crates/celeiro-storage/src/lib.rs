//! Bucket access for celeiro (S3, Cloud Storage or Azure Blob): worker code, manifests, host
//! claims and node heartbeats. The bindings' data and the cluster's leases are workerd's,
//! under `workerd/` in the same bucket; celeiro never writes there.

mod aws;
mod bucket;
mod conformance;
mod cloud;
pub mod kms;
mod resources;
mod settings;
mod updates;
pub mod workerd;
mod workers;
pub mod wrangler;

pub use bucket::{Bucket, BucketArgs};
pub use resources::{HyperdriveConfig, HyperdriveOrigin, MtlsCertificate};
pub use settings::{BrowserSettings, ClusterSettings, DEFAULT_BROWSER_WORKER, OtlpSettings, SETTINGS_KEY};
pub use updates::{CELEIRO_TARGET_KEY, SystemMode, system_key, CeleiroMode, CeleiroSettings, CeleiroVersion, UpdateFailure, UpdateSettings, UpdateTarget, WORKERD_TARGET_KEY, WorkerdMode, WorkerdSettings, WorkerdVersion};
pub use conformance::{CheckResult, run_conformance};
pub use workers::{
    API_ROLE, SYSTEM_LABEL, admins_only,
    AnalyticsEngineBinding, Assets, Conflict, ContainerConfig, D1Binding, HyperdriveBinding, MtlsBinding, DeployMode, DurableObjectBinding, DurableObjectClass, KvNamespaceBinding,
    MAX_ASSET_BYTES, MAX_ASSET_FILES, MAX_MODULES, Module, ModuleKind, QueueBinding, ServiceBinding, Upload,
    WorkerLoaderBinding, validate_file_path, version_timestamp,
    QueueConsumer, R2BucketBinding, RateLimitBinding, SecretsRef, SysAccess, WorkerManifest, WorkerVersion,
    WorkflowBinding, durable_object_classes, parse_label, queue_names, validate_compatibility_date, validate_worker_name, workflow_owners,
};

use std::sync::Arc;

use anyhow::{Context, Result};
use bytes::Bytes;
use futures::TryStreamExt;
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, UpdateVersion};

/// Outcome of a conditional write.
#[derive(Debug, PartialEq, Eq)]
pub enum CondPut {
    Written { version: Option<String> },
    PreconditionFailed,
}

#[derive(Clone)]
pub struct Store {
    inner: Arc<dyn ObjectStore>,
    prefix: Path,
    /// Versions are Cloud Storage generations, not ETags.
    generations: bool,
    /// Seals and opens secrets; None until `with_kms`.
    keyring: Option<Arc<kms::Keyring>>,
}

impl Store {
    pub fn connect(bucket: &Bucket) -> Result<Self> {
        Ok(Self {
            inner: bucket.object_store()?,
            prefix: Path::from(bucket.prefix()),
            generations: bucket.is_gcs(),
            keyring: None,
        })
    }

    fn key(&self, key: &str) -> Path {
        let key = key.trim_matches('/');
        if self.prefix.as_ref().is_empty() {
            Path::from(key)
        } else {
            Path::from(format!("{}/{key}", self.prefix))
        }
    }

    pub async fn put(&self, key: &str, data: Bytes) -> Result<()> {
        self.inner
            .put(&self.key(key), PutPayload::from(data))
            .await
            .with_context(|| format!("put {key}"))?;
        Ok(())
    }

    pub async fn get(&self, key: &str) -> Result<Option<Bytes>> {
        match self.inner.get(&self.key(key)).await {
            Ok(r) => Ok(Some(
                r.bytes().await.with_context(|| format!("read {key}"))?,
            )),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e).with_context(|| format!("get {key}")),
        }
    }

    /// The object's version, which `put_if_match` takes: its generation on
    /// Cloud Storage, which ignores `If-Match` on writes, else its ETag.
    fn version(&self, e_tag: Option<String>, version: Option<String>) -> Option<String> {
        if self.generations { version } else { e_tag }
    }

    /// Returns the object and its version.
    pub async fn get_with_version(&self, key: &str) -> Result<Option<(Bytes, Option<String>)>> {
        match self.inner.get(&self.key(key)).await {
            Ok(r) => {
                let version = self.version(r.meta.e_tag.clone(), r.meta.version.clone());
                Ok(Some((r.bytes().await?, version)))
            }
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(e).with_context(|| format!("get {key}")),
        }
    }

    pub async fn delete(&self, key: &str) -> Result<()> {
        match self.inner.delete(&self.key(key)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(e) => Err(e).with_context(|| format!("delete {key}")),
        }
    }

    /// Keys under `prefix`, relative to the store prefix.
    pub async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        Ok(self.list_sizes(prefix).await?.into_iter().map(|(k, _)| k).collect())
    }

    /// Keys under `prefix` with their sizes in bytes, relative to the store prefix.
    pub async fn list_sizes(&self, prefix: &str) -> Result<Vec<(String, u64)>> {
        let base = self.key(prefix);
        let strip = self.prefix.as_ref().len();
        let metas: Vec<_> = self
            .inner
            .list(Some(&base))
            .try_collect()
            .await
            .with_context(|| format!("list {prefix}"))?;
        Ok(metas
            .into_iter()
            .map(|m| {
                // object_store percent-encodes what it can't store as is (`[`,
                // `%`, ...) when [`Self::key`] builds a path: decode, so that
                // a listed key reads back with `get`.
                let key = m.location.as_ref()[strip..].trim_start_matches('/');
                let key = percent_encoding::percent_decode_str(key).decode_utf8_lossy().into_owned();
                (key, m.size)
            })
            .collect())
    }

    /// The JSON object at `key`, if there is one.
    pub async fn get_json<T: serde::de::DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        match self.get(key).await? {
            Some(raw) => Ok(Some(serde_json::from_slice(&raw).with_context(|| format!("reading {key}"))?)),
            None => Ok(None),
        }
    }

    /// Create only if absent (`If-None-Match: *`, or generation 0 on Cloud Storage).
    pub async fn put_if_absent(&self, key: &str, data: Bytes) -> Result<CondPut> {
        self.put_mode(key, data, PutMode::Create).await
    }

    /// Replace only if the object is still at `version` (from `get_with_version`).
    pub async fn put_if_match(&self, key: &str, data: Bytes, version: &str) -> Result<CondPut> {
        let v = Some(version.to_string());
        let mode = PutMode::Update(if self.generations {
            UpdateVersion { e_tag: None, version: v }
        } else {
            UpdateVersion { e_tag: v, version: None }
        });
        self.put_mode(key, data, mode).await
    }

    async fn put_mode(&self, key: &str, data: Bytes, mode: PutMode) -> Result<CondPut> {
        let opts = PutOptions {
            mode,
            ..Default::default()
        };
        match self
            .inner
            .put_opts(&self.key(key), PutPayload::from(data), opts)
            .await
        {
            Ok(r) => Ok(CondPut::Written {
                version: self.version(r.e_tag, r.version),
            }),
            Err(
                object_store::Error::AlreadyExists { .. }
                | object_store::Error::Precondition { .. },
            ) => Ok(CondPut::PreconditionFailed),
            Err(e) => Err(e).with_context(|| format!("conditional put {key}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn listed_keys_read_back() {
        let store = Store {
            inner: Arc::new(object_store::memory::InMemory::new()),
            prefix: Path::from("p"),
            generations: false,
            keyring: None,
        };
        for key in ["a/[trpc]/route.js", "a/100%.txt", "a/plain.js"] {
            store.put(key, Bytes::from_static(b"x")).await.unwrap();
        }
        let mut keys = store.list("a").await.unwrap();
        keys.sort();
        assert_eq!(keys, ["a/100%.txt", "a/[trpc]/route.js", "a/plain.js"]);
        for k in &keys {
            assert!(store.get(k).await.unwrap().is_some(), "{k}");
        }
    }
}
