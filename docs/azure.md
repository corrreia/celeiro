# Azure Blob Storage

workerd's cluster speaks S3 and Google Cloud Storage, not Azure. Set
`CELEIRO_AZURE_ACCOUNT`, `CELEIRO_AZURE_CONTAINER` and `CELEIRO_AZURE_KEY` (or
`CELEIRO_AZURE_SAS`) instead of the `CELEIRO_S3_*` variables, and each celeiro
process runs a small S3 endpoint on loopback (`celeiro-azure`) that answers
with Azure's native calls; workerd and celeiro both use it. Nothing about the
nodes changes: they stay identical and keep nothing.

- Conditional writes, which leases and Durable Object leadership rest on, are
  Azure's own atomic `If-Match` / `If-None-Match: *` on Put Blob.
- ETags are the content's MD5, as on S3 and R2; an `If-Match` on one is
  checked against the blob and then pinned to its Azure ETag, so it stays
  atomic. Multipart objects keep Azure's ETag.
- Multipart uploads are block blobs (Put Block, Put Block List). The upload id
  and block ids carry what the upload needs, so any node can add a part or
  finish it.
- Metadata names are hex-encoded, since Azure only takes C# identifiers.
- Limits: a plain PUT or a finished upload to a key discards other unfinished
  uploads to that key (Azure keeps one block list per blob); aborted uploads'
  blocks are collected by Azure within a week.

Test locally with Azurite (`CELEIRO_AZURE_ENDPOINT=http://127.0.0.1:10000/devstoreaccount1`,
its well-known account `devstoreaccount1`); `celeiro s3-check` verifies the
conditional writes end to end.
