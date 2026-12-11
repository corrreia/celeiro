//! Names celeiro and workerd must agree on: the storage keys celeiro gives
//! the Durable Object namespaces it configures, and the names workerd's
//! bundled Workers give their own objects. The config renderer and the
//! storage inventory both use these, so they cannot drift apart.
//!
//! Everything here is a coupling to workerd internals, listed in
//! `docs/scope.md`: re-check it on every workerd bump.

/// The Durable Object classes of workerd's bundled Workers. Their storage
/// key (`uniqueKey`) is the class name, as workerd's wrangler reader sets it
/// (`server/cli/wrangler.rs`), so their objects are where workerd itself
/// would keep them. A user class's key is `<worker>-<class>`, which always
/// has a '-', so none can be one of these.
pub const D1_CLASS: &str = "D1Database";
pub const KV_CLASS: &str = "KVNamespace";
pub const QUEUES_CLASS: &str = "QueueShard";
pub const CRON_CLASS: &str = "Schedule";

/// The storage key of a Durable Object class `class` that `worker` exports.
/// Class names have no '-', so the pair is recoverable.
pub fn class_unique_key(worker: &str, class: &str) -> String {
    format!("{worker}-{class}")
}

/// Where a Workflow's instances live, cluster-wide: workerd's
/// `workflow_namespace_key` (`server/cluster/compose.rs`).
pub fn workflow_namespace_key(workflow: &str) -> String {
    format!("miniflare-workflows-{workflow}")
}

/// How many shards `/workerd/queues.js` spreads a queue over (`SHARDS`).
pub const QUEUE_SHARDS: u32 = 1024;

/// The Durable Object name of shard `n` of `queue` in `/workerd/queues.js`.
pub fn queue_shard_name(queue: &str, n: u32) -> String {
    format!("{queue}#{n}")
}
