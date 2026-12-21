# Metrics

celeiro pushes its metrics over OpenTelemetry (OTLP/HTTP, JSON) to the
collector named in the cluster's settings, with workerd's traces and logs
([below](#the-collector)). There is nothing to scrape: nodes come and go
(upgrades, more nodes for a busy hour) and nobody has to know their
addresses. The usual receiver is an OpenTelemetry Collector, which writes on
to Prometheus, VictoriaMetrics, Grafana, Datadog and the rest; a backend
that takes OTLP/HTTP with JSON bodies directly works too (celeiro doesn't send
protobuf).

The series come in two sets, so that none arrives twice:

- **Each node's**, pushed by every node: what happened on it (requests,
  invocations and binding calls, CPU, memory, generations). The resource
  carries `service.instance.id` and `celeiro.node`, and every point `node`.
  Sum the nodes in the collector or in queries: `sum(rate(...))`, never
  `rate(sum(...))`. A new node starts its counters at 0, and every point
  carries `startTimeUnixNano`, so a restart is a reset, not a drop. A node
  pushes once more as it stops, so what it counted since its last push isn't
  lost; after that its series go stale and drop out of the sums.
- **The cluster's**, pushed by one node: what is deployed, the bucket, and
  `celeiro_node_up` / `celeiro_node_heartbeat_age_seconds` for every node seen
  in the last hour (`nodes/<node>.json`), so a node that died without a word
  still shows, as down. That node is the first by name of those with a fresh
  heartbeat that aren't draining; when it goes, the next takes over within
  three heartbeats, and while they hand over both may push once or twice.
  The resource has no instance.

The series cover the platform as a whole: what is deployed, load, latency
and storage. Per-node series carry `node`; sum it away for cluster totals.
Counters are named here as Prometheus shows them; over OTLP they are
cumulative sums without `_total`, which Prometheus adds back when it takes
OTLP. Other labels are small fixed sets
(`op`, `handler`, `code`, `access`, `kind`), never a worker, database or
bucket, so the number of series doesn't grow with what you deploy.

| Where it comes from (set) | Series |
|---|---|
| Manifests (cluster) | `celeiro_resources{kind}` (workers, D1 databases, KV namespaces, R2 buckets, queues, crons, Durable Object classes, Workflows, rate limits) |
| Each node's heartbeat (cluster) | `celeiro_node_up`, `celeiro_node_heartbeat_age_seconds` |
| Each node (node) | `celeiro_node_serving`, `celeiro_node_health{state}` (what its `/readyz` says), `celeiro_node_generation`, `celeiro_node_info{version}`, `celeiro_node_start_time_seconds`, `celeiro_node_workers_loaded`, `celeiro_node_workers_refused` (deployed versions workerd refused to start, which the node leaves out: `celeirod list` names them), `celeiro_workerd_processes` (two while a generation swaps), `celeiro_workerd_restarts_total`, `celeiro_generation_failures_total`, `celeiro_telemetry_enabled`, `celeiro_telemetry_spans_total`, `celeiro_telemetry_dropped_series_total` (spans not counted because the node keeps too many series), `celeiro_otlp_enabled`, `celeiro_otlp_exports_total{result}` (pushes to the cluster's collector, [below](#the-collector)), `celeiro_process_cpu_seconds_total{process=celeiro\|workerd}`, `celeiro_process_resident_memory_bytes` (the machine's own CPU, memory and load: use a node exporter) |
| The router (node) | `celeiro_requests_total{code}`, `celeiro_request_duration_seconds`, all workers together; `celeiro_unrouted_requests_total` (hosts no worker claims), `celeiro_upstream_errors_total` (requests it could not deliver to workerd) |
| workerd's traces (node) | `celeiro_invocations_total{handler,system}`, `celeiro_kv_operations_total{op,access,cache}`, `celeiro_r2_operations_total{op,access}`, `celeiro_r2_bytes_total{direction}`, `celeiro_d1_calls_total{op}`, `celeiro_d1_queries_total{method}`, `celeiro_d1_rows_read_total`, `celeiro_d1_rows_written_total`, `celeiro_queue_sends_total`, `celeiro_queue_batches_total`, `celeiro_queue_messages_delivered_total`, `celeiro_cron_runs_total`, `celeiro_do_storage_operations_total{op,access,system}`, `celeiro_do_active_objects{system}`, `celeiro_subrequests_total`, each with `_errors_total` and a `_duration_seconds` histogram. `access` is `read` or `write` |
| A listing of the bucket, every 60 s at most (cluster) | `celeiro_storage_bytes{area}`, `celeiro_storage_objects{area}`, `celeiro_resource_storage_bytes{kind}`, `celeiro_r2_objects`, `celeiro_do_objects`, `celeiro_workflow_instances`, `celeiro_queue_shards`, `celeiro_storage_orphaned_bytes`, `celeiro_storage_orphaned_objects`; `celeiro_inventory_up` (0 while no listing could be read), `celeiro_inventory_age_seconds`, `celeiro_inventory_scan_seconds` |

For figures per worker, database or bucket, write a metrics Worker with
`--sys read`: `env.SYS.nodes.list()` returns
each node's heartbeat with its trace counts by worker, binding and Durable
Object, `env.SYS.inventory()` the bucket's usage by database, bucket and
class, and `env.SYS.workers.list()` the manifests. The built-in series,
`crates/celeiro-node/src/metrics/`, show what each field means.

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
  collector of your own can't receive workerd's traces directly: set it in the
  cluster's settings instead (below), and celeiro forwards them.

## The collector

Name an OTLP/HTTP collector in the cluster's settings, kept in the bucket
(`cluster/settings.json`) and read by every node within 15 s:

```sh
celeirod settings otlp https://otel.example.com:4318 --header "authorization=Bearer $TOKEN"
celeirod settings otlp --off
```

(or `env.SYS.settings.put`, or the dashboard's Settings page). Headers are
sealed with the KMS, as workers' secrets are. Every signal is JSON, posted to
`<endpoint>/v1/traces`, `/v1/logs` and `/v1/metrics`; `--no-traces`,
`--no-logs` and `--no-metrics` leave one out, and `--metrics-interval` (30 s)
sets how often metrics go. Nothing arrives twice:

- **Traces and logs:** each node forwards what its own workerd exports: a span
  for every invocation and binding call, and the invocations' `console` calls
  and uncaught exceptions, with their trace ids. A span or log record is made
  on one node only. `service.name` is the worker, as workerd sets it; celeiro
  adds `celeiro.node`, `celeiro.version` and `service.namespace=celeiro`.
  workerd starts a trace at the invocation: it doesn't continue a
  `traceparent` from the request.
- **Metrics:** each node's from every node, the cluster's from one, as above.

Without a collector there are no metrics outside the dashboard, which reads
the heartbeats.

Exports are sent once: a collector that refuses or can't be reached loses
them, as with workerd's own exporter. `celeiro_otlp_exports_total{result}`
counts them per node (`sent`, `failed`, `dropped` when eight are already on
their way). With `CELEIRO_TELEMETRY=false` there are no traces or logs to
forward; metrics are still pushed.
