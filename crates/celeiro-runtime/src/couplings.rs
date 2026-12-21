//! celeiro's couplings to workerd internals that a workerd binary shows:
//! the bundled Workers' source is embedded in it as text, so each name
//! celeiro relies on is a literal the binary must contain. Every node checks
//! a workerd before it runs it (`updates.rs`), and so does
//! `celeirod check-workerd` (after a bump, in CI). The full list, with what
//! this cannot see, is in docs/scope.md.

/// `(where celeiro depends on it, the literal text)`.
pub const NEEDED: &[(&str, &str)] = &[
    ("config/: bundled module", "/workerd/r2.js"),
    ("config/: bundled module", "/workerd/kv.js"),
    ("config/: bundled module", "/workerd/d1.js"),
    ("config/: bundled module", "/workerd/queues.js"),
    ("config/: bundled module", "/workerd/cron.js"),
    ("config/: bundled module", "/workerd/ratelimit.js"),
    ("config/: bundled module", "/workerd/workflows.js"),
    ("config/: KV's class", "export class KVNamespace"),
    ("config/: D1's class", "export class D1Database"),
    ("config/: queues' class", "export class QueueShard"),
    ("config/: cron's class", "export class Schedule"),
    ("config/: rate limit entrypoint", "export class RateLimit"),
    ("config/: Workflow API entrypoint", "WorkflowBinding"),
    ("workerd.rs: QUEUE_SHARDS", "const SHARDS = 1024;"),
    ("workerd.rs: queue_shard_name", "name = `${queue}#${"),
    ("workerd.rs: workflow_namespace_key", "miniflare-workflows-"),
    ("telemetry.rs: span", "kv_get"),
    ("telemetry.rs: span", "r2_get"),
    ("telemetry.rs: span", "r2_put"),
    ("telemetry.rs: span", "d1_"),
    ("telemetry.rs: span", "queue_send"),
    ("telemetry.rs: span", "durable_object_storage_"),
    ("telemetry.rs: span", "cloudflare.outcome"),
    ("telemetry.rs: span", "cloudflare.handler_type"),
];

/// The couplings `binary` lacks.
pub fn missing(binary: &[u8]) -> Vec<(&'static str, &'static str)> {
    NEEDED
        .iter()
        .filter(|(_, text)| memchr::memmem::find(binary, text.as_bytes()).is_none())
        .copied()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_is_missing() {
        let all: Vec<u8> = NEEDED.iter().flat_map(|(_, t)| t.bytes().chain(*b"\0")).collect();
        assert!(missing(&all).is_empty());
        let without_kv: Vec<u8> = NEEDED.iter().filter(|(_, t)| !t.contains("KVNamespace")).flat_map(|(_, t)| t.bytes().chain(*b"\0")).collect();
        assert_eq!(missing(&without_kv), vec![("config/: KV's class", "export class KVNamespace")]);
    }

    /// The pinned workerd, when `scripts/fetch-workerd.sh` put it in ./bin.
    #[test]
    fn the_pinned_workerd_has_them_all() {
        let bin = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bin/workerd");
        let Ok(bytes) = std::fs::read(&bin) else { return };
        assert_eq!(missing(&bytes), vec![]);
    }
}
