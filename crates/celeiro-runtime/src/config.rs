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
use celeiro_storage::{SysAccess, WorkerManifest};
use serde_json::json;

/// A worker as materialized on disk for one generation.
pub struct LocalWorker<'a> {
    pub manifest: &'a WorkerManifest,
    /// Module path relative to the config file.
    pub module_path: String,
    /// Absolute path of the unix socket workerd listens on for this worker.
    pub socket: &'a Path,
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

/// The service workerd exports traces to.
const TELEMETRY: &str = "celeiro-telemetry";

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

/// Durable Object namespace key of a user class. Bundled Workers use
/// `celeiro.<x>`, which no worker name can produce.
fn unique_key(worker: &str, class: &str) -> String {
    format!("{worker}-{class}")
}

pub fn render(workers: &[LocalWorker<'_>], paths: RenderPaths<'_>) -> Result<String> {
    let mut services = String::new();
    let mut sockets = String::new();
    let mut defs = String::new();
    let manifests: Vec<&WorkerManifest> = workers.iter().map(|w| w.manifest).collect();

    // Durable Object classes each worker must export, from every binding.
    let names: BTreeSet<&str> = manifests.iter().map(|m| m.name.as_str()).collect();
    let mut classes: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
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
            classes.entry(owner).or_default().insert(&b.class);
        }
    }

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
            Some("KVNamespace"),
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
            Some("D1Database"),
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
            Some("QueueShard"),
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
            Some("Schedule"),
            &bindings,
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
        writeln!(
            sockets,
            "    (name = {}, address = {}, http = (), service = {}),",
            q(&format!("s{i}")),
            q(&format!("unix:{socket}")),
            q(&m.name)
        )?;
        let flags: Vec<String> = m.compatibility_flags.iter().map(|f| q(f)).collect();
        let mut bindings = Vec::new();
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
                    .map(|c| {
                        format!(
                            "(className = {}, uniqueKey = {}, enableSql = true)",
                            q(c),
                            q(&unique_key(&m.name, c))
                        )
                    })
                    .collect();
                format!(
                    "  durableObjectNamespaces = [{}],\n  durableObjectStorage = (localDisk = {}),\n",
                    ns.join(", "),
                    q(DO_STORAGE)
                )
            }
            None => String::new(),
        };
        write!(
            defs,
            "\nconst w{i} :Workerd.Worker = (\n  modules = [ (name = {}, esModule = embed {}) ],\n  compatibilityDate = {},\n  compatibilityFlags = [{}],\n{actors}  bindings = [{}],\n);\n",
            q(&m.main_module),
            q(&w.module_path),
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
            q(&format!("celeiro.{module}")),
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
    use celeiro_storage::{
        D1Binding, DurableObjectBinding, KvNamespaceBinding, QueueBinding, QueueConsumer,
        R2BucketBinding,
    };
    use std::path::PathBuf;

    fn manifest(name: &str) -> WorkerManifest {
        WorkerManifest {
            name: name.into(),
            version: "v1".into(),
            hosts: vec![format!("{name}.localhost")],
            main_module: "worker.js".into(),
            compatibility_date: "2026-12-01".into(),
            compatibility_flags: vec!["nodejs_compat".into()],
            r2_buckets: vec![],
            kv_namespaces: vec![],
            durable_objects: vec![],
            d1_databases: vec![],
            queues: vec![],
            queue_consumers: vec![],
            crons: vec![],
            sys: None,
            labels: Default::default(),
        }
    }

    fn one(m: &WorkerManifest) -> Result<String> {
        let s = PathBuf::from("/d/s/0.sock");
        render(
            &[LocalWorker {
                manifest: m,
                module_path: "workers/a/worker.js".into(),
                socket: &s,
            }],
            RenderPaths::default(),
        )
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
                },
                LocalWorker {
                    manifest: &b,
                    module_path: "workers/b/worker.js".into(),
                    socket: &sb,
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
        let mut m = manifest("a");
        m.durable_objects = vec![DurableObjectBinding::parse("R=Room@nope").unwrap()];
        assert!(one(&m).is_err(), "class owner must be deployed");
    }

    #[test]
    fn renders_storage_bindings_on_bundled_workers() {
        let mut m = manifest("app");
        m.r2_buckets = vec![R2BucketBinding::parse("FILES=photos").unwrap()];
        m.kv_namespaces = vec![KvNamespaceBinding::parse("CACHE=sessions").unwrap()];
        m.d1_databases = vec![D1Binding::parse("DB=main").unwrap()];
        m.durable_objects = vec![DurableObjectBinding::parse("ROOMS=Room").unwrap()];
        m.queues = vec![QueueBinding::parse("JOBS=jobs").unwrap()];
        m.queue_consumers = vec![QueueConsumer::parse("jobs,max_retries=5").unwrap()];
        m.crons = vec!["*/5 * * * *".into()];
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
            r#"uniqueKey = "celeiro.queues""#,
        ] {
            assert!(out.contains(want), "missing {want}\n{out}");
        }
    }

    #[test]
    fn cross_worker_durable_objects_live_with_their_class() {
        let mut chat = manifest("chat");
        chat.durable_objects = vec![DurableObjectBinding::parse("ROOMS=Room").unwrap()];
        let mut bot = manifest("bot");
        bot.durable_objects = vec![DurableObjectBinding::parse("ROOMS=Room@chat").unwrap()];
        let s = PathBuf::from("/s");
        let lw = |m| LocalWorker { manifest: m, module_path: "x.js".into(), socket: &s };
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
        let lw = |m| LocalWorker { manifest: m, module_path: "a.js".into(), socket: &s };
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
        let w = vec![LocalWorker { manifest: &m, module_path: "a.js".into(), socket: &sock }];
        let on = render(&w, RenderPaths { telemetry: Some(&t), ..Default::default() }).unwrap();
        assert!(on.contains(r#"(name = "celeiro-telemetry", external = (address = "unix:/d/telemetry.sock", http = ())),"#), "{on}");
        assert!(on.contains(r#"tracing = (otlp = "celeiro-telemetry", protocol = httpJson, batchDelay = 1000),"#), "{on}");
    }

    #[test]
    fn quoting() {
        assert_eq!(q(r#"a"b\c"#), r#""a\"b\\c""#);
    }
}
