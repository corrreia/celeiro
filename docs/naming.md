# Names, hosts and labels

Celeiro has one flat namespace, like a single Cloudflare account: worker
names, hostnames, and the names of KV namespaces, D1 databases, R2 buckets
and queues are global. Two workers binding KV `main` share its data. A
platform serving several users on top of celeiro owns the naming: it deploys
each user's worker and resources under generated names (`w-7f3k9q2m`,
`kv-9d1x…`, as Cloudflare does with ids), refuses Durable Object bindings with a `script_name` naming
other users' workers, and never hands out `SYS`. Celeiro gives it three
guarantees:

- **Hostnames have one owner.** A deploy or rollback claims each host in
  `hosts/<host>` with an atomic create-if-absent and fails (SYS: 409) if
  another worker has it. Deleting a worker, or deploying without a host,
  frees it. Hosts are lowercase names or IPs, without a port.
- **`--new` only creates** (SYS: `"create": true`). It fails if the name is
  live *or was ever used*: a deleted worker's name keeps its versions and its
  Durable Objects, so reusing it would hand one user another's state. Of
  concurrent creates of one name, exactly one wins.
- **Labels** (`--label owner=42`; `--label owner=` removes one; SYS:
  `"labels": {"owner": "42", "tier": null}`) are kept across deploys and
  rollbacks, shown by `celeiro list` and the dashboard, and filter
  `celeiro list --label k=v` and `GET /workers?label=k=v`.
