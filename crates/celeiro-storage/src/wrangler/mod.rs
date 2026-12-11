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
//! - `services` bind another deployed worker (or this one), at an
//!   `entrypoint` with `props`; `worker_loaders` are workerd's Worker
//!   Loaders; `version_metadata` is a JSON binding of the version's id and
//!   time. workerd's own reader has none of these, but its runtime does.
//! - Durable Object classes come from `exports` or `migrations`, keyed as
//!   workerd keys them (renames keep their objects), plus any class a
//!   binding names. Every class gets SQLite storage, which also serves the
//!   key-value API.
//! - `build.command`, bundling with esbuild and `assets` are the CLI's
//!   (`celeiro deploy`), which reads the project's files: a config sent
//!   through SYS can have none of them.
//! - Not supported yet: environments (`env`). Probably never:
//!   `secrets_store_secrets` (one value per name across every owner).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;

use crate::workers::{
    D1Binding, DurableObjectBinding, DurableObjectClass, KvNamespaceBinding, QueueBinding,
    QueueConsumer, R2BucketBinding, RateLimitBinding, ServiceBinding, WorkerLoaderBinding,
    WorkerManifest, WorkflowBinding,
};

mod apply;
mod jsonc;

use jsonc::strip_jsonc;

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
    exports: BTreeMap<String, Export>,
    #[serde(default)]
    migrations: Vec<Migration>,
    #[serde(default)]
    services: Vec<Service>,
    #[serde(default)]
    worker_loaders: Vec<WorkerLoader>,
    version_metadata: Option<VersionMetadata>,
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
    /// Minify the bundle.
    pub minify: Option<bool>,
    /// Module rules: which files esbuild loads as text, data or Wasm.
    #[serde(default)]
    rules: Vec<Rule>,
    routes: Option<Vec<Route>>,
    route: Option<Route>,
    /// Run before bundling, by the CLI.
    pub build: Option<Build>,
    /// Uploaded and served by the CLI's deploy.
    pub assets: Option<AssetsConfig>,

    // Not supported yet: refused with a reason rather than ignored.
    secrets_store_secrets: Option<IgnoredAny>,
    env: Option<IgnoredAny>,

    // Deploy-to-Cloudflare settings: ignored with a warning, as workerd does.
    observability: Option<IgnoredAny>,
    account_id: Option<IgnoredAny>,
    workers_dev: Option<IgnoredAny>,
    preview_urls: Option<IgnoredAny>,
    upload_source_maps: Option<IgnoredAny>,
    logpush: Option<IgnoredAny>,
    keep_vars: Option<IgnoredAny>,
}

/// `build`: a command run before bundling, as wrangler runs it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub command: Option<String>,
    /// Relative to the config's directory.
    pub cwd: Option<String>,
    #[serde(rename = "watch_dir")]
    _watch_dir: Option<IgnoredAny>,
}

/// `assets`, as wrangler and workerd read it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetsConfig {
    /// Relative to the config's directory.
    pub directory: String,
    pub binding: Option<String>,
    pub html_handling: Option<String>,
    pub not_found_handling: Option<String>,
    pub run_worker_first: Option<Value>,
    #[serde(rename = "experimental_serve_directly")]
    _serve_directly: Option<IgnoredAny>,
}

impl AssetsConfig {
    /// workerd's assets config, given the text of the directory's
    /// `_headers`, `_redirects` and `.assetsignore`.
    pub fn service_config(&self, headers: Option<String>, redirects: Option<String>, ignore: Option<String>) -> Result<Value> {
        let one_of = |field: &str, v: &Option<String>, ok: &[&str]| match v {
            Some(v) if !ok.contains(&v.as_str()) => bail!("assets.{field}: {v:?} is not one of {ok:?}"),
            _ => Ok(()),
        };
        one_of("html_handling", &self.html_handling, &["auto-trailing-slash", "force-trailing-slash", "drop-trailing-slash", "none"])?;
        one_of("not_found_handling", &self.not_found_handling, &["single-page-application", "404-page", "none"])?;
        let rwf_ok = match &self.run_worker_first {
            None | Some(Value::Bool(_)) => true,
            Some(Value::Array(a)) => a.iter().all(Value::is_string),
            _ => false,
        };
        if !rwf_ok {
            bail!("assets.run_worker_first: use true, false or a list of route patterns");
        }
        Ok(serde_json::json!({
            "html_handling": self.html_handling,
            "not_found_handling": self.not_found_handling,
            "run_worker_first": self.run_worker_first,
            "headers": headers,
            "redirects": redirects,
            "ignore": ignore,
        }))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Service {
    binding: String,
    service: String,
    entrypoint: Option<String>,
    props: Option<serde_json::Map<String, Value>>,
    #[serde(rename = "environment")]
    _environment: Option<IgnoredAny>,
    #[serde(rename = "remote")]
    _remote: Option<IgnoredAny>,
    #[serde(rename = "experimental_remote")]
    _experimental_remote: Option<IgnoredAny>,
}

/// A module rule, as wrangler reads it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    #[serde(rename = "type")]
    kind: RuleType,
    globs: Vec<String>,
    #[serde(rename = "fallthrough")]
    _fallthrough: Option<bool>,
}

#[derive(Debug, Deserialize)]
enum RuleType {
    ESModule,
    CommonJS,
    CompiledWasm,
    Text,
    Data,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerLoader {
    binding: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionMetadata {
    binding: String,
}

/// An `exports` entry: a Durable Object class's state.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    #[serde(rename = "type")]
    _type: ExportType,
    #[serde(default)]
    state: ExportState,
    storage: Option<ExportStorage>,
    renamed_to: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ExportType {
    DurableObject,
}

#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum ExportState {
    #[default]
    Created,
    Deleted,
    Renamed,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ExportStorage {
    Sqlite,
    KeyValue,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Migration {
    #[serde(rename = "tag")]
    _tag: Option<String>,
    #[serde(default)]
    new_classes: Vec<String>,
    #[serde(default)]
    new_sqlite_classes: Vec<String>,
    #[serde(default)]
    renamed_classes: Vec<Rename>,
    #[serde(default)]
    deleted_classes: Vec<String>,
    #[serde(rename = "transferred_classes")]
    _transferred: Option<IgnoredAny>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rename {
    from: String,
    to: String,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(name: &str) -> WorkerManifest {
        WorkerManifest {
            name: name.into(),
            version: "v1".into(),
            main_module: "worker.js".into(),
            ..Default::default()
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
        assert!(apply(r#"{"compatibility_date": "2026-12-01", "secrets_store_secrets": []}"#).is_err());
        assert!(apply(r#"{"compatibility_date": "2026-12-01", "services": [{"binding": "B"}]}"#).is_err(), "no service");
        assert!(apply(
            r#"{"compatibility_date": "2026-12-01", "workflows": [{"binding": "F", "name": "f", "class_name": "F", "script_name": "other"}]}"#
        )
        .is_err());
        let w = Wrangler::parse(r#"{"compatibility_date": "2026-12-01", "routes": ["example.com/api/*"]}"#).unwrap();
        assert!(w.hosts().is_err(), "paths are not routed");
    }

    #[test]
    fn deploy_hosts_merge_flags_then_routes() {
        let w = Wrangler::parse(r#"{"routes": ["App.example.com/*", "b.example.com"]}"#).unwrap();
        let flags = ["b.example.com".to_string(), "APP.example.com".into(), "c.example.com".into()];
        assert_eq!(
            Wrangler::deploy_hosts(&flags, Some(&w)).unwrap(),
            ["b.example.com", "app.example.com", "c.example.com"]
        );
        assert_eq!(Wrangler::deploy_hosts(&flags[2..], None).unwrap(), ["c.example.com"]);
        let bad = Wrangler::parse(r#"{"routes": ["a.example.com/x/*"]}"#).unwrap();
        assert!(Wrangler::deploy_hosts(&[], Some(&bad)).is_err());
    }

    #[test]
    fn services_loaders_and_version_metadata() {
        let w = Wrangler::parse(
            r#"{ "compatibility_date": "2026-12-01",
                 "services": [{ "binding": "API", "service": "backend", "entrypoint": "Api", "props": { "tenant": 7 } },
                              { "binding": "SELF", "service": "app" }],
                 "worker_loaders": [{ "binding": "LOADER" }],
                 "version_metadata": { "binding": "CF_VERSION_METADATA" },
                 "build": { "command": "npm run build" },
                 "assets": { "directory": "dist", "binding": "ASSETS", "not_found_handling": "single-page-application" },
                 "minify": true }"#,
        )
        .unwrap();
        assert_eq!(w.project_fields(), vec!["build", "assets"]);
        let r = Wrangler::parse(r#"{"rules": [{"type": "Text", "globs": ["**/*.md"], "fallthrough": false}]}"#).unwrap();
        assert_eq!(r.loaders().unwrap(), vec![("md".to_string(), "text")]);
        let r = Wrangler::parse(r#"{"rules": [{"type": "Data", "globs": ["data/**"]}]}"#).unwrap();
        assert!(r.loaders().is_err());
        assert!(w.ignored().is_empty());
        let mut m = manifest("app");
        w.apply(&mut m).unwrap();
        assert_eq!(m.services[0].entrypoint.as_deref(), Some("Api"));
        assert_eq!(m.services[0].props.as_ref().unwrap()["tenant"], 7);
        assert_eq!(m.worker_loaders[0].binding, "LOADER");
        assert_eq!(m.version_metadata.as_deref(), Some("CF_VERSION_METADATA"));
        let a = w.assets.as_ref().unwrap();
        let c = a.service_config(Some("/*\n  X: y".into()), None, None).unwrap();
        assert_eq!(c["not_found_handling"], "single-page-application");
        let bad = Wrangler::parse(r#"{"assets": {"directory": "d", "html_handling": "sideways"}}"#).unwrap();
        assert!(bad.assets.unwrap().service_config(None, None, None).is_err());
    }

    #[test]
    fn classes_from_migrations_and_exports() {
        let classes = |s: &str| {
            let mut m = manifest("app");
            Wrangler::parse(s).and_then(|w| w.apply(&mut m)).map(|()| {
                m.classes.into_iter().map(|c| (c.class, c.key)).collect::<Vec<_>>()
            })
        };
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            classes(r#"{"migrations": [
                {"tag": "v1", "new_sqlite_classes": ["User", "Room"]},
                {"tag": "v2", "renamed_classes": [{"from": "Room", "to": "Chat"}]},
                {"tag": "v3", "deleted_classes": ["User"], "new_classes": ["User"]}]}"#)
            .unwrap(),
            vec![pair("Chat", "Room"), pair("User", "User~1")],
            "a rename keeps its key; a re-created class starts empty"
        );
        assert_eq!(
            classes(r#"{"exports": {
                "Old": {"type": "durable-object", "state": "renamed", "renamed_to": "New"},
                "New": {"type": "durable-object", "storage": "sqlite"},
                "Gone": {"type": "durable-object", "state": "deleted"}}}"#)
            .unwrap(),
            vec![pair("New", "Old")]
        );
        assert!(classes(r#"{"migrations": [{"deleted_classes": ["X"]}]}"#).is_err());
        assert!(classes(r#"{"exports": {"A": {"type": "durable-object", "storage": "sqlite"}},
                            "migrations": [{"new_classes": ["B"]}]}"#).is_err());
    }
}
