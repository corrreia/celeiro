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
use celeiro_storage::{HyperdriveOrigin, ModuleKind, SysAccess, WorkerManifest, WorkflowBinding, durable_object_classes, validate_compatibility_date, version_timestamp, workflow_owners};
use serde_json::json;

use crate::outbound::Outbound;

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

/// What the config refers to besides the workers: node-local sockets, and
/// the network workers reach.
#[derive(Debug, Default, Clone, Copy)]
pub struct RenderOptions<'a> {
    /// SYS API socket that refuses writes.
    pub sys_read: Option<&'a Path>,
    /// SYS API socket that allows deploys.
    pub sys_admin: Option<&'a Path>,
    /// celeiro's trace collector: when set, workerd exports every
    /// invocation's spans to it (`tracing.otlp`).
    pub telemetry: Option<&'a Path>,
    /// workerd's `internet` service; None keeps workerd's default.
    pub outbound: Option<&'a Outbound>,
    /// A config to check the workers outside the cluster: workerd logs JSON
    /// lines with their level (`structuredLogging`), and bucket services
    /// keep their objects on the local disk.
    pub check: bool,
    /// The cluster's resources the workers bind, when some do.
    pub resources: Option<&'a Resources>,
}

/// What workers bind besides each other and workerd's bundled Workers: the
/// cluster's Hyperdrive configs and mTLS certificates (their secrets written
/// beside the config by the node, see [`hyperdrive_password_file`]), the
/// browser Worker, the node's Docker, and the Analytics Engine store's socket.
#[derive(Debug, Default, Clone)]
pub struct Resources {
    pub hyperdrive: BTreeMap<String, HyperdriveOrigin>,
    pub mtls: BTreeSet<String>,
    /// The worker that runs browsers for `browser` bindings.
    pub browser_worker: String,
    pub docker: Option<Docker>,
    /// The socket workerd serves the Analytics Engine store on, which each
    /// dataset's service reaches it through.
    pub analytics_socket: Option<std::path::PathBuf>,
}

/// The node's Docker, for containers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Docker {
    /// e.g. `unix:/var/run/docker.sock`, as workerd takes it.
    pub socket: String,
    /// Names this node's containers, so that its next workerd adopts them.
    pub session: String,
    /// The sidecar workerd puts beside each container for its traffic
    /// (`containerEgressInterceptorImage`, which workerd requires).
    pub egress_image: String,
}

/// The egress sidecar workerd's own tests use.
pub const DEFAULT_EGRESS_IMAGE: &str = "cloudflare/proxy-everything:main";

/// A Hyperdrive config's password, beside the config (workerd takes it in
/// the config, not from its environment): readable by the node's user only,
/// in a generation's directory, which is deleted with it.
pub fn hyperdrive_password_file(id: &str) -> String {
    format!("secrets/hyperdrive-{id}")
}
/// An mTLS certificate's private key and chain, like a Hyperdrive password.
pub fn mtls_key_file(id: &str) -> String {
    format!("secrets/mtls-{id}.key")
}
pub fn mtls_chain_file(id: &str) -> String {
    format!("secrets/mtls-{id}.pem")
}

/// File names of celeiro's own Workers in a generation's directory.
pub const ANALYTICS_MODULE_FILE: &str = "celeiro-analytics.js";
pub const ANALYTICS_MODULE_SOURCE: &str = include_str!("analytics.js");
/// Cloudflare's Analytics Engine SQL, translated to SQLite.
pub const ANALYTICS_SQL_FILE: &str = "celeiro-analytics-sql.js";
pub const ANALYTICS_SQL_SOURCE: &str = include_str!("analytics_sql.js");
pub const BROWSER_MODULE_FILE: &str = "celeiro-browser.js";
pub const BROWSER_MODULE_SOURCE: &str = include_str!("browser.js");
pub use celeiro_storage::DEFAULT_BROWSER_WORKER;

const ANALYTICS: &str = "celeiro-analytics";
const BROWSER: &str = "celeiro-browser";
/// Durable Object class of the Analytics Engine store, and its storage key.
const ANALYTICS_CLASS: &str = "Dataset";
const ANALYTICS_KEY: &str = "celeiro-analytics-Dataset";

fn hyperdrive_service(id: &str) -> String {
    format!("celeiro-hyperdrive:{id}")
}
fn mtls_service(id: &str) -> String {
    format!("celeiro-mtls:{id}")
}
/// workerd names an Analytics Engine binding's dataset after its service.
fn dataset_service(dataset: &str) -> String {
    format!("celeiro-ae:{dataset}")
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

mod bundled;
mod worker;
pub use worker::cache_dir;

/// The config being written: its `services` and `sockets` lists, and the
/// constant definitions (`defs`) they point at.
#[derive(Default)]
struct Out {
    services: String,
    sockets: String,
    defs: String,
}

pub fn render(workers: &[LocalWorker<'_>], paths: RenderOptions<'_>) -> Result<String> {
    let mut out = Out::default();
    let manifests: Vec<&WorkerManifest> = workers.iter().map(|w| w.manifest).collect();
    let names: BTreeSet<&str> = manifests.iter().map(|m| m.name.as_str()).collect();
    check_durable_object_owners(&manifests, &names)?;
    // Durable Object classes each worker must export: those it declares
    // (exports, migrations) and those any binding names.
    let classes = durable_object_classes(&manifests);
    let grants = sys_services(&mut out, &manifests, paths)?;
    bundled::workers(&mut out, &manifests, paths.check)?;
    let workflow_owner = bundled::workflow_engines(&mut out, &manifests)?;
    let empty = Resources::default();
    let res = paths.resources.unwrap_or(&empty);
    resources(&mut out, &manifests, &names, res, paths.outbound)?;
    // Each worker, and whether only workers with admin access to SYS may
    // call it: deploys refuse a call to one from a worker without, but one
    // deployed before would keep it.
    let deployed: BTreeMap<&str, bool> = manifests.iter().map(|m| (m.name.as_str(), celeiro_storage::admins_only(m))).collect();
    for (i, w) in workers.iter().enumerate() {
        worker::define(&mut out, i, w, &deployed, &classes, &workflow_owner, res)?;
    }
    writeln!(
        out.services,
        "    (name = {}, disk = (writable = true)),",
        q(DO_STORAGE)
    )?;
    if let Some(internet) = paths.outbound.and_then(Outbound::service) {
        out.services.push_str(&internet);
    }
    let trace_config = telemetry(&mut out, paths)?;
    let extensions = if grants.is_empty() {
        String::new()
    } else {
        format!(
            "  extensions = [ (modules = [ (name = \"celeiro:sys\", internal = true, esModule = embed {}) ]) ],\n",
            q(SYS_MODULE_FILE)
        )
    };
    let Out { services, sockets, defs } = out;
    let logging = if paths.check { "  structuredLogging = true,\n" } else { "" };
    Ok(format!(
        "# generated by celeiro — do not edit\nusing Workerd = import \"/workerd/workerd.capnp\";\n\nconst config :Workerd.Config = (\n{logging}  services = [\n{services}  ],\n  sockets = [\n{sockets}  ],\n{extensions}{trace_config});\n{defs}"
    ))
}

/// The services behind the bindings to the cluster's resources, each once.
fn resources(out: &mut Out, manifests: &[&WorkerManifest], names: &BTreeSet<&str>, res: &Resources, outbound: Option<&Outbound>) -> Result<()> {
    let hyperdrive: BTreeSet<&str> = manifests.iter().flat_map(|m| &m.hyperdrive).map(|b| b.id.as_str()).collect();
    for id in hyperdrive {
        let Some(o) = res.hyperdrive.get(id) else { continue };
        writeln!(out.services, "    (name = {}, external = (address = {}, tcp = ())),", q(&hyperdrive_service(id)), q(&o.address()))?;
    }
    let mtls: BTreeSet<&str> = manifests.iter().flat_map(|m| &m.mtls_certificates).map(|b| b.certificate.as_str()).collect();
    let default_outbound = Outbound::default();
    let net = outbound.unwrap_or(&default_outbound);
    for id in mtls.into_iter().filter(|id| res.mtls.contains(*id)) {
        out.services.push_str(&net.service_named(&mtls_service(id), Some((&mtls_key_file(id), &mtls_chain_file(id)))));
    }
    let datasets: BTreeSet<&str> = manifests.iter().flat_map(|m| &m.analytics_engine_datasets).map(|b| b.dataset.as_str()).collect();
    if !datasets.is_empty() {
        let Some(sock) = res.analytics_socket.as_deref().and_then(|p| p.to_str()) else {
            bail!("Analytics Engine bindings need the store's socket")
        };
        for d in &datasets {
            writeln!(out.services, "    (name = {}, external = (address = {}, http = ())),", q(&dataset_service(d)), q(&format!("unix:{sock}")))?;
        }
        writeln!(out.sockets, "    (name = \"analytics\", address = {}, http = (), service = {}),", q(&format!("unix:{sock}")), q(ANALYTICS))?;
    }
    // The store also answers SYS's queries, so it runs wherever a worker
    // has a grant, with or without datasets bound.
    if uses_analytics(manifests) {
        writeln!(out.services, "    (name = {}, worker = .celeiroAnalytics),", q(ANALYTICS))?;
        write!(
            out.defs,
            "\nconst celeiroAnalytics :Workerd.Worker = (\n  modules = [ (name = \"analytics.js\", esModule = embed {}), (name = \"sql.js\", esModule = embed {}) ],\n  compatibilityDate = {},\n  compatibilityFlags = [\"nodejs_compat\"],\n  durableObjectNamespaces = [(className = {}, uniqueKey = {}, enableSql = true)],\n  durableObjectStorage = (localDisk = {}),\n  bindings = [(name = \"DATASET\", durableObjectNamespace = {})],\n);\n",
            q(ANALYTICS_MODULE_FILE),
            q(ANALYTICS_SQL_FILE),
            q(BUNDLED_DATE),
            q(ANALYTICS_CLASS),
            q(ANALYTICS_KEY),
            q(DO_STORAGE),
            q(ANALYTICS_CLASS)
        )?;
    }
    if manifests.iter().any(|m| m.browser.is_some()) {
        let target = if names.contains(res.browser_worker.as_str()) {
            format!(", (name = \"BROWSER_WORKER\", service = {})", q(&res.browser_worker))
        } else {
            tracing::warn!(worker = %res.browser_worker, "browser bindings need the browser Worker, which is not deployed; they answer 503");
            String::new()
        };
        writeln!(out.services, "    (name = {}, worker = .celeiroBrowser),", q(BROWSER))?;
        write!(
            out.defs,
            "\nconst celeiroBrowser :Workerd.Worker = (\n  modules = [ (name = \"browser.js\", esModule = embed {}) ],\n  compatibilityDate = {},\n  bindings = [(name = \"WORKER_NAME\", text = {}){target}],\n);\n",
            q(BROWSER_MODULE_FILE),
            q(BUNDLED_DATE),
            q(&res.browser_worker)
        )?;
    }
    Ok(())
}

/// Whether the Analytics Engine store runs: for datasets, and for SYS.
pub fn uses_analytics(manifests: &[&WorkerManifest]) -> bool {
    manifests.iter().any(|m| !m.analytics_engine_datasets.is_empty() || m.sys.is_some())
}

/// Every Durable Object binding names a deployed worker's class.
fn check_durable_object_owners(manifests: &[&WorkerManifest], names: &BTreeSet<&str>) -> Result<()> {
    for m in manifests {
        for b in &m.durable_objects {
            let owner = b.owner(&m.name);
            if !names.contains(owner) {
                bail!(
                    "worker {}: binding {} needs worker {owner}, which is not deployed",
                    m.name,
                    b.binding
                );
            }
        }
    }
    Ok(())
}

/// SYS: celeiro's own API, over unix sockets. Returns the grants in use.
fn sys_services(out: &mut Out, manifests: &[&WorkerManifest], paths: RenderOptions<'_>) -> Result<Vec<SysAccess>> {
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
            out.services,
            "    (name = {}, external = (address = {}, http = ())),",
            q(&sys_service(*access)),
            q(&format!("unix:{sock}"))
        )?;
    }
    Ok(grants)
}

/// The trace collector, when there is one, and the `tracing` line naming it.
fn telemetry(out: &mut Out, paths: RenderOptions<'_>) -> Result<String> {
    let Some(sock) = paths.telemetry else {
        return Ok(String::new());
    };
    let Some(sock) = sock.to_str() else {
        bail!("non-utf8 telemetry socket path")
    };
    writeln!(
        out.services,
        "    (name = {}, external = (address = {}, http = ())),",
        q(TELEMETRY),
        q(&format!("unix:{sock}"))
    )?;
    // Batched about once a second; workerd drops exports rather than
    // slowing requests when the collector falls behind.
    // Logs too, which celeiro forwards to the cluster's collector when one is set.
    Ok(format!("  tracing = (otlp = {}, protocol = httpJson, batchDelay = 1000, exportLogs = true),\n", q(TELEMETRY)))
}

pub(crate) fn q(s: &str) -> String {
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
            RenderOptions::default(),
        )
    }

    #[test]
    fn renders_tails_hyperdrive_mtls_analytics_browser_and_containers() {
        let m = wrangler(
            "a",
            r#""tail_consumers": [{ "service": "logs" }, { "service": "gone" }],
               "hyperdrive": [{ "binding": "DB", "id": "shop" }],
               "mtls_certificates": [{ "binding": "CERT", "certificate_id": "partner" }],
               "analytics_engine_datasets": [{ "binding": "AE", "dataset": "hits" }],
               "browser": { "binding": "BROWSER" },
               "containers": [{ "class_name": "Box", "image": "ghcr.io/acme/box:1" }],
               "exports": { "Box": { "type": "durable-object", "storage": "sqlite" } }"#,
        );
        let logs = manifest("logs");
        let (origin, _) = HyperdriveOrigin::parse("postgres://app:x@db.internal:5432/shop").unwrap();
        let res = Resources {
            hyperdrive: [("shop".to_string(), origin)].into(),
            mtls: ["partner".to_string()].into(),
            browser_worker: "kitesurf".into(),
            docker: Some(Docker { socket: "unix:/var/run/docker.sock".into(), session: "celeiro-n1".into(), egress_image: DEFAULT_EGRESS_IMAGE.into() }),
            analytics_socket: Some(PathBuf::from("/d/s/ae.sock")),
        };
        let s = PathBuf::from("/d/s/0.sock");
        let c = render(
            &[
                LocalWorker { manifest: &m, module_path: "a.js".into(), socket: &s, assets_dir: None },
                LocalWorker { manifest: &logs, module_path: "logs.js".into(), socket: &s, assets_dir: None },
            ],
            RenderOptions { resources: Some(&res), ..Default::default() },
        )
        .unwrap();
        assert!(c.contains(r#"tails = ["logs"],"#), "{c}");
        assert!(!c.contains("\"gone\""), "an undeployed tail is left out");
        assert!(c.contains(r#"(name = "celeiro-hyperdrive:shop", external = (address = "db.internal:5432", tcp = ()))"#), "{c}");
        assert!(c.contains(r#"hyperdrive = (designator = "celeiro-hyperdrive:shop", database = "shop", user = "app", password = embed "secrets/hyperdrive-shop", scheme = "postgresql")"#), "{c}");
        assert!(c.contains(r#"(name = "celeiro-mtls:partner", network = (allow = ["public"], deny = [], tlsOptions = (keypair = (privateKey = embed "secrets/mtls-partner.key", certificateChain = embed "secrets/mtls-partner.pem")"#), "{c}");
        assert!(c.contains(r#"(name = "CERT", service = "celeiro-mtls:partner")"#));
        assert!(c.contains(r#"(name = "AE", analyticsEngine = "celeiro-ae:hits")"#));
        assert!(c.contains(r#"(name = "celeiro-ae:hits", external = (address = "unix:/d/s/ae.sock", http = ()))"#));
        assert!(c.contains(r#"uniqueKey = "celeiro-analytics-Dataset""#));
        assert!(c.contains(r#"(name = "BROWSER", service = "celeiro-browser")"#));
        assert!(c.contains(r#"(name = "WORKER_NAME", text = "kitesurf")]"#), "no kitesurf deployed: no BROWSER_WORKER");
        assert!(c.contains(r#"container = (imageName = "ghcr.io/acme/box:1")"#), "{c}");
        assert!(c.contains(r#"containerEngine = (localDocker = (socketPath = "unix:/var/run/docker.sock", containerEgressInterceptorImage = "cloudflare/proxy-everything:main", sessionId = "celeiro-n1"))"#));
    }

    #[test]
    fn every_worker_has_its_own_cache() {
        let c = one(&manifest("a")).unwrap();
        assert!(c.contains(r#"(name = "celeiro-cache:a", cache = (path = "cache/a")),"#), "{c}");
        assert!(c.contains(r#"cacheApiOutbound = "celeiro-cache:a""#), "{c}");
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
            RenderOptions::default(),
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
            RenderOptions::default(),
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
        let out = render(&[lw(&bot), lw(&chat)], RenderOptions::default()).unwrap();
        assert_eq!(out.matches("uniqueKey = \"chat-Room\"").count(), 1, "{out}");
        assert_eq!(out.matches("serviceName = \"chat\"").count(), 2);
    }

    #[test]
    fn leaves_out_calls_to_admin_workers_from_others() {
        let mut dash = manifest("dash");
        dash.sys = Some(SysAccess::Admin);
        let mut app = manifest("app");
        app.services.push(celeiro_storage::ServiceBinding { binding: "D".into(), service: "dash".into(), entrypoint: None, props: None });
        let mut ops = manifest("ops");
        ops.sys = Some(SysAccess::Admin);
        ops.services = app.services.clone();
        let s = PathBuf::from("/s");
        let lw = |m| LocalWorker { manifest: m, module_path: "a.js".into(), socket: &s, assets_dir: None };
        let ad = PathBuf::from("/d/sys-admin.sock");
        let out = render(&[lw(&dash), lw(&app), lw(&ops)], RenderOptions { sys_admin: Some(&ad), ..Default::default() }).unwrap();
        assert_eq!(out.matches(r#"(name = "D", service = (name = "dash"))"#).count(), 1, "only ops calls dash: {out}");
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
        assert!(render(&w, RenderOptions::default()).is_err(), "sys needs sockets");
        let out = render(&w, RenderOptions { sys_read: Some(&rd), sys_admin: Some(&ad), ..Default::default() }).unwrap();
        assert!(out.contains(r#"(name = "celeiro-sys:admin", external = (address = "unix:/d/sys-admin.sock", http = ())),"#), "{out}");
        assert!(out.contains(r#"(name = "celeiro-sys:read", external = (address = "unix:/d/sys-read.sock", http = ())),"#));
        assert!(out.contains(r#"esModule = embed "celeiro-sys.js""#));
        assert_eq!(out.matches("wrapped = ").count(), 2, "app gets no SYS:\n{out}");
        let no_sys = render(&w[2..], RenderOptions::default()).unwrap();
        assert!(!no_sys.contains("extensions"));
    }

    #[test]
    fn defines_internet_only_when_widened() {
        let m = manifest("a");
        let s = PathBuf::from("/s");
        let w = [LocalWorker { manifest: &m, module_path: "a.js".into(), socket: &s, assets_dir: None }];
        let default = Outbound::default();
        let wide = Outbound::parse("public,10.0.0.0/8", "", None).unwrap();
        for o in [None, Some(&default)] {
            let out = render(&w, RenderOptions { outbound: o, ..Default::default() }).unwrap();
            assert!(!out.contains("\"internet\""), "workerd's own default:\n{out}");
        }
        let out = render(&w, RenderOptions { outbound: Some(&wide), ..Default::default() }).unwrap();
        assert!(out.contains(r#"(name = "internet", network = (allow = ["public", "10.0.0.0/8"], deny = [], tlsOptions = (trustBrowserCas = true))),"#), "{out}");
    }

    #[test]
    fn exports_traces_only_with_a_collector() {
        let m = manifest("a");
        let off = one(&m).unwrap();
        assert!(!off.contains("tracing"), "{off}");
        let sock = PathBuf::from("/d/w.sock");
        let t = PathBuf::from("/d/telemetry.sock");
        let w = vec![LocalWorker { manifest: &m, module_path: "a.js".into(), socket: &sock, assets_dir: None }];
        let on = render(&w, RenderOptions { telemetry: Some(&t), ..Default::default() }).unwrap();
        assert!(on.contains(r#"(name = "celeiro-telemetry", external = (address = "unix:/d/telemetry.sock", http = ())),"#), "{on}");
        assert!(on.contains(r#"tracing = (otlp = "celeiro-telemetry", protocol = httpJson, batchDelay = 1000, exportLogs = true),"#), "{on}");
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
        assert!(render(&[lw(&router, None)], RenderOptions::default()).is_err(), "assets need their files");
        let out = render(&[lw(&backend, None), lw(&router, Some(&dir))], RenderOptions::default()).unwrap();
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
    fn renders_an_assets_only_worker() {
        let mut site = manifest("site");
        site.main_module = String::new();
        site.assets = Some(celeiro_storage::Assets { binding: None, config: json!({}), files: 1 });
        let (s, dir) = (PathBuf::from("/d/s/0.sock"), PathBuf::from("/d/assets/site/v1"));
        let out = render(
            &[LocalWorker { manifest: &site, module_path: "workers/site/".into(), socket: &s, assets_dir: Some(&dir) }],
            RenderOptions { check: true, ..Default::default() },
        )
        .unwrap();
        for want in [
            r#"(name = "site", assets = (path = "/d/assets/site/v1", config = "{}", compatibilityDate = "2026-12-01", compatibilityFlags = ["nodejs_compat"])),"#,
            r#"http = (), service = "site"),"#,
            "  structuredLogging = true,\n",
        ] {
            assert!(out.contains(want), "missing {want}\n{out}");
        }
        assert!(!out.contains("const w0"), "no Worker");
    }

    #[test]
    fn quoting() {
        assert_eq!(q(r#"a"b\c"#), r#""a\"b\\c""#);
    }
}

