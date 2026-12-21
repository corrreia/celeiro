# Names, hosts and labels

Celeiro has one flat namespace, like a single Cloudflare account: worker
names, hostnames, and the names of KV namespaces, D1 databases, R2 buckets
and queues are global. Two workers binding KV `main` share its data. A
platform serving several users on top of celeiro owns the naming: it deploys
each user's worker and resources under generated names (`w-7f3k9q2m`,
`kv-9d1x…`, as Cloudflare does with ids), refuses Durable Object bindings with a `script_name` naming
other users' workers, and never hands out `SYS`. Celeiro gives it three
guarantees, and a fourth for its own workers:

- **Hostnames have one owner.** A deploy or rollback claims each host in
  `hosts/<host>` with an atomic create-if-absent and fails (SYS: 409) if
  another worker has it. Deleting a worker, or deploying without a host,
  frees it. Hosts are lowercase names or IPs, without a port.
- **`--new` only creates** (SYS: `"create": true`). It fails if the name is
  live *or was ever used*: a delete takes the worker's versions but leaves
  its Durable Objects, and keeps the name in `deleted/<name>`, so reusing it
  would hand one user another's state. Of concurrent creates of one name,
  exactly one wins.
- **Labels** (`--label owner=42`; `--label owner=` removes one; SYS:
  `"labels": {"owner": "42", "tier": null}`) are kept across deploys and
  rollbacks, shown by `celeirod list` and the dashboard, and filter
  `celeirod list --label k=v` and `GET /workers?label=k=v`.
- **Only a worker with admin access to SYS reaches one.** Such a worker
  deploys and deletes every other, so a worker without that
  access may not call it, bind its Durable Objects or Workflows, or share a
  KV namespace, D1 database, R2 bucket or queue with it: the deploy fails,
  whichever of the two comes second, and a node leaves out a service binding
  that slipped through. The API worker (`celeiro.system=api`) is the one
  that may be called, by a service binding, as it asks each request who
  sends it; its data stays closed. Likewise the browser worker (Kitesurf) is reached
  through `browser` bindings, which keep its limits, and never by a service
  or Durable Object binding.
