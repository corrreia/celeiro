//! Generates workerd's capnp config for a set of workers.
//!
//! Every node renders the same config from the same manifests: workerd's
//! cluster mode requires identical configs on all instances. Storage
//! bindings are workerd's own bundled Workers (`/workerd/r2.js`, `kv.js`,
//! `d1.js`, `queues.js`, `cron.js`); their state lives in the cluster's
//! bucket, so celeiro only wires them up.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Result, bail};
use celeiro_storage::workerd::{CRON_CLASS, D1_CLASS, KV_CLASS, QUEUES_CLASS, class_unique_key, workflow_namespace_key};
use celeiro_storage::{ModuleKind, SysAccess, WorkerManifest, WorkflowBinding, version_timestamp};
use serde_json::json;

/// A worker as materialized on disk for one generation.
pub struct LocalWorker<'a> {
    pub manifest: &'a WorkerManifest,
    /// Main module path relative to the config file. The manifest's other
    /// modules are beside it, at their names.
    pub module_path: String,
    /// Absolute path of the unix socket workerd listens on for this worker.
    pub socket: &'a Path,
    /// The directory holding the worker's asset files, if it has assets.
    pub assets_dir: Option<&'a Path>,
}

/// Node-local paths the config refers to.
#[derive(Debug, Default, Clone, Copy)]
pub struct RenderPaths<'a> {
    /// SYS API socket that refuses writes.
    pub sys_read: Option<&'a Path>,
    /// SYS API socket that allows deploys.
    pub sys_admin: Option<&'a Path>,
    /// celeiro's trace collector: when set, workerd exports every
    /// invocation's spans to it (`tracing.otlp`).
    pub telemetry: Option<&'a Path>,
}

/// File name of the `celeiro:sys` wrapper module inside a generation dir.
pub const SYS_MODULE_FILE: &str = "celeiro-sys.js";
/// Source of the `celeiro:sys` wrapper module.
pub const SYS_MODULE_SOURCE: &str = include_str!("sys.js");

/// The disk service holding each instance's copy of its Durable Objects.
/// workerd's cluster mode requires this name.
pub const DO_STORAGE: &str = "do-storage";

/// Compatibility date for workerd's bundled Workers.
const BUNDLED_DATE: &str = "2026-12-01";

const R2: &str = "celeiro-r2";
const KV: &str = "celeiro-kv";
const D1: &str = "celeiro-d1";
const QUEUES: &str = "celeiro-queues";
const CRON: &str = "celeiro-cron";
const RATELIMIT: &str = "celeiro-ratelimit";
/// The engine running a worker's Workflows: `celeiro-workflows:<worker>`.
const WORKFLOWS: &str = "celeiro-workflows";
/// The flag workerd's Workflows engine takes to report a step's
/// NonRetryableError message as the worker's own flags ask.
const PRESERVE_NON_RETRYABLE: &str = "workflows_preserve_non_retryable_error_message";
const REPLACE_NON_RETRYABLE: &str = "workflows_replace_non_retryable_error_message";

/// The assets service of `worker`, which its socket serves when it has
/// assets: `celeiro-assets:<worker>`, a name no worker can take.
fn assets_service(worker: &str) -> String {
    format!("celeiro-assets:{worker}")
}

/// The service workerd exports traces to.
const TELEMETRY: &str = "celeiro-telemetry";

/// The environment variable workerd reads secret `name` of `worker` from.
/// The config names it, the same on every node; each node passes the value
/// to its workerd process, so values are never written to disk.
pub fn secret_env(worker: &str, name: &str) -> String {
    let hex: String = worker.bytes().map(|b| format!("{b:02x}")).collect();
    format!("CELEIRO_SECRET_{hex}_{name}")
}

fn sys_service(access: SysAccess) -> String {
    format!("celeiro-sys:{}", access.as_str())
}

/// A designator for a bundled service with JSON props.
fn with_props(service: &str, props: serde_json::Value) -> String {
    format!(
        "(name = {}, props = (json = {}))",
        q(service),
        q(&props.to_string())
    )
}

fn workflows_engine(worker: &str) -> String {
    format!("{WORKFLOWS}:{worker}")
}

/// A Workflow's API for the engine of `worker`.
fn workflow_api(worker: &str, workflow: &str) -> String {
    format!(
        "(name = {}, entrypoint = \"WorkflowBinding\", props = (json = {}))",
        q(&workflows_engine(worker)),
        q(&json!({ "workflow": workflow }).to_string())
    )
}

/// The Workflows `m` runs: those it defines, unless another worker took the name.
fn owned<'a>(m: &'a WorkerManifest, owner: &BTreeMap<&str, &str>) -> Vec<&'a WorkflowBinding> {
    m.workflows
        .iter()
        .filter(|wf| owner.get(wf.name.as_str()) == Some(&m.name.as_str()))
        .collect()
}

pub fn render(workers: &[LocalWorker<'_>], paths: RenderPaths<'_>) -> Result<String> {
    let mut services = String::new();
    let mut sockets = String::new();
    let mut defs = String::new();
    let manifests: Vec<&WorkerManifest> = workers.iter().map(|w| w.manifest).collect();

    // Durable Object classes each worker must export: those it declares
    // (exports, migrations) and those any binding names.
    let names: BTreeSet<&str> = manifests.iter().map(|m| m.name.as_str()).collect();
    let mut bound: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for m in &manifests {
        for b in &m.durable_objects {
            let owner = b.owner(&m.name);
            if !names.contains(owner) {
                bail!(
                    "worker {}: binding {} needs worker {owner}, which is not deployed",
                    m.name,
                    b.binding
                );
            }
            bound.entry(owner).or_default().insert(&b.class);
        }
    }
    let classes: BTreeMap<&str, Vec<(&str, &str)>> = manifests
        .iter()
        .map(|m| {
            let b = bound.get(m.name.as_str()).into_iter().flatten().copied();
            (m.name.as_str(), m.exported_classes(b))
        })
        .filter(|(_, c)| !c.is_empty())
        .collect();

    // SYS: celeiro's own API, over unix sockets.
    let mut grants: Vec<SysAccess> = manifests.iter().filter_map(|m| m.sys).collect();
    grants.sort_by_key(|a| a.as_str());
    grants.dedup();
    for access in &grants {
        let sock = match access {
            SysAccess::Read => paths.sys_read,
            SysAccess::Admin => paths.sys_admin,
        };
        let Some(sock) = sock.and_then(|p| p.to_str()) else {
            bail!("SYS bindings need the SYS service sockets")
        };
        writeln!(
            services,
            "    (name = {}, external = (address = {}, http = ())),",
            q(&sys_service(*access)),
            q(&format!("unix:{sock}"))
        )?;
    }

    // workerd's bundled Workers, only when some worker uses them.
    let uses = |f: fn(&WorkerManifest) -> bool| manifests.iter().any(|m| f(m));
    if uses(|m| !m.r2_buckets.is_empty()) {
        let objects = format!("{R2}-objects");
        bundled(
            &mut services,
            &mut defs,
            R2,
            "r2",
            &[],
            None,
            &[format!("(name = \"BLOBS\", service = {})", q(&objects))],
        )?;
        writeln!(services, "    (name = {}, bucket = (path = \"r2\")),", q(&objects))?;
    }
    if uses(|m| !m.kv_namespaces.is_empty()) {
        let blobs = format!("{KV}-blobs");
        bundled(
            &mut services,
            &mut defs,
            KV,
            "kv",
            &[],
            Some(KV_CLASS),
            &[
                "(name = \"SHARD\", durableObjectNamespace = \"KVNamespace\")".into(),
                format!("(name = \"BLOBS\", service = {})", q(&blobs)),
                "(name = \"CLUSTERED\", json = \"true\")".into(),
            ],
        )?;
        writeln!(services, "    (name = {}, bucket = (path = \"kv\")),", q(&blobs))?;
    }
    if uses(|m| !m.d1_databases.is_empty()) {
        bundled(
            &mut services,
            &mut defs,
            D1,
            "d1",
            &[],
            Some(D1_CLASS),
            &["(name = \"DATABASE\", durableObjectNamespace = \"D1Database\")".into()],
        )?;
    }
    if uses(|m| !m.queues.is_empty() || !m.queue_consumers.is_empty()) {
        let mut consumers = serde_json::Map::new();
        let mut bindings = vec![
            "(name = \"SHARD\", durableObjectNamespace = \"QueueShard\")".to_string(),
            "(name = \"CLUSTERED\", json = \"true\")".into(),
        ];
        for m in manifests.iter().filter(|m| !m.queue_consumers.is_empty()) {
            for c in &m.queue_consumers {
                if consumers.contains_key(&c.queue) {
                    tracing::warn!(queue = %c.queue, worker = %m.name, "queue already has a consumer; ignoring");
                    continue;
                }
                let mut o = serde_json::Map::new();
                o.insert("consumer".into(), m.name.clone().into());
                for (k, x) in [
                    ("maxBatchSize", c.max_batch_size),
                    ("maxBatchTimeout", c.max_batch_timeout),
                    ("maxRetries", c.max_retries),
                    ("retryDelay", c.retry_delay),
                    ("maxConcurrency", c.max_concurrency),
                ] {
                    if let Some(x) = x {
                        o.insert(k.into(), x.into());
                    }
                }
                if let Some(d) = &c.dead_letter_queue {
                    o.insert("deadLetterQueue".into(), d.clone().into());
                }
                consumers.insert(c.queue.clone(), o.into());
            }
            bindings.push(format!("(name = {}, service = {})", q(&m.name), q(&m.name)));
        }
        bindings.push(format!(
            "(name = \"CONSUMERS\", json = {})",
            q(&serde_json::Value::Object(consumers).to_string())
        ));
        bundled(
            &mut services,
            &mut defs,
            QUEUES,
            "queues",
            &["service_binding_extra_handlers"],
            Some(QUEUES_CLASS),
            &bindings,
        )?;
    }
    if uses(|m| !m.crons.is_empty()) {
        let mut crons = serde_json::Map::new();
        let mut bindings =
            vec!["(name = \"SCHEDULE\", durableObjectNamespace = \"Schedule\")".to_string()];
        for m in manifests.iter().filter(|m| !m.crons.is_empty()) {
            crons.insert(m.name.clone(), json!(m.crons));
            bindings.push(format!("(name = {}, service = {})", q(&m.name), q(&m.name)));
        }
        bindings.push(format!(
            "(name = \"CRONS\", json = {})",
            q(&serde_json::Value::Object(crons).to_string())
        ));
        bundled(
            &mut services,
            &mut defs,
            CRON,
            "cron",
            &["service_binding_extra_handlers"],
            Some(CRON_CLASS),
            &bindings,
        )?;
    }

    if uses(|m| !m.ratelimits.is_empty()) {
        // Counts live in this isolate: per node, like Cloudflare's per location.
        bundled(&mut services, &mut defs, RATELIMIT, "ratelimit", &[], None, &[])?;
    }

    // Workflows: each worker defining some gets its own engine, as workerd's
    // wrangler path does. Their names are cluster-wide; deploys refuse a
    // name another worker owns, and a duplicate that slips through is left
    // to the worker first in name order.
    let mut workflow_owner: BTreeMap<&str, &str> = BTreeMap::new();
    for m in &manifests {
        for wf in &m.workflows {
            if let Some(owner) = workflow_owner.get(wf.name.as_str()) {
                tracing::warn!(workflow = %wf.name, worker = %m.name, owner = %owner, "workflow already defined by another worker; ignoring");
                continue;
            }
            workflow_owner.insert(&wf.name, &m.name);
        }
    }
    for (i, m) in manifests.iter().enumerate() {
        let wfs = owned(m, &workflow_owner);
        if wfs.is_empty() {
            continue;
        }
        let engine = workflows_engine(&m.name);
        let mut config = serde_json::Map::new();
        let mut bindings = Vec::new();
        for wf in &wfs {
            // As workerd's wrangler reader renders them.
            let mut settings = json!({});
            if let Some(steps) = wf.steps {
                settings["steps"] = steps.into();
            }
            if let Some(r) = &wf.retention {
                settings["retention"] = r.clone();
            }
            config.insert(wf.name.clone(), settings);
            bindings.push(format!(
                "(name = {}, durableObjectNamespace = (className = {}, serviceName = {}))",
                q(&format!("workflow:{}", wf.name)),
                q(&workflow_namespace_key(&wf.name)),
                q(&m.name)
            ));
        }
        bindings.push(format!(
            "(name = \"WORKFLOWS\", json = {})",
            q(&serde_json::Value::Object(config).to_string())
        ));
        let flag = |f: &str| m.compatibility_flags.iter().any(|g| g == f);
        let preserve = flag(PRESERVE_NON_RETRYABLE)
            || (m.compatibility_date.as_str() >= "2026-05-14"
                && !flag(REPLACE_NON_RETRYABLE));
        // The engine runs at BUNDLED_DATE, where preserving is the default.
        let flags = if preserve { String::new() } else { q(REPLACE_NON_RETRYABLE) };
        writeln!(services, "    (name = {}, worker = .wf{i}),", q(&engine))?;
        write!(
            defs,
            "\nconst wf{i} :Workerd.Worker = (\n  modules = [ (name = \"workflows.js\", bundled = \"/workerd/workflows.js\") ],\n  compatibilityDate = {},\n  compatibilityFlags = [{flags}],\n  durableObjectStorage = (localDisk = {}),\n  bindings = [{}],\n);\n",
            q(BUNDLED_DATE),
            q(DO_STORAGE),
            bindings.join(", ")
        )?;
    }

    for (i, w) in workers.iter().enumerate() {
        let m = w.manifest;
        validate_date(&m.compatibility_date)?;
        for f in &m.compatibility_flags {
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                bail!("worker {}: invalid compatibility flag {f:?}", m.name);
            }
        }
        let Some(socket) = w.socket.to_str() else {
            bail!("non-utf8 socket path")
        };

        writeln!(services, "    (name = {}, worker = .w{i}),", q(&m.name))?;
        let front = match (&m.assets, w.assets_dir) {
            (Some(a), Some(dir)) => {
                let Some(dir) = dir.to_str() else { bail!("non-utf8 assets path") };
                writeln!(
                    services,
                    "    (name = {}, assets = (path = {}, config = {}, userWorker = {})),",
                    q(&assets_service(&m.name)),
                    q(dir),
                    q(&a.config.to_string()),
                    q(&m.name)
                )?;
                assets_service(&m.name)
            }
            (Some(_), None) => bail!("worker {}: its assets were not materialized", m.name),
            (None, _) => m.name.clone(),
        };
        writeln!(
            sockets,
            "    (name = {}, address = {}, http = (), service = {}),",
            q(&format!("s{i}")),
            q(&format!("unix:{socket}")),
            q(&front)
        )?;
        let flags: Vec<String> = m.compatibility_flags.iter().map(|f| q(f)).collect();
        let mut bindings = Vec::new();
        for (k, v) in &m.vars {
            bindings.push(match v {
                serde_json::Value::String(s) => format!("(name = {}, text = {})", q(k), q(s)),
                other => format!("(name = {}, json = {})", q(k), q(&other.to_string())),
            });
        }
        for name in m.secrets.iter().flat_map(|r| &r.names) {
            bindings.push(format!(
                "(name = {}, fromEnvironment = {})",
                q(name),
                q(&secret_env(&m.name, name))
            ));
        }
        for b in &m.r2_buckets {
            bindings.push(format!(
                "(name = {}, r2Bucket = {})",
                q(&b.binding),
                with_props(R2, json!({ "bucket": b.bucket }))
            ));
        }
        for b in &m.kv_namespaces {
            bindings.push(format!(
                "(name = {}, kvNamespace = {})",
                q(&b.binding),
                with_props(KV, json!({ "namespace": b.namespace }))
            ));
        }
        for b in &m.durable_objects {
            bindings.push(format!(
                "(name = {}, durableObjectNamespace = (className = {}, serviceName = {}))",
                q(&b.binding),
                q(&b.class),
                q(b.owner(&m.name))
            ));
        }
        for b in &m.d1_databases {
            bindings.push(format!(
                "(name = {}, wrapped = (moduleName = \"cloudflare-internal:d1-api\", innerBindings = [(name = \"fetcher\", service = {})]))",
                q(&b.binding),
                with_props(D1, json!({ "database": b.database }))
            ));
        }
        for b in &m.queues {
            bindings.push(format!(
                "(name = {}, queue = {})",
                q(&b.binding),
                with_props(QUEUES, json!({ "queue": b.queue }))
            ));
        }
        for b in &m.ratelimits {
            bindings.push(format!(
                "(name = {}, service = (name = {}, entrypoint = \"RateLimit\", props = (json = {})))",
                q(&b.binding),
                q(RATELIMIT),
                q(&json!({ "namespace": b.namespace, "limit": b.limit, "period": b.period }).to_string())
            ));
        }
        let wfs = owned(m, &workflow_owner);
        for wf in &wfs {
            bindings.push(format!(
                "(name = {}, wrapped = (moduleName = \"cloudflare-internal:workflows-api\", innerBindings = [(name = \"fetcher\", service = {})]))",
                q(&wf.binding),
                workflow_api(&m.name, &wf.name)
            ));
        }
        for b in &m.services {
            if !names.contains(b.service.as_str()) {
                // Deploys check the target exists; it was deleted since.
                tracing::warn!(worker = %m.name, binding = %b.binding, service = %b.service, "service binding to a worker that is not deployed; leaving it out");
                continue;
            }
            let mut d = format!("(name = {}", q(&b.service));
            if let Some(e) = &b.entrypoint {
                write!(d, ", entrypoint = {}", q(e))?;
            }
            if let Some(p) = &b.props {
                write!(d, ", props = (json = {})", q(&p.to_string()))?;
            }
            bindings.push(format!("(name = {}, service = {d}))", q(&b.binding)));
        }
        for b in &m.worker_loaders {
            bindings.push(format!("(name = {}, workerLoader = ())", q(&b.binding)));
        }
        if let Some(b) = &m.version_metadata {
            let meta = json!({ "id": m.version, "tag": "", "timestamp": version_timestamp(&m.version).unwrap_or_default() });
            bindings.push(format!("(name = {}, json = {})", q(b), q(&meta.to_string())));
        }
        if let Some(b) = m.assets.as_ref().and_then(|a| a.binding.as_ref()) {
            bindings.push(format!(
                "(name = {}, service = (name = {}, entrypoint = \"AssetWorker\"))",
                q(b),
                q(&assets_service(&m.name))
            ));
        }
        if let Some(access) = m.sys {
            bindings.push(format!(
                "(name = \"SYS\", wrapped = (moduleName = \"celeiro:sys\", innerBindings = [(name = \"api\", service = {})]))",
                q(&sys_service(access))
            ));
        }
        let actors = match classes.get(m.name.as_str()) {
            Some(cs) => {
                let ns: Vec<String> = cs
                    .iter()
                    .map(|(c, key)| {
                        format!(
                            "(className = {}, uniqueKey = {}, enableSql = true)",
                            q(c),
                            q(&class_unique_key(&m.name, key))
                        )
                    })
                    .collect();
                format!(
                    "  durableObjectNamespaces = [{}],\n  durableObjectStorage = (localDisk = {}),\n",
                    ns.join(", "),
                    q(DO_STORAGE)
                )
            }
            None if !wfs.is_empty() => {
                format!("  durableObjectStorage = (localDisk = {}),\n", q(DO_STORAGE))
            }
            None => String::new(),
        };
        let engine = if wfs.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = wfs
                .iter()
                .map(|wf| {
                    format!(
                        "(className = {}, name = {}, bindingService = {})",
                        q(&wf.class),
                        q(&wf.name),
                        workflow_api(&m.name, &wf.name)
                    )
                })
                .collect();
            format!(
                "  workflowsEngine = (actorClass = (name = {}, entrypoint = \"Engine\"), workflows = [{}]),\n",
                q(&workflows_engine(&m.name)),
                list.join(", ")
            )
        };
        let dir = w.module_path.rsplit_once('/').map_or("", |(d, _)| d);
        let mut modules = vec![format!("(name = {}, esModule = embed {})", q(&m.main_module), q(&w.module_path))];
        for x in &m.modules {
            let kind = match x.kind {
                ModuleKind::EsModule => "esModule",
                ModuleKind::CommonJs => "commonJsModule",
                ModuleKind::Text => "text",
                ModuleKind::Data => "data",
                ModuleKind::Wasm => "wasm",
            };
            let path = if dir.is_empty() { x.name.clone() } else { format!("{dir}/{}", x.name) };
            modules.push(format!("(name = {}, {kind} = embed {})", q(&x.name), q(&path)));
        }
        write!(
            defs,
            "\nconst w{i} :Workerd.Worker = (\n  modules = [ {} ],\n  compatibilityDate = {},\n  compatibilityFlags = [{}],\n{actors}{engine}  bindings = [{}],\n);\n",
            modules.join(", "),
            q(&m.compatibility_date),
            flags.join(", "),
            bindings.join(", ")
        )?;
    }
    writeln!(
        services,
        "    (name = {}, disk = (writable = true)),",
        q(DO_STORAGE)
    )?;
    let mut trace_config = String::new();
    if let Some(sock) = paths.telemetry {
        let Some(sock) = sock.to_str() else {
            bail!("non-utf8 telemetry socket path")
        };
        writeln!(
            services,
            "    (name = {}, external = (address = {}, http = ())),",
            q(TELEMETRY),
            q(&format!("unix:{sock}"))
        )?;
        // Batched about once a second; workerd drops exports rather than
        // slowing requests when the collector falls behind.
        trace_config = format!("  tracing = (otlp = {}, protocol = httpJson, batchDelay = 1000),\n", q(TELEMETRY));
    }

    let extensions = if grants.is_empty() {
        String::new()
    } else {
        format!(
            "  extensions = [ (modules = [ (name = \"celeiro:sys\", internal = true, esModule = embed {}) ]) ],\n",
            q(SYS_MODULE_FILE)
        )
    };
    Ok(format!(
        "# generated by celeiro — do not edit\nusing Workerd = import \"/workerd/workerd.capnp\";\n\nconst config :Workerd.Config = (\n  services = [\n{services}  ],\n  sockets = [\n{sockets}  ],\n{extensions}{trace_config});\n{defs}"
    ))
}

/// One of workerd's bundled Workers (`/workerd/<module>.js`), with its
/// Durable Object class if it has one.
fn bundled(
    services: &mut String,
    defs: &mut String,
    name: &str,
    module: &str,
    flags: &[&str],
    class: Option<&str>,
    bindings: &[String],
) -> Result<()> {
    // capnp constant names must be camelCase: celeiro-r2 → celeiroR2.
    let ident: String = name
        .split('-')
        .enumerate()
        .map(|(i, p)| match i {
            0 => p.to_string(),
            _ => p[..1].to_uppercase() + &p[1..],
        })
        .collect();
    writeln!(services, "    (name = {}, worker = .{ident}),", q(name))?;
    let actors = match class {
        Some(c) => format!(
            "  durableObjectNamespaces = [(className = {}, uniqueKey = {}, enableSql = true)],\n  durableObjectStorage = (localDisk = {}),\n",
            q(c),
            q(c),
            q(DO_STORAGE)
        ),
        None => String::new(),
    };
    let flags: Vec<String> = flags.iter().map(|f| q(f)).collect();
    write!(
        defs,
        "\nconst {ident} :Workerd.Worker = (\n  modules = [ (name = {}, bundled = {}) ],\n  compatibilityDate = {},\n  compatibilityFlags = [{}],\n{actors}  bindings = [{}],\n);\n",
        q(&format!("{module}.js")),
        q(&format!("/workerd/{module}.js")),
        q(BUNDLED_DATE),
        flags.join(", "),
        bindings.join(", ")
    )?;
    Ok(())
}

fn q(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn validate_date(d: &str) -> Result<()> {
    let b = d.as_bytes();
    let ok = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if !ok {
        bail!("invalid compatibility date {d:?}, expected YYYY-MM-DD");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use celeiro_storage::SecretsRef;
    use celeiro_storage::wrangler::Wrangler;
    use std::path::PathBuf;

    fn manifest(name: &str) -> WorkerManifest {
        WorkerManifest {
            name: name.into(),
            version: "v1".into(),
            hosts: vec![format!("{name}.localhost")],
            main_module: "worker.js".into(),
            compatibility_date: "2026-12-01".into(),
            compatibility_flags: vec!["nodejs_compat".into()],
            ..Default::default()
        }
    }

    /// A worker whose bindings come from a wrangler config's fields.
    fn wrangler(name: &str, fields: &str) -> WorkerManifest {
        let mut m = manifest(name);
        let cfg = format!(r#"{{ "compatibility_date": "2026-12-01", "compatibility_flags": ["nodejs_compat"], {fields} }}"#);
        Wrangler::parse(&cfg).unwrap().apply(&mut m).unwrap();
        m
    }

    fn one(m: &WorkerManifest) -> Result<String> {
        let s = PathBuf::from("/d/s/0.sock");
        render(
            &[LocalWorker {
                manifest: m,
                module_path: "workers/a/worker.js".into(),
                socket: &s,
                assets_dir: None,
            }],
            RenderPaths::default(),
        )
    }

    #[test]
    fn renders_ratelimits_and_workflows() {
        let plain = one(&manifest("a")).unwrap();
        assert!(!plain.contains(RATELIMIT) && !plain.contains(WORKFLOWS));
        let m = wrangler(
            "a",
            r#""ratelimits": [{ "name": "LIMIT", "namespace_id": "api", "simple": { "limit": 5, "period": 10 } }],
               "workflows": [{ "binding": "FLOW", "name": "signup", "class_name": "Signup", "limits": { "steps": 7 } }]"#,
        );
        let c = one(&m).unwrap();
        assert!(c.contains(r#"(name = "WORKFLOWS", json = "{\"signup\":{\"steps\":7}}")"#), "{c}");
        assert!(c.contains("bundled = \"/workerd/ratelimit.js\""));
        assert!(c.contains("entrypoint = \"RateLimit\""));
        assert!(c.contains(r#"{\"limit\":5,\"namespace\":\"api\",\"period\":10}"#), "{c}");
        assert!(c.contains("bundled = \"/workerd/workflows.js\""));
        assert!(c.contains("(name = \"celeiro-workflows:a\", worker = .wf0)"));
        assert!(c.contains("className = \"miniflare-workflows-signup\", serviceName = \"a\""));
        assert!(c.contains("workflowsEngine = (actorClass = (name = \"celeiro-workflows:a\", entrypoint = \"Engine\")"));
        assert!(c.contains("moduleName = \"cloudflare-internal:workflows-api\""));
        // Workflow instances need storage even without Durable Objects.
        assert!(c.contains("durableObjectStorage"));
    }

    #[test]
    fn a_workflow_name_runs_on_one_worker() {
        let a = wrangler("a", r#""workflows": [{ "binding": "F", "name": "flow", "class_name": "A" }]"#);
        let b = wrangler("b", r#""workflows": [{ "binding": "F", "name": "flow", "class_name": "B" }]"#);
        let s = PathBuf::from("/d/s/0.sock");
        let c = render(
            &[
                LocalWorker { manifest: &a, module_path: "a.js".into(), socket: &s, assets_dir: None },
                LocalWorker { manifest: &b, module_path: "b.js".into(), socket: &s, assets_dir: None },
            ],
            RenderPaths::default(),
        )
        .unwrap();
        assert_eq!(c.matches("miniflare-workflows-flow").count(), 1);
        assert!(!c.contains("celeiro-workflows:b"));
    }

    #[test]
    fn renders_one_service_and_socket_per_worker() {
        let (a, b) = (manifest("a"), manifest("b"));
        let (sa, sb) = (PathBuf::from("/d/s/0.sock"), PathBuf::from("/d/s/1.sock"));
        let out = render(
            &[
                LocalWorker {
                    manifest: &a,
                    module_path: "workers/a/worker.js".into(),
                    socket: &sa,
                    assets_dir: None,
                },
                LocalWorker {
                    manifest: &b,
                    module_path: "workers/b/worker.js".into(),
                    socket: &sb,
                    assets_dir: None,
                },
            ],
            RenderPaths::default(),
        )
        .unwrap();
        assert!(out.contains(r#"(name = "a", worker = .w0),"#));
        assert!(out.contains(r#"address = "unix:/d/s/1.sock", http = (), service = "b""#));
        assert!(out.contains(r#"esModule = embed "workers/b/worker.js""#));
        assert!(out.contains(r#"compatibilityFlags = ["nodejs_compat"]"#));
        assert!(out.contains(r#"(name = "do-storage", disk = (writable = true)),"#));
        assert!(!out.contains("bundled"), "no storage, no bundled workers:\n{out}");
    }

    #[test]
    fn rejects_bad_input() {
        let mut m = manifest("a");
        m.compatibility_date = "tomorrow".into();
        assert!(one(&m).is_err());
        let mut m = manifest("a");
        m.compatibility_flags = vec!["x\"]".into()];
        assert!(one(&m).is_err());
        let m = wrangler(
            "a",
            r#""durable_objects": { "bindings": [{ "name": "R", "class_name": "Room", "script_name": "nope" }] }"#,
        );
        assert!(one(&m).is_err(), "class owner must be deployed");
    }

    #[test]
    fn renders_storage_bindings_on_bundled_workers() {
        let m = wrangler(
            "app",
            r#""r2_buckets": [{ "binding": "FILES", "bucket_name": "photos" }],
               "kv_namespaces": [{ "binding": "CACHE", "id": "sessions" }],
               "d1_databases": [{ "binding": "DB", "database_id": "main" }],
               "durable_objects": { "bindings": [{ "name": "ROOMS", "class_name": "Room" }] },
               "queues": { "producers": [{ "binding": "JOBS", "queue": "jobs" }],
                           "consumers": [{ "queue": "jobs", "max_retries": 5 }] },
               "triggers": { "crons": ["*/5 * * * *"] },
               "vars": { "GREETING": "hi \"there\"", "LIMITS": { "max": 3 } }"#,
        );
        let out = one(&m).unwrap();
        for want in [
            r#"(name = "FILES", r2Bucket = (name = "celeiro-r2", props = (json = "{\"bucket\":\"photos\"}")))"#,
            r#"(name = "celeiro-r2-objects", bucket = (path = "r2")),"#,
            r#"(name = "CACHE", kvNamespace = (name = "celeiro-kv", props = (json = "{\"namespace\":\"sessions\"}")))"#,
            r#"wrapped = (moduleName = "cloudflare-internal:d1-api", innerBindings = [(name = "fetcher", service = (name = "celeiro-d1", props = (json = "{\"database\":\"main\"}")))])"#,
            r#"(name = "ROOMS", durableObjectNamespace = (className = "Room", serviceName = "app"))"#,
            r#"durableObjectNamespaces = [(className = "Room", uniqueKey = "app-Room", enableSql = true)]"#,
            r#"(name = "JOBS", queue = (name = "celeiro-queues", props = (json = "{\"queue\":\"jobs\"}")))"#,
            r#"(name = "CONSUMERS", json = "{\"jobs\":{\"consumer\":\"app\",\"maxRetries\":5}}")"#,
            r#"(name = "CRONS", json = "{\"app\":[\"*/5 * * * *\"]}")"#,
            r#"bundled = "/workerd/d1.js""#,
            r#"(className = "QueueShard", uniqueKey = "QueueShard""#,
            r#"(name = "GREETING", text = "hi \"there\"")"#,
            r#"(name = "LIMITS", json = "{\"max\":3}")"#,
        ] {
            assert!(out.contains(want), "missing {want}\n{out}");
        }
    }

    #[test]
    fn cross_worker_durable_objects_live_with_their_class() {
        let chat = wrangler("chat", r#""durable_objects": { "bindings": [{ "name": "ROOMS", "class_name": "Room" }] }"#);
        let bot = wrangler(
            "bot",
            r#""durable_objects": { "bindings": [{ "name": "ROOMS", "class_name": "Room", "script_name": "chat" }] }"#,
        );
        let s = PathBuf::from("/s");
        let lw = |m| LocalWorker { manifest: m, module_path: "x.js".into(), socket: &s, assets_dir: None };
        let out = render(&[lw(&bot), lw(&chat)], RenderPaths::default()).unwrap();
        assert_eq!(out.matches("uniqueKey = \"chat-Room\"").count(), 1, "{out}");
        assert_eq!(out.matches("serviceName = \"chat\"").count(), 2);
    }

    #[test]
    fn renders_sys_only_for_granted_workers() {
        let mut dash = manifest("dash");
        dash.sys = Some(SysAccess::Admin);
        let mut metrics = manifest("metrics");
        metrics.sys = Some(SysAccess::Read);
        let app = manifest("app");
        let s = PathBuf::from("/d/s/0.sock");
        let (rd, ad) = (
            PathBuf::from("/d/sys-read.sock"),
            PathBuf::from("/d/sys-admin.sock"),
        );
        let lw = |m| LocalWorker { manifest: m, module_path: "a.js".into(), socket: &s, assets_dir: None };
        let w = [lw(&dash), lw(&metrics), lw(&app)];
        assert!(render(&w, RenderPaths::default()).is_err(), "sys needs sockets");
        let out = render(&w, RenderPaths { sys_read: Some(&rd), sys_admin: Some(&ad), ..Default::default() }).unwrap();
        assert!(out.contains(r#"(name = "celeiro-sys:admin", external = (address = "unix:/d/sys-admin.sock", http = ())),"#), "{out}");
        assert!(out.contains(r#"(name = "celeiro-sys:read", external = (address = "unix:/d/sys-read.sock", http = ())),"#));
        assert!(out.contains(r#"esModule = embed "celeiro-sys.js""#));
        assert_eq!(out.matches("wrapped = ").count(), 2, "app gets no SYS:\n{out}");
        let no_sys = render(&w[2..], RenderPaths::default()).unwrap();
        assert!(!no_sys.contains("extensions"));
    }

    #[test]
    fn exports_traces_only_with_a_collector() {
        let m = manifest("a");
        let off = one(&m).unwrap();
        assert!(!off.contains("tracing"), "{off}");
        let sock = PathBuf::from("/d/w.sock");
        let t = PathBuf::from("/d/telemetry.sock");
        let w = vec![LocalWorker { manifest: &m, module_path: "a.js".into(), socket: &sock, assets_dir: None }];
        let on = render(&w, RenderPaths { telemetry: Some(&t), ..Default::default() }).unwrap();
        assert!(on.contains(r#"(name = "celeiro-telemetry", external = (address = "unix:/d/telemetry.sock", http = ())),"#), "{on}");
        assert!(on.contains(r#"tracing = (otlp = "celeiro-telemetry", protocol = httpJson, batchDelay = 1000),"#), "{on}");
    }

    #[test]
    fn secrets_come_from_the_environment() {
        let mut m = manifest("my-app");
        m.secrets = Some(SecretsRef { id: "x".into(), names: vec!["API_KEY".into()] });
        let out = one(&m).unwrap();
        assert!(out.contains(r#"(name = "API_KEY", fromEnvironment = "CELEIRO_SECRET_6d792d617070_API_KEY")"#), "{out}");
        assert_eq!(secret_env("my-app", "API_KEY"), "CELEIRO_SECRET_6d792d617070_API_KEY");
    }

    #[test]
    fn renders_services_loaders_metadata_classes_modules_and_assets() {
        let mut backend = wrangler(
            "backend",
            r#""migrations": [{ "tag": "v1", "new_sqlite_classes": ["User"] },
                              { "tag": "v2", "renamed_classes": [{ "from": "User", "to": "Member" }] }],
               "worker_loaders": [{ "binding": "LOADER" }],
               "version_metadata": { "binding": "META" }"#,
        );
        backend.version = "01a250ec-7ce0-7182-b2f2-6acac8a393fd".into();
        backend.modules = vec![celeiro_storage::Module { name: "lib/add.wasm".into(), kind: ModuleKind::Wasm }];
        let mut router = wrangler(
            "router",
            r#""services": [{ "binding": "API", "service": "backend", "entrypoint": "Api", "props": { "t": 1 } },
                            { "binding": "GONE", "service": "deleted" }]"#,
        );
        router.assets = Some(celeiro_storage::Assets {
            binding: Some("ASSETS".into()),
            config: json!({ "not_found_handling": "single-page-application" }),
            files: 3,
        });
        let (s, dir) = (PathBuf::from("/d/s/0.sock"), PathBuf::from("/d/assets/router/v1"));
        let lw = |m, assets_dir| LocalWorker { manifest: m, module_path: "workers/x/index.js".into(), socket: &s, assets_dir };
        assert!(render(&[lw(&router, None)], RenderPaths::default()).is_err(), "assets need their files");
        let out = render(&[lw(&backend, None), lw(&router, Some(&dir))], RenderPaths::default()).unwrap();
        for want in [
            r#"durableObjectNamespaces = [(className = "Member", uniqueKey = "backend-User", enableSql = true)]"#,
            r#"(name = "LOADER", workerLoader = ())"#,
            r#"(name = "META", json = "{\"id\":\"01a250ec-7ce0-7182-b2f2-6acac8a393fd\",\"tag\":\"\",\"timestamp\":\"2026-"#,
            r#"(name = "lib/add.wasm", wasm = embed "workers/x/lib/add.wasm")"#,
            r#"(name = "API", service = (name = "backend", entrypoint = "Api", props = (json = "{\"t\":1}")))"#,
            r#"(name = "celeiro-assets:router", assets = (path = "/d/assets/router/v1", config = "{\"not_found_handling\":\"single-page-application\"}", userWorker = "router")),"#,
            r#"(name = "ASSETS", service = (name = "celeiro-assets:router", entrypoint = "AssetWorker"))"#,
            r#"http = (), service = "celeiro-assets:router"),"#,
        ] {
            assert!(out.contains(want), "missing {want}\n{out}");
        }
        assert!(!out.contains("GONE"), "a binding to a worker that is gone is left out");
    }

    #[test]
    fn quoting() {
        assert_eq!(q(r#"a"b\c"#), r#""a\"b\\c""#);
    }
}
