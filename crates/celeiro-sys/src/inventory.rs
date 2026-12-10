//! What the cluster stores, from one listing of the bucket: bytes and
//! objects per area, per D1 database, KV namespace, queue, R2 bucket and
//! Durable Object class. Objects are attributed with [`crate::ids`], the
//! same derivation workerd uses, so nothing is asked of workerd.
//!
//! Listing is proportional to the number of objects in the bucket (tens of
//! thousands of keys take a minute or more on a slow store), and it competes
//! with workerd's own listings of leases and alarms. So the cluster scans at
//! most once per [`refresh`] (every minute while a scan is quick, less often
//! as the bucket grows, so that scanning never takes more than about a tenth
//! of the time): the node that finds the shared result stale
//! claims the scan in the bucket, runs it in the background and stores the
//! result at `cluster/inventory.json` for every node. Callers never wait for
//! a scan; they get the last result, which says how old it is.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use bytes::Bytes;
use celeiro_storage::workerd::{
    QUEUE_SHARDS, bundled_unique_key, class_unique_key, queue_shard_name, workflow_namespace_key,
};
use celeiro_storage::{CondPut, Store, WorkerManifest};
use serde::Serialize;
use tokio::sync::Mutex;

use crate::heartbeat::now_ms;
use crate::ids::{namespace_hash, object_id};

/// How often the cluster lists the bucket, given how long the last listing
/// took: ten times that, between one minute and fifteen.
pub fn refresh(took_ms: u64) -> Duration {
    Duration::from_millis(took_ms.saturating_mul(10))
        .clamp(Duration::from_secs(60), Duration::from_secs(15 * 60))
}
/// How long a node reuses the shared result before reading it again.
const LOCAL_TTL: Duration = Duration::from_secs(20);
/// A claim older than this belongs to a node that stopped mid-scan (a
/// restart, a crash): three times the last scan, between two minutes and
/// thirty.
fn claim_stale(took_ms: u64) -> Duration {
    Duration::from_millis(took_ms.saturating_mul(3)).clamp(Duration::from_secs(120), Duration::from_secs(30 * 60))
}
const SHARED: &str = "cluster/inventory.json";
const CLAIM: &str = "cluster/inventory.scanning";
/// workerd's bundled queue Worker spreads a queue over this many shards, `<queue>#<n>`.
const DO_PREFIX: &str = "workerd/v1/do/";
const R2_PREFIX: &str = "workerd/v1/services/r2/";
const KV_PREFIX: &str = "workerd/v1/services/kv/";

#[derive(Debug, Default, Clone, Copy, Serialize, PartialEq)]
pub struct Usage {
    pub objects: u64,
    pub bytes: u64,
}

impl Usage {
    fn add(&mut self, bytes: u64) {
        self.objects += 1;
        self.bytes += bytes;
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Named {
    pub name: String,
    /// Bucket objects and bytes (snapshots and logs for a Durable Object).
    #[serde(flatten)]
    pub usage: Usage,
    /// Durable Objects behind it: a D1 database or KV namespace is one, a
    /// queue one per shard in use, a class one per object.
    pub durable_objects: u64,
    /// Durable Object id → this name, for attributing telemetry.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Inventory {
    pub scanned_ms: u64,
    pub took_ms: u64,
    /// workers (code), durable_objects, r2, kv_blobs, cluster (workerd's
    /// leases, alarms, deployments), celeiro (heartbeats, hosts, keys),
    /// other (anything else under the prefix, such as other clusters' prefixes).
    pub areas: BTreeMap<String, Usage>,
    pub d1: Vec<Named>,
    pub kv: Vec<Named>,
    pub queues: Vec<Named>,
    pub r2: Vec<Named>,
    /// User Durable Object classes, `name` = class.
    pub classes: Vec<Named>,
    /// Workflows, `name` = the Workflow; one Durable Object per instance.
    pub workflows: Vec<Named>,
    /// Durable Object namespaces no deployed binding explains (deleted
    /// workers, renamed classes): their storage is still in the bucket.
    pub orphaned: Usage,
}

pub async fn get(store: &Store) -> Result<serde_json::Value> {
    static CACHE: Mutex<Option<(Instant, serde_json::Value)>> = Mutex::const_new(None);
    let mut cache = CACHE.lock().await;
    if let Some((at, v)) = cache.as_ref()
        && at.elapsed() < LOCAL_TTL
    {
        return Ok(v.clone());
    }
    let shared = match store.get(SHARED).await? {
        Some(b) => serde_json::from_slice::<serde_json::Value>(&b).ok(),
        None => None,
    };
    let stale = shared.as_ref().is_none_or(|v| {
        let age = now_ms().saturating_sub(v["scanned_ms"].as_u64().unwrap_or(0));
        age > refresh(v["took_ms"].as_u64().unwrap_or(0)).as_millis() as u64
    });
    if stale {
        let took_ms = shared.as_ref().and_then(|v| v["took_ms"].as_u64()).unwrap_or(0);
        claim_scan(store, claim_stale(took_ms)).await;
    }
    let Some(v) = shared else {
        anyhow::bail!("the bucket has not been scanned yet; a scan is running");
    };
    *cache = Some((Instant::now(), v.clone()));
    Ok(v)
}

/// Starts a scan in the background unless one runs, here or on another node.
async fn claim_scan(store: &Store, stale_after: Duration) {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.load(Ordering::Acquire) {
        return;
    }
    let claim = Bytes::from(now_ms().to_string());
    let claimed = match store.put_if_absent(CLAIM, claim.clone()).await {
        Ok(CondPut::Written { .. }) => true,
        Ok(CondPut::PreconditionFailed) => {
            // Someone is scanning, or died while scanning.
            let since = store
                .get(CLAIM)
                .await
                .ok()
                .flatten()
                .and_then(|b| std::str::from_utf8(&b).ok()?.parse::<u64>().ok());
            let stale =
                since.is_none_or(|t| now_ms().saturating_sub(t) > stale_after.as_millis() as u64);
            stale && store.put(CLAIM, claim).await.is_ok()
        }
        Err(e) => {
            tracing::warn!(error = %e, "claiming the inventory scan failed");
            false
        }
    };
    if !claimed || RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let store = store.clone();
    tokio::spawn(async move {
        let result = async {
            let started = Instant::now();
            let workers = store.list_workers().await?;
            let keys = store.list_sizes("").await?;
            let mut inv = scan(&workers, &keys);
            inv.took_ms = started.elapsed().as_millis() as u64;
            store.put(SHARED, serde_json::to_vec(&inv)?.into()).await?;
            tracing::info!(
                keys = keys.len(),
                took_ms = inv.took_ms,
                "bucket inventory scanned"
            );
            anyhow::Ok(())
        }
        .await;
        if let Err(e) = result {
            tracing::warn!(error = %e, "inventory scan failed");
        }
        let _ = store.delete(CLAIM).await;
        RUNNING.store(false, Ordering::Release);
    });
}

/// What a Durable Object namespace holds, by object id.
struct Namespace {
    /// object id → owner name (e.g. a database); None: every object is the owner's.
    names: Option<HashMap<String, String>>,
    owner: Option<String>,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    D1,
    Kv,
    Queues,
    Class,
    Workflow,
    System,
}

pub fn scan(workers: &[WorkerManifest], keys: &[(String, u64)]) -> Inventory {
    let mut d1: BTreeSet<&str> = BTreeSet::new();
    let mut kv: BTreeSet<&str> = BTreeSet::new();
    let mut queues: BTreeSet<&str> = BTreeSet::new();
    let mut r2: BTreeSet<&str> = BTreeSet::new();
    // (worker, class, storage key), as the config renders them.
    let mut classes: BTreeSet<(&str, &str, &str)> = BTreeSet::new();
    // Workflow name → the worker running it (the first, as the config does).
    let mut workflows: BTreeMap<&str, &str> = BTreeMap::new();
    for w in workers {
        for f in &w.workflows {
            workflows.entry(&f.name).or_insert(&w.name);
        }
        d1.extend(w.d1_databases.iter().map(|b| b.database.as_str()));
        kv.extend(w.kv_namespaces.iter().map(|b| b.namespace.as_str()));
        r2.extend(w.r2_buckets.iter().map(|b| b.bucket.as_str()));
        queues.extend(w.queues.iter().map(|b| b.queue.as_str()));
        for c in &w.queue_consumers {
            queues.insert(&c.queue);
            if let Some(d) = &c.dead_letter_queue {
                queues.insert(d);
            }
        }
    }
    let mut bound: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for w in workers {
        for b in &w.durable_objects {
            bound.entry(b.owner(&w.name)).or_default().push(&b.class);
        }
    }
    for w in workers {
        let b = bound.get(w.name.as_str()).into_iter().flatten().copied();
        classes.extend(w.exported_classes(b).into_iter().map(|(c, k)| (w.name.as_str(), c, k)));
    }

    let by_name = |key: &str, names: &BTreeSet<&str>| -> HashMap<String, String> {
        names
            .iter()
            .map(|n| (object_id(key, n), n.to_string()))
            .collect()
    };
    let (d1_key, kv_key, queues_key) = (
        bundled_unique_key("d1"),
        bundled_unique_key("kv"),
        bundled_unique_key("queues"),
    );
    let mut namespaces: HashMap<String, Namespace> = HashMap::new();
    namespaces.insert(
        namespace_hash(&d1_key),
        Namespace {
            names: Some(by_name(&d1_key, &d1)),
            owner: None,
            kind: Kind::D1,
        },
    );
    namespaces.insert(
        namespace_hash(&kv_key),
        Namespace {
            names: Some(by_name(&kv_key, &kv)),
            owner: None,
            kind: Kind::Kv,
        },
    );
    let queues_key_ref = queues_key.as_str();
    let shards: HashMap<String, String> = queues
        .iter()
        .flat_map(|q| {
            (0..QUEUE_SHARDS).map(move |n| {
                (
                    object_id(queues_key_ref, &queue_shard_name(q, n)),
                    q.to_string(),
                )
            })
        })
        .collect();
    namespaces.insert(
        namespace_hash(&queues_key),
        Namespace {
            names: Some(shards),
            owner: None,
            kind: Kind::Queues,
        },
    );
    namespaces.insert(
        namespace_hash(&bundled_unique_key("cron")),
        Namespace {
            names: None,
            owner: None,
            kind: Kind::System,
        },
    );
    for (worker, class, key) in &classes {
        namespaces.insert(
            namespace_hash(&class_unique_key(worker, key)),
            Namespace {
                names: None,
                owner: Some(format!("{worker}\u{0}{class}")),
                kind: Kind::Class,
            },
        );
    }

    for name in workflows.keys() {
        namespaces.insert(
            namespace_hash(&workflow_namespace_key(name)),
            Namespace {
                names: None,
                owner: Some(name.to_string()),
                kind: Kind::Workflow,
            },
        );
    }

    let mut areas: BTreeMap<String, Usage> = BTreeMap::new();
    let mut orphaned = Usage::default();
    // (kind, name) → usage and the distinct objects behind it.
    let mut found: HashMap<(u8, String), (Usage, BTreeSet<String>)> = HashMap::new();
    let mut r2_found: BTreeMap<String, Usage> = BTreeMap::new();

    for (key, size) in keys {
        let area = if key.starts_with("workers/") {
            "workers"
        } else if let Some(rest) = key.strip_prefix(DO_PREFIX) {
            let mut parts = rest.splitn(3, '/');
            let (ns, object) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            match namespaces.get(ns) {
                None => orphaned.add(*size),
                Some(n) if n.kind == Kind::System => {}
                Some(n) => {
                    let name = match (&n.names, &n.owner) {
                        (Some(names), _) => names.get(object).cloned(),
                        (None, owner) => owner.clone(),
                    };
                    match name {
                        Some(name) => {
                            let e = found.entry((n.kind as u8, name)).or_default();
                            e.0.add(*size);
                            e.1.insert(object.to_string());
                        }
                        // An object of a known namespace that no current name maps to.
                        None => orphaned.add(*size),
                    }
                }
            }
            "durable_objects"
        } else if let Some(rest) = key.strip_prefix(R2_PREFIX) {
            let bucket = rest.split('/').next().unwrap_or("");
            r2_found.entry(bucket.to_string()).or_default().add(*size);
            "r2"
        } else if key.starts_with(KV_PREFIX) {
            "kv_blobs"
        } else if key.starts_with("workerd/") {
            "cluster"
        } else if ["nodes/", "hosts/", "cluster/"]
            .iter()
            .any(|p| key.starts_with(p))
        {
            "celeiro"
        } else {
            // Not this cluster's: another prefix sharing the bucket, or stray files.
            "other"
        };
        areas.entry(area.to_string()).or_default().add(*size);
    }

    let named =
        |kind: Kind, names: &BTreeSet<&str>, ids_for: &dyn Fn(&str) -> Vec<String>| -> Vec<Named> {
            names
                .iter()
                .map(|n| {
                    let (usage, objects) = found
                        .get(&(kind as u8, n.to_string()))
                        .cloned()
                        .unwrap_or_default();
                    Named {
                        name: n.to_string(),
                        usage,
                        durable_objects: objects.len() as u64,
                        ids: ids_for(n),
                        worker: None,
                    }
                })
                .collect()
        };
    let none = |_: &str| Vec::new();
    Inventory {
        scanned_ms: now_ms(),
        took_ms: 0,
        areas,
        d1: named(Kind::D1, &d1, &|n| vec![object_id(&d1_key, n)]),
        kv: named(Kind::Kv, &kv, &none),
        queues: named(Kind::Queues, &queues, &none),
        r2: r2
            .iter()
            .map(|b| Named {
                name: b.to_string(),
                usage: r2_found.get(*b).copied().unwrap_or_default(),
                durable_objects: 0,
                ids: Vec::new(),
                worker: None,
            })
            .collect(),
        classes: classes
            .iter()
            .map(|(w, c, _)| {
                let (usage, objects) = found
                    .get(&(Kind::Class as u8, format!("{w}\u{0}{c}")))
                    .cloned()
                    .unwrap_or_default();
                Named {
                    name: c.to_string(),
                    usage,
                    durable_objects: objects.len() as u64,
                    ids: Vec::new(),
                    worker: Some(w.to_string()),
                }
            })
            .collect(),
        workflows: workflows
            .iter()
            .map(|(name, worker)| {
                let (usage, objects) = found
                    .get(&(Kind::Workflow as u8, name.to_string()))
                    .cloned()
                    .unwrap_or_default();
                Named {
                    name: name.to_string(),
                    usage,
                    durable_objects: objects.len() as u64,
                    ids: Vec::new(),
                    worker: Some(worker.to_string()),
                }
            })
            .collect(),
        orphaned,
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(json: serde_json::Value) -> WorkerManifest {
        let mut base = serde_json::json!({
            "name": "demo", "version": "v", "hosts": ["demo.example.com"], "main_module": "w.js",
            "compatibility_date": "2026-12-01", "created_ms": 0,
        });
        base.as_object_mut()
            .unwrap()
            .extend(json.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    #[test]
    fn scans_less_often_as_scans_get_slower() {
        assert_eq!(refresh(2_000), Duration::from_secs(60));
        assert_eq!(refresh(30_000), Duration::from_secs(300));
        assert_eq!(refresh(400_000), Duration::from_secs(900));
        assert_eq!(claim_stale(0), Duration::from_secs(120));
        assert_eq!(claim_stale(89_000), Duration::from_secs(267));
    }

    #[test]
    fn attributes_storage() {
        let w = manifest(serde_json::json!({
            "d1_databases": [{"binding": "DB", "database": "demo"}],
            "kv_namespaces": [{"binding": "KV", "namespace": "demo"}],
            "r2_buckets": [{"binding": "FILES", "bucket": "demo-files"}],
            "queues": [{"binding": "Q", "queue": "jobs"}],
            "durable_objects": [{"binding": "V", "class": "Visits"}],
        }));
        let obj = |key: &str, name: &str, file: &str| {
            format!(
                "{DO_PREFIX}{}/{}/{file}",
                namespace_hash(key),
                object_id(key, name)
            )
        };
        let keys: Vec<(String, u64)> = vec![
            ("workers/demo/manifest.json".into(), 10),
            (obj("celeiro.d1", "demo", "snapshot/a"), 100),
            (obj("celeiro.d1", "demo", "log/b"), 20),
            (obj("celeiro.d1", "gone", "snapshot/a"), 7),
            (obj("celeiro.kv", "demo", "snapshot/a"), 30),
            (obj("celeiro.queues", "jobs#3", "snapshot/a"), 5),
            (obj("celeiro.queues", "jobs#9", "snapshot/a"), 6),
            (obj("demo-Visits", "all", "snapshot/a"), 40),
            (obj("demo-Visits", "other", "snapshot/a"), 2),
            (obj("old-Thing", "x", "snapshot/a"), 9),
            (format!("{R2_PREFIX}demo-files/a.txt"), 3),
            (format!("{R2_PREFIX}demo-files/b.txt"), 4),
            ("workerd/v1/nodes/n1".into(), 1),
            ("nodes/n1.json".into(), 1),
            ("localtest/nodes/n1.json".into(), 5),
        ];
        let inv = scan(&[w], &keys);
        assert_eq!(
            inv.areas["workers"],
            Usage {
                objects: 1,
                bytes: 10
            }
        );
        assert_eq!(inv.areas["durable_objects"].objects, 9);
        assert_eq!(
            inv.areas["r2"],
            Usage {
                objects: 2,
                bytes: 7
            }
        );
        assert_eq!(inv.areas["cluster"].objects, 1);
        assert_eq!(inv.areas["celeiro"].objects, 1);
        assert_eq!(inv.areas["other"].bytes, 5);
        assert_eq!(
            inv.d1[0].usage,
            Usage {
                objects: 2,
                bytes: 120
            }
        );
        assert_eq!(inv.d1[0].durable_objects, 1);
        assert_eq!(inv.d1[0].ids, vec![object_id("celeiro.d1", "demo")]);
        assert_eq!(inv.kv[0].usage.bytes, 30);
        assert_eq!(
            (inv.queues[0].durable_objects, inv.queues[0].usage.bytes),
            (2, 11)
        );
        assert_eq!(
            inv.r2[0].usage,
            Usage {
                objects: 2,
                bytes: 7
            }
        );
        assert_eq!(inv.classes[0].name, "Visits");
        assert_eq!(
            (inv.classes[0].durable_objects, inv.classes[0].usage.bytes),
            (2, 42)
        );
        assert_eq!(
            inv.orphaned,
            Usage {
                objects: 2,
                bytes: 16
            }
        ); // "gone" and old-Thing
    }
}
