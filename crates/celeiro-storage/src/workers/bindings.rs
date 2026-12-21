//! The bindings a manifest can hold, each checking its own fields.

use super::*;

/// `env.<binding>` in the worker is the KV namespace `<namespace>`, shared by
/// name across workers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KvNamespaceBinding {
    pub binding: String,
    pub namespace: String,
}

impl KvNamespaceBinding {
    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_store_name("KV namespace", &self.namespace)
    }
}

/// `env.<binding>` in the worker is the R2 bucket `<bucket>`. Buckets are
/// shared by name across workers, like buckets in one Cloudflare account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct R2BucketBinding {
    pub binding: String,
    pub bucket: String,
}

impl R2BucketBinding {
    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_bucket_name(&self.bucket)
    }
}

/// `env.<binding>` is the Durable Object namespace of `class`, exported by
/// `worker` (this worker when unset). Each class gets one namespace, shared
/// by every worker bound to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableObjectBinding {
    pub binding: String,
    pub class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
}

impl DurableObjectBinding {
    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_class_name(&self.class)?;
        if let Some(w) = &self.worker {
            validate_worker_name(w)?;
        }
        Ok(())
    }

    /// The worker exporting the class, given the worker holding the binding.
    pub fn owner<'a>(&'a self, holder: &'a str) -> &'a str {
        self.worker.as_deref().unwrap_or(holder)
    }
}

/// `env.<binding>` is the D1 database `<database>`, shared by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct D1Binding {
    pub binding: String,
    pub database: String,
}

impl D1Binding {
    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_store_name("D1 database", &self.database)
    }
}

/// `env.<binding>` is a rate limit: `limit` calls per `period` seconds (10
/// or 60) for each key. Bindings sharing a `namespace` share counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateLimitBinding {
    pub binding: String,
    pub namespace: String,
    pub limit: u32,
    pub period: u32,
}

impl RateLimitBinding {
    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_store_name("rate limit namespace", &self.namespace)?;
        if self.limit == 0 {
            bail!("rate limit {}: limit must be at least 1", self.binding);
        }
        if ![10, 60].contains(&self.period) {
            bail!("rate limit {}: period must be 10 or 60 seconds", self.binding);
        }
        Ok(())
    }
}

/// `env.<binding>` creates and manages instances of the Workflow `<name>`,
/// whose steps are this worker's class `<class>`. Workflow names are unique
/// in the cluster, as in a Cloudflare account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowBinding {
    pub binding: String,
    pub name: String,
    pub class: String,
    /// `limits.steps`: the most steps an instance may run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<u32>,
    /// `default_retention`, as `{ "success": …, "error": … }`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<serde_json::Value>,
}

impl WorkflowBinding {
    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_workflow_name(&self.name)?;
        validate_class_name(&self.class)
    }
}

/// `env.<binding>` is a service binding to `service`, a worker's name, at
/// its `entrypoint` (the default export when unset), with `props` as
/// `ctx.props` there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceBinding {
    pub binding: String,
    pub service: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub props: Option<serde_json::Value>,
}

impl ServiceBinding {
    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_worker_name(&self.service)?;
        if let Some(e) = &self.entrypoint {
            validate_binding_name(e).map_err(|_| anyhow::anyhow!("invalid entrypoint {e:?}"))?;
        }
        if self.props.as_ref().is_some_and(|p| !p.is_object()) {
            bail!("service binding {}: props must be an object", self.binding);
        }
        Ok(())
    }
}

/// `env.<binding>` is a Worker Loader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerLoaderBinding {
    pub binding: String,
}

/// A Durable Object class this worker exports, and the storage key its
/// objects are kept under (`<worker>-<key>`): its name, or the name it had
/// before a rename, or `<name>~<n>` when an earlier class used the name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableObjectClass {
    pub class: String,
    pub key: String,
}

impl DurableObjectClass {
    pub fn validate(&self) -> Result<()> {
        validate_class_name(&self.class)?;
        let (base, n) = self.key.split_once('~').unwrap_or((&self.key, "1"));
        if validate_class_name(base).is_err() || n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            bail!("invalid storage key {:?} for class {}", self.key, self.class);
        }
        Ok(())
    }
}

/// `env.<binding>` sends to the queue `<queue>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueBinding {
    pub binding: String,
    pub queue: String,
}

impl QueueBinding {
    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_resource_name("queue", &self.queue)
    }
}

/// This worker consumes `<queue>`; unset settings take Cloudflare's defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueConsumer {
    pub queue: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_batch_size: Option<u32>,
    /// Seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_batch_timeout: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    /// Seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_delay: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dead_letter_queue: Option<String>,
}

impl QueueConsumer {
    pub fn validate(&self) -> Result<()> {
        validate_resource_name("queue", &self.queue)?;
        if let Some(d) = &self.dead_letter_queue {
            validate_resource_name("queue", d)?;
        }
        Ok(())
    }
}

/// `env.<binding>` connects to the Postgres or MySQL database of the
/// Hyperdrive config `id` (`celeirod hyperdrive create`), through workerd's
/// Hyperdrive binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HyperdriveBinding {
    pub binding: String,
    pub id: String,
}

impl HyperdriveBinding {
    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_store_name("Hyperdrive config", &self.id)
    }
}

/// `env.<binding>.fetch()` presents the client certificate `certificate`
/// (`celeirod mtls-certificate upload`) to the servers it calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MtlsBinding {
    pub binding: String,
    pub certificate: String,
}

impl MtlsBinding {
    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_store_name("mTLS certificate", &self.certificate)
    }
}

/// `env.<binding>.writeDataPoint()` writes to the Analytics Engine dataset
/// `dataset`, shared by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalyticsEngineBinding {
    pub binding: String,
    pub dataset: String,
}

impl AnalyticsEngineBinding {
    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_store_name("Analytics Engine dataset", &self.dataset)
    }
}

/// A container attached to each object of Durable Object class `class`
/// (`ctx.container`), started from `image` by Docker on the node that leads
/// the object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerConfig {
    pub class: String,
    /// An image reference Docker can pull, e.g. `ghcr.io/acme/app:1.2`.
    pub image: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_instances: Option<u32>,
}

impl ContainerConfig {
    pub fn validate(&self) -> Result<()> {
        validate_class_name(&self.class)?;
        validate_image(&self.image)
    }
}

/// An image reference as Docker takes it: `[registry/]name[:tag][@digest]`.
pub fn validate_image(image: &str) -> Result<()> {
    let ok = !image.is_empty()
        && image.len() <= 255
        && !image.starts_with(['-', '.', '/', ':', '@'])
        && image
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-/:@".contains(&b) || b.is_ascii_uppercase());
    if !ok {
        bail!("invalid container image {image:?}: an image reference such as registry.example.com/app:1.0");
    }
    Ok(())
}
