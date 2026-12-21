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
#[cfg(test)]
mod testing;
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
use futures::{StreamExt, TryStreamExt};
use object_store::path::Path;
use object_store::{GetOptions, ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, UpdateVersion};

/// Outcome of a conditional write.
#[derive(Debug, PartialEq, Eq)]
pub enum CondPut {
    Written { version: Option<String> },
    PreconditionFailed,
}

/// Every write that changes what nodes serve (a deploy, a rollback, a
/// delete, a secret, a var, a Hyperdrive config, an mTLS certificate, the
/// cluster's settings) gives this object a new value once it is done, so a
/// node learns of it from one conditional GET instead of listing the workers.
pub const GENERATION_KEY: &str = "cluster/generation";

/// `cluster/generation` as a node read it: its ETag, or none while nothing
/// has written it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterGeneration(Option<String>);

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

    /// Gives `cluster/generation` a new value, so every node lists the
    /// workers again. Writers call it after a write that changes what nodes
    /// serve. Best effort: a node lists again within a minute regardless.
    pub async fn bump_generation(&self) {
        if let Err(e) = self.put(GENERATION_KEY, uuid::Uuid::now_v7().to_string().into()).await {
            tracing::warn!(error = %format!("{e:#}"), "could not move cluster/generation on; nodes see the change within a minute");
        }
    }

    /// `cluster/generation`, unless it is still `seen`: one conditional GET
    /// (`If-None-Match`). With `seen` None it is read whatever it is.
    pub async fn generation_since(&self, seen: Option<&ClusterGeneration>) -> Result<Option<ClusterGeneration>> {
        let opts = GetOptions { if_none_match: seen.and_then(|g| g.0.clone()), ..Default::default() };
        let now = match self.inner.get_opts(&self.key(GENERATION_KEY), opts).await {
            Ok(r) => {
                let e_tag = r.meta.e_tag.clone();
                // Read to the end, so the connection is kept for the next tick.
                r.bytes().await.with_context(|| format!("read {GENERATION_KEY}"))?;
                ClusterGeneration(e_tag)
            }
            Err(object_store::Error::NotModified { .. }) => return Ok(None),
            Err(object_store::Error::NotFound { .. }) => ClusterGeneration(None),
            Err(e) => return Err(e).with_context(|| format!("get {GENERATION_KEY}")),
        };
        // A store that ignores If-None-Match answers with the same ETag.
        Ok((seen != Some(&now)).then_some(now))
    }

    pub async fn delete(&self, key: &str) -> Result<()> {
        match self.inner.delete(&self.key(key)).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(e) => Err(e).with_context(|| format!("delete {key}")),
        }
    }

    /// Deletes every key under `prefix`: a thousand to a request on S3,
    /// 256 on Azure, one each elsewhere.
    pub(crate) async fn delete_all(&self, prefix: &str) -> Result<()> {
        let keys = self.inner.list(Some(&self.key(prefix))).map_ok(|m| m.location).boxed();
        let mut deleted = self.inner.delete_stream(keys);
        while let Some(r) = deleted.next().await {
            match r {
                Ok(_) | Err(object_store::Error::NotFound { .. }) => {}
                Err(e) => return Err(e).with_context(|| format!("delete {prefix}")),
            }
        }
        Ok(())
    }

    /// The names one level under `prefix` that hold keys: one request per
    /// thousand names, however much lies below them.
    pub(crate) async fn list_dirs(&self, prefix: &str) -> Result<Vec<String>> {
        let listed = self
            .inner
            .list_with_delimiter(Some(&self.key(prefix)))
            .await
            .with_context(|| format!("list {prefix}"))?;
        Ok(listed
            .common_prefixes
            .iter()
            .filter_map(|p| p.filename())
            .map(|n| percent_encoding::percent_decode_str(n).decode_utf8_lossy().into_owned())
            .collect())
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
    use std::collections::BTreeMap;

    use super::*;

    #[tokio::test]
    async fn listed_keys_read_back() {
        let (store, _) = testing::store();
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

    #[tokio::test]
    async fn an_unchanged_generation_costs_one_request() {
        let (store, calls) = testing::store();
        let never_written = store.generation_since(None).await.unwrap().expect("read whatever it is");
        calls.take();
        assert_eq!(store.generation_since(Some(&never_written)).await.unwrap(), None);
        assert_eq!(calls.take(), BTreeMap::from([("get", 1)]));

        store.bump_generation().await;
        let first = store.generation_since(Some(&never_written)).await.unwrap().expect("written");
        store.bump_generation().await;
        let second = store.generation_since(Some(&first)).await.unwrap().expect("moved on");
        assert_ne!(first, second);
        calls.take();
        assert_eq!(store.generation_since(Some(&second)).await.unwrap(), None);
        assert_eq!(calls.take(), BTreeMap::from([("get", 1)]));
    }

    /// Whether the generation moved on since `seen`, which then follows it.
    async fn moved(store: &Store, seen: &mut ClusterGeneration) -> bool {
        match store.generation_since(Some(seen)).await.unwrap() {
            Some(now) => {
                *seen = now;
                true
            }
            None => false,
        }
    }

    #[tokio::test]
    async fn every_write_that_changes_what_nodes_serve_moves_the_generation() {
        let (store, _) = testing::store();
        let mut seen = store.generation_since(None).await.unwrap().unwrap();
        let first = WorkerManifest {
            name: "demo".into(),
            version: uuid::Uuid::now_v7().to_string(),
            main_module: "worker.js".into(),
            compatibility_date: "2026-12-01".into(),
            ..Default::default()
        };
        let code = || Bytes::from_static(b"export default {}");

        store.deploy_worker(&first, code(), DeployMode::Upsert).await.unwrap();
        assert!(moved(&store, &mut seen).await, "deploy");
        store.list_workers().await.unwrap();
        store.get_worker("demo").await.unwrap();
        assert!(!moved(&store, &mut seen).await, "reads");

        store.set_var("demo", "LIMIT", Some(serde_json::json!(5))).await.unwrap();
        assert!(moved(&store, &mut seen).await, "var");
        store.set_secret("demo", "API_KEY", Some("s3cret")).await.unwrap();
        assert!(moved(&store, &mut seen).await, "secret");
        store.activate(&first).await.unwrap();
        assert!(moved(&store, &mut seen).await, "rollback");

        let (origin, password) = HyperdriveOrigin::parse("postgres://app:pw@db.internal:5432/shop").unwrap();
        store.put_hyperdrive("shop", origin, Some(&password)).await.unwrap();
        assert!(moved(&store, &mut seen).await, "hyperdrive put");
        store.delete_hyperdrive("shop").await.unwrap();
        assert!(moved(&store, &mut seen).await, "hyperdrive delete");

        let pem = |label: &str| format!("-----BEGIN {label}-----\nAAAA\n-----END {label}-----\n");
        store.put_mtls("partner", &pem("CERTIFICATE"), &pem("PRIVATE KEY")).await.unwrap();
        assert!(moved(&store, &mut seen).await, "mtls put");
        store.delete_mtls("partner").await.unwrap();
        assert!(moved(&store, &mut seen).await, "mtls delete");

        let settings = ClusterSettings { browser: Some(BrowserSettings { worker: "browsers".into() }), ..Default::default() };
        store.put_cluster_settings(settings, None).await.unwrap();
        assert!(moved(&store, &mut seen).await, "settings");

        store.delete_worker("demo").await.unwrap();
        assert!(moved(&store, &mut seen).await, "delete");
    }
}
