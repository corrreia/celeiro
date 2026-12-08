//! S3 access for cellar. S3 is the source of truth for everything a node
//! needs: worker code, manifests, and (later) binding data and leases.

mod conformance;
mod workers;

pub use conformance::{CheckResult, run_conformance};
pub use workers::{
    D1Binding, DurableObjectBinding, KvNamespaceBinding, QueueBinding, QueueConsumer,
    R2BucketBinding, SysAccess, WorkerManifest, WorkerVersion,
    validate_binding_name, validate_bucket_name, validate_cron, validate_worker_name,
};

use std::sync::Arc;

use anyhow::{Context, Result};
use bytes::Bytes;
use futures::TryStreamExt;
use object_store::aws::{AmazonS3Builder, S3ConditionalPut};
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload, UpdateVersion};

/// Connection settings for the external S3-compatible store.
#[derive(Debug, Clone, clap::Args)]
pub struct S3Args {
    /// S3 endpoint URL, e.g. http://localhost:9000. Omit for AWS.
    #[arg(long = "s3-endpoint", env = "CELLAR_S3_ENDPOINT")]
    pub endpoint: Option<String>,
    #[arg(long = "s3-bucket", env = "CELLAR_S3_BUCKET")]
    pub bucket: String,
    #[arg(
        long = "s3-region",
        env = "CELLAR_S3_REGION",
        default_value = "us-east-1"
    )]
    pub region: String,
    #[arg(long = "s3-access-key-id", env = "CELLAR_S3_ACCESS_KEY_ID")]
    pub access_key_id: String,
    #[arg(
        long = "s3-secret-access-key",
        env = "CELLAR_S3_SECRET_ACCESS_KEY",
        hide_env_values = true
    )]
    pub secret_access_key: String,
    /// Key prefix inside the bucket, so several clusters can share one bucket.
    #[arg(long = "s3-prefix", env = "CELLAR_S3_PREFIX", default_value = "")]
    pub prefix: String,
}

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
    pub fn connect(args: &S3Args) -> Result<Self> {
        let mut b = AmazonS3Builder::new()
            .with_bucket_name(&args.bucket)
            .with_region(&args.region)
            .with_access_key_id(&args.access_key_id)
            .with_secret_access_key(&args.secret_access_key)
            .with_conditional_put(S3ConditionalPut::ETagMatch);
        if let Some(endpoint) = &args.endpoint {
            b = b
                .with_endpoint(endpoint)
                .with_allow_http(endpoint.starts_with("http://"))
                .with_virtual_hosted_style_request(false);
        }
        let inner = b.build().context("building S3 client")?;
        Ok(Self {
            inner: Arc::new(inner),
            prefix: Path::from(args.prefix.trim_matches('/')),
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
