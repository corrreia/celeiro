# Backups

A cluster is its bucket plus the master key that opens its secrets. Nodes
hold nothing. So keep three things, the last two apart from the first:

| What | Why |
|---|---|
| A copy of the bucket | Workers, their data, the cluster's settings and its key (`cluster/key`). Everything but the secrets is in clear: guard it as you guard the bucket |
| The master key (`CELEIRO_KMS`) | without it a restored cluster runs with every secret `null`. With `local`, save `CELEIRO_KMS_KEY` in a password manager. A cloud KMS key cannot be exported: protect it from deletion, and a copy meant for another account or region needs access to it there |
| Terraform's state, if you use it | on Proxmox it holds `CELEIRO_KMS_KEY` (`terraform output -raw kms_key`) |

## Never copy a bucket while its nodes write

`rclone sync` or `aws s3 sync` of a bucket in use mixes instants. A Durable
Object is a `leader.json` naming a log, and files of that log, which workerd
replaces as it compacts them or as the object moves. A copy that has the one
without the other **opens as an empty database, with no error**; D1, KV and
queues are Durable Objects too. In the [test](#what-was-tested), 23 of 40
objects came up empty this way and 2 did not open.

Copy the bucket as it was at one instant, which any store with versioning can
give, or stop every node first.

## Keep history in the bucket

With versioning on, the store keeps what is deleted or overwritten, and the
bucket can be read, copied or put back as it was at any second. It undoes a
mistake (a deleted Worker, a bad migration); it is not a second copy.

| Store | How |
|---|---|
| AWS, by `deploy/terraform` | on for a bucket the module makes; `bucket_history_days` (7). With `create_bucket = false`, turn it on yourself, below |
| Azure, by `deploy/terraform` | on, as point-in-time restore; `bucket_history_days` (7) |
| Google Cloud | [soft delete](https://docs.cloud.google.com/storage/docs/soft-delete), on by default for 7 days. It brings back single objects (`gcloud storage restore`); putting the whole bucket back at an instant with it is untested, so also keep [copies made with the nodes stopped](#without-versioning) |
| S3, RustFS, MinIO, Ceph RGW | turn on versioning, below. RustFS's docs ask for [at least four disks](https://docs.rustfs.com/features/versioning), but 1.1.0 took it on one |
| Garage, Cloudflare R2 | [neither](https://garagehq.deuxfleurs.fr/documentation/reference-manual/s3-compatibility/) [has it](https://developers.cloudflare.com/r2/api/s3/api/): [stop the nodes](#without-versioning) |

```sh
aws s3api put-bucket-versioning --bucket celeiro --versioning-configuration Status=Enabled
aws s3api put-bucket-lifecycle-configuration --bucket celeiro --lifecycle-configuration '{"Rules": [
  {"ID": "history", "Status": "Enabled", "Filter": {}, "NoncurrentVersionExpiration": {"NoncurrentDays": 7}},
  {"ID": "leases", "Status": "Enabled", "Filter": {"Prefix": "workerd/v1/nodes/"}, "NoncurrentVersionExpiration": {"NoncurrentDays": 1}},
  {"ID": "heartbeats", "Status": "Enabled", "Filter": {"Prefix": "nodes/"}, "NoncurrentVersionExpiration": {"NoncurrentDays": 1}}]}'
```

(With `--endpoint-url` for a store that is not AWS.) The second command
replaces any lifecycle rules the bucket has. It matters: each node rewrites
its lease every 3 s, so without it versions pile up for ever.

## Back up

With [rclone](https://rclone.org) (tested with 1.72) and two remotes, `live` for
the cluster's store and `backup` for another one, ideally elsewhere. The
flags are the same in every command here:

- `-M` keeps object metadata, where workerd's R2 stores `httpMetadata` and
  `customMetadata`. Without it they are lost.
- The two `--exclude` leave out leases and heartbeats. They are of no use
  later, and a restored node that read the lease of a node still running would
  send it requests.

If `CELEIRO_BUCKET` has a prefix (`s3://bucket/prefix`), put it in the rclone
paths too.

### With versioning, while the cluster runs

```sh
T=$(date -u -d '1 minute ago' +%Y-%m-%dT%H:%M:%SZ)
rclone sync "live,version_at=\"$T\":celeiro" backup:celeiro-backup -M \
  --exclude '/nodes/**' --exclude '/workerd/v1/nodes/**' \
  && date -u +%Y-%m-%dT%H:%M:%SZ >> celeiro-backups.log
```

`version_at` belongs inside the source's name: as a flag it applies to the
destination too, and rclone refuses to write. Every write acknowledged by `T`
is in the copy. Run it from cron, on a machine that is not a node, and alert
when it exits non-zero: such a copy is incomplete. The next run copies only
what changed. Turn on versioning in the backup bucket as well, or each run
replaces your only copy. The last line of `celeiro-backups.log` is then when
the backup bucket last held a complete one.

This works on S3 and stores that list versions as it does. rclone has no such
option for Google Cloud and Azure: there, stop the nodes, or go back
[in place](#roll-back-in-place) (Azure).

### Without versioning

Stop every node ([how](#stop-every-node)), copy, start them:

```sh
rclone sync live:celeiro backup:celeiro-backup -M \
  --exclude '/nodes/**' --exclude '/workerd/v1/nodes/**'
```

A directory can be the destination, on a filesystem with extended attributes
(ext4, xfs, btrfs, ZFS), which hold the metadata. But it cannot hold both an
R2 object `a` and an `a/b`; a bucket can.

## Restore

### Stop every node

All of them, before touching the bucket: a node still running writes over what
you restore.

- systemd: `sudo systemctl stop celeiro` on each.
- `deploy/terraform` on a cloud: `node_count = 0` and apply. Stopping the
  service is not enough, as the group replaces VMs that stop answering.

### Into a new bucket

For a lost bucket, or to try a backup. Nothing is overwritten.

1. Create an empty bucket and copy the backup into it:

   ```sh
   rclone sync backup:celeiro-backup live:celeiro-restored -M
   rclone check backup:celeiro-backup live:celeiro-restored
   ```

   If the last backup did not finish, `backup:celeiro-backup` mixes two. With
   versioning there, read the last complete one, from the log, by writing the
   source as `"backup,version_at=\"<time>\":celeiro-backup"` in both commands.

2. On each node, in `/etc/celeiro/env`, set `CELEIRO_BUCKET` to the new
   bucket. Keep `CELEIRO_KMS` and `CELEIRO_KMS_KEY` as they were. The node's
   celeiro must be the version that wrote the backup or a later one.
3. Start one node, `sudo systemctl start celeiro`, and [check](#check-it).
   Then start the others.

With `deploy/terraform` on a cloud there is no node left to edit, and changing
`bucket_name` would replace the bucket. If the bucket is **lost**: set
`node_count = 0` and apply, which makes it again, empty; copy the backup into
it; then set `node_count = 1`, check, and go back to the full count. The module
keeps the same key. Do not do this to a bucket that still has data, as the copy
overwrites it: [roll it back](#roll-back-in-place) instead. To try a backup, use
a bucket and a machine outside this Terraform, [below](#try-it-before-you-need-it).

### Roll back in place

To undo a mistake, on a bucket with versioning. `T` is the last good second,
in UTC. With every node stopped:

```sh
T=2026-12-28T13:48:52Z
rclone sync "live,version_at=\"$T\":celeiro" live:celeiro -M --use-server-modtime \
  --exclude '/nodes/**' --exclude '/workerd/v1/nodes/**' --dry-run
```

Read what it would do, run it again without `--dry-run`, and start the nodes.
Everything written after `T` goes, in every Worker, but versioning keeps that
too: the same command with a later `T` undoes the rollback.
`--use-server-modtime` compares the store's own times; without it a large R2
object overwritten by one of the same size may be left as it is.

On Azure, use the account's
[point-in-time restore](https://learn.microsoft.com/azure/storage/blobs/point-in-time-restore-overview)
(`az storage blob restore`), also with every node stopped.

### Check it

```sh
celeirod list                                # the Workers, and any that workerd refuses
celeirod secret list --name my-worker
curl -H 'Host: app.example.com' localhost:8080
sudo journalctl -u celeiro | grep -E 'ERROR|secrets unreadable'
```

Then look at data you know: a row in D1, the count of something in a Durable
Object. An object that lost its log does not report it; it is just empty.

What to expect:

- Alarms, crons, queues and Workflows go on from the instant of the copy. What
  was due since runs at once, and what had run since may run again.
- API tokens, users and roles are back as they were too: delete again any token
  or user removed since the copy, before you let traffic in.
- `etag` changes for R2 objects larger than 5 MB or so, because the copy is
  uploaded in different parts. The bytes and metadata do not.
- rclone does not copy an empty object whose key ends in `/` (a "folder").

### Try it before you need it

Restore into a new bucket and start one node on it, on a machine apart. The
restored cluster is live: **its crons, alarms and queues run**, and send the
mail and call the APIs that yours do. Give that machine no way out to the
internet, and no traffic from your load balancer.

## Losing the master key

The Workers and their data are intact; the secrets are gone, with Hyperdrive
passwords, mTLS private keys and the OTLP exporter's headers. Workers run with
their secrets `null`, and nodes log `secrets unreadable`.

First try to get the key back. A deleted cloud key waits before it is destroyed
(30 days by default on AWS, 7 for a vault made by `deploy/terraform` on Azure)
and the deletion can be undone until then.

If it is gone, start over with a new one:

1. Copy the whole bucket, with the nodes stopped or [at an
   instant](#with-versioning-while-the-cluster-runs). If the old key turns up
   later, that copy is what it opens: the steps below overwrite the sealed
   values.
2. Write down the names of each Worker's secrets, `celeirod secret list --name
   <worker>`: the first one you put again replaces the list.
3. Set the new `CELEIRO_KMS` (and `CELEIRO_KMS_KEY`) on every node and restart
   them. Set it in the shell where you run `celeirod` as well.
4. Delete the data key nobody can open any more:
   `rclone deletefile live:celeiro/secrets/key.json`.
5. Put each secret again, its value on stdin: `celeirod secret put --name
   <worker> <KEY>`. The first one makes a new data key.
6. Create the Hyperdrive configs and upload the mTLS certificates again, and
   give the OTLP exporter its headers: `celeirod settings otlp <endpoint>
   --header name=value`, with the options you had, then see that your collector
   gets data.

The API's session key is one of these secrets, which celeiro made itself. Give
it another, and everyone signs in again:
`openssl rand -hex 32 | celeirod secret put --name api BETTER_AUTH_SECRET`.

## What was tested

2026-12-28, celeiro 0.6.0, workerd 1.20261209.1, rclone 1.72.1, against
[moto](https://github.com/getmoto/moto), an S3 stand-in, on one machine:

| Test | Result |
|---|---|
| Copy at an instant (`version_at`), two nodes taking about 50 writes a second to 40 Durable Objects, with two deploys moving them | 40 of 40 held every write acknowledged by `T`, and none from after it |
| Plain `rclone sync` during the same load | 23 of 40 empty, 2 did not open; rclone exited with errors |
| Copy with the nodes stopped, to a bucket and to a directory, restored from each | Durable Objects, D1, KV (3 MB value), R2 (40 MB object, metadata) and secrets intact |
| Roll back in place, after deleting the Worker, overwriting, adding and deleting R2 objects and writing to D1 | everything as at `T` |
| The same command with a later `T` | the rollback undone (on plain objects, without a node) |
| An alarm due after the copy | fired on the restored node |
| Another master key | secrets `null`, the rest intact; a new data key after the steps above |

The same day on Proxmox: three nodes in VMs and a bucket on RustFS 1.1.0 with
one disk, 1.9 GiB in 6,419 objects. A copy at an instant, with 60 requests a
second and a deploy during it, took 294 s, and restoring it into a new bucket
210 s, with 0 differences. 32 of 32 counters agreed with the instant of the
copy; 3,000 Durable Objects and 40 files of 50 MB were intact.

Not tested: a real cloud's bucket or KMS, Google Cloud's soft delete, Azure's
point-in-time restore, and buckets much larger than that.
