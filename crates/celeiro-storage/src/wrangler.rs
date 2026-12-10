//! A worker's `wrangler.json` / `wrangler.jsonc`, the same file workerd and
//! wrangler read, turned into the bindings of a celeiro manifest.
//!
//! The fields, and what each means, follow workerd's own reader
//! (`src/workerd/server/cli/wrangler.rs`): a KV namespace is its `id`, else
//! its binding name; an R2 bucket its `bucket_name`, else its binding name; a
//! rate limit is `ratelimits[].simple` over `namespace_id`; Workflows take
//! `limits.steps` and `default_retention`, refuse `schedules` and another
//! Worker's `script_name`. Fields that only matter to a deploy to Cloudflare
//! are ignored with a warning, and any other unknown field is an error, as
//! there.
//!
//! Where celeiro differs, it is because it serves many Workers at once:
//!
//! - A D1 database is its `database_id` (else `preview_database_id`, else its
//!   binding name): a deploy, not `wrangler dev`.
//! - `durable_objects.bindings[].script_name` binds another Worker's class,
//!   as on Cloudflare.
//! - `routes` / `route` with `custom_domain: true` (or a bare hostname) are
//!   the hosts the router sends to the Worker.
//! - `main` is uploaded as one ES module: celeiro does not bundle (yet), as
//!   with `"no_bundle": true`. Bundle first, or keep to a single module.
//! - Not supported yet: `assets`, `secrets_store_secrets`, `exports`,
//!   environments (`env`). `migrations` are accepted and need nothing:
//!   every class gets SQLite storage, which also serves the key-value API.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;

use crate::workers::{
    D1Binding, DurableObjectBinding, KvNamespaceBinding, QueueBinding, QueueConsumer,
    R2BucketBinding, RateLimitBinding, WorkerManifest, WorkflowBinding,
};

/// A wrangler config, as the file has it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wrangler {
    #[serde(rename = "$schema")]
    _schema: Option<IgnoredAny>,
    pub name: Option<String>,
    pub main: Option<String>,
    pub compatibility_date: Option<String>,
    #[serde(default)]
    pub compatibility_flags: Vec<String>,
    #[serde(default)]
    vars: BTreeMap<String, Value>,
    durable_objects: Option<DurableObjects>,
    #[serde(default)]
    migrations: Vec<IgnoredAny>,
    #[serde(default)]
    kv_namespaces: Vec<KvNamespace>,
    #[serde(default)]
    r2_buckets: Vec<R2Bucket>,
    #[serde(default)]
    triggers: Triggers,
    #[serde(default)]
    queues: Queues,
    #[serde(default)]
    workflows: Vec<Workflow>,
    #[serde(default)]
    d1_databases: Vec<D1Database>,
    #[serde(default)]
    ratelimits: Vec<Ratelimit>,
    no_bundle: Option<bool>,
    routes: Option<Vec<Route>>,
    route: Option<Route>,

    // Not supported yet: refused with a reason rather than ignored.
    assets: Option<IgnoredAny>,
    secrets_store_secrets: Option<IgnoredAny>,
    exports: Option<IgnoredAny>,
    env: Option<IgnoredAny>,

    // Deploy-to-Cloudflare settings: ignored with a warning, as workerd does.
    observability: Option<IgnoredAny>,
    account_id: Option<IgnoredAny>,
    workers_dev: Option<IgnoredAny>,
    preview_urls: Option<IgnoredAny>,
    upload_source_maps: Option<IgnoredAny>,
    logpush: Option<IgnoredAny>,
    keep_vars: Option<IgnoredAny>,
    minify: Option<IgnoredAny>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Route {
    Pattern(String),
    Object {
        pattern: String,
        #[serde(default)]
        custom_domain: bool,
        #[serde(rename = "zone_name")]
        _zone_name: Option<IgnoredAny>,
        #[serde(rename = "zone_id")]
        _zone_id: Option<IgnoredAny>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DurableObjects {
    bindings: Vec<DurableObjectBindingCfg>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DurableObjectBindingCfg {
    name: String,
    class_name: String,
    script_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct KvNamespace {
    binding: String,
    id: Option<String>,
    #[serde(rename = "preview_id")]
    _preview_id: Option<IgnoredAny>,
    #[serde(rename = "remote")]
    _remote: Option<IgnoredAny>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct R2Bucket {
    binding: String,
    bucket_name: Option<String>,
    #[serde(rename = "preview_bucket_name")]
    _preview_bucket_name: Option<IgnoredAny>,
    #[serde(rename = "jurisdiction")]
    _jurisdiction: Option<IgnoredAny>,
    #[serde(rename = "remote")]
    _remote: Option<IgnoredAny>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Triggers {
    #[serde(default)]
    crons: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Queues {
    #[serde(default)]
    producers: Vec<Producer>,
    #[serde(default)]
    consumers: Vec<Consumer>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Producer {
    binding: String,
    queue: String,
    #[serde(rename = "remote")]
    _remote: Option<IgnoredAny>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Consumer {
    queue: String,
    max_batch_size: Option<u32>,
    max_batch_timeout: Option<u32>,
    max_retries: Option<u32>,
    dead_letter_queue: Option<String>,
    retry_delay: Option<u32>,
    max_concurrency: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Workflow {
    binding: String,
    name: String,
    class_name: String,
    script_name: Option<String>,
    limits: Option<WorkflowLimits>,
    #[serde(rename = "concurrency")]
    _concurrency: Option<IgnoredAny>,
    schedules: Option<IgnoredAny>,
    default_retention: Option<WorkflowRetention>,
    #[serde(rename = "jurisdiction")]
    _jurisdiction: Option<IgnoredAny>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowLimits {
    steps: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowRetention {
    success_retention: Option<Value>,
    error_retention: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct D1Database {
    binding: String,
    database_id: Option<String>,
    preview_database_id: Option<String>,
    #[serde(rename = "database_name")]
    _database_name: Option<IgnoredAny>,
    #[serde(rename = "migrations_table")]
    _migrations_table: Option<IgnoredAny>,
    #[serde(rename = "migrations_dir")]
    _migrations_dir: Option<IgnoredAny>,
    #[serde(rename = "migrations_pattern")]
    _migrations_pattern: Option<IgnoredAny>,
    #[serde(rename = "database_internal_env")]
    _database_internal_env: Option<IgnoredAny>,
    #[serde(rename = "remote")]
    _remote: Option<IgnoredAny>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ratelimit {
    name: String,
    namespace_id: String,
    simple: SimpleLimit,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SimpleLimit {
    limit: u32,
    period: u32,
}

impl Wrangler {
    /// Parses a config's text: JSON, or JSONC (comments, trailing commas).
    pub fn parse(text: &str) -> Result<Self> {
        let json = strip_jsonc(text);
        serde_json::from_str(&json).map_err(|e| anyhow::anyhow!("invalid wrangler config: {e}"))
    }

    /// Reads a config file, or the `wrangler.jsonc` / `wrangler.json` in a
    /// directory. Returns the config and the directory `main` is relative to.
    pub fn load(path: &Path) -> Result<(Self, PathBuf)> {
        let file = if path.is_dir() {
            ["wrangler.jsonc", "wrangler.json"]
                .iter()
                .map(|f| path.join(f))
                .find(|f| f.is_file())
                .with_context(|| format!("no wrangler.jsonc or wrangler.json in {}", path.display()))?
        } else {
            path.to_path_buf()
        };
        if file.extension().is_some_and(|e| e == "toml") {
            bail!("{}: wrangler.toml is not supported; use wrangler.jsonc", file.display());
        }
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        let cfg = Self::parse(&text).with_context(|| file.display().to_string())?;
        let dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
        Ok((cfg, dir))
    }

    /// Fields that only matter to a deploy to Cloudflare, which celeiro
    /// ignores: print them as warnings.
    pub fn ignored(&self) -> Vec<&'static str> {
        [
            ("observability", self.observability.is_some()),
            ("account_id", self.account_id.is_some()),
            ("workers_dev", self.workers_dev.is_some()),
            ("preview_urls", self.preview_urls.is_some()),
            ("upload_source_maps", self.upload_source_maps.is_some()),
            ("logpush", self.logpush.is_some()),
            ("keep_vars", self.keep_vars.is_some()),
            ("minify", self.minify.is_some()),
        ]
        .into_iter()
        .filter_map(|(f, set)| set.then_some(f))
        .collect()
    }

    /// Whether wrangler and workerd would bundle `main` with esbuild, which
    /// celeiro does not do: it uploads `main` as one module, as with
    /// `"no_bundle": true`.
    pub fn bundles(&self) -> bool {
        self.no_bundle != Some(true)
    }

    /// The hostnames `routes` and `route` give the Worker: custom domains and
    /// bare hostnames. A route pattern with a path or wildcard is an error:
    /// celeiro routes whole hostnames.
    pub fn hosts(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for r in self.routes.iter().flatten().chain(&self.route) {
            let (pattern, custom) = match r {
                Route::Pattern(p) => (p.as_str(), false),
                Route::Object { pattern, custom_domain, .. } => (pattern.as_str(), *custom_domain),
            };
            let host = pattern.strip_suffix("/*").filter(|_| !custom).unwrap_or(pattern);
            if host.contains(['/', '*']) {
                bail!("route {pattern:?}: celeiro routes whole hostnames; use a custom domain or a bare hostname");
            }
            out.push(host.to_ascii_lowercase());
        }
        Ok(out)
    }

    /// Fills `m`'s compatibility settings, bindings and vars from this config.
    /// `m.name` must already be the Worker's name. A deploy then requires a
    /// compatibility date, from here or from its caller.
    pub fn apply(&self, m: &mut WorkerManifest) -> Result<()> {
        for (field, set) in [
            ("assets", self.assets.is_some()),
            ("secrets_store_secrets", self.secrets_store_secrets.is_some()),
            ("exports", self.exports.is_some()),
            ("env", self.env.is_some()),
        ] {
            if set {
                bail!("{field} is not supported by celeiro yet");
            }
        }
        let _ = &self.migrations;
        if let Some(d) = &self.compatibility_date {
            m.compatibility_date = d.clone();
        }
        m.compatibility_flags = self.compatibility_flags.clone();
        m.vars = self.vars.clone();
        m.kv_namespaces = self
            .kv_namespaces
            .iter()
            .map(|k| KvNamespaceBinding {
                binding: k.binding.clone(),
                namespace: k.id.clone().unwrap_or_else(|| k.binding.clone()),
            })
            .collect();
        m.r2_buckets = self
            .r2_buckets
            .iter()
            .map(|b| R2BucketBinding {
                binding: b.binding.clone(),
                bucket: b.bucket_name.clone().unwrap_or_else(|| b.binding.clone()),
            })
            .collect();
        m.durable_objects = self
            .durable_objects
            .iter()
            .flat_map(|d| &d.bindings)
            .map(|d| DurableObjectBinding {
                binding: d.name.clone(),
                class: d.class_name.clone(),
                worker: d.script_name.clone().filter(|w| *w != m.name),
            })
            .collect();
        m.d1_databases = self
            .d1_databases
            .iter()
            .map(|d| D1Binding {
                binding: d.binding.clone(),
                database: d
                    .database_id
                    .clone()
                    .or_else(|| d.preview_database_id.clone())
                    .unwrap_or_else(|| d.binding.clone()),
            })
            .collect();
        m.queues = self
            .queues
            .producers
            .iter()
            .map(|p| QueueBinding { binding: p.binding.clone(), queue: p.queue.clone() })
            .collect();
        m.queue_consumers = self
            .queues
            .consumers
            .iter()
            .map(|c| QueueConsumer {
                queue: c.queue.clone(),
                max_batch_size: c.max_batch_size,
                max_batch_timeout: c.max_batch_timeout,
                max_retries: c.max_retries,
                retry_delay: c.retry_delay,
                max_concurrency: c.max_concurrency,
                dead_letter_queue: c.dead_letter_queue.clone(),
            })
            .collect();
        m.crons = self.triggers.crons.clone();
        m.ratelimits = self
            .ratelimits
            .iter()
            .map(|r| RateLimitBinding {
                binding: r.name.clone(),
                namespace: r.namespace_id.clone(),
                limit: r.simple.limit,
                period: r.simple.period,
            })
            .collect();
        let mut workflows = Vec::new();
        for w in &self.workflows {
            if w.schedules.is_some() {
                bail!("workflow {}: schedules are not supported", w.name);
            }
            if w.script_name.as_ref().is_some_and(|s| *s != m.name) {
                bail!("workflow {}: another worker's Workflow (script_name) is not supported", w.name);
            }
            workflows.push(WorkflowBinding {
                binding: w.binding.clone(),
                name: w.name.clone(),
                class: w.class_name.clone(),
                steps: w.limits.as_ref().and_then(|l| l.steps),
                retention: w.default_retention.as_ref().map(|r| {
                    serde_json::json!({ "success": r.success_retention, "error": r.error_retention })
                }),
            });
        }
        m.workflows = workflows;
        Ok(())
    }
}

/// JSONC to JSON: drops `//` and `/* */` comments and trailing commas,
/// leaving strings alone.
fn strip_jsonc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    // Position in `out` of a comma that may turn out to be trailing.
    let mut pending_comma: Option<usize> = None;
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                pending_comma = None;
                out.push(c);
                while let Some(c) = chars.next() {
                    out.push(c);
                    match c {
                        '\\' => {
                            if let Some(n) = chars.next() {
                                out.push(n);
                            }
                        }
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
                out.push(' ');
            }
            ',' => {
                pending_comma = Some(out.len());
                out.push(c);
            }
            '}' | ']' => {
                if let Some(at) = pending_comma.take() {
                    out.replace_range(at..at + 1, " ");
                }
                out.push(c);
            }
            c if c.is_whitespace() => out.push(c),
            c => {
                pending_comma = None;
                out.push(c);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(name: &str) -> WorkerManifest {
        WorkerManifest {
            name: name.into(),
            version: "v1".into(),
            hosts: vec![],
            main_module: "worker.js".into(),
            compatibility_date: String::new(),
            compatibility_flags: vec![],
            r2_buckets: vec![],
            kv_namespaces: vec![],
            durable_objects: vec![],
            d1_databases: vec![],
            queues: vec![],
            queue_consumers: vec![],
            crons: vec![],
            ratelimits: vec![],
            workflows: vec![],
            vars: Default::default(),
            sys: None,
            labels: Default::default(),
            secrets: None,
        }
    }

    #[test]
    fn jsonc() {
        let s = strip_jsonc("{\n // c\n \"a\": \"x // y /* z */\", /* b */ \"b\": [1, 2,],\n}");
        let v: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v, serde_json::json!({ "a": "x // y /* z */", "b": [1, 2] }));
        let s = strip_jsonc(r#"{"a": "q\"uote,}", "b": {"c": 1,},}"#);
        let v: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["a"], "q\"uote,}");
    }

    #[test]
    fn maps_every_binding_as_workerd_does() {
        let w = Wrangler::parse(
            r#"{
              "$schema": "node_modules/wrangler/config-schema.json",
              "name": "app", "main": "src/index.js",
              "compatibility_date": "2026-12-01",
              "compatibility_flags": ["nodejs_compat"],
              "vars": { "GREETING": "hi", "LIMITS": { "max": 3 } },
              "kv_namespaces": [{ "binding": "CACHE", "id": "0f2ac74b498b48028cb68387c421e279" },
                                { "binding": "SESSIONS" }],
              "r2_buckets": [{ "binding": "FILES", "bucket_name": "photos" }],
              "d1_databases": [{ "binding": "DB", "database_name": "main", "database_id": "main-db" }],
              "durable_objects": { "bindings": [
                { "name": "ROOMS", "class_name": "Room" },
                { "name": "USERS", "class_name": "User", "script_name": "accounts" },
                { "name": "SELF", "class_name": "Me", "script_name": "app" } ] },
              "migrations": [{ "tag": "v1", "new_sqlite_classes": ["Room"] }],
              "queues": { "producers": [{ "binding": "JOBS", "queue": "jobs" }],
                          "consumers": [{ "queue": "jobs", "max_batch_size": 10, "dead_letter_queue": "jobs-dlq" }] },
              "triggers": { "crons": ["*/5 * * * *"] },
              "ratelimits": [{ "name": "LIMITER", "namespace_id": "1001", "simple": { "limit": 100, "period": 60 } }],
              "workflows": [{ "binding": "SIGNUP", "name": "signup", "class_name": "SignupFlow",
                              "limits": { "steps": 50 }, "default_retention": { "success_retention": "1 day" } }],
              "routes": [{ "pattern": "app.example.com", "custom_domain": true }, "www.example.com/*"],
              "observability": { "enabled": true },
            }"#,
        )
        .unwrap();
        assert_eq!(w.ignored(), vec!["observability"]);
        assert_eq!(w.hosts().unwrap(), vec!["app.example.com", "www.example.com"]);
        let mut m = manifest("app");
        w.apply(&mut m).unwrap();
        assert_eq!(m.compatibility_date, "2026-12-01");
        assert_eq!(m.vars["GREETING"], "hi");
        assert_eq!(m.kv_namespaces[0].namespace, "0f2ac74b498b48028cb68387c421e279");
        assert_eq!(m.kv_namespaces[1].namespace, "SESSIONS", "binding name when no id");
        assert_eq!(m.r2_buckets[0].bucket, "photos");
        assert_eq!(m.d1_databases[0].database, "main-db");
        assert_eq!(m.durable_objects[1].owner("app"), "accounts");
        assert_eq!(m.durable_objects[2].worker, None, "own script_name is this worker");
        assert_eq!(m.queue_consumers[0].dead_letter_queue.as_deref(), Some("jobs-dlq"));
        assert_eq!(m.crons, vec!["*/5 * * * *"]);
        assert_eq!((m.ratelimits[0].limit, m.ratelimits[0].period), (100, 60));
        assert_eq!(m.workflows[0].steps, Some(50));
        assert_eq!(m.workflows[0].retention.as_ref().unwrap()["success"], "1 day");
    }

    #[test]
    fn refuses_what_it_cannot_do() {
        let apply = |s: &str| Wrangler::parse(s).and_then(|w| w.apply(&mut manifest("app")));
        assert!(apply(r#"{"compatibility_date": "2026-12-01", "nope": 1}"#).is_err(), "unknown field");
        assert!(apply(r#"{"compatibility_date": "2026-12-01", "assets": {"directory": "public"}}"#).is_err());
        assert!(apply(
            r#"{"compatibility_date": "2026-12-01", "workflows": [{"binding": "F", "name": "f", "class_name": "F", "script_name": "other"}]}"#
        )
        .is_err());
        let w = Wrangler::parse(r#"{"compatibility_date": "2026-12-01", "routes": ["example.com/api/*"]}"#).unwrap();
        assert!(w.hosts().is_err(), "paths are not routed");
    }
}
