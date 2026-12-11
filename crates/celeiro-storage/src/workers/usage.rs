//! What deployed workers use together, worked out once for the config every
//! node renders and for what reads the bucket back (the inventory, metrics),
//! so the two never disagree on who owns what.

use super::*;
use std::collections::BTreeSet;

/// Workflow name → the worker that runs it. Names are cluster-wide and
/// deploys refuse one another worker owns; a duplicate that slips through
/// goes to the first worker in `workers`' order.
pub fn workflow_owners<'a>(workers: impl IntoIterator<Item = &'a WorkerManifest>) -> BTreeMap<&'a str, &'a str> {
    let mut owners = BTreeMap::new();
    for m in workers {
        for wf in &m.workflows {
            owners.entry(wf.name.as_str()).or_insert(m.name.as_str());
        }
    }
    owners
}

/// The Durable Object classes each worker exports, with their storage keys:
/// those it declares (`exports`, `migrations`) and those any worker's binding
/// names. Workers with none are left out.
pub fn durable_object_classes<'a>(workers: &[&'a WorkerManifest]) -> BTreeMap<&'a str, Vec<(&'a str, &'a str)>> {
    let mut bound: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for m in workers {
        for b in &m.durable_objects {
            bound.entry(b.owner(&m.name)).or_default().insert(&b.class);
        }
    }
    workers
        .iter()
        .map(|m| {
            let b = bound.get(m.name.as_str()).into_iter().flatten().copied();
            (m.name.as_str(), m.exported_classes(b))
        })
        .filter(|(_, c)| !c.is_empty())
        .collect()
}

/// Every queue the workers send to or consume, dead-letter queues included.
pub fn queue_names<'a>(workers: impl IntoIterator<Item = &'a WorkerManifest>) -> BTreeSet<&'a str> {
    let mut out = BTreeSet::new();
    for w in workers {
        out.extend(w.queues.iter().map(|b| b.queue.as_str()));
        for c in &w.queue_consumers {
            out.insert(c.queue.as_str());
            out.extend(c.dead_letter_queue.as_deref());
        }
    }
    out
}
