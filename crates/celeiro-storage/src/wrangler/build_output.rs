//! The Build Output Specification: what `cf build` writes under
//! `.cloudflare/output/v1/` from a project's `cloudflare.config.ts`, and what
//! `cf deploy --prebuilt` deploys. Read as the wrangler config it means, so
//! one reader applies both to a manifest.
//!
//! A Worker is `workers/<dir>/`: its `worker.config.json`, its code in
//! `bundle/` and its static files in `assets/`. The schema and the module
//! rules are `@cloudflare/build-output-utils`' and `@cloudflare/config`'s:
//! a `partial` manifest lists the modules it types, and every `.js` / `.mjs`
//! under `bundle/` is an ES module, every `.map` a source map; a `complete`
//! one lists them all. Bindings are `env`, each `{ "type": ... }`; Durable
//! Object classes and their states are `exports`, as in wrangler's own
//! `exports`; workflows are bound in `env` and set up in `exports`.
//!
//! Settings for Cloudflare's network (placement, limits, cache,
//! observability, ...) are ignored with a warning, as in a wrangler config;
//! `dev` settings, which only `cf dev` reads, without one. A binding workerd
//! has no implementation of is refused.

use serde_json::{Map, Value, json};

use super::*;

/// The version directory celeiro reads.
const OUTPUT: &str = ".cloudflare/output/v1";

/// The Worker `cf deploy` deploys first.
const DEFAULT_WORKER: &str = "default";

/// Settings of Cloudflare's network, by their name in the Build Output.
const CLOUDFLARE_ONLY: &[&str] = &[
    "placement",
    "limits",
    "cache",
    "logpush",
    "observability",
    "workersDev",
    "previewUrls",
    "images",
];

/// What a project's Build Output holds for its default Worker.
pub struct BuildOutput {
    pub config: Wrangler,
    /// The Worker's directory: `main` and `assets.directory` are relative to it.
    pub dir: PathBuf,
    /// Other Workers the project builds, which celeiro does not deploy.
    pub others: Vec<String>,
}

impl Wrangler {
    /// Whether `dir` is a project `cf` builds: it has a `cloudflare.config.ts`.
    pub fn is_cf_project(dir: &Path) -> bool {
        ["cloudflare.config.ts", "cloudflare.config.js", "cloudflare.config.mjs"]
            .iter()
            .any(|f| dir.join(f).is_file())
    }

    /// The default Worker of the Build Output under `root`, if there is one.
    pub fn load_build_output(root: &Path) -> Result<Option<BuildOutput>> {
        let workers = root.join(OUTPUT).join("workers");
        let dir = workers.join(DEFAULT_WORKER);
        let file = dir.join("worker.config.json");
        if !file.is_file() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(&file).with_context(|| file.display().to_string())?;
        let raw: Value = serde_json::from_str(&text).with_context(|| file.display().to_string())?;
        let config = Self::from_build_output(&raw, &dir).with_context(|| file.display().to_string())?;
        let mut others: Vec<String> = std::fs::read_dir(&workers)?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir() && e.file_name() != DEFAULT_WORKER)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        others.sort();
        Ok(Some(BuildOutput { config, dir: std::path::absolute(&dir)?, others }))
    }

    /// The config a Worker's `worker.config.json` means, with its modules
    /// read from `dir/bundle`.
    fn from_build_output(raw: &Value, dir: &Path) -> Result<Self> {
        let modules = match raw.get("manifest") {
            Some(m) if dir.join("bundle").is_dir() => Some(modules(m, &dir.join("bundle"))?),
            _ => None,
        };
        let (w, notes) = translate(raw, dir.join("assets").is_dir(), modules.as_ref().map(|(main, _)| main.as_str()))?;
        let mut cfg: Self = serde_json::from_value(w).context("translating to a wrangler config")?;
        check_other(&cfg.other)?;
        cfg.prebuilt = modules.map(|(_, m)| m);
        cfg.notes = notes;
        Ok(cfg)
    }

    /// The modules beside `main` a Build Output lists, as `(name relative
    /// to bundle/, kind)`, for a config read from one.
    pub fn prebuilt(&self) -> Option<&[(String, ModuleKind)]> {
        self.prebuilt.as_deref()
    }
}

/// The main module and the others, as the manifest and the bundle give them.
fn modules(manifest: &Value, bundle: &Path) -> Result<(String, Vec<(String, ModuleKind)>)> {
    let main = manifest["mainModule"].as_str().context("manifest.mainModule is missing")?.to_string();
    let mut all: BTreeMap<String, String> = BTreeMap::new();
    if manifest["type"] == "partial" {
        scan(bundle, bundle, &mut all)?;
        if all.get(&main).map(String::as_str) != Some("esm") {
            bail!("partial manifest has main module {main:?}, but bundle/ has no such ES module");
        }
    }
    for (name, m) in manifest["modules"].as_object().into_iter().flatten() {
        let kind = m["type"].as_str().with_context(|| format!("module {name}: no type"))?;
        all.insert(name.clone(), kind.to_string());
    }
    if main.contains('/') {
        bail!("main module {main:?} is in a subdirectory of bundle/: celeiro takes the main module at its top");
    }
    let mut out = Vec::new();
    for (name, kind) in all {
        let kind = match kind.as_str() {
            _ if name == main => continue,
            "sourcemap" => continue,
            "esm" => ModuleKind::EsModule,
            "cjs" => ModuleKind::CommonJs,
            "text" => ModuleKind::Text,
            "data" => ModuleKind::Data,
            "wasm" => ModuleKind::Wasm,
            "json" => ModuleKind::Json,
            other => bail!("module {name}: {other} modules are not supported by celeiro"),
        };
        out.push((name, kind));
    }
    Ok((main, out))
}

/// `.js` / `.mjs` files are ES modules and `.map` files source maps, as a
/// partial manifest infers them.
fn scan(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) -> Result<()> {
    for e in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
        let p = e?.path();
        if p.is_dir() {
            scan(root, &p, out)?;
            continue;
        }
        let kind = match p.extension().and_then(|e| e.to_str()) {
            Some("js" | "mjs") => "esm",
            Some("map") => "sourcemap",
            _ => continue,
        };
        let rel = p.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
        out.insert(rel, kind.into());
    }
    Ok(())
}

/// A `worker.config.json` as a wrangler config, and the warnings for what
/// it ignores.
fn translate(c: &Value, has_assets: bool, main: Option<&str>) -> Result<(Value, Vec<String>)> {
    let name = c["name"].as_str().context("name is missing")?;
    let mut w = Map::new();
    let mut notes = Vec::new();
    let mut refused = Vec::new();
    w.insert("name".into(), name.into());
    w.insert("compatibility_date".into(), c["compatibilityDate"].clone());
    if let Some(f) = c.get("compatibilityFlags") {
        w.insert("compatibility_flags".into(), f.clone());
    }
    if let Some(main) = main {
        w.insert("main".into(), format!("bundle/{main}").into());
        w.insert("no_bundle".into(), true.into());
    }
    for key in CLOUDFLARE_ONLY {
        if c.get(*key).is_some_and(|v| !is_empty(v)) {
            notes.push(format!("ignoring `{key}`: it only applies to deploys to Cloudflare"));
        }
    }
    let tails = |v: &Value| -> Vec<Value> {
        v.as_array().into_iter().flatten().map(|t| json!({ "service": t["worker"] })).collect()
    };
    let tail_consumers = tails(&c["tailConsumers"]);
    if !tail_consumers.is_empty() {
        w.insert("tail_consumers".into(), tail_consumers.into());
    }
    let streaming = tails(&c["experimental"]["streamingTailConsumers"]);
    if !streaming.is_empty() {
        w.insert("streaming_tail_consumers".into(), streaming.into());
    }
    if let Some(e) = c["experimental"].as_object() {
        for (k, v) in e {
            if k != "streamingTailConsumers" && !is_empty(v) {
                refused.push(format!("`experimental.{k}`"));
            }
        }
    }
    if c.get("unsafe").is_some_and(|v| !is_empty(v)) {
        refused.push("`unsafe`".into());
    }

    let mut routes = Vec::new();
    for d in c["domains"].as_array().into_iter().flatten() {
        let host = d.as_str().or_else(|| d["hostname"].as_str()).context("domains: an entry has no hostname")?;
        routes.push(json!({ "pattern": host, "custom_domain": true }));
    }
    let (mut crons, mut consumers) = (Vec::new(), Vec::new());
    for t in c["triggers"].as_array().into_iter().flatten() {
        match t["type"].as_str() {
            Some("scheduled") => crons.push(t["schedule"].clone()),
            Some("fetch") => routes.push(json!({ "pattern": t["pattern"] })),
            Some("queue") => consumers.push(json!({
                "queue": t["name"],
                "max_batch_size": t.get("maxBatchSize"),
                "max_batch_timeout": t.get("maxBatchTimeout"),
                "max_retries": t.get("maxRetries"),
                "dead_letter_queue": t.get("deadLetterQueue"),
                "retry_delay": t.get("retryDelay"),
                "max_concurrency": t.get("maxConcurrency"),
            })),
            other => refused.push(format!("{} triggers", other.unwrap_or("untyped"))),
        }
    }

    let exports = c["exports"].as_object().cloned().unwrap_or_default();
    let mut wexports = Map::new();
    for (class, e) in &exports {
        match e["type"].as_str() {
            Some("durable-object") => {
                if e.get("container").is_some() {
                    refused.push(format!("the container of {class}"));
                }
                let state = e["state"].as_str().unwrap_or("created");
                let storage = match e["storage"].as_str() {
                    Some("legacy-kv") => Some("key-value"),
                    Some(_) => Some("sqlite"),
                    None => None,
                };
                match state {
                    "created" => wexports.insert(class.clone(), json!({ "type": "durable-object", "storage": storage })),
                    "deleted" => wexports.insert(class.clone(), json!({ "type": "durable-object", "state": "deleted" })),
                    "renamed" => wexports.insert(
                        class.clone(),
                        json!({ "type": "durable-object", "state": "renamed", "renamed_to": e["renamedTo"] }),
                    ),
                    other => {
                        refused.push(format!("Durable Object {class} in state {other:?}"));
                        None
                    }
                };
            }
            Some("worker") => {}
            Some("workflow") => {}
            other => refused.push(format!("export {class} of type {}", other.unwrap_or("none"))),
        }
    }

    let mut vars = Map::new();
    let mut required = Vec::new();
    let (mut kv, mut r2, mut d1, mut producers) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut dos, mut services, mut workflows, mut ratelimits) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut loaders, mut store_secrets) = (Vec::new(), Vec::new());
    let (mut hyperdrive, mut mtls, mut datasets) = (Vec::new(), Vec::new(), Vec::new());
    let mut assets_binding = None;
    let mut bound_workflows = Vec::new();
    for (b, v) in c["env"].as_object().into_iter().flatten() {
        let t = v["type"].as_str().unwrap_or_default();
        match t {
            "text" | "json" => {
                vars.insert(b.clone(), v["value"].clone());
            }
            "secret" => required.push(b.clone()),
            "kv" => kv.push(json!({ "binding": b, "id": v.get("id") })),
            "r2" => r2.push(json!({ "binding": b, "bucket_name": v.get("name") })),
            "d1" => d1.push(json!({ "binding": b, "database_id": v.get("id").or(v.get("name")) })),
            "queue" => {
                if v.get("deliveryDelay").is_some() {
                    refused.push(format!("deliveryDelay of {b}"));
                }
                producers.push(json!({ "binding": b, "queue": v.get("name").and_then(Value::as_str).unwrap_or(b) }));
            }
            "durable-object" => {
                let other = v["worker"].as_str().filter(|w| *w != name);
                dos.push(json!({ "name": b, "class_name": v["exportName"], "script_name": other }));
            }
            "worker" => services.push(json!({
                "binding": b, "service": v["worker"], "entrypoint": v.get("exportName"), "props": v.get("props"),
            })),
            "workflow" => {
                let class = v["exportName"].as_str().unwrap_or_default();
                let other = v["worker"].as_str().filter(|w| *w != name);
                let mut wf = json!({ "binding": b, "name": v["name"], "class_name": class, "script_name": other });
                if other.is_none() {
                    bound_workflows.push(class.to_string());
                    if let Some(e) = exports.get(class).filter(|e| e["type"] == "workflow") {
                        wf["limits"] = e.get("limits").cloned().unwrap_or(Value::Null);
                        wf["schedules"] = e.get("schedules").cloned().unwrap_or(Value::Null);
                        if let Some(r) = e.get("defaultRetention") {
                            wf["default_retention"] = json!({
                                "success_retention": r.get("successRetention"),
                                "error_retention": r.get("errorRetention"),
                            });
                        }
                    }
                }
                workflows.push(wf);
            }
            "rate-limit" => ratelimits.push(json!({
                "name": b, "namespace_id": v["namespace"], "simple": v["simple"],
            })),
            "version-metadata" => {
                w.insert("version_metadata".into(), json!({ "binding": b }));
            }
            "worker-loader" => loaders.push(json!({ "binding": b })),
            "hyperdrive" => hyperdrive.push(json!({ "binding": b, "id": v["id"] })),
            "mtls-certificate" => mtls.push(json!({ "binding": b, "certificate_id": v["id"] })),
            "analytics-engine-dataset" => datasets.push(json!({ "binding": b, "dataset": v.get("name") })),
            "browser" => {
                w.insert("browser".into(), json!({ "binding": b }));
            }
            "assets" => assets_binding = Some(b.clone()),
            "secrets-store-secret" => store_secrets.push(v.clone()),
            other => refused.push(format!("{b} ({other})")),
        }
    }
    for (class, e) in &exports {
        if e["type"] == "workflow" && !bound_workflows.contains(class) {
            refused.push(format!("workflow {class}, which no binding names"));
        }
    }
    if !refused.is_empty() {
        // `@astrojs/cloudflare` binds Cloudflare Images in every build, for
        // its image service; workerd has no implementation of it.
        let hint = match refused.iter().any(|r| r.ends_with("(images)")) {
            true => " (Astro: set `imageService: 'passthrough'` in the cloudflare adapter's options)",
            false => "",
        };
        bail!(
            "not supported by celeiro: {}. workerd has no such binding, or celeiro does not wire it yet{hint}",
            refused.join(", ")
        );
    }

    if has_assets {
        let a = &c["assets"];
        if a.get("basePath").is_some_and(|v| !is_empty(v)) {
            bail!("assets.basePath is not supported by celeiro");
        }
        w.insert(
            "assets".into(),
            json!({
                "directory": "assets",
                "binding": assets_binding,
                "html_handling": a.get("htmlHandling"),
                "not_found_handling": a.get("notFoundHandling"),
                "run_worker_first": a.get("runWorkerFirst"),
            }),
        );
    } else if assets_binding.is_some() {
        bail!("an assets binding, but the build has no assets/");
    }
    let lists = [
        ("kv_namespaces", kv),
        ("r2_buckets", r2),
        ("d1_databases", d1),
        ("services", services),
        ("workflows", workflows),
        ("ratelimits", ratelimits),
        ("worker_loaders", loaders),
        ("secrets_store_secrets", store_secrets),
        ("hyperdrive", hyperdrive),
        ("mtls_certificates", mtls),
        ("analytics_engine_datasets", datasets),
    ];
    for (key, list) in lists {
        if !list.is_empty() {
            w.insert(key.into(), list.into());
        }
    }
    if !dos.is_empty() {
        w.insert("durable_objects".into(), json!({ "bindings": dos }));
    }
    if !wexports.is_empty() {
        w.insert("exports".into(), wexports.into());
    }
    if !vars.is_empty() {
        w.insert("vars".into(), vars.into());
    }
    if !required.is_empty() {
        w.insert("secrets".into(), json!({ "required": required }));
    }
    if !routes.is_empty() {
        w.insert("routes".into(), routes.into());
    }
    if !crons.is_empty() {
        w.insert("triggers".into(), json!({ "crons": crons }));
    }
    if !producers.is_empty() || !consumers.is_empty() {
        w.insert("queues".into(), json!({ "producers": producers, "consumers": consumers }));
    }
    Ok((strip_nulls(Value::Object(w)), notes))
}

/// Drops `null` fields, which wrangler's structs read as absent anyway but
/// some (`Option<IgnoredAny>`-free ones) would refuse as the wrong type.
fn strip_nulls(v: Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(o.into_iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k, strip_nulls(v))).collect()),
        Value::Array(a) => Value::Array(a.into_iter().map(strip_nulls).collect()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workers::WorkerManifest;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("celeiro-bo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("bundle/chunks")).unwrap();
        d
    }

    #[test]
    fn reads_a_worker_config() {
        let d = dir("full");
        for f in ["index.js", "chunks/a.js", "index.js.map", "data.json"] {
            std::fs::write(d.join("bundle").join(f), "x").unwrap();
        }
        let raw = serde_json::json!({
            "name": "app", "compatibilityDate": "2026-12-08", "compatibilityFlags": ["nodejs_compat"],
            "domains": ["app.example.com", { "hostname": "b.example.com", "production": true, "previews": false }],
            "placement": { "mode": "smart" }, "observability": { "enabled": true },
            "triggers": [
                { "type": "scheduled", "schedule": "*/5 * * * *" },
                { "type": "queue", "name": "jobs", "maxRetries": 3 },
            ],
            "env": {
                "TITLE": { "type": "text", "value": "hi" },
                "LIMITS": { "type": "json", "value": { "n": 1 } },
                "TOKEN": { "type": "secret" },
                "CACHE": { "type": "kv", "dev": { "remote": false } },
                "FILES": { "type": "r2", "name": "files" },
                "DB": { "type": "d1", "name": "app-db" },
                "JOBS": { "type": "queue", "name": "jobs" },
                "ROOMS": { "type": "durable-object", "worker": "app", "exportName": "Room" },
                "FLOW": { "type": "workflow", "name": "flow", "worker": "app", "exportName": "Flow" },
                "API": { "type": "worker", "worker": "api", "exportName": "Public" },
                "RL": { "type": "rate-limit", "namespace": "1001", "simple": { "limit": 10, "period": 60 } },
                "VERSION": { "type": "version-metadata" },
            },
            "exports": {
                "Room": { "type": "durable-object", "storage": "sqlite" },
                "Old": { "type": "durable-object", "state": "renamed", "renamedTo": "Room" },
                "Flow": { "type": "workflow", "name": "flow", "limits": { "steps": 50 } },
            },
            "manifest": { "type": "partial", "mainModule": "index.js", "modules": { "data.json": { "type": "json" } } },
        });
        let w = Wrangler::from_build_output(&raw, &d).unwrap();
        assert_eq!(
            w.ignored(),
            [
                "ignoring `placement`: it only applies to deploys to Cloudflare",
                "ignoring `observability`: it only applies to deploys to Cloudflare",
            ]
        );
        assert_eq!(w.main.as_deref(), Some("bundle/index.js"));
        assert_eq!(
            w.prebuilt().unwrap(),
            [("chunks/a.js".to_string(), ModuleKind::EsModule), ("data.json".to_string(), ModuleKind::Json)]
        );
        assert_eq!(w.secrets.as_ref().unwrap().required, ["TOKEN"]);
        assert_eq!(w.hosts().unwrap(), ["app.example.com", "b.example.com"]);
        let mut m = WorkerManifest { name: "app".into(), version: "v1".into(), main_module: "index.js".into(), ..Default::default() };
        w.apply(&mut m).unwrap();
        assert_eq!(m.compatibility_flags, ["nodejs_compat"]);
        assert_eq!(m.vars["TITLE"], "hi");
        assert_eq!(m.vars["LIMITS"], serde_json::json!({ "n": 1 }));
        assert_eq!(m.kv_namespaces[0].namespace, "CACHE");
        assert_eq!(m.r2_buckets[0].bucket, "files");
        assert_eq!(m.d1_databases[0].database, "app-db");
        assert_eq!((m.queues.len(), m.queue_consumers[0].queue.as_str()), (1, "jobs"));
        assert_eq!(m.crons, ["*/5 * * * *"]);
        assert_eq!((m.durable_objects[0].class.as_str(), m.durable_objects[0].worker.as_deref()), ("Room", None));
        assert!(m.classes.iter().any(|c| c.class == "Room"));
        assert_eq!((m.workflows[0].class.as_str(), m.workflows[0].steps), ("Flow", Some(50)));
        assert_eq!(m.services[0].binding, "API");
        assert_eq!((m.ratelimits[0].limit, m.ratelimits[0].period), (10, 60));
        assert_eq!(m.version_metadata.as_deref(), Some("VERSION"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn refuses_what_workerd_lacks() {
        let raw = serde_json::json!({
            "name": "app", "compatibilityDate": "2026-12-08",
            "env": { "AI": { "type": "ai" }, "MAIL": { "type": "send-email" }, "T": { "type": "text", "value": "x" } },
            "triggers": [{ "type": "email", "addresses": ["a@example.com"] }],
        });
        let e = Wrangler::from_build_output(&raw, Path::new("/nonexistent")).unwrap_err().to_string();
        assert!(e.contains("email triggers, AI (ai), MAIL (send-email)"), "{e}");
    }

    #[test]
    fn a_partial_manifest_needs_its_main_module() {
        let d = dir("nomain");
        let raw = serde_json::json!({
            "name": "app", "compatibilityDate": "2026-12-08",
            "manifest": { "type": "partial", "mainModule": "index.js", "modules": {} },
        });
        let e = Wrangler::from_build_output(&raw, &d).unwrap_err().to_string();
        assert!(e.contains("no such ES module"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
