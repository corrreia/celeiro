//! Worker manifests in S3.
//!
//! Layout:
//!   workers/<name>/manifest.json               current version pointer + config
//!   workers/<name>/versions/<version>/<module> uploaded code (main module)
//!   workers/<name>/versions/<version>/modules/<module>  its other modules
//!   workers/<name>/versions/<version>/assets/<path>     its static assets
//!   workers/<name>/versions/<version>/manifest.json  manifest as deployed (for rollback)
//!   hosts/<host>                               which worker owns a hostname
//!   secrets/<name>/<id>.json                   a worker's secret values
//!   nodes/<node>.json                          node heartbeat + stats
//!
//! Code is written before the manifest, so a node never sees a manifest
//! pointing at missing code.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::Store;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Service bindings: `env.<binding>` calls another worker (or this one).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<ServiceBinding>,
    /// Worker Loader bindings: `env.<binding>.get(id, ...)` runs code given
    /// at runtime.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worker_loaders: Vec<WorkerLoaderBinding>,
    /// `env.<binding>` holds this version's id, tag and timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_metadata: Option<String>,
    /// Durable Object classes this worker exports, from its `exports` or
    /// `migrations`, with their storage keys. Classes only named by a
    /// binding are keyed by their name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub classes: Vec<DurableObjectClass>,
    /// Modules besides `main_module`, stored under `modules/`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<Module>,
    /// Static assets, stored under `assets/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assets: Option<Assets>,
    /// Plain-text (strings) and JSON (anything else) bindings: wrangler's
    /// `vars`. Part of a version, as on Cloudflare.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, serde_json::Value>,
    /// Access to celeiro's own API as `env.SYS`. Only granted by whoever holds
    /// the S3 credentials (the CLI); deploys made through SYS keep a worker's
    /// existing grant and can never add one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sys: Option<SysAccess>,
    /// Free-form key/value pairs for whatever runs on top of celeiro (an
    /// owner, a project). Like `sys`, they follow the worker, not a version.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    /// Secret text bindings (`wrangler secret put`). Like labels, they follow
    /// the worker, not a version: deploys and rollbacks keep them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets: Option<SecretsRef>,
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

/// How workerd reads a module: wrangler's module rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModuleKind {
    EsModule,
    CommonJs,
    Text,
    Data,
    Wasm,
}

impl ModuleKind {
    /// wrangler's default rule for a file name.
    pub fn of(name: &str) -> Option<Self> {
        Some(match name.rsplit_once('.')?.1 {
            "js" | "mjs" => Self::EsModule,
            "cjs" => Self::CommonJs,
            "wasm" => Self::Wasm,
            "txt" | "html" | "sql" => Self::Text,
            "bin" => Self::Data,
            _ => return None,
        })
    }
}

/// A module besides the main one, by its name as the main module imports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Module {
    pub name: String,
    pub kind: ModuleKind,
}

/// A worker's static assets, served as Cloudflare does: `config` is
/// workerd's assets config (`html_handling`, `not_found_handling`,
/// `run_worker_first`, and the text of `_headers`, `_redirects` and
/// `.assetsignore`); `binding` the `env` name of the assets, if any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assets {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<String>,
    pub config: serde_json::Value,
    /// How many files were uploaded.
    pub files: usize,
}

/// The most modules and asset files a version may have, and the largest
/// asset, as on Cloudflare.
pub const MAX_MODULES: usize = 256;
pub const MAX_ASSET_FILES: usize = 20_000;
pub const MAX_ASSET_BYTES: usize = 25 * 1024 * 1024;

/// A module name or asset path: `/`-separated segments of letters, digits,
/// `-`, `_`, `.`, `~`, `@`, `+` and spaces, none of them `.` or `..`.
pub fn validate_file_path(what: &str, p: &str) -> Result<()> {
    let ok = !p.is_empty()
        && p.len() <= 512
        && p.split('/').all(|s| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~@+ ()[],=!$&'".contains(&b))
        });
    if !ok {
        bail!("invalid {what} {p:?}");
    }
    Ok(())
}

/// What a deploy uploads besides the manifest.
#[derive(Debug, Default)]
pub struct Upload {
    /// The main module.
    pub code: Bytes,
    /// The other modules, named as in the manifest.
    pub modules: Vec<(String, Bytes)>,
    /// Asset files, by path in the assets directory.
    pub assets: Vec<(String, Bytes)>,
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

/// The worker's secrets: their names, and the id of the object in the bucket
/// holding their values (`secrets/<worker>/<id>.json`). Values never appear
/// in a manifest, so nothing that reads manifests (SYS read grants, `celeiro
/// list`, the dashboard) sees them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretsRef {
    pub id: String,
    pub names: Vec<String>,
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

/// The name of a KV namespace, D1 database or rate limit namespace. workerd
/// hashes it into a Durable Object id, so it is never a path: 1-64 chars of
/// letters, digits, '-' and '_' (wrangler's binding-name fallback included).
fn validate_store_name(kind: &str, name: &str) -> Result<()> {
    let ok = (1..=64).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if !ok {
        bail!("invalid {kind} {name:?}: use 1-64 chars of letters, digits, '-' and '_'");
    }
    Ok(())
}

fn validate_class_name(name: &str) -> Result<()> {
    validate_binding_name(name).map_err(|_| anyhow::anyhow!("invalid class name {name:?}"))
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

    /// Where a module besides the main one is stored.
    pub fn extra_module_key(&self, module: &str) -> String {
        format!("workers/{}/versions/{}/modules/{module}", self.name, self.version)
    }

    /// The prefix under which this version's asset files are stored.
    pub fn assets_prefix(&self) -> String {
        format!("workers/{}/versions/{}/assets/", self.name, self.version)
    }

    /// The classes this worker exports, with their storage keys, given the
    /// classes other workers' bindings (and its own) ask of it.
    pub fn exported_classes<'a>(&'a self, bound: impl IntoIterator<Item = &'a str>) -> Vec<(&'a str, &'a str)> {
        let mut out: Vec<(&str, &str)> = self.classes.iter().map(|c| (c.class.as_str(), c.key.as_str())).collect();
        for c in bound {
            if !out.iter().any(|(d, _)| *d == c) {
                out.push((c, c));
            }
        }
        out.sort();
        out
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

/// `YYYY-MM-DD`. There is no default: a Worker's behaviour depends on it.
pub fn validate_compatibility_date(d: &str) -> Result<()> {
    let b = d.as_bytes();
    let ok = b.len() == 10
        && b.iter()
            .enumerate()
            .all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() });
    if !ok {
        bail!("invalid or missing compatibility date {d:?}: set compatibility_date (YYYY-MM-DD)");
    }
    Ok(())
}

/// Everything a deploy or rollback checks before writing.
fn validate_manifest(m: &WorkerManifest) -> Result<()> {
    validate_worker_name(&m.name)?;
    validate_compatibility_date(&m.compatibility_date)?;
    validate_module_name(&m.main_module)?;
    validate_files(m)?;
    validate_bindings(m)?;
    validate_hosts(m)?;
    validate_labels(&m.labels)
}

fn validate_files(m: &WorkerManifest) -> Result<()> {
    if m.modules.len() > MAX_MODULES {
        bail!("invalid modules: at most {MAX_MODULES}");
    }
    let mut seen = std::collections::HashSet::from([m.main_module.as_str()]);
    for module in &m.modules {
        validate_file_path("module name", &module.name)?;
        if !seen.insert(&module.name) {
            bail!("module {} is defined twice", module.name);
        }
    }
    if let Some(a) = &m.assets {
        if !a.config.is_object() {
            bail!("invalid assets config: not an object");
        }
        if a.files > MAX_ASSET_FILES {
            bail!("invalid assets: at most {MAX_ASSET_FILES} files");
        }
    }
    Ok(())
}

/// The most a worker's vars may hold, JSON-encoded, as on Cloudflare
/// (64 vars of up to 5 KiB each).
const MAX_VARS: usize = 64;
const MAX_VAR_BYTES: usize = 5 * 1024;

fn validate_bindings(m: &WorkerManifest) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    if m.vars.len() > MAX_VARS {
        bail!("invalid vars: at most {MAX_VARS}");
    }
    for (k, v) in &m.vars {
        let len = match v {
            serde_json::Value::String(s) => s.len(),
            other => other.to_string().len(),
        };
        if len > MAX_VAR_BYTES {
            bail!("invalid var {k}: at most {MAX_VAR_BYTES} bytes");
        }
    }
    let secrets = m.secrets.iter().flat_map(|s| s.names.iter());
    let names = m
        .vars
        .keys()
        .map(|k| (k, validate_binding_name(k)))
        .chain(secrets.map(|k| (k, validate_binding_name(k))))
        .chain(m.r2_buckets.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.kv_namespaces.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.durable_objects.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.d1_databases.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.queues.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.ratelimits.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.workflows.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.services.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.worker_loaders.iter().map(|b| (&b.binding, validate_binding_name(&b.binding))))
        .chain(m.version_metadata.iter().map(|b| (b, validate_binding_name(b))))
        .chain(m.assets.iter().flat_map(|a| &a.binding).map(|b| (b, validate_binding_name(b))));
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
    let mut classes = std::collections::HashSet::new();
    let mut keys = std::collections::HashSet::new();
    for c in &m.classes {
        c.validate()?;
        if !classes.insert(&c.class) || !keys.insert(&c.key) {
            bail!("class {} is declared twice, or shares its storage key", c.class);
        }
    }
    let mut workflows = std::collections::HashSet::new();
    for w in &m.workflows {
        if !workflows.insert(&w.name) {
            bail!("workflow {} is defined twice", w.name);
        }
        if m.durable_objects.iter().any(|d| d.worker.is_none() && d.class == w.class)
            || m.classes.iter().any(|c| c.class == w.class)
        {
            bail!("class {} can't be both a Durable Object and a Workflow", w.class);
        }
    }
    // Rate limits, Workflows and Worker Loaders are reached over JS RPC.
    if (!m.ratelimits.is_empty() || !m.workflows.is_empty() || !m.worker_loaders.is_empty())
        && m.compatibility_date.as_str() < "2024-04-03"
        && !m.compatibility_flags.iter().any(|f| f == "rpc")
    {
        bail!("rate limits, workflows and worker loaders need a compatibility date of 2024-04-03 or later, or the flag rpc");
    }
    Ok(())
}

impl Store {
    /// Stores the code and makes it the live version. Hostnames are claimed
    /// first, so a deploy never takes a host another worker serves. The
    /// worker's secrets are kept, whatever `manifest` says. Returns the
    /// manifest as it went live.
    pub async fn deploy_worker(
        &self,
        manifest: &WorkerManifest,
        code: Bytes,
        mode: DeployMode,
    ) -> Result<WorkerManifest> {
        self.deploy_upload(manifest, Upload { code, ..Default::default() }, mode).await
    }

    /// Like [`Store::deploy_worker`], with modules and asset files besides
    /// the main module, which `manifest` must list.
    pub async fn deploy_upload(
        &self,
        manifest: &WorkerManifest,
        upload: Upload,
        mode: DeployMode,
    ) -> Result<WorkerManifest> {
        let name = &manifest.name;
        validate_worker_name(name)?;
        let previous = self.get_worker(name).await?;
        let mut manifest = manifest.clone();
        manifest.secrets = previous.as_ref().and_then(|p| p.secrets.clone());
        validate_manifest(&manifest)?;
        if mode == DeployMode::Create && !self.list(&format!("workers/{name}/")).await?.is_empty() {
            return Err(Conflict(format!(
                "worker {name} exists or existed: a new worker needs a name never used before"
            ))
            .into());
        }
        check_upload(&manifest, &upload)?;
        if !manifest.workflows.is_empty() {
            self.check_workflow_names(&manifest).await?;
        }
        self.check_services(&manifest).await?;
        let claimed = self.claim_hosts(name, &manifest.hosts).await?;
        let written = async {
            self.put_files(&manifest, upload).await?;
            let json = serde_json::to_vec_pretty(&manifest)?;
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
        Ok(manifest)
    }

    /// Takes `hosts/<host>` for `worker`, atomically. Returns the hosts newly
    /// claimed, to release if the deploy then fails.
    async fn claim_hosts(&self, worker: &str, hosts: &[String]) -> Result<Vec<String>> {
        let mut newly = Vec::new();
        let result = async {
            for host in hosts {
                let key = format!("hosts/{host}");
                let claim = serde_json::to_vec(&HostClaim {
                    worker: worker.to_string(),
                    claimed_ms: now_ms(),
                })?;
                if let Some((raw, etag)) = self.get_with_version(&key).await? {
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
        match self
            .get(&format!("workers/{name}/versions/{version}/manifest.json"))
            .await?
        {
            Some(raw) => Ok(Some(serde_json::from_slice(&raw)?)),
            None => Ok(None),
        }
    }

    /// Writes a version's files: the main module last, since its presence is
    /// what marks a version's code as stored.
    async fn put_files(&self, manifest: &WorkerManifest, upload: Upload) -> Result<()> {
        use futures::{StreamExt, TryStreamExt};
        let files = upload
            .modules
            .into_iter()
            .map(|(n, b)| (manifest.extra_module_key(&n), b))
            .chain(upload.assets.into_iter().map(|(p, b)| (format!("{}{p}", manifest.assets_prefix()), b)));
        futures::stream::iter(files)
            .map(|(key, bytes)| async move { self.put(&key, bytes).await })
            .buffer_unordered(16)
            .try_collect::<Vec<()>>()
            .await?;
        self.put(&manifest.module_key(), upload.code).await
    }

    /// Every service binding names this worker or one that is deployed, as
    /// Cloudflare requires.
    async fn check_services(&self, manifest: &WorkerManifest) -> Result<()> {
        for b in &manifest.services {
            if b.service != manifest.name && self.get_worker(&b.service).await?.is_none() {
                bail!("service binding {}: worker {} is not deployed", b.binding, b.service);
            }
        }
        Ok(())
    }

    /// A version's modules besides the main one, by name.
    pub async fn version_modules(&self, manifest: &WorkerManifest) -> Result<Vec<(String, Bytes)>> {
        use futures::{StreamExt, TryStreamExt};
        futures::stream::iter(&manifest.modules)
            .map(|m| async move {
                let key = manifest.extra_module_key(&m.name);
                let b = self.get(&key).await?.with_context(|| format!("{key} is missing"))?;
                Ok::<_, anyhow::Error>((m.name.clone(), b))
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

    /// Make an existing manifest live again (rollback/forward). Code is
    /// already stored. The worker's secrets are kept, as by a deploy.
    pub async fn activate(&self, manifest: &WorkerManifest) -> Result<WorkerManifest> {
        let name = &manifest.name;
        validate_worker_name(name)?;
        let previous = self.get_worker(name).await?;
        let mut manifest = manifest.clone();
        manifest.secrets = previous.as_ref().and_then(|p| p.secrets.clone());
        validate_manifest(&manifest)?;
        if !manifest.workflows.is_empty() {
            self.check_workflow_names(&manifest).await?;
        }
        if self.get(&manifest.module_key()).await?.is_none() {
            bail!(
                "code for {} version {} is missing",
                manifest.name,
                manifest.version
            );
        }
        let claimed = self.claim_hosts(name, &manifest.hosts).await?;
        let json = serde_json::to_vec_pretty(&manifest)?;
        if let Err(e) = self.put(&format!("workers/{name}/manifest.json"), json.into()).await {
            self.release_hosts(name, &claimed).await;
            return Err(e);
        }
        if let Some(prev) = previous {
            let dropped: Vec<String> =
                prev.hosts.into_iter().filter(|h| !manifest.hosts.contains(h)).collect();
            self.release_hosts(name, &dropped).await;
        }
        Ok(manifest)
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

    /// Takes the worker off every node, frees its hostnames and deletes its
    /// secrets. Its versions and Durable Objects stay, so the name is never
    /// handed to a new worker by a create-only deploy.
    pub async fn delete_worker(&self, name: &str) -> Result<()> {
        validate_worker_name(name)?;
        let previous = self.get_worker(name).await?;
        self.delete(&format!("workers/{name}/manifest.json")).await?;
        if let Some(prev) = previous {
            self.release_hosts(name, &prev.hosts).await;
        }
        for key in self.list(&format!("secrets/{name}/")).await? {
            self.delete(&key).await?;
        }
        Ok(())
    }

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
                tracing::warn!(worker = %manifest.name, "secrets in clear text: `celeiro secret put` seals them");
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

/// The upload holds exactly the files the manifest names.
fn check_upload(m: &WorkerManifest, u: &Upload) -> Result<()> {
    let names: std::collections::BTreeSet<&str> = u.modules.iter().map(|(n, _)| n.as_str()).collect();
    let listed: std::collections::BTreeSet<&str> = m.modules.iter().map(|x| x.name.as_str()).collect();
    if names != listed || names.len() != u.modules.len() {
        bail!("the uploaded modules are not the ones the manifest lists");
    }
    match &m.assets {
        None if !u.assets.is_empty() => bail!("asset files without an assets config"),
        Some(a) if a.files != u.assets.len() => bail!("the manifest counts {} asset files, the upload has {}", a.files, u.assets.len()),
        _ => {}
    }
    for (p, b) in &u.assets {
        validate_file_path("asset path", p)?;
        if b.len() > MAX_ASSET_BYTES {
            bail!("asset {p}: at most {MAX_ASSET_BYTES} bytes");
        }
    }
    Ok(())
}

/// The largest secret value, as on Cloudflare.
const MAX_SECRET_BYTES: usize = 5 * 1024;

fn secrets_key(worker: &str, id: &str) -> String {
    format!("secrets/{worker}/{id}.json")
}

/// When a version was created, from its UUIDv7 id, in RFC 3339, as
/// Cloudflare's version metadata gives it.
pub fn version_timestamp(id: &str) -> Option<String> {
    let ms = i64::try_from(uuid_v7_ms(id)?).ok()?;
    let t = chrono::DateTime::from_timestamp_millis(ms)?;
    Some(t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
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
        let r2 = |b: &str, n: &str| R2BucketBinding { binding: b.into(), bucket: n.into() }.validate();
        assert!(r2("MY_BUCKET", "photos-1").is_ok());
        for (b, n) in [("1X", "photos"), ("X", "ab"), ("X", "Photos"), ("X", "-ab"), ("X-Y", "abc")] {
            assert!(r2(b, n).is_err(), "{b}={n}");
        }
        let kv = |n: &str| KvNamespaceBinding { binding: "KV".into(), namespace: n.into() }.validate();
        for ok in ["sessions", "SESSIONS", "0f2ac74b498b48028cb68387c421e279", "a_b-c"] {
            assert!(kv(ok).is_ok(), "{ok}");
        }
        for bad in ["", "a/b", "a.b", &"x".repeat(65)] {
            assert!(kv(bad).is_err(), "{bad}");
        }
        let d = DurableObjectBinding { binding: "ROOMS".into(), class: "ChatRoom".into(), worker: Some("chat".into()) };
        assert_eq!((d.validate().is_ok(), d.owner("x")), (true, "chat"));
        assert!(DurableObjectBinding { binding: "C".into(), class: "1x".into(), worker: None }.validate().is_err());
        assert!(QueueBinding { binding: "JOBS".into(), queue: "Jobs".into() }.validate().is_err());
        assert!(validate_cron("*/5 * * * *").is_ok());
        assert!(validate_cron("\"; rm").is_err());
        assert_eq!(
            uuid_v7_ms("01a250ec-7ce0-7182-b2f2-6acac8a393fd"),
            Some(0x01a250ec7ce0)
        );
        assert_eq!(uuid_v7_ms("not-a-uuid"), None);
    }
}
