# The API and its CLI

A cluster's control plane for people: an HTTP API with logins, and a CLI
that speaks it from anywhere. Nobody needs a shell on a node, or the
bucket's credentials, to deploy.

| | |
|---|---|
| `system/api` | the `api` Worker: signs people in, answers the API, calls [SYS](sys.md) as an admin |
| `system/api/openapi.yaml` | the API's description; the Worker's routes and the CLI's commands are checked against it |
| `cli` | the CLI, in TypeScript (`npm run build` gives `dist/celeiro.mjs`, Node 22.18 or later) |

The node-side `celeiro` binary keeps its commands (`deploy`, `secret`,
`list`, ...): they need the bucket, and are what installs the API in the
first place.

Early: one account, two roles, and the dashboard does not use it yet.

## Installing it

```sh
npm ci --prefix system/api
celeiro deploy -c system/api --host api.celeiro.example.com --sys admin

# The key sessions are signed with:
openssl rand -base64 32 | tr -d '\n' | celeiro secret put BETTER_AUTH_SECRET --name api

# A setup token, to create the first admin; the cluster keeps only its hash:
TOKEN=$(openssl rand -hex 24)
echo -n "$TOKEN" | sha256sum | cut -d' ' -f1 | tr -d '\n' | celeiro secret put SETUP_TOKEN_SHA256 --name api
echo "https://api.celeiro.example.com/setup#token=$TOKEN"
```

Open the link, choose an email and a password: that is the first admin. The
token works once, and only while the cluster has no user; after that
`/setup` refuses everyone. Nothing has a default password.

| Variable or secret of `api` | |
|---|---|
| `BETTER_AUTH_SECRET` (secret) | required; without it the Worker answers 503 |
| `SETUP_TOKEN_SHA256` (secret) | the SHA-256 of the setup token, in hex; without it there is no setup |
| `PUBLIC_URL` | the API's URL as people reach it, when the `Host` it sees is another |
| `TRUSTED_ORIGINS` | origins, comma-separated, whose pages may call the API with a session cookie (a dashboard on another host) |

Users, sessions and tokens live in the Worker's D1 database, `celeiro-api`.
Only system Workers can bind it (`reach.rs`).

## Signing in

[Better Auth](https://better-auth.com) under `/api/auth/*`: email and
password, sessions, API tokens (`cel_...`), and the device flow (RFC 8628)
for the CLI. Signing up is closed: an admin creates users (Better Auth's
admin endpoints, `/api/auth/admin/*`).

A request is who its `Authorization: Bearer` says: an API token, or a
session's token. A browser's session cookie counts too, and then a request
that changes something must come from the API's own origin or one of
`TRUSTED_ORIGINS`.

| Role | May |
|---|---|
| `admin` | everything |
| `user` | read: Workers (their config and code too), versions, nodes, settings, inventory, Analytics Engine; and manage their own tokens |

A secret's value, a Hyperdrive password or a certificate's key is never
sent back, to anyone.

## The API

Cloudflare's API, where Cloudflare has one: the same paths under
`/client/v4`, the same envelope (`success`, `errors`, `messages`, `result`,
`result_info`), the same names. A cluster has one account, with a random id;
`GET /client/v4/accounts` gives it.

| | |
|---|---|
| `GET /user`, `/user/tokens`, `/user/tokens/verify` | who is calling, and their tokens |
| `GET /accounts`, `/accounts/{id}` | the account |
| `/accounts/{id}/workers/scripts[/{name}]` | list, get, upload (`PUT`), delete; `/content`, `/versions`, `/deployments`, `/secrets` |
| `/accounts/{id}/hyperdrive/configs`, `/mtls_certificates` | as Cloudflare's |
| `/accounts/{id}/analytics_engine/sql` | Analytics Engine's SQL API |
| `/accounts/{id}/celeiro/...` | what Cloudflare has no name for: `nodes`, `updates`, `settings`, `inventory`, `analytics/datasets` |

`openapi.yaml` has every operation. Not Cloudflare's API whole: a client
written for Cloudflare works only as far as these paths go.

An upload is Cloudflare's script upload, `multipart/form-data`: a `metadata`
part (JSON) and a part per module, named by its path. celeiro adds to
`metadata`: `config`, the project's `wrangler.jsonc` as an object, read as
`celeiro deploy` reads it ([bindings](bindings.md)); `hosts`; `labels`;
`create`. Parts named `assets` are the files of the config's `assets`
directory, each with its path as its filename. The Worker hands the body to
SYS as it comes (`PUT /workers/<name>`, [SYS](sys.md)).

A deploy through the API keeps the Worker's SYS grant and cannot give one:
`--sys` stays with the node-side binary.

## The CLI

```sh
cd cli && npm ci && npm run build      # bin/celeiro.js runs it
celeiro login api.celeiro.example.com  # shows a code; approve it in a browser
celeiro deploy                         # the project in this directory
celeiro workers list
celeiro workers secrets put demo API_KEY < key.txt
celeiro workers deployments create demo --versions '[{"version_id":"<version>","percentage":100}]'   # roll back
```

`login` opens `/device`, where a signed-in person approves the code; the
CLI then makes itself an API token and keeps it in
`~/.config/celeiro/config.json` (mode 0600). `login --token` takes one
instead. `CELEIRO_API_URL`, `CELEIRO_API_TOKEN` and `CELEIRO_ACCOUNT_ID`
go over the file, for CI.

`deploy` builds as `wrangler deploy` does: `build.command`, then esbuild
with the settings of workerd's wrangler reader, or the files as they are
under `"no_bundle": true`; and the `assets` directory. Not yet, of what the
node-side binary does: Build Output (`cf build`) projects, WebAssembly and
other non-JavaScript imports in a bundled project.

Every other command comes from `openapi.yaml`: `npm run generate` reads it
with Cloudflare's [Forge](https://github.com/cloudflare/forge) and writes
`src/operations.ts`, the table the CLI runs from. A path is a command
(`workers secrets put`), its parameters are arguments, a body's fields are
flags; a field marked `x-forge-sensitive` is read from stdin, and an
operation with `x-forge-require-confirmation` wants `--yes`. Adding an
operation to the API is: the route, its entry in `openapi.yaml`, `npm run
generate`.

## Working on it

```sh
(cd system/api && npm ci && npx tsc --noEmit && npm test)
(cd cli && npm ci && npx tsc --noEmit && npm test)
```

The tests check that the Worker's routes, the description and the CLI's
table agree.
