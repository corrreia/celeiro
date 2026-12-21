# Stress test

Deploys a swarm of apps that use every binding celeiro offers, in random
mixes, and keeps them busy with random traffic for as long as you like. It
answers: does a cluster stay up, correct and reasonably fast with hundreds of
workers, shared databases and buckets, queues with retries and dead letters,
Workflows, alarms, crons and redeploys going on at once?

| File | What it is |
|---|---|
| `app.js` | The one module every app runs. Each request names an action (`/kv.get`, `/d1.batch`, `/wf.start`...); what an app can do depends on its bindings |
| `plan.py` | Plans N apps: a profile for each, bindings over shared pools, action weights → `plan.json` |
| `deploy.py` | `up [START END]` deploys them with the CLI, labelled `test=stress`; `down` deletes them |
| `load.py` | Random traffic straight at the nodes; a stats line per minute and a summary by action and node |
| `watch.py` | Each node's state (generation, workers loaded, memory, restarts) as the nodes push it: a small OTLP receiver |

## Profiles

| Profile | Bindings | Does |
|---|---|---|
| web | KV, D1 | KV cache in front of D1 (cache-aside), invalidated on write |
| media | R2 | Gets, range reads, heads, conditional gets, puts up to 4 MiB, multipart uploads, lists, deletes |
| data | D1 | Reads, writes, batches, `raw()`, `exec()`, a heavier self-join; consumes queues |
| stateful | Durable Object | SQL and key-value storage, alarms that re-arm, lists, fan-out to 5 objects, `deleteAll()`, and calls spread over 50,000 objects per app, so objects pile up by the thousand |
| pipeline | Queue, D1 | `send`, `sendBatch`, `delaySeconds`; consumers retry about 5% of messages, which end in dead letter queues |
| flow | Workflow, KV, D1 | Instances that sleep, retry a flaky step, wait for an event that sometimes comes; status checks, terminations |
| gateway | Rate limit, KV | Rate-limited keys; with `plan.py --peers`, `fetch()` to other apps through the router |
| cache | KV | Gets, puts with TTLs, metadata, lists, deletes, values up to 1 MB (stored as blobs) |
| mixed | 2–5 at random | The actions of each |
| static | none | `ok` and some CPU |

Every app also answers `ok`, `cpu` (up to a few hundred ms of CPU) and
`boom` (an uncaught exception, counted apart from real failures). About one
app in ten with D1 or KV has a cron trigger.

## Running it

```sh
cd stress
python3 plan.py 300 --domain celeiro.example.com
export CELEIRO_BUCKET=s3://... AWS_ENDPOINT_URL=... AWS_ACCESS_KEY_ID=... AWS_SECRET_ACCESS_KEY=...
python3 deploy.py up 0 100                 # in stages, watching memory
echo 100 > active                          # how many apps load.py drives
python3 load.py --nodes 192.0.2.1:8080,192.0.2.2:8080 --duration 7200 > load.log &
python3 watch.py 4318 > nodes.log &          # then, once:
celeirod settings otlp http://<this host>:4318 --no-traces --no-logs --metrics-interval 60
python3 deploy.py up 100 300 && echo 300 > active
...
python3 deploy.py down
```

Requests from `load.py` go to the nodes directly, so the apps' hostnames
need no DNS. `--peers` makes gateways call other apps with `fetch()`: that
needs `*.domain` to resolve to the nodes at public addresses, since workerd
refuses connections to private ones (as Cloudflare does).

Failures are 5xx answers other than `boom`, 404s (an action the plan gave an
app without its binding) and connection errors. The summary lists the most
common with sample bodies.

`deploy.py down` deletes the workers, not their data: D1 databases, KV
namespaces, R2 objects, queue shards, Durable Objects and Workflow instances
stay in the bucket, shown as orphaned by the metrics until removed.
