# The API and its CLI

A cluster's control plane for people: an HTTP API with logins, and a CLI
that speaks it from anywhere. Nobody needs a shell on a node, or the
bucket's credentials, to deploy.

| | |
|---|---|
| `system/api` | the `api` Worker: signs people in, answers the API, calls [SYS](sys.md) as an admin |
| `system/dash` | the dashboard: the same API, in a browser |
| `system/api/openapi.yaml` | the API's description; the Worker's routes and the CLI's commands are checked against it |
| `cli` | the CLI, in TypeScript (`npm run build` gives `dist/celeiro.mjs`, Node 22.18 or later) |

The node-side `celeiro` binary keeps its commands (`deploy`, `secret`,
`list`, ...): they need the bucket's credentials, and are the way in when
the API is not.

Early: one account and two roles.

## Installing it

A cluster made by [deploy/terraform](../deploy/terraform/README.md) with a
`dashboard_host` installs both itself, and `terraform output -raw setup_url`
is the link below. By hand, with the bucket's credentials:

```sh
# A setup token, to create the first admin; the cluster keeps only its hash:
TOKEN=$(openssl rand -hex 24)
celeirod system install api --setup-token-sha256 "$(echo -n "$TOKEN" | sha256sum | cut -d' ' -f1)"
celeirod system install dashboard --host dash.celeiro.example.com
echo "https://dash.celeiro.example.com/setup#token=$TOKEN"
```

Open the link, choose an email and a password: that is the first admin. The
token works once, and only while the cluster has no user; after that
`/setup` refuses everyone. Nothing has a default password. Then sign in to
the dashboard, and add the others under Settings → Users.

`system install` takes both from this celeiro's release and keeps them up to
date ([running](running.md#system-workers)); the API gets the key its
sessions are signed with there, made once and sealed with the Workers'
secrets (nodes need `CELEIRO_KMS`). Nodes do the same by themselves when
told the hostnames: `CELEIRO_DASH_HOST`, `CELEIRO_API_HOST` and
`CELEIRO_SETUP_TOKEN_SHA256` in their environment, which is what the
Terraform modules write.

The dashboard's hostname serves the API too (`/client/v4`, `/api/auth`):
its Worker hands those to the API over a service binding, so one hostname is
enough, for the CLI as well. `/setup` and `/device` there are the
dashboard's own pages; the API has plain ones for a cluster without it. `--host
api.celeiro.example.com` on the API gives it one of its own.

From a checkout: `celeirod deploy -c system/api --sys admin --label
celeiro.system=api`, the secrets `BETTER_AUTH_SECRET` (any long random text)
and `SETUP_TOKEN_SHA256` with `celeirod secret put --name api`, then
`celeirod deploy -c system/dash --sys read`.

A cluster that had the dashboard before the API: it stays as it was, with no
login, until `celeirod system install api`; then the first node moves it to
the one that signs people in.

| Variable or secret of `api` | |
|---|---|
| `BETTER_AUTH_SECRET` (secret) | required; without it the Worker answers 503 |
| `SETUP_TOKEN_SHA256` (secret) | the SHA-256 of the setup token, in hex; without it there is no setup |
| `TRUSTED_ORIGINS` | origins, comma-separated, whose pages may call the API with a session cookie: a page of yours on another host, not the dashboard, which calls it as its own origin |

Users, sessions and tokens live in the Worker's D1 database, `celeiro-api`.
No other Worker can bind it. Any Worker may call the API by a service
binding, as the dashboard does: it asks each request who sends it
([naming](naming.md)).

TLS ends at the load balancer, so the API takes the scheme people use from
`X-Forwarded-Proto`: session cookies are `Secure` behind HTTPS. The host is
the request's, the API's own or the dashboard's, and the API keeps nothing
per host: one Better Auth serves every host on HTTPS, and one on HTTP.

## Signing in

[Better Auth](https://better-auth.com) under `/api/auth/*`: email and
password, sessions, API tokens (`cel_...`), and the device flow (RFC 8628)
for the CLI. Signing up is closed: an admin adds people in the dashboard
(Settings → Users, which is Better Auth's admin endpoints,
`/api/auth/admin/*`), with a password to give them; they change it once
signed in.

A sign-in (`POST /api/auth/sign-in/email`) is JSON or a form
(`application/x-www-form-urlencoded`), as Better Auth reads it; any other
body gets 415. Sign-ins are limited in the API's D1 database, so that every
node counts the same. In fifteen minutes an email takes ten attempts from
one client and fifty from all of them; past either, the API answers 429
with `Retry-After`. One client alone cannot lock the email's owner out. A
sign-in that succeeds forgives its client's attempts. Better Auth's own
limit runs too: three sign-ins in ten seconds per client.

A client is the address in `cf-connecting-ip`, which the router sets
([`CELEIRO_TRUSTED_PROXIES`](running.md)); an IPv6 address counts by its
/64. A call without one came
by a service binding, and all such calls count as one client, `binding`.
A Worker calling the API by a service binding can still name any address,
and nothing the API receives tells that call from the router's: such a
Worker gets fifty attempts at an email in fifteen minutes, and can lock its
owner out for that long.

A request is who its `Authorization: Bearer` says: an API token, or a
session's token. A browser's session cookie counts too, and then a request
that changes something must come from the API's own origin or one of
`TRUSTED_ORIGINS`.

| Role | May |
|---|---|
| `admin` | everything |
| `user` | every Worker of the cluster but the cluster's own: deploy, roll back, delete, secrets and vars; Hyperdrive configurations and mTLS certificates; read nodes, settings, inventory and Analytics Engine; their own tokens |

The cluster itself is an admin's: its settings, its nodes, who signs in, and
its own Workers: those labelled `celeiro.system` (the API, the dashboard),
any with a `SYS` grant, and the browser Worker. Whoever changes their code
acts as the cluster, so a `user` gets 403 there. Workers have no owners yet:
every user manages every other Worker.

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
| `/accounts/{id}/celeiro/...` | what Cloudflare has no name for: `nodes`, `updates`, `settings`, `inventory`, `analytics/datasets`, and one var of a Worker (`workers/{name}/vars/{var}`) |

`openapi.yaml` has every operation. Not Cloudflare's API whole: a client
written for Cloudflare works only as far as these paths go.

An upload is Cloudflare's script upload, `multipart/form-data`: a `metadata`
part (JSON) and a part per module, named by its path. celeiro adds to
`metadata`: `config`, the project's `wrangler.jsonc` as an object, read as
`celeirod deploy` reads it ([bindings](bindings.md)); `hosts`; `labels`;
`create`. Parts named `assets` are the files of the config's `assets`
directory, each with its path as its filename. The Worker hands the body to
SYS as it comes (`PUT /workers/<name>`, [SYS](sys.md)).

A deploy through the API keeps the Worker's SYS grant and cannot give one:
`--sys` stays with `celeirod`, the node-side binary.

## The CLI

`celeiro` speaks this API; `celeirod` is the node, and the only binary
that reads and writes the bucket itself.

Each release on GitHub carries it as `celeiro-cli.tgz`, an npm package. With
Node 22.18 or later:

```sh
npm install -g --allow-remote=root https://github.com/corrreia/celeiro/releases/latest/download/celeiro-cli.tgz
```

The same command updates it. For one version, put `download/v<version>` in
place of `latest/download`. npm 12 installs from a URL only with
`--allow-remote`; its warning about esbuild's install script can be ignored.
From a checkout: `cd cli && npm ci && npm run build`, and `bin/celeiro.js`
runs it.

```sh
celeiro login dash.celeiro.example.com # shows a code; approve it in a browser
celeiro deploy                         # the project in this directory
celeiro workers list
celeiro workers secrets put demo API_KEY < key.txt
celeiro workers vars put demo LIMIT --value 5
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

## The dashboard

`system/dash` is the same API in a browser: the app calls `/client/v4` and
`/api/auth` on its own origin, and every change is made as the person
signed in. Its Worker changes nothing in the cluster itself: it hands those
paths to the API, and keeps the request history (a week, per minute, in its
D1 database), for which it reads the nodes' heartbeats with a `read` grant
to [SYS](sys.md).

## Working on it

```sh
(cd system/api && npm ci && npx tsc --noEmit && npm test)
(cd cli && npm ci && npx tsc --noEmit && npm test)
(cd system/dash && npm ci && npm run check)
```

The tests check that the Worker's routes, the description and the CLI's
table agree.
