#!/usr/bin/env bash
# Checks celeiro's couplings to workerd internals (docs/scope.md) against a
# workerd binary: the bundled Workers' source is embedded in it as text.
# Run it after bumping WORKERD_VERSION:
#   ./scripts/fetch-workerd.sh && ./scripts/check-workerd.sh
# What it cannot see (the bucket layout in workerd's Rust code) is covered by
# the tests of crates/celeiro-sys/src/ids.rs and inventory.rs.
set -euo pipefail
BIN="${1:-$(dirname "$0")/../bin/workerd}"
[ -x "$BIN" ] || { echo "no workerd at $BIN (run scripts/fetch-workerd.sh)" >&2; exit 1; }
"$BIN" --version

fail=0
need() { # <where celeiro depends on it> <literal text>
  if grep -aqF -- "$2" "$BIN"; then
    printf 'ok    %-44s %s\n' "$1" "$2"
  else
    printf 'GONE  %-44s %s\n' "$1" "$2"; fail=1
  fi
}

# config.rs: bundled Worker paths and their Durable Object classes.
for m in r2 kv d1 queues cron ratelimit workflows secrets-store; do
  need "config.rs: bundled module" "/workerd/$m.js"
done
need "config.rs: KV's class" "export class KVNamespace"
need "config.rs: D1's class" "export class D1Database"
need "config.rs: queues' class" "export class QueueShard"
need "config.rs: cron's class" "export class Schedule"
need "config.rs: rate limit entrypoint" "export class RateLimit"
need "config.rs: secrets store entrypoint" "class SecretsStoreSecret"
need "config.rs: secrets store value binding" 'env:${name}'
need "config.rs: Workflow API entrypoint" "WorkflowBinding"

# workerd.rs: names the inventory recomputes.
need "workerd.rs: QUEUE_SHARDS" "const SHARDS = 1024;"
need "workerd.rs: queue_shard_name" 'name = `${queue}#${'
need "workerd.rs: workflow_namespace_key" "miniflare-workflows-"

# telemetry.rs: span names and attributes it counts.
for s in kv_get r2_get r2_put d1_ queue_send durable_object_storage_ \
         cloudflare.outcome cloudflare.handler_type; do
  need "telemetry.rs: span" "$s"
done

if [ "$fail" = 1 ]; then
  echo "some couplings changed: update celeiro before using this workerd" >&2
  exit 1
fi
echo "all couplings found"
