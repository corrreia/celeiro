//! Bucket access for celeiro (S3 or Azure Blob): worker code, manifests, host
//! claims and node heartbeats. The bindings' data and the cluster's leases are workerd's,
//! under `workerd/` in the same bucket; celeiro never writes there.

mod bucket;
mod conformance;
pub mod workerd;
mod workers;
pub mod wrangler;

pub use bucket::{Bucket, BucketArgs};
pub use conformance::{CheckResult, run_conformance};
pub use workers::{
    Conflict, D1Binding, DeployMode, DurableObjectBinding, KvNamespaceBinding, QueueBinding,
    QueueConsumer, R2BucketBinding, RateLimitBinding, SecretsRef, SysAccess, WorkerManifest, WorkerVersion,
    WorkflowBinding, parse_label, validate_binding_name, validate_bucket_name, validate_compatibility_date, validate_cron,
    validate_host, validate_labels, validate_worker_name, validate_workflow_name,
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
    Written { etag: Option<String> },
    PreconditionFailed,
}

#[derive(Clone)]
pub struct Store {
    inner: Arc<dyn ObjectStore>,
    prefix: Path,
}

impl Store {
    pub fn connect(bucket: &Bucket) -> Result<Self> {
        Ok(Self {
            inner: bucket.object_store()?,
            prefix: Path::from(bucket.prefix()),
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

    /// Returns the object and its etag.
    pub async fn get_with_etag(&self, key: &str) -> Result<Option<(Bytes, Option<String>)>> {
        match self.inner.get(&self.key(key)).await {
            Ok(r) => {
                let etag = r.meta.e_tag.clone();
                Ok(Some((r.bytes().await?, etag)))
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
                m.location.as_ref()[strip..]
                    .trim_start_matches('/')
                    .to_string()
            })
            .collect())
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
                let key = m.location.as_ref()[strip..].trim_start_matches('/').to_string();
                (key, m.size)
            })
            .collect())
    }

    /// Create only if absent (`If-None-Match: *`).
    pub async fn put_if_absent(&self, key: &str, data: Bytes) -> Result<CondPut> {
        self.put_mode(key, data, PutMode::Create).await
    }

    /// Replace only if the current etag matches (`If-Match`).
    pub async fn put_if_match(&self, key: &str, data: Bytes, etag: &str) -> Result<CondPut> {
        let mode = PutMode::Update(UpdateVersion {
            e_tag: Some(etag.to_string()),
            version: None,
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
            Ok(r) => Ok(CondPut::Written { etag: r.e_tag }),
            Err(
                object_store::Error::AlreadyExists { .. }
                | object_store::Error::Precondition { .. },
            ) => Ok(CondPut::PreconditionFailed),
            Err(e) => Err(e).with_context(|| format!("conditional put {key}")),
        }
    }
}
