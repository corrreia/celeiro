//! workerd's bundled Workers (`/workerd/<module>.js`) that back R2, KV, D1,
//! Queues, Cron and rate limits, and each worker's Workflows engine.

use super::*;

/// The bundled Workers some worker uses, and only those.
///
/// A bucket service keeps its objects in the cluster's bucket; with `local`,
/// for a check outside the cluster, on the disk service [`DO_STORAGE`].
pub(super) fn workers(out: &mut Out, manifests: &[&WorkerManifest], local: bool) -> Result<()> {
    let disk = if local { format!(", localDisk = {}", q(DO_STORAGE)) } else { String::new() };
    let uses = |f: fn(&WorkerManifest) -> bool| manifests.iter().any(|m| f(m));
    if uses(|m| !m.r2_buckets.is_empty()) {
        let objects = format!("{R2}-objects");
        bundled(
            out,
            R2,
            "r2",
            &[],
            None,
            &[format!("(name = \"BLOBS\", service = {})", q(&objects))],
        )?;
        writeln!(out.services, "    (name = {}, bucket = (path = \"r2\"{disk})),", q(&objects))?;
    }
    if uses(|m| !m.kv_namespaces.is_empty()) {
        let blobs = format!("{KV}-blobs");
        bundled(
            out,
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
        writeln!(out.services, "    (name = {}, bucket = (path = \"kv\"{disk})),", q(&blobs))?;
    }
    if uses(|m| !m.d1_databases.is_empty()) {
        bundled(
            out,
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
            out,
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
            out,
            CRON,
            "cron",
            &["service_binding_extra_handlers"],
            Some(CRON_CLASS),
            &bindings,
        )?;
    }

    if uses(|m| !m.ratelimits.is_empty()) {
        // Counts live in this isolate: per node, like Cloudflare's per location.
        bundled(out, RATELIMIT, "ratelimit", &[], None, &[])?;
    }
    Ok(())
}

/// Workflows: each worker defining some gets its own engine, as workerd's
/// wrangler path does. Their names are cluster-wide; deploys refuse a name
/// another worker owns, and a duplicate that slips through is left to the
/// worker first in name order. Returns who runs each.
pub(super) fn workflow_engines<'a>(out: &mut Out, manifests: &[&'a WorkerManifest]) -> Result<BTreeMap<&'a str, &'a str>> {
    let workflow_owner = workflow_owners(manifests.iter().copied());
    for m in manifests {
        for wf in &m.workflows {
            let owner = workflow_owner[wf.name.as_str()];
            if owner != m.name {
                tracing::warn!(workflow = %wf.name, worker = %m.name, owner = %owner, "workflow already defined by another worker; ignoring");
            }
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
        writeln!(out.services, "    (name = {}, worker = .wf{i}),", q(&engine))?;
        write!(
            out.defs,
            "\nconst wf{i} :Workerd.Worker = (\n  modules = [ (name = \"workflows.js\", bundled = \"/workerd/workflows.js\") ],\n  compatibilityDate = {},\n  compatibilityFlags = [{flags}],\n  durableObjectStorage = (localDisk = {}),\n  bindings = [{}],\n);\n",
            q(BUNDLED_DATE),
            q(DO_STORAGE),
            bindings.join(", ")
        )?;
    }
    Ok(workflow_owner)
}

/// One of workerd's bundled Workers (`/workerd/<module>.js`), with its
/// Durable Object class if it has one.
fn bundled(
    out: &mut Out,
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
    writeln!(out.services, "    (name = {}, worker = .{ident}),", q(name))?;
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
        out.defs,
        "\nconst {ident} :Workerd.Worker = (\n  modules = [ (name = {}, bundled = {}) ],\n  compatibilityDate = {},\n  compatibilityFlags = [{}],\n{actors}  bindings = [{}],\n);\n",
        q(&format!("{module}.js")),
        q(&format!("/workerd/{module}.js")),
        q(BUNDLED_DATE),
        flags.join(", "),
        bindings.join(", ")
    )?;
    Ok(())
}
