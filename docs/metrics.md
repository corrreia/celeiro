# Metrics

Every node serves `/metrics` on its ops port (`CELEIRO_OPS_LISTEN`,
`:8081`), next to `/readyz`. The answer is the whole cluster, the same on
every node: it is built from every node's heartbeat in the bucket
(`nodes/<node>.json`, every 10 s), the manifests and the bucket inventory,
not from the node that answers. So point Prometheus or VictoriaMetrics at one
address, a load balancer in front of the ops ports
(`deploy/victoriametrics-scrape.yml`), not at every node: each series would
come once per node. A node that stops writing heartbeats shows
`celeiro_node_up 0`; its counters drop out. Renders are cached 5 s.

It describes the platform as a whole: how much is deployed, how
busy and how fast it is, and how much it stores. Per-node series carry
`node`; sum it away for cluster totals. Other labels are small fixed sets
(`op`, `handler`, `code`, `access`, `kind`), never a worker, database or
bucket, so the number of series doesn't grow with what you deploy.

| Where it comes from | Series |
|---|---|
| Manifests | `celeiro_resources{kind}` (workers, D1 databases, KV namespaces, R2 buckets, queues, crons, Durable Object classes, Workflows, rate limits) |
| Each node | `celeiro_node_up`, `celeiro_node_serving`, `celeiro_node_health{state}` (what its `/readyz` says), `celeiro_node_generation`, `celeiro_node_info{version}`, `celeiro_node_start_time_seconds`, `celeiro_node_heartbeat_age_seconds`, `celeiro_node_workers_loaded`, `celeiro_workerd_processes` (two while a generation swaps), `celeiro_workerd_restarts_total`, `celeiro_generation_failures_total`, `celeiro_telemetry_enabled`, `celeiro_telemetry_spans_total`, `celeiro_telemetry_dropped_series_total` (spans not counted because the node keeps too many series), `celeiro_process_cpu_seconds_total{process=celeiro\|workerd}`, `celeiro_process_resident_memory_bytes` (the machine's own CPU, memory and load: use a node exporter) |
| The router | `celeiro_requests_total{code}`, `celeiro_request_duration_seconds`, all workers together; `celeiro_unrouted_requests_total` (hosts no worker claims), `celeiro_upstream_errors_total` (requests it could not deliver to workerd) |
| workerd's traces | `celeiro_invocations_total{handler,system}`, `celeiro_kv_operations_total{op,access,cache}`, `celeiro_r2_operations_total{op,access}`, `celeiro_r2_bytes_total{direction}`, `celeiro_d1_calls_total{op}`, `celeiro_d1_queries_total{method}`, `celeiro_d1_rows_read_total`, `celeiro_d1_rows_written_total`, `celeiro_queue_sends_total`, `celeiro_queue_batches_total`, `celeiro_queue_messages_delivered_total`, `celeiro_cron_runs_total`, `celeiro_do_storage_operations_total{op,access,system}`, `celeiro_do_active_objects{system}`, `celeiro_subrequests_total`, each with `_errors_total` and a `_duration_seconds` histogram. `access` is `read` or `write` |
| A listing of the bucket (every 60 s at most) | `celeiro_storage_bytes{area}`, `celeiro_storage_objects{area}`, `celeiro_resource_storage_bytes{kind}`, `celeiro_r2_objects`, `celeiro_do_objects`, `celeiro_workflow_instances`, `celeiro_queue_shards`, `celeiro_storage_orphaned_bytes`, `celeiro_storage_orphaned_objects`; `celeiro_inventory_up` (0 while no listing could be read), `celeiro_inventory_age_seconds`, `celeiro_inventory_scan_seconds` |
| The node that answers | `celeiro_metrics_render_seconds` |

For figures per worker, database or bucket (per customer, say), write a
metrics Worker of your own with `--sys read`: `env.SYS.nodes.list()` returns
each node's heartbeat with its trace counts by worker, binding and Durable
Object, `env.SYS.inventory()` the bucket's usage by database, bucket and
class, and `env.SYS.workers.list()` the manifests. The built-in renderer,
`crates/celeiro-ops/src/metrics.rs`, shows what each field means.

The trace counts use workerd's own OpenTelemetry export: celeiro sets
`tracing.otlp` to a unix socket it serves and counts the spans (one per
invocation and one per binding call) without keeping them. Durable Object
work, D1 queries included, is counted on the node that runs the object.
Storage is attributed by computing each object's path the way workerd does
(`do/<namespace hash>/<object id>`), so nothing is asked of workerd.

Costs and limits:
- **Throughput:** in a local benchmark of a page making about 15 binding
  calls per request, it cost about 6% of throughput. Turn it off with
  `CELEIRO_TELEMETRY=false`. Router metrics, process metrics and storage
  metrics stay.
- **CPU time:** workerd doesn't measure it per invocation, so durations are
  wall time.
- **D1 and queue-send spans:** they don't name their binding, so the
  heartbeats can tell which worker made a call but not which database or
  queue it went to.
- **Your own OpenTelemetry collector:** while celeiro holds `tracing.otlp`, a
  collector of your own can't receive workerd's traces too.
