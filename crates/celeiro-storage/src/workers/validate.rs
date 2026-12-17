//! Checks of a whole manifest, and of an upload against it, before anything is written.

use super::*;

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

/// Everything a deploy or rollback checks before writing.
pub(super) fn validate_manifest(m: &WorkerManifest) -> Result<()> {
    validate_worker_name(&m.name)?;
    validate_compatibility_date(&m.compatibility_date)?;
    validate_main(m)?;
    validate_files(m)?;
    validate_bindings(m)?;
    validate_hosts(m)?;
    validate_labels(&m.labels)
}

/// The main module's name; or, for an assets-only worker, that it has assets
/// and nothing that needs a Worker, as workerd's reader checks (`assets_only`).
pub(super) fn validate_main(m: &WorkerManifest) -> Result<()> {
    if !m.is_assets_only() {
        return validate_module_name(&m.main_module);
    }
    let needs_worker = [
        ("assets", m.assets.is_none()),
        ("modules", !m.modules.is_empty()),
        ("vars", !m.vars.is_empty()),
        ("secrets", m.secrets.as_ref().is_some_and(|s| !s.names.is_empty())),
        ("durable_objects", !m.durable_objects.is_empty() || !m.classes.is_empty()),
        ("kv_namespaces", !m.kv_namespaces.is_empty()),
        ("r2_buckets", !m.r2_buckets.is_empty()),
        ("d1_databases", !m.d1_databases.is_empty()),
        ("queues", !m.queues.is_empty() || !m.queue_consumers.is_empty()),
        ("triggers.crons", !m.crons.is_empty()),
        ("ratelimits", !m.ratelimits.is_empty()),
        ("workflows", !m.workflows.is_empty()),
        ("services", !m.services.is_empty()),
        ("worker_loaders", !m.worker_loaders.is_empty()),
        ("version_metadata", m.version_metadata.is_some()),
        ("tail_consumers", !m.tail_consumers.is_empty() || !m.streaming_tail_consumers.is_empty()),
        ("hyperdrive", !m.hyperdrive.is_empty()),
        ("mtls_certificates", !m.mtls_certificates.is_empty()),
        ("analytics_engine_datasets", !m.analytics_engine_datasets.is_empty()),
        ("browser", m.browser.is_some()),
        ("containers", !m.containers.is_empty()),
        ("assets.binding", m.assets.as_ref().is_some_and(|a| a.binding.is_some())),
        ("sys", m.sys.is_some()),
    ];
    match needs_worker.iter().find(|(_, set)| *set) {
        Some(("assets", _)) => bail!("no main module: a worker without one serves only its assets, and has none"),
        Some((field, _)) => bail!("{field} needs a Worker, but there is no main module"),
        None => Ok(()),
    }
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

pub(super) fn validate_bindings(m: &WorkerManifest) -> Result<()> {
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
        .chain(m.hyperdrive.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.mtls_certificates.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.analytics_engine_datasets.iter().map(|b| (&b.binding, b.validate())))
        .chain(m.browser.iter().map(|b| (b, validate_binding_name(b))))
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
    let mut tails = std::collections::HashSet::new();
    for t in m.tail_consumers.iter().chain(&m.streaming_tail_consumers) {
        validate_worker_name(t)?;
        if *t == m.name {
            bail!("tail consumer {t}: a worker can't tail itself");
        }
        if !tails.insert(t) {
            bail!("tail consumer {t} is named twice");
        }
    }
    let mut contained = std::collections::HashSet::new();
    for c in &m.containers {
        c.validate()?;
        if !m.classes.iter().any(|k| k.class == c.class) {
            bail!("container for class {}: the worker exports no Durable Object class of that name", c.class);
        }
        if !contained.insert(&c.class) {
            bail!("class {} has two containers", c.class);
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

/// The upload holds exactly the files the manifest names.
pub(super) fn check_upload(m: &WorkerManifest, u: &Upload) -> Result<()> {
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
