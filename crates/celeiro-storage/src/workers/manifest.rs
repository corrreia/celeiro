//! A worker's manifest: what one version is and binds, as `workers/<name>/manifest.json` holds it.

use super::*;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerManifest {
    pub name: String,
    pub version: String,
    /// Hostnames routed to this worker.
    pub hosts: Vec<String>,
    /// File name of the ES module entrypoint. Empty for a worker that only
    /// serves its assets, as a wrangler config without `main` deploys.
    #[serde(default)]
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
    /// Workers whose `tail()` handler receives this worker's events (logs,
    /// exceptions, outcome) after each invocation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tail_consumers: Vec<String>,
    /// Workers whose `tailStream()` handler receives this worker's events
    /// as they happen.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub streaming_tail_consumers: Vec<String>,
    /// Hyperdrive bindings: `env.<binding>.connectionString` reaches a
    /// Postgres or MySQL database.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hyperdrive: Vec<HyperdriveBinding>,
    /// mTLS bindings: `env.<binding>.fetch()` presents a client certificate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mtls_certificates: Vec<MtlsBinding>,
    /// Analytics Engine datasets this worker writes to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub analytics_engine_datasets: Vec<AnalyticsEngineBinding>,
    /// `env.<binding>` launches headless browsers (`@cloudflare/puppeteer`),
    /// run by the cluster's browser Worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<String>,
    /// Containers attached to this worker's Durable Object classes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub containers: Vec<ContainerConfig>,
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

/// How workerd reads a module: wrangler's module rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModuleKind {
    EsModule,
    CommonJs,
    Text,
    Data,
    Wasm,
    /// A JSON module, which only a Build Output names.
    Json,
}

impl ModuleKind {
    /// wrangler's default module rules, by extension (workerd's `kind_of`).
    pub fn of_extension(ext: &str) -> Option<Self> {
        match ext {
            "js" | "mjs" => Some(Self::EsModule),
            "cjs" => Some(Self::CommonJs),
            "wasm" => Some(Self::Wasm),
            "txt" | "html" | "sql" => Some(Self::Text),
            "bin" => Some(Self::Data),
            _ => None,
        }
    }

    /// A module's kind by its name: the config's `rules` (extension and
    /// kind), then wrangler's defaults.
    pub fn of_name(name: &str, rules: &[(String, ModuleKind)]) -> Option<Self> {
        let file = name.rsplit('/').next().unwrap_or(name);
        rules
            .iter()
            .find(|(ext, _)| file.ends_with(&format!(".{ext}")))
            .map(|(_, k)| *k)
            .or_else(|| Self::of_extension(file.rsplit_once('.')?.1))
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
/// asset, as on Cloudflare. Cloudflare limits a Worker's size, not its
/// modules: a framework's build can leave hundreds of chunks.
pub const MAX_MODULES: usize = 4096;
pub const MAX_ASSET_FILES: usize = 20_000;
pub const MAX_ASSET_BYTES: usize = 25 * 1024 * 1024;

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

/// The worker's secrets: their names, and the id of the object in the bucket
/// holding their values (`secrets/<worker>/<id>.json`). Values never appear
/// in a manifest, so nothing that reads manifests (SYS read grants, `celeiro
/// list`, the dashboard) sees them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretsRef {
    pub id: String,
    pub names: Vec<String>,
}

impl WorkerManifest {
    /// A worker with no code, which only serves its assets (workerd's assets
    /// service without a user Worker).
    pub fn is_assets_only(&self) -> bool {
        self.main_module.is_empty()
    }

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
