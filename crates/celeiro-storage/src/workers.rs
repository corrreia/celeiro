//! Worker manifests in S3.
//!
//! Layout:
//!   workers/<name>/manifest.json               current version pointer + config
//!   workers/<name>/versions/<version>/<module> uploaded code
//!   workers/<name>/versions/<version>/manifest.json  manifest as deployed (for rollback)
//!   hosts/<host>                               which worker owns a hostname
//!   nodes/<node>.json                          node heartbeat + stats
//!
//! Code is written before the manifest, so a node never sees a manifest
//! pointing at missing code.

use std::collections::BTreeMap;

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
    /// Rate limits (`env.<binding>.limit({ key })`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ratelimits: Vec<RateLimitBinding>,
    /// Workflows this worker defines (a class extending `WorkflowEntrypoint`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflows: Vec<WorkflowBinding>,
    /// Access to celeiro's own API as `env.SYS`. Only granted by whoever holds
    /// the S3 credentials (the CLI); deploys made through SYS keep a worker's
    /// existing grant and can never add one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sys: Option<SysAccess>,
    /// Free-form key/value pairs for whatever runs on top of celeiro (an
    /// owner, a project). Like `sys`, they follow the worker, not a version.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

/// What a deploy may do when the name is taken.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DeployMode {
    /// Replace the live version, or create the worker.
    #[default]
    Upsert,
    /// Only create: fail if the name is live or was ever used, since a
    /// name keeps its Durable Objects and versions after a delete.
    Create,
}

/// A deploy refused because something it needs belongs to another worker,
/// or the name is taken. SYS answers 409 for it.
#[derive(Debug)]
pub struct Conflict(pub String);

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Conflict {}

/// Who holds `hosts/<host>`.
#[derive(Debug, Serialize, Deserialize)]
struct HostClaim {
    worker: String,
    claimed_ms: u64,
}

/// A claim whose worker never went live with the host (a deploy that failed
/// half-way) may be taken over after this long.
const STALE_CLAIM_MS: u64 = 5 * 60 * 1000;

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
    /// Parses `BINDING=namespace:limit/period`, e.g. `LIMITER=api:100/60`.
    pub fn parse(s: &str) -> Result<Self> {
        let (binding, rest) = split_binding(s, "namespace:limit/period")?;
        let bad = || anyhow::anyhow!("expected BINDING=namespace:limit/period, got {s:?}");
        let (namespace, rate) = rest.split_once(':').ok_or_else(bad)?;
        let (limit, period) = rate.split_once('/').ok_or_else(bad)?;
        let b = Self {
            binding: binding.into(),
            namespace: namespace.into(),
            limit: limit.parse().map_err(|_| bad())?,
            period: period.parse().map_err(|_| bad())?,
        };
        b.validate()?;
        Ok(b)
    }

    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        let ok = (1..=64).contains(&self.namespace.len())
            && self
                .namespace
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !ok {
            bail!(
                "invalid rate limit namespace {:?}: use 1-64 chars of letters, digits, '-' and '_'",
                self.namespace
            );
        }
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
}

impl WorkflowBinding {
    /// Parses `BINDING=name:Class`, e.g. `SIGNUP=signup:SignupFlow`.
    pub fn parse(s: &str) -> Result<Self> {
        let (binding, rest) = split_binding(s, "name:Class")?;
        let (name, class) = rest
            .split_once(':')
            .with_context(|| format!("expected BINDING=name:Class, got {s:?}"))?;
        let b = Self {
            binding: binding.into(),
            name: name.into(),
            class: class.into(),
        };
        b.validate()?;
        Ok(b)
    }

    pub fn validate(&self) -> Result<()> {
        validate_binding_name(&self.binding)?;
        validate_workflow_name(&self.name)?;
        validate_binding_name(&self.class)
            .map_err(|_| anyhow::anyhow!("invalid class name {:?}", self.class))
    }
}

/// Cloudflare's rule for Workflow names.
pub fn validate_workflow_name(name: &str) -> Result<()> {
    let ok_first = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut chars = name.chars();
    let ok = name.len() <= 64
        && chars.next().is_some_and(ok_first)
        && chars.all(|c| ok_first(c) || c == '-');
    if !ok {
        bail!(
            "invalid workflow name {name:?}: 1-64 chars, starting with a letter, digit or '_', \
             then letters, digits, '_' and '-'"
        );
    }
    Ok(())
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

/// A hostname as the router matches it: lowercase, no port. DNS names, IPv4
/// addresses and bracketed IPv6 addresses.
pub fn validate_host(host: &str) -> Result<()> {
    let ok = if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        !inner.is_empty()
            && inner.len() <= 45
            && inner.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase() || matches!(b, b':' | b'.'))
    } else {
        !host.is_empty()
            && host.len() <= 253
            && host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
            })
    };
    if !ok {
        bail!("invalid host {host:?}: use a lowercase hostname or IP address, without a port");
    }
    Ok(())
}

/// Labels: up to 32; keys like `owner` or `example.com/team`, values up to
/// 256 printable characters.
pub fn validate_labels(labels: &BTreeMap<String, String>) -> Result<()> {
    if labels.len() > 32 {
        bail!("invalid labels: at most 32");
    }
    for (k, v) in labels {
        let key_ok = (1..=63).contains(&k.len())
            && k.bytes().next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && k.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.' | b'/')
            });
        if !key_ok {
            bail!("invalid label key {k:?}: use 1-63 chars of a-z, 0-9, '-', '_', '.', '/'");
        }
        if v.len() > 256 || v.chars().any(char::is_control) {
            bail!("invalid label value for {k}: at most 256 printable characters");
        }
    }
    Ok(())
}

/// Parses `key=value`; an empty value (`key=`) means "remove the label".
pub fn parse_label(s: &str) -> Result<(String, String)> {
    let (k, v) = s
        .split_once('=')
        .with_context(|| format!("invalid label {s:?}: use key=value"))?;
    Ok((k.to_string(), v.to_string()))
}

fn validate_hosts(m: &WorkerManifest) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for h in &m.hosts {
        validate_host(h)?;
        if !seen.insert(h) {
            bail!("invalid hosts: {h} is listed twice");
        }
    }
    Ok(())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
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

/// Everything a deploy or rollback checks before writing.
fn validate_manifest(m: &WorkerManifest) -> Result<()> {
    validate_worker_name(&m.name)?;
    validate_module_name(&m.main_module)?;
    validate_bindings(m)?;
    validate_hosts(m)?;
    validate_labels(&m.labels)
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
        .chain(m.queues.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.ratelimits.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.workflows.iter().map(|b| (&b.binding, b.validate())));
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
    let mut workflows = std::collections::HashSet::new();
    for w in &m.workflows {
        if !workflows.insert(&w.name) {
            bail!("workflow {} is defined twice", w.name);
        }
        if m.durable_objects.iter().any(|d| d.worker.is_none() && d.class == w.class) {
            bail!("class {} can't be both a Durable Object and a Workflow", w.class);
        }
    }
    // Rate limits and Workflows are reached over JS RPC.
    if (!m.ratelimits.is_empty() || !m.workflows.is_empty())
        && m.compatibility_date.as_str() < "2024-04-03"
        && !m.compatibility_flags.iter().any(|f| f == "rpc")
    {
        bail!("rate limits and workflows need a compatibility date of 2024-04-03 or later, or the flag rpc");
    }
    Ok(())
}

impl Store {
    /// Stores the code and makes it the live version. Hostnames are claimed
    /// first, so a deploy never takes a host another worker serves.
    pub async fn deploy_worker(
        &self,
        manifest: &WorkerManifest,
        code: Bytes,
        mode: DeployMode,
    ) -> Result<()> {
        validate_manifest(manifest)?;
        let name = &manifest.name;
        if mode == DeployMode::Create && !self.list(&format!("workers/{name}/")).await?.is_empty() {
            return Err(Conflict(format!(
                "worker {name} exists or existed: a new worker needs a name never used before"
            ))
            .into());
        }
        if !manifest.workflows.is_empty() {
            self.check_workflow_names(manifest).await?;
        }
        let previous = self.get_worker(name).await?;
        let claimed = self.claim_hosts(name, &manifest.hosts).await?;
        let written = async {
            self.put(&manifest.module_key(), code).await?;
            let json = serde_json::to_vec_pretty(manifest)?;
            self.put(
                &format!("workers/{name}/versions/{}/manifest.json", manifest.version),
                json.clone().into(),
            )
            .await?;
            let key = format!("workers/{name}/manifest.json");
            match mode {
                DeployMode::Upsert => self.put(&key, json.into()).await,
                DeployMode::Create => match self.put_if_absent(&key, json.into()).await? {
                    crate::CondPut::Written { .. } => Ok(()),
                    crate::CondPut::PreconditionFailed => {
                        Err(Conflict(format!("worker {name} was created by another deploy")).into())
                    }
                },
            }
        }
        .await;
        if let Err(e) = written {
            self.release_hosts(name, &claimed).await;
            return Err(e);
        }
        if let Some(prev) = previous {
            let dropped: Vec<String> = prev
                .hosts
                .into_iter()
                .filter(|h| !manifest.hosts.contains(h))
                .collect();
            self.release_hosts(name, &dropped).await;
        }
        Ok(())
    }

    /// Takes `hosts/<host>` for `worker`, atomically. Returns the hosts newly
    /// claimed, to release if the deploy then fails.
    async fn claim_hosts(&self, worker: &str, hosts: &[String]) -> Result<Vec<String>> {
        let mut newly = Vec::new();
        let mut live: Option<Vec<WorkerManifest>> = None;
        let result = async {
            for host in hosts {
                let key = format!("hosts/{host}");
                let claim = serde_json::to_vec(&HostClaim {
                    worker: worker.to_string(),
                    claimed_ms: now_ms(),
                })?;
                // Workers deployed before claims existed hold hosts without
                // one: check them before the first claim of a host.
                if let Some((raw, etag)) = self.get_with_etag(&key).await? {
                    let held: HostClaim = serde_json::from_slice(&raw)
                        .with_context(|| format!("reading {key}"))?;
                    if held.worker == worker {
                        continue;
                    }
                    let owner_serves = self
                        .get_worker(&held.worker)
                        .await?
                        .is_some_and(|m| m.hosts.contains(host));
                    let stale = now_ms().saturating_sub(held.claimed_ms) > STALE_CLAIM_MS;
                    if owner_serves || !stale {
                        bail!(Conflict(format!("host {host} belongs to worker {}", held.worker)));
                    }
                    let etag = etag.context("store returned no etag")?;
                    match self.put_if_match(&key, claim.into(), &etag).await? {
                        crate::CondPut::Written { .. } => newly.push(host.clone()),
                        crate::CondPut::PreconditionFailed => {
                            bail!(Conflict(format!("host {host} was just claimed by another deploy")))
                        }
                    }
                    continue;
                }
                if live.is_none() {
                    live = Some(self.list_workers().await?);
                }
                if let Some(other) = live
                    .iter()
                    .flatten()
                    .find(|m| m.name != worker && m.hosts.contains(host))
                {
                    bail!(Conflict(format!("host {host} belongs to worker {}", other.name)));
                }
                match self.put_if_absent(&key, claim.into()).await? {
                    crate::CondPut::Written { .. } => newly.push(host.clone()),
                    crate::CondPut::PreconditionFailed => {
                        bail!(Conflict(format!("host {host} was just claimed by another deploy")))
                    }
                }
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => Ok(newly),
            Err(e) => {
                self.release_hosts(worker, &newly).await;
                Err(e)
            }
        }
    }

    /// Drops the claims `worker` holds on `hosts`. Best effort: a claim left
    /// behind goes stale and can be taken over.
    async fn release_hosts(&self, worker: &str, hosts: &[String]) {
        for host in hosts {
            let key = format!("hosts/{host}");
            let held = match self.get(&key).await {
                Ok(Some(raw)) => serde_json::from_slice::<HostClaim>(&raw).ok(),
                _ => None,
            };
            if held.is_some_and(|c| c.worker == worker)
                && let Err(e) = self.delete(&key).await
            {
                tracing::warn!(%host, error = %e, "could not release host claim");
            }
        }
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

    /// A Workflow's instances live under its name alone, so another worker
    /// defining the same name would share them.
    async fn check_workflow_names(&self, manifest: &WorkerManifest) -> Result<()> {
        for other in self.list_workers().await? {
            if other.name == manifest.name {
                continue;
            }
            if let Some(w) = other
                .workflows
                .iter()
                .find(|w| manifest.workflows.iter().any(|m| m.name == w.name))
            {
                return Err(Conflict(format!(
                    "workflow {} is defined by worker {}",
                    w.name, other.name
                ))
                .into());
            }
        }
        Ok(())
    }

    pub async fn version_code(&self, name: &str, version: &str) -> Result<Option<Bytes>> {
        let Some(m) = self.version_manifest(name, version).await? else {
            return Ok(None);
        };
        self.get(&m.module_key()).await
    }

    /// Make an existing manifest live again (rollback/forward). Code is already stored.
    pub async fn activate(&self, manifest: &WorkerManifest) -> Result<()> {
        validate_manifest(manifest)?;
        if !manifest.workflows.is_empty() {
            self.check_workflow_names(manifest).await?;
        }
        if self.get(&manifest.module_key()).await?.is_none() {
            bail!(
                "code for {} version {} is missing",
                manifest.name,
                manifest.version
            );
        }
        let name = &manifest.name;
        let previous = self.get_worker(name).await?;
        let claimed = self.claim_hosts(name, &manifest.hosts).await?;
        let json = serde_json::to_vec_pretty(manifest)?;
        if let Err(e) = self.put(&format!("workers/{name}/manifest.json"), json.into()).await {
            self.release_hosts(name, &claimed).await;
            return Err(e);
        }
        if let Some(prev) = previous {
            let dropped: Vec<String> =
                prev.hosts.into_iter().filter(|h| !manifest.hosts.contains(h)).collect();
            self.release_hosts(name, &dropped).await;
        }
        Ok(())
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

    /// Takes the worker off every node and frees its hostnames. Its versions
    /// and Durable Objects stay, so the name is never handed to a new worker
    /// by a create-only deploy.
    pub async fn delete_worker(&self, name: &str) -> Result<()> {
        validate_worker_name(name)?;
        let previous = self.get_worker(name).await?;
        self.delete(&format!("workers/{name}/manifest.json")).await?;
        if let Some(prev) = previous {
            self.release_hosts(name, &prev.hosts).await;
        }
        Ok(())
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
    fn hosts_and_labels() {
        for ok in ["demo.celeiro.example", "192.0.2.10", "a_b.localhost", "[::1]", "[fe80::1]"] {
            assert!(validate_host(ok).is_ok(), "{ok}");
        }
        for bad in ["", "Demo.example", "a.example:8080", "a..b", "a/b", "[::1", "[]", "a b", &"x".repeat(64)] {
            assert!(validate_host(bad).is_err(), "{bad}");
        }
        let labels = |pairs: &[(&str, &str)]| {
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>()
        };
        assert!(validate_labels(&labels(&[("owner", "42"), ("example.com/team", "a b")])).is_ok());
        for bad in [("Owner", "x"), ("-x", "x"), ("", "x"), ("k", "a\nb")] {
            assert!(validate_labels(&labels(&[bad])).is_err(), "{bad:?}");
        }
        assert!(validate_labels(&(0..33).map(|i| (format!("k{i}"), String::new())).collect()).is_err());
        assert_eq!(parse_label("owner=").unwrap(), ("owner".into(), String::new()));
        assert!(parse_label("owner").is_err());
    }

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
