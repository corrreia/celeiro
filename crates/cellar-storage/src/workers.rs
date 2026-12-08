//! Worker manifests in S3.
//!
//! Layout:
//!   workers/<name>/manifest.json               current version pointer + config
//!   workers/<name>/versions/<version>/<module> uploaded code
//!   workers/<name>/versions/<version>/manifest.json  manifest as deployed (for rollback)
//!   nodes/<node>.json                          node heartbeat + stats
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub r2_buckets: Vec<R2BucketBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kv_namespaces: Vec<KvNamespaceBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub durable_objects: Vec<DurableObjectBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub d1_databases: Vec<D1Binding>,
    /// Queues this worker sends to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queues: Vec<QueueBinding>,
    /// Queues whose batches this worker's `queue()` handler receives.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queue_consumers: Vec<QueueConsumer>,
    /// Cron expressions that call this worker's `scheduled()` handler.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crons: Vec<String>,
    /// Access to cellar's own API as `env.SYS`. Only granted by whoever holds
    /// the S3 credentials (the CLI); deploys made through SYS keep a worker's
    /// existing grant and can never add one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sys: Option<SysAccess>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum SysAccess {
    /// List workers, versions, code and node health.
    Read,
    /// Read, plus deploy, roll back and delete workers.
    Admin,
}

impl SysAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            SysAccess::Read => "read",
            SysAccess::Admin => "admin",
        }
    }
}

/// A stored version of a worker.
#[derive(Debug, Clone, Serialize)]
pub struct WorkerVersion {
    pub id: String,
    /// Upload time, from the UUIDv7 version id.
    pub created_ms: Option<u64>,
    pub main_module: Option<String>,
}

/// `env.<binding>` in the worker is the KV namespace `<namespace>`, shared by
/// name across workers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KvNamespaceBinding {
    pub binding: String,
    pub namespace: String,
}

impl KvNamespaceBinding {
    /// Parses `BINDING=namespace`.
    pub fn parse(s: &str) -> Result<Self> {
        let (binding, namespace) = s
            .split_once('=')
            .with_context(|| format!("expected BINDING=namespace, got {s:?}"))?;
        let b = Self {
            binding: binding.to_string(),
            namespace: namespace.to_string(),
        };
        b.validate()?;
        Ok(b)
    }

    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        // Same naming rule as buckets.
        validate_bucket_name(&self.namespace).map_err(|_| {
            anyhow::anyhow!(
                "invalid namespace name {:?}: use 3-63 chars of a-z, 0-9 and '-'",
                self.namespace
            )
        })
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
    /// Parses `BINDING=bucket`.
    pub fn parse(s: &str) -> Result<Self> {
        let (binding, bucket) = s
            .split_once('=')
            .with_context(|| format!("expected BINDING=bucket, got {s:?}"))?;
        let b = Self {
            binding: binding.to_string(),
            bucket: bucket.to_string(),
        };
        b.validate()?;
        Ok(b)
    }

    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_bucket_name(&self.bucket)
    }
}

fn split_binding<'a>(s: &'a str, what: &str) -> Result<(&'a str, &'a str)> {
    s.split_once('=')
        .with_context(|| format!("expected BINDING={what}, got {s:?}"))
}

/// `env.<binding>` is the Durable Object namespace of `class`, exported by
/// `worker` (this worker when unset). Each class gets one namespace,
/// `<worker>-<class>`, shared by every worker bound to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurableObjectBinding {
    pub binding: String,
    pub class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
}

impl DurableObjectBinding {
    /// Parses `BINDING=Class` or `BINDING=Class@worker`.
    pub fn parse(s: &str) -> Result<Self> {
        let (binding, target) = split_binding(s, "Class[@worker]")?;
        let (class, worker) = match target.split_once('@') {
            Some((c, w)) => (c, Some(w.to_string())),
            None => (target, None),
        };
        let b = Self {
            binding: binding.into(),
            class: class.into(),
            worker,
        };
        b.validate()?;
        Ok(b)
    }

    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_binding_name(&self.class)
            .map_err(|_| anyhow::anyhow!("invalid class name {:?}", self.class))?;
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
    pub fn parse(s: &str) -> Result<Self> {
        let (binding, database) = split_binding(s, "database")?;
        let b = Self {
            binding: binding.into(),
            database: database.into(),
        };
        b.validate()?;
        Ok(b)
    }

    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_resource_name("database", &self.database)
    }
}

/// `env.<binding>` sends to the queue `<queue>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueBinding {
    pub binding: String,
    pub queue: String,
}

impl QueueBinding {
    pub fn parse(s: &str) -> Result<Self> {
        let (binding, queue) = split_binding(s, "queue")?;
        let b = Self {
            binding: binding.into(),
            queue: queue.into(),
        };
        b.validate()?;
        Ok(b)
    }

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
    /// Parses `queue[,max_batch_size=N,max_batch_timeout=S,max_retries=N,
    /// retry_delay=S,max_concurrency=N,dead_letter_queue=name]`.
    pub fn parse(s: &str) -> Result<Self> {
        let mut parts = s.split(',');
        let mut c = QueueConsumer {
            queue: parts.next().unwrap_or_default().to_string(),
            ..Default::default()
        };
        for kv in parts {
            let (k, v) = kv
                .split_once('=')
                .with_context(|| format!("expected setting=value, got {kv:?}"))?;
            let n = || {
                v.parse::<u32>()
                    .with_context(|| format!("{k} must be a whole number, got {v:?}"))
            };
            match k {
                "max_batch_size" => c.max_batch_size = Some(n()?),
                "max_batch_timeout" => c.max_batch_timeout = Some(n()?),
                "max_retries" => c.max_retries = Some(n()?),
                "retry_delay" => c.retry_delay = Some(n()?),
                "max_concurrency" => c.max_concurrency = Some(n()?),
                "dead_letter_queue" => c.dead_letter_queue = Some(v.to_string()),
                _ => bail!("unknown queue consumer setting {k:?}"),
            }
        }
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<()> {
        validate_resource_name("queue", &self.queue)?;
        if let Some(d) = &self.dead_letter_queue {
            validate_resource_name("queue", d)?;
        }
        Ok(())
    }
}

/// Cron expressions in Cloudflare's dialect; workerd's cron Worker checks the
/// grammar, this only keeps them to the characters it uses.
pub fn validate_cron(expr: &str) -> Result<()> {
    let ok = !expr.trim().is_empty()
        && expr.len() <= 100
        && expr
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" */,-#?".contains(&b));
    if !ok {
        bail!("invalid cron expression {expr:?}");
    }
    Ok(())
}

fn validate_resource_name(kind: &str, name: &str) -> Result<()> {
    validate_bucket_name(name)
        .map_err(|_| anyhow::anyhow!("invalid {kind} name {name:?}: use 3-63 chars of a-z, 0-9 and '-'"))
}

/// Bindings become JS property names on `env`.
pub fn validate_binding_name(name: &str) -> Result<()> {
    let mut chars = name.chars();
    let ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok {
        bail!("invalid binding name {name:?}: use a JS identifier (letters, digits, _)");
    }
    Ok(())
}

/// R2's bucket naming rule: 3-63 chars of a-z, 0-9, '-', not starting/ending with '-'.
pub fn validate_bucket_name(name: &str) -> Result<()> {
    let ok = (3..=63).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if !ok {
        bail!("invalid bucket name {name:?}: use 3-63 chars of a-z, 0-9 and '-'");
    }
    Ok(())
}

impl WorkerManifest {
    pub fn module_key(&self) -> String {
        format!(
            "workers/{}/versions/{}/{}",
            self.name, self.version, self.main_module
        )
    }
}

/// Worker names end up in S3 keys, file paths and workerd config, so keep them boring.
pub fn validate_worker_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 63
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-');
    if !ok {
        bail!("invalid worker name {name:?}: use 1-63 chars of a-z, 0-9 and '-'");
    }
    Ok(())
}

fn validate_module_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !name.starts_with('.');
    if !ok {
        bail!("invalid module name {name:?}");
    }
    Ok(())
}

fn validate_bindings(m: &WorkerManifest) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    let names = m
        .r2_buckets
        .iter()
        .map(|b| (&b.binding, b.validate()))
        .chain(m.kv_namespaces.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.durable_objects.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.d1_databases.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.queues.iter().map(|b| (&b.binding, b.validate())));
    for (name, valid) in names {
        valid?;
        if !seen.insert(name) {
            bail!("binding {name} is defined twice");
        }
        if name == "SYS" {
            bail!("binding name SYS is reserved");
        }
    }
    let mut consumed = std::collections::HashSet::new();
    for c in &m.queue_consumers {
        c.validate()?;
        if !consumed.insert(&c.queue) {
            bail!("queue {} is consumed twice", c.queue);
        }
    }
    for c in &m.crons {
        validate_cron(c)?;
    }
    Ok(())
}

impl Store {
    pub async fn deploy_worker(&self, manifest: &WorkerManifest, code: Bytes) -> Result<()> {
        validate_worker_name(&manifest.name)?;
        validate_module_name(&manifest.main_module)?;
        validate_bindings(manifest)?;
        self.put(&manifest.module_key(), code).await?;
        let json = serde_json::to_vec_pretty(manifest)?;
        self.put(
            &format!(
                "workers/{}/versions/{}/manifest.json",
                manifest.name, manifest.version
            ),
            json.clone().into(),
        )
        .await?;
        self.put(
            &format!("workers/{}/manifest.json", manifest.name),
            json.into(),
        )
        .await
    }

    pub async fn get_worker(&self, name: &str) -> Result<Option<WorkerManifest>> {
        validate_worker_name(name)?;
        let Some(raw) = self.get(&format!("workers/{name}/manifest.json")).await? else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_slice(&raw)?))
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

    /// The manifest a version was deployed with. Versions uploaded before
    /// per-version manifests existed are rebuilt from the current manifest.
    pub async fn version_manifest(
        &self,
        name: &str,
        version: &str,
    ) -> Result<Option<WorkerManifest>> {
        validate_worker_name(name)?;
        if version.is_empty() || !version.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            bail!("invalid version id {version:?}");
        }
        if let Some(raw) = self
            .get(&format!("workers/{name}/versions/{version}/manifest.json"))
            .await?
        {
            return Ok(Some(serde_json::from_slice(&raw)?));
        }
        let Some(v) = self
            .list_versions(name)
            .await?
            .into_iter()
            .find(|v| v.id == version)
        else {
            return Ok(None);
        };
        let (Some(main_module), Some(current)) = (v.main_module, self.get_worker(name).await?)
        else {
            return Ok(None);
        };
        Ok(Some(WorkerManifest {
            version: v.id,
            main_module,
            ..current
        }))
    }

    pub async fn version_code(&self, name: &str, version: &str) -> Result<Option<Bytes>> {
        let Some(m) = self.version_manifest(name, version).await? else {
            return Ok(None);
        };
        self.get(&m.module_key()).await
    }

    /// Make an existing manifest live again (rollback/forward). Code is already stored.
    pub async fn activate(&self, manifest: &WorkerManifest) -> Result<()> {
        validate_worker_name(&manifest.name)?;
        validate_module_name(&manifest.main_module)?;
        validate_bindings(manifest)?;
        if self.get(&manifest.module_key()).await?.is_none() {
            bail!(
                "code for {} version {} is missing",
                manifest.name,
                manifest.version
            );
        }
        let json = serde_json::to_vec_pretty(manifest)?;
        self.put(
            &format!("workers/{}/manifest.json", manifest.name),
            json.into(),
        )
        .await
    }

    pub async fn list_workers(&self) -> Result<Vec<WorkerManifest>> {
        let mut out = Vec::new();
        for key in self.list("workers/").await? {
            let Some(rest) = key.strip_prefix("workers/") else {
                continue;
            };
            let Some(name) = rest.strip_suffix("/manifest.json") else {
                continue;
            };
            if name.contains('/') {
                continue;
            }
            let Some(raw) = self.get(&key).await? else {
                continue;
            };
            match serde_json::from_slice::<WorkerManifest>(&raw) {
                Ok(m)
                    if m.name == name
                        && validate_worker_name(name).is_ok()
                        && validate_module_name(&m.main_module).is_ok()
                        && validate_bindings(&m).is_ok() =>
                {
                    out.push(m)
                }
                Ok(_) => tracing::warn!(%key, "skipping manifest with mismatched or invalid name"),
                Err(e) => tracing::warn!(%key, error = %e, "skipping unreadable manifest"),
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub async fn worker_code(&self, manifest: &WorkerManifest) -> Result<Bytes> {
        self.get(&manifest.module_key()).await?.with_context(|| {
            format!(
                "code for {} version {} is missing",
                manifest.name, manifest.version
            )
        })
    }

    pub async fn delete_worker(&self, name: &str) -> Result<()> {
        validate_worker_name(name)?;
        self.delete(&format!("workers/{name}/manifest.json")).await
    }
}

/// Milliseconds since the epoch encoded in a UUIDv7.
fn uuid_v7_ms(id: &str) -> Option<u64> {
    let hex: String = id.chars().filter(|c| *c != '-').take(12).collect();
    let u = uuid::Uuid::parse_str(id).ok()?;
    (u.get_version_num() == 7)
        .then(|| u64::from_str_radix(&hex, 16).ok())
        .flatten()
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
        assert!(R2BucketBinding::parse("MY_BUCKET=photos-1").is_ok());
        for bad in [
            "photos",
            "1X=photos",
            "X=ab",
            "X=Photos",
            "X=-ab",
            "X-Y=abc",
        ] {
            assert!(R2BucketBinding::parse(bad).is_err(), "{bad}");
            assert!(KvNamespaceBinding::parse(bad).is_err(), "{bad}");
        }
        assert!(KvNamespaceBinding::parse("CACHE=sessions").is_ok());
        let d = DurableObjectBinding::parse("ROOMS=ChatRoom@chat").unwrap();
        assert_eq!((d.class.as_str(), d.owner("x")), ("ChatRoom", "chat"));
        assert_eq!(DurableObjectBinding::parse("C=Counter").unwrap().owner("me"), "me");
        assert!(DurableObjectBinding::parse("C=1x").is_err());
        assert!(D1Binding::parse("DB=main-db").is_ok());
        assert!(QueueBinding::parse("JOBS=Jobs").is_err());
        let c = QueueConsumer::parse("jobs,max_batch_size=5,dead_letter_queue=jobs-dlq").unwrap();
        assert_eq!((c.max_batch_size, c.dead_letter_queue.as_deref()), (Some(5), Some("jobs-dlq")));
        assert!(QueueConsumer::parse("jobs,nope=1").is_err());
        assert!(validate_cron("*/5 * * * *").is_ok());
        assert!(validate_cron("\"; rm").is_err());
        assert_eq!(
            uuid_v7_ms("01a250ec-7ce0-7182-b2f2-6acac8a393fd"),
            Some(0x01a250ec7ce0)
        );
        assert_eq!(uuid_v7_ms("not-a-uuid"), None);
    }
}
