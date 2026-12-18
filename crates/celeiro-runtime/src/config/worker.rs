//! One worker's definition: its service, socket, modules, Durable Objects,
//! Workflows engine and bindings.

use super::*;

/// Defines worker `w`, the `i`th, with its service and socket.
pub(super) fn define(
    out: &mut Out,
    i: usize,
    w: &LocalWorker<'_>,
    deployed: &BTreeMap<&str, bool>,
    classes: &BTreeMap<&str, Vec<(&str, &str)>>,
    workflow_owner: &BTreeMap<&str, &str>,
    res: &Resources,
) -> Result<()> {
    let m = w.manifest;
    validate_compatibility_date(&m.compatibility_date)?;
    for f in &m.compatibility_flags {
        if f.is_empty() || !f.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            bail!("worker {}: invalid compatibility flag {f:?}", m.name);
        }
    }
    let Some(socket) = w.socket.to_str() else {
        bail!("non-utf8 socket path")
    };

    let flags: Vec<String> = m.compatibility_flags.iter().map(|f| q(f)).collect();
    if m.is_assets_only() {
        // workerd's assets service alone, under the worker's name, so that
        // service bindings reach it; the compatibility settings select its
        // behavior, as a user Worker's would.
        let (Some(a), Some(dir)) = (&m.assets, w.assets_dir) else {
            bail!("worker {}: its assets were not materialized", m.name)
        };
        let Some(dir) = dir.to_str() else { bail!("non-utf8 assets path") };
        writeln!(
            out.services,
            "    (name = {}, assets = (path = {}, config = {}, compatibilityDate = {}, compatibilityFlags = [{}])),",
            q(&m.name),
            q(dir),
            q(&a.config.to_string()),
            q(&m.compatibility_date),
            flags.join(", ")
        )?;
        writeln!(
            out.sockets,
            "    (name = {}, address = {}, http = (), service = {}),",
            q(&format!("s{i}")),
            q(&format!("unix:{socket}")),
            q(&m.name)
        )?;
        return Ok(());
    }

    writeln!(out.services, "    (name = {}, worker = .w{i}),", q(&m.name))?;
    // The Cache API, a cache per worker so that no worker reads another's
    // `caches.open(name)`, as workerd gives every Worker it reads from a
    // wrangler config (`cache_service`). In a cluster the instances share
    // it, each holding the entries it is home to.
    writeln!(
        out.services,
        "    (name = {}, cache = (path = {})),",
        q(&cache_service(&m.name)),
        q(&cache_dir(&m.name))
    )?;
    let front = match (&m.assets, w.assets_dir) {
        (Some(a), Some(dir)) => {
            let Some(dir) = dir.to_str() else { bail!("non-utf8 assets path") };
            writeln!(
                out.services,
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
        out.sockets,
        "    (name = {}, address = {}, http = (), service = {}),",
        q(&format!("s{i}")),
        q(&format!("unix:{socket}")),
        q(&front)
    )?;
    let wfs = owned(m, workflow_owner);
    let bindings = bindings(m, deployed, &wfs, res)?;
    let actors = actors(m, classes, !wfs.is_empty());
    let engine = engine(m, &wfs);
    let modules = modules(w);
    let tails = tails(m, deployed);
    let docker = match (&res.docker, m.containers.is_empty()) {
        (Some(d), false) => format!(
            "  containerEngine = (localDocker = (socketPath = {}, containerEgressInterceptorImage = {}, sessionId = {})),\n",
            q(&d.socket),
            q(&d.egress_image),
            q(&d.session)
        ),
        (None, false) => {
            tracing::warn!(worker = %m.name, "the worker has containers, but this node has no Docker (CELEIRO_DOCKER_SOCKET); its objects start none");
            String::new()
        }
        _ => String::new(),
    };
    write!(
        out.defs,
        "\nconst w{i} :Workerd.Worker = (\n  modules = [ {} ],\n  compatibilityDate = {},\n  compatibilityFlags = [{}],\n{actors}{engine}{tails}{docker}  bindings = [{}],\n  cacheApiOutbound = {},\n);\n",
        modules.join(", "),
        q(&m.compatibility_date),
        flags.join(", "),
        bindings.join(", "),
        q(&cache_service(&m.name))
    )?;
    Ok(())
}

/// The cache service of a worker's Cache API.
fn cache_service(worker: &str) -> String {
    format!("celeiro-cache:{worker}")
}

/// Where a worker's cache keeps its entries, relative to the generation's
/// directory, workerd's current directory.
pub fn cache_dir(worker: &str) -> String {
    format!("cache/{worker}")
}

/// The workers that receive this one's tail events: `tails` (each
/// invocation's, after it) and `streamingTails` (as they happen). One that
/// is no longer deployed is left out.
fn tails(m: &WorkerManifest, deployed: &BTreeMap<&str, bool>) -> String {
    let list = |field: &str, ts: &[String]| -> String {
        let live: Vec<String> = ts
            .iter()
            .filter(|t| {
                let ok = deployed.contains_key(t.as_str());
                if !ok {
                    tracing::warn!(worker = %m.name, tail = %t, "tail consumer is not deployed; leaving it out");
                }
                ok
            })
            .map(|t| q(t))
            .collect();
        if live.is_empty() { String::new() } else { format!("  {field} = [{}],\n", live.join(", ")) }
    };
    list("tails", &m.tail_consumers) + &list("streamingTails", &m.streaming_tail_consumers)
}

/// The worker's bindings, in the order workerd gets them.
fn bindings(m: &WorkerManifest, deployed: &BTreeMap<&str, bool>, wfs: &[&WorkflowBinding], res: &Resources) -> Result<Vec<String>> {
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
    for wf in wfs {
        bindings.push(format!(
            "(name = {}, wrapped = (moduleName = \"cloudflare-internal:workflows-api\", innerBindings = [(name = \"fetcher\", service = {})]))",
            q(&wf.binding),
            workflow_api(&m.name, &wf.name)
        ));
    }
    for b in &m.services {
        let Some(&admins_only) = deployed.get(b.service.as_str()) else {
            // Deploys check the target exists; it was deleted since.
            tracing::warn!(worker = %m.name, binding = %b.binding, service = %b.service, "service binding to a worker that is not deployed; leaving it out");
            continue;
        };
        if admins_only && m.sys != Some(SysAccess::Admin) && b.service != m.name {
            tracing::warn!(worker = %m.name, binding = %b.binding, service = %b.service, "service binding to a worker only admins of SYS may call, from one that is not; leaving it out");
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
    for b in &m.hyperdrive {
        let Some(o) = res.hyperdrive.get(&b.id) else {
            tracing::warn!(worker = %m.name, binding = %b.binding, id = %b.id, "Hyperdrive config not found; leaving the binding out");
            continue;
        };
        bindings.push(format!(
            "(name = {}, hyperdrive = (designator = {}, database = {}, user = {}, password = embed {}, scheme = {}))",
            q(&b.binding),
            q(&hyperdrive_service(&b.id)),
            q(&o.database),
            q(&o.user),
            q(&hyperdrive_password_file(&b.id)),
            q(&o.scheme)
        ));
    }
    for b in &m.mtls_certificates {
        if !res.mtls.contains(&b.certificate) {
            tracing::warn!(worker = %m.name, binding = %b.binding, certificate = %b.certificate, "mTLS certificate not found; leaving the binding out");
            continue;
        }
        bindings.push(format!("(name = {}, service = {})", q(&b.binding), q(&mtls_service(&b.certificate))));
    }
    for b in &m.analytics_engine_datasets {
        bindings.push(format!("(name = {}, analyticsEngine = {})", q(&b.binding), q(&dataset_service(&b.dataset))));
    }
    if let Some(b) = &m.browser {
        bindings.push(format!("(name = {}, service = {})", q(b), q(BROWSER)));
    }
    if let Some(access) = m.sys {
        bindings.push(format!(
            "(name = \"SYS\", wrapped = (moduleName = \"celeiro:sys\", innerBindings = [(name = \"api\", service = {}), (name = \"analytics\", service = (name = {}, entrypoint = \"Query\"))]))",
            q(&sys_service(access)),
            q(ANALYTICS)
        ));
    }
    Ok(bindings)
}

/// The worker's Durable Object namespaces and their storage. A worker
/// running Workflows needs the storage even without classes of its own.
fn actors(m: &WorkerManifest, classes: &BTreeMap<&str, Vec<(&str, &str)>>, runs_workflows: bool) -> String {
    match classes.get(m.name.as_str()) {
        Some(cs) => {
            let ns: Vec<String> = cs
                .iter()
                .map(|(c, key)| {
                    let container = m
                        .containers
                        .iter()
                        .find(|x| x.class == *c)
                        .map(|x| format!(", container = (imageName = {})", q(&x.image)))
                        .unwrap_or_default();
                    format!(
                        "(className = {}, uniqueKey = {}, enableSql = true{container})",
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
        None if runs_workflows => {
            format!("  durableObjectStorage = (localDisk = {}),\n", q(DO_STORAGE))
        }
        None => String::new(),
    }
}

/// The engine that runs the worker's Workflows, if it runs any.
fn engine(m: &WorkerManifest, wfs: &[&WorkflowBinding]) -> String {
    if wfs.is_empty() {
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
    }
}

/// The main module and the worker's others, embedded from beside it.
fn modules(w: &LocalWorker<'_>) -> Vec<String> {
    let m = w.manifest;
    let dir = w.module_path.rsplit_once('/').map_or("", |(d, _)| d);
    let mut modules = vec![format!("(name = {}, esModule = embed {})", q(&m.main_module), q(&w.module_path))];
    for x in &m.modules {
        let kind = match x.kind {
            ModuleKind::EsModule => "esModule",
            ModuleKind::CommonJs => "commonJsModule",
            ModuleKind::Text => "text",
            ModuleKind::Data => "data",
            ModuleKind::Wasm => "wasm",
            ModuleKind::Json => "json",
        };
        let path = if dir.is_empty() { x.name.clone() } else { format!("{dir}/{}", x.name) };
        modules.push(format!("(name = {}, {kind} = embed {})", q(&x.name), q(&path)));
    }
    modules
}
