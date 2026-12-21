//! Reading a config (`wrangler.json` or JSONC) and applying it to a manifest.

use super::*;

impl Wrangler {
    /// Parses a config's text: JSON, or JSONC (comments, trailing commas).
    pub fn parse(text: &str) -> Result<Self> {
        let json = strip_jsonc(text);
        let cfg: Self = serde_json::from_str(&json).map_err(|e| anyhow::anyhow!("invalid wrangler config: {e}"))?;
        check_other(&cfg.other)?;
        Ok(cfg)
    }

    /// Reads a config file, or the config a directory holds. Returns the
    /// config and the directory `main` is relative to.
    ///
    /// A directory's config is the one its `.wrangler/deploy/config.json`
    /// names, as wrangler deploys it: a build tool such as the Vite plugin
    /// writes the Worker it built there, with its own config. Else it is the
    /// directory's `wrangler.jsonc` or `wrangler.json`. A config file named
    /// on its own is read as it is, also as in wrangler.
    pub fn load(path: &Path) -> Result<(Self, PathBuf)> {
        let file = if path.is_dir() {
            match Self::redirect(path)? {
                Some(file) => file,
                None => ["wrangler.jsonc", "wrangler.json"]
                    .iter()
                    .map(|f| path.join(f))
                    .find(|f| f.is_file())
                    .with_context(|| format!("no wrangler.jsonc or wrangler.json in {}", path.display()))?,
            }
        } else {
            path.to_path_buf()
        };
        if file.extension().is_some_and(|e| e == "toml") {
            bail!("{}: wrangler.toml is not supported; use wrangler.jsonc", file.display());
        }
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        let cfg = Self::parse(&text).with_context(|| file.display().to_string())?;
        let file = std::path::absolute(&file)?;
        let dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
        Ok((cfg, dir))
    }

    /// The config `dir/.wrangler/deploy/config.json` names
    /// (`{"configPath": "<relative to that file>"}`), if there is one.
    pub fn redirect(dir: &Path) -> Result<Option<PathBuf>> {
        let at = dir.join(".wrangler/deploy/config.json");
        let text = match std::fs::read_to_string(&at) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| at.display().to_string()),
        };
        #[derive(Deserialize)]
        struct Redirect {
            #[serde(rename = "configPath")]
            config_path: String,
        }
        let r: Redirect = serde_json::from_str(&strip_jsonc(&text)).with_context(|| at.display().to_string())?;
        let file = at.parent().unwrap_or(dir).join(&r.config_path);
        if !file.is_file() {
            bail!("{} names {}, which does not exist: build the project first", at.display(), file.display());
        }
        Ok(Some(file))
    }

    /// The esbuild loaders `rules` ask for, as `(extension, loader)`, after
    /// wrangler's defaults. Only globs by extension (`**/*.txt`) are read.
    pub fn loaders(&self) -> Result<Vec<(String, &'static str)>> {
        Ok(self
            .rule_kinds()?
            .into_iter()
            .map(|(ext, kind)| {
                let loader = match kind {
                    ModuleKind::Text => "text",
                    ModuleKind::Data => "binary",
                    ModuleKind::Wasm => "copy",
                    ModuleKind::EsModule | ModuleKind::CommonJs => "js",
                    ModuleKind::Json => "json",
                };
                (ext, loader)
            })
            .collect())
    }

    /// The module kinds `rules` give file extensions, in order. Only globs by
    /// extension (`**/*.txt`) are read.
    pub fn rule_kinds(&self) -> Result<Vec<(String, ModuleKind)>> {
        let mut out = Vec::new();
        for r in &self.rules {
            let kind = match r.kind {
                RuleType::Text => ModuleKind::Text,
                RuleType::Data => ModuleKind::Data,
                RuleType::CompiledWasm => ModuleKind::Wasm,
                RuleType::ESModule => ModuleKind::EsModule,
                RuleType::CommonJS => ModuleKind::CommonJs,
            };
            for g in &r.globs {
                let ext = g
                    .strip_prefix("**/*.")
                    .or_else(|| g.strip_prefix("*."))
                    .filter(|e| !e.is_empty() && e.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'))
                    .with_context(|| format!("rules: only globs by extension (\"**/*.txt\") are supported, not {g:?}"))?;
                out.push((ext.to_string(), kind));
            }
        }
        Ok(out)
    }

    /// Fields only `celeirod deploy` can act on, as they name the project's
    /// files: a config sent through SYS must have none.
    pub fn project_fields(&self) -> Vec<&'static str> {
        [("build", self.build.is_some()), ("assets", self.assets.is_some())]
            .into_iter()
            .filter_map(|(f, set)| set.then_some(f))
            .collect()
    }

    /// The Durable Object classes from `exports` or `migrations` applied in
    /// order, with their storage keys, as workerd's reader derives them
    /// (`do_classes`): a class keeps its key across renames, and a key is
    /// never reused, so a class created under a name an earlier class was
    /// keyed by gets `<name>~<n>` and starts empty. Classes only a binding
    /// names are left to the binding.
    fn do_classes(&self) -> Result<Vec<(String, String)>> {
        let mut classes: Vec<(String, String)> = Vec::new();
        let mut used: Vec<String> = Vec::new();
        let mut key = |c: &str| {
            let k = std::iter::once(c.to_owned())
                .chain((1..=used.len()).map(|n| format!("{c}~{n}")))
                .find(|k| !used.contains(k))
                .unwrap_or_default();
            used.push(k.clone());
            k
        };
        if self.exports.values().any(|e| e.kind == ExportType::DurableObject) && !self.migrations.is_empty() {
            bail!("exports and migrations cannot both declare Durable Objects");
        }
        let objects: BTreeMap<&String, &Export> =
            self.exports.iter().filter(|(_, e)| e.kind == ExportType::DurableObject).collect();
        let live = |c: &str| objects.iter().any(|(n, e)| n.as_str() == c && e.state == ExportState::Created);
        for (c, e) in &objects {
            let c = *c;
            match (&e.state, &e.storage, &e.renamed_to) {
                (ExportState::Created, Some(_), None) => {
                    let from = objects.iter().find(|(_, e)| e.renamed_to.as_ref() == Some(c));
                    let k = key(from.map_or(c, |(f, _)| f));
                    classes.push((c.clone(), k));
                }
                (ExportState::Deleted, None, None) => {}
                (ExportState::Renamed, None, Some(to)) => {
                    if objects.values().filter(|e| e.renamed_to.as_ref() == Some(to)).count() > 1 {
                        bail!("exports: more than one class is renamed to {to}");
                    }
                    if !live(to) {
                        bail!("exports: {c} is renamed to {to}, which is not live");
                    }
                }
                _ => bail!("exports: {c} has the wrong fields for its state"),
            }
        }
        for m in &self.migrations {
            // In wrangler's order: deletes, then renames, then new classes.
            let find = |classes: &[(String, String)], c: &str, what: &str| {
                classes
                    .iter()
                    .position(|(n, _)| n == c)
                    .ok_or_else(|| anyhow::anyhow!("migrations: {what} class {c} does not exist"))
            };
            for c in &m.deleted_classes {
                classes.remove(find(&classes, c, "deleted")?);
            }
            for r in &m.renamed_classes {
                let i = find(&classes, &r.from, "renamed")?;
                if find(&classes, &r.to, "").is_ok() {
                    bail!("migrations: renamed-to class {} already exists", r.to);
                }
                classes[i].0.clone_from(&r.to);
            }
            for c in m.new_classes.iter().chain(&m.new_sqlite_classes) {
                if find(&classes, c, "").is_ok() {
                    bail!("migrations: new class {c} already exists");
                }
                classes.push((c.clone(), key(c)));
            }
        }
        Ok(classes)
    }

    /// What the config sets that celeiro ignores, as warnings to print:
    /// deploy-to-Cloudflare settings, and environments.
    pub fn ignored(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .other
            .keys()
            .filter(|k| CLOUDFLARE_ONLY.contains(&k.as_str()))
            .map(|k| format!("ignoring `{k}`: it only applies to deploys to Cloudflare"))
            .collect();
        if self.other.get("env").is_some_and(|v| !is_empty(v)) {
            out.push("ignoring `env`: the top-level settings are deployed, as by `wrangler deploy` without --env".into());
        }
        out.extend(self.notes.iter().cloned());
        out
    }

    /// Whether `main` is bundled with esbuild, as wrangler and workerd do;
    /// with `"no_bundle": true` it is uploaded as one module.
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

    /// A deploy's hostnames: `flags` (as given on the command line or to the
    /// SYS API), then those `routes` give, lowercased and each once.
    pub fn deploy_hosts(flags: &[String], config: Option<&Self>) -> Result<Vec<String>> {
        let mut hosts: Vec<String> = Vec::new();
        for h in flags
            .iter()
            .map(|h| h.to_ascii_lowercase())
            .chain(config.map(Self::hosts).transpose()?.into_iter().flatten())
        {
            if !hosts.contains(&h) {
                hosts.push(h);
            }
        }
        Ok(hosts)
    }

    /// Fills `m`'s compatibility settings, bindings and vars from this config.
    /// `m.name` must already be the Worker's name. A deploy then requires a
    /// compatibility date, from here or from its caller.
    pub fn apply(&self, m: &mut WorkerManifest) -> Result<()> {
        // workerd gives a Secrets Store name one value in every store: in a
        // cluster of many owners, any worker could read any other's.
        if !self.secrets_store_secrets.is_empty() {
            bail!("secrets_store_secrets is probably never going to be supported by celeiro; use `celeirod secret put`");
        }
        m.classes = self
            .do_classes()?
            .into_iter()
            .map(|(class, key)| DurableObjectClass { class, key })
            .collect();
        m.services = self
            .services
            .iter()
            .map(|s| ServiceBinding {
                binding: s.binding.clone(),
                service: s.service.clone(),
                entrypoint: s.entrypoint.clone(),
                props: s.props.clone().map(Value::Object),
            })
            .collect();
        m.worker_loaders = self
            .worker_loaders
            .iter()
            .map(|l| WorkerLoaderBinding { binding: l.binding.clone() })
            .collect();
        m.version_metadata = self.version_metadata.as_ref().map(|v| v.binding.clone());
        m.tail_consumers = self.tail_consumers.iter().map(|t| t.service.clone()).collect();
        m.streaming_tail_consumers = self.streaming_tail_consumers.iter().map(|t| t.service.clone()).collect();
        m.hyperdrive = self
            .hyperdrive
            .iter()
            .map(|h| HyperdriveBinding { binding: h.binding.clone(), id: h.id.clone() })
            .collect();
        m.mtls_certificates = self
            .mtls_certificates
            .iter()
            .map(|c| MtlsBinding { binding: c.binding.clone(), certificate: c.certificate_id.clone() })
            .collect();
        m.analytics_engine_datasets = self
            .analytics_engine_datasets
            .iter()
            .map(|d| AnalyticsEngineBinding {
                binding: d.binding.clone(),
                dataset: d.dataset.clone().unwrap_or_else(|| d.binding.clone()),
            })
            .collect();
        m.browser = self.browser.as_ref().map(|b| b.binding.clone());
        let mut containers = Vec::new();
        for c in &self.containers {
            if c.image.starts_with('.') || c.image.starts_with('/') || c.image.ends_with("Dockerfile") {
                bail!(
                    "container {}: image {:?} is a Dockerfile; celeiro pulls images, it does not build them. \
                     Build and push it (docker build -t registry.example.com/app:1 . && docker push ...), then name the image",
                    c.class_name,
                    c.image
                );
            }
            containers.push(ContainerConfig { class: c.class_name.clone(), image: c.image.clone(), max_instances: c.max_instances });
        }
        m.containers = containers;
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
