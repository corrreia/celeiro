use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use celeiro_node::router::{RouteTable, SharedRoutes};
use celeiro_node::stats::Stats;
use celeiro_runtime::{ClusterConfig, Outbound, RuntimeConfig};
use celeiro_storage::kms::KmsArgs;
use celeiro_storage::wrangler::Wrangler;
use celeiro_storage::{
    CondPut, DeployMode, Bucket, BucketArgs, Module, Store, SysAccess, Upload, WorkerManifest,
    parse_label, validate_worker_name,
};
use clap::{Parser, Subcommand};
use futures::{FutureExt, StreamExt, future::LocalBoxFuture, stream::FuturesUnordered};

mod project;
mod system;
mod upgrade;

#[derive(Parser)]
#[command(
    name = "celeiro",
    version,
    about = "Self-hosted Cloudflare Workers on workerd + a bucket"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a node. All nodes are identical; start as many as you like
    /// against the same bucket.
    Serve(Box<ServeArgs>),
    /// Upload a worker and make it live on every node. Its bindings, vars
    /// and compatibility settings come from its wrangler.jsonc, the file
    /// workerd and wrangler read; flags override it, as with `wrangler deploy`.
    /// Runs `build.command`, bundles `main` with esbuild (unless
    /// `"no_bundle": true`) and uploads `assets`, as wrangler does. A project
    /// with a cloudflare.config.ts is built with `cf build` and deployed from
    /// its Build Output, as `cf deploy` does.
    Deploy(DeployArgs),
    /// A worker's secrets: text bindings whose values only the worker sees.
    /// Like `wrangler secret`; they follow the worker across deploys.
    Secret {
        #[command(subcommand)]
        cmd: SecretCmd,
    },
    /// A worker's vars, outside a deploy: each change deploys a new version,
    /// the live one with that var changed, as Cloudflare's dashboard does.
    /// The next deploy drops them unless its config has `"keep_vars": true`.
    Var {
        #[command(subcommand)]
        cmd: VarCmd,
    },
    /// Hyperdrive configs: Postgres and MySQL databases Workers bind by id
    /// (`hyperdrive` in wrangler.jsonc), like `wrangler hyperdrive`.
    Hyperdrive {
        #[command(subcommand)]
        cmd: HyperdriveCmd,
    },
    /// mTLS client certificates Workers bind by id (`mtls_certificates`),
    /// like `wrangler mtls-certificate`.
    MtlsCertificate {
        #[command(subcommand)]
        cmd: MtlsCmd,
    },
    /// The workerd and celeiro the cluster runs and moves to, the versions
    /// that failed, and what each node runs.
    Updates {
        #[command(flatten)]
        bucket: BucketArgs,
    },
    /// Checks a workerd binary for everything celeiro relies on (its
    /// couplings to workerd internals, docs/scope.md). Every node checks a
    /// new workerd so before it runs it.
    CheckWorkerd {
        /// The binary.
        #[arg(default_value = "bin/workerd")]
        bin: PathBuf,
    },
    /// Before each start (systemd's ExecStartPre, from the previous
    /// release): undoes a new celeiro that does not become ready.
    #[command(hide = true)]
    UpdateGuard {
        #[arg(long, env = "CELEIRO_INSTALL_DIR")]
        install_dir: PathBuf,
    },
    /// The cluster's own workers celeiro installs and keeps up to date:
    /// the dashboard and the browser worker.
    System {
        #[command(subcommand)]
        cmd: SystemCmd,
    },
    /// The cluster's settings, kept in the bucket and read by every node.
    Settings {
        #[command(subcommand)]
        cmd: SettingsCmd,
    },
    /// On a node: stop asking for traffic (/readyz answers 503) until
    /// `celeiro undrain` or a restart. Requests in flight finish.
    Drain {
        /// The running node's data dir.
        #[arg(long, env = "CELEIRO_DATA_DIR", default_value = ".celeiro")]
        data_dir: PathBuf,
    },
    /// On a node: ask for traffic again after `celeiro drain`.
    Undrain {
        #[arg(long, env = "CELEIRO_DATA_DIR", default_value = ".celeiro")]
        data_dir: PathBuf,
    },
    /// List deployed workers.
    List(ListArgs),
    /// Remove a worker from every node.
    Delete {
        #[command(flatten)]
        bucket: BucketArgs,
        name: String,
    },
    /// Verify the bucket supports what celeiro needs (incl. conditional writes).
    BucketCheck {
        #[command(flatten)]
        bucket: BucketArgs,
    },
}

#[derive(clap::Args)]
struct ServeArgs {
    #[command(flatten)]
    bucket: BucketArgs,
    #[arg(long, env = "CELEIRO_LISTEN", default_value = "0.0.0.0:8080")]
    listen: SocketAddr,
    /// /livez and /readyz, for load balancers and probes. Keep it off the
    /// public internet.
    #[arg(long, env = "CELEIRO_OPS_LISTEN", default_value = "0.0.0.0:8081")]
    ops_listen: SocketAddr,
    /// Seconds between a stop signal and the stop itself, while /readyz
    /// answers 503 so load balancers stop sending requests. 0 to skip.
    #[arg(long, env = "CELEIRO_DRAIN_SECONDS", default_value_t = 5)]
    drain_seconds: u64,
    /// Local scratch space. Disposable: rebuilt from the bucket on start.
    #[arg(long, env = "CELEIRO_DATA_DIR", default_value = ".celeiro")]
    data_dir: PathBuf,
    #[arg(long, env = "CELEIRO_WORKERD_BIN", default_value = "workerd")]
    workerd_bin: PathBuf,
    /// The version of CELEIRO_WORKERD_BIN: the one celeiro is released with
    /// unless you installed another.
    #[arg(long, env = "CELEIRO_WORKERD_VERSION", default_value = celeiro_runtime::PINNED_WORKERD)]
    workerd_version: String,
    /// Where releases of celeiro go, for the node to update itself:
    /// `<dir>/current/celeiro` is what systemd runs (deploy/celeiro.service).
    /// Unset (Docker, hand-installed), the node does not update itself.
    #[arg(long, env = "CELEIRO_INSTALL_DIR")]
    install_dir: Option<PathBuf>,
    /// Seconds between checks for new workerd and celeiro releases.
    #[arg(long, env = "CELEIRO_UPDATE_INTERVAL", default_value_t = 600)]
    update_interval: u64,
    /// Seconds between one node taking a new version and the next, and that
    /// a node watches a new version before it counts as good.
    #[arg(long, env = "CELEIRO_UPDATE_SOAK", default_value_t = 900)]
    update_soak: u64,
    /// Have the cluster install the API itself, served at this hostname
    /// (`celeiro system install api`, done once by the first node).
    #[arg(long, env = "CELEIRO_API_HOST")]
    api_host: Option<String>,
    /// The same for the dashboard, and the API it needs.
    #[arg(long, env = "CELEIRO_DASH_HOST")]
    dash_host: Option<String>,
    /// With either: the SHA-256, in hex, of the token that makes the first
    /// admin at `/setup#token=<token>`.
    #[arg(long, env = "CELEIRO_SETUP_TOKEN_SHA256")]
    setup_token_sha256: Option<String>,
    /// How often to check the bucket for deploys, in seconds.
    #[arg(long, env = "CELEIRO_POLL_INTERVAL", default_value_t = 2)]
    poll_interval: u64,
    /// Load balancers and proxies whose `x-forwarded-for` is believed for
    /// `cf-connecting-ip`, as addresses or CIDR ranges, comma-separated.
    #[arg(long, env = "CELEIRO_TRUSTED_PROXIES", default_value = "", value_parser = celeiro_node::router::TrustedProxies::parse)]
    trusted_proxies: celeiro_node::router::TrustedProxies,
    /// Client connections the router keeps open, WebSockets included. Past
    /// it, a new connection is answered 503.
    #[arg(long, env = "CELEIRO_MAX_CONNECTIONS", default_value_t = 10_000)]
    max_connections: usize,
    /// Name of this node, passed to workers as `cf-celeiro-node`. Defaults to the hostname.
    #[arg(long, env = "CELEIRO_NODE_NAME")]
    node_name: Option<String>,
    /// How often this node publishes its health and counters to the bucket, in seconds.
    #[arg(long, env = "CELEIRO_HEARTBEAT_INTERVAL", default_value_t = 10)]
    heartbeat_interval: u64,
    /// Count invocations and binding calls (KV, R2, D1, queues, Durable
    /// Objects) from workerd's traces, for the metrics pushed to the collector.
    #[arg(long, env = "CELEIRO_TELEMETRY", default_value_t = true, action = clap::ArgAction::Set)]
    telemetry: bool,
    /// Docker's socket on this node (e.g. /var/run/docker.sock), on which
    /// workerd starts the containers of Durable Objects; unset runs none.
    /// workerd reaches containers on the ports Docker publishes on
    /// 127.0.0.1, so the node must share Docker's host network.
    #[arg(long, env = "CELEIRO_DOCKER_SOCKET")]
    docker_socket: Option<PathBuf>,
    /// The sidecar image workerd puts beside each container for its traffic.
    #[arg(long, env = "CELEIRO_CONTAINER_EGRESS_IMAGE", default_value = celeiro_runtime::DEFAULT_EGRESS_IMAGE)]
    container_egress_image: String,
    #[command(flatten)]
    cluster: ClusterArgs,
    #[command(flatten)]
    outbound: OutboundArgs,
    #[command(flatten)]
    kms: KmsArgs,
}

/// What workers reach with `fetch()` and `connect()`: workerd's `internet`
/// service. The same on every node; workerd's cluster needs identical configs.
#[derive(Debug, Clone, clap::Args)]
struct OutboundArgs {
    /// Comma-separated, as workerd's `allow`: CIDRs, `public`, `private`,
    /// `local`, `network`. Workers can never reach the cluster's own
    /// addresses: celeiro refuses to start if this covers them.
    #[arg(long, env = "CELEIRO_OUTBOUND_ALLOW", default_value = "public")]
    outbound_allow: String,
    /// Comma-separated CIDRs carved out of `allow`; the more specific rule wins.
    #[arg(long, env = "CELEIRO_OUTBOUND_DENY", default_value = "")]
    outbound_deny: String,
    /// PEM file of CAs to trust besides the browser ones, for internal TLS.
    #[arg(long, env = "CELEIRO_OUTBOUND_CA")]
    outbound_ca: Option<PathBuf>,
}

impl OutboundArgs {
    fn resolve(&self) -> Result<Outbound> {
        let ca = match &self.outbound_ca {
            Some(p) => Some(std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?),
            None => None,
        };
        Outbound::parse(&self.outbound_allow, &self.outbound_deny, ca)
    }
}

/// Refuses an outbound network that lets workers reach this node's cluster
/// port, its ops port or the bucket at an address workerd's default would
/// refuse: widening must not expose the cluster. Public addresses are
/// reachable either way; only warn about a node's own.
fn check_outbound(o: &Outbound, cluster: &ClusterConfig, bucket_ips: &[IpAddr], ops: SocketAddr) -> Result<()> {
    let default = Outbound::default();
    let own = [("the cluster address", cluster.advertise_ip), ("the cluster bind address", cluster.bind_ip), ("the ops address", ops.ip())];
    let bucket = bucket_ips.iter().map(|ip| ("the bucket", *ip));
    for (what, ip) in own.into_iter().chain(bucket) {
        if !ip.is_unspecified() && o.admits(ip) && !default.admits(ip) {
            anyhow::bail!("CELEIRO_OUTBOUND_ALLOW lets workers reach {what} ({ip}); deny it with CELEIRO_OUTBOUND_DENY or keep the cluster on addresses outside it");
        }
    }
    for (what, ip) in own {
        if o.admits(ip) && default.admits(ip) {
            tracing::warn!("{what} ({ip}) is public: workers, like anyone, can reach it; keep the cluster on private addresses");
        }
    }
    if *o != default {
        for (what, ip) in [("CELEIRO_CLUSTER_BIND", cluster.bind_ip), ("CELEIRO_OPS_LISTEN", ops.ip())] {
            if ip.is_unspecified() {
                tracing::warn!("{what} listens on every address; workers reach it through any of them that CELEIRO_OUTBOUND_ALLOW covers");
            }
        }
    }
    Ok(())
}

#[derive(clap::Args)]
struct DeployArgs {
    #[command(flatten)]
    bucket: BucketArgs,
    /// The worker's entry module. Defaults to `main` in the config.
    script: Option<PathBuf>,
    /// The wrangler.jsonc or wrangler.json, or a project's directory: its
    /// Build Output if it has a cloudflare.config.ts (`cf build` is run
    /// first), else its wrangler config. Defaults to the current directory.
    #[arg(long, short = 'c')]
    config: Option<PathBuf>,
    /// Deploy the existing Build Output without running `cf build`, as
    /// `cf deploy --prebuilt`.
    #[arg(long)]
    prebuilt: bool,
    /// The worker's name. Defaults to `name` in the config.
    #[arg(long)]
    name: Option<String>,
    /// Hostname to route to this worker (repeatable), besides the custom
    /// domains in the config's `routes`.
    #[arg(long = "host")]
    hosts: Vec<String>,
    /// Overrides `compatibility_date`.
    #[arg(long)]
    compatibility_date: Option<String>,
    /// Added to `compatibility_flags` (repeatable).
    #[arg(long = "compatibility-flag")]
    compatibility_flags: Vec<String>,
    /// Give the worker celeiro's own API as `env.SYS` (read or admin).
    #[arg(long, value_enum)]
    sys: Option<SysAccess>,
    /// Set a label as key=value; key= removes it. Labels the worker
    /// already has are kept (repeatable).
    #[arg(long = "label", value_parser = parse_label)]
    labels: Vec<(String, String)>,
    /// Only create: fail if a worker of this name exists or ever existed.
    #[arg(long)]
    new: bool,
    /// Write what would be uploaded to this file (a .tar.gz) instead: how a
    /// release carries the API and the dashboard, built (`celeiro system install`).
    #[arg(long, hide = true)]
    out: Option<PathBuf>,
}

#[derive(clap::Args)]
struct ListArgs {
    #[command(flatten)]
    bucket: BucketArgs,
    /// Only workers with this label, as key=value (repeatable: all must match).
    #[arg(long = "label", value_parser = parse_label)]
    labels: Vec<(String, String)>,
}

#[derive(Subcommand)]
enum VarCmd {
    /// Set a var. The value is text, or JSON with `--json`.
    Put {
        #[command(flatten)]
        bucket: BucketArgs,
        key: String,
        value: String,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        name: String,
    },
    /// Delete a var.
    Delete {
        #[command(flatten)]
        bucket: BucketArgs,
        key: String,
        #[arg(long)]
        name: String,
    },
}

#[derive(Subcommand)]
enum HyperdriveCmd {
    /// Create a config, or replace one, from a connection string:
    /// postgres://user:password@host:port/database (or mysql://). The
    /// password is sealed with the KMS.
    Create {
        #[command(flatten)]
        bucket: BucketArgs,
        #[command(flatten)]
        kms: KmsArgs,
        /// The id Workers bind it by.
        id: String,
        #[arg(long)]
        connection_string: String,
    },
    /// List the configs (never their passwords).
    List {
        #[command(flatten)]
        bucket: BucketArgs,
    },
    /// Delete a config no worker binds.
    Delete {
        #[command(flatten)]
        bucket: BucketArgs,
        id: String,
    },
}

#[derive(Subcommand)]
enum MtlsCmd {
    /// Upload a client certificate and its private key, both PEM; the key is
    /// sealed with the KMS.
    Upload {
        #[command(flatten)]
        bucket: BucketArgs,
        #[command(flatten)]
        kms: KmsArgs,
        /// The id Workers bind it by.
        #[arg(long)]
        name: String,
        #[arg(long)]
        cert: PathBuf,
        #[arg(long)]
        key: PathBuf,
    },
    /// List the certificates.
    List {
        #[command(flatten)]
        bucket: BucketArgs,
    },
    /// Delete a certificate no worker binds.
    Delete {
        #[command(flatten)]
        bucket: BucketArgs,
        #[arg(long)]
        name: String,
    },
}

#[derive(Subcommand)]
enum SettingsCmd {
    /// Print the settings (OTLP header names, never their values).
    Show {
        #[command(flatten)]
        bucket: BucketArgs,
    },
    /// The OpenTelemetry collector every node pushes to (OTLP/HTTP, JSON):
    /// workerd's traces and logs, and celeiro's metrics: each node its own,
    /// one node the cluster's. Nodes pick a change up within 15 seconds.
    Otlp {
        #[command(flatten)]
        bucket: BucketArgs,
        #[command(flatten)]
        kms: KmsArgs,
        /// Base URL, as OTEL_EXPORTER_OTLP_ENDPOINT: signals go to
        /// <endpoint>/v1/traces, /v1/logs and /v1/metrics.
        #[arg(required_unless_present = "off")]
        endpoint: Option<String>,
        /// Stop exporting.
        #[arg(long, conflicts_with = "endpoint")]
        off: bool,
        #[arg(long)]
        no_traces: bool,
        #[arg(long)]
        no_logs: bool,
        #[arg(long)]
        no_metrics: bool,
        /// Seconds between metric pushes.
        #[arg(long, default_value_t = 30)]
        metrics_interval: u64,
        /// A header sent with every export, `name=value`, repeatable; sealed
        /// with the KMS. Replaces the ones set before; without any, those stay.
        #[arg(long = "header", value_parser = parse_header)]
        headers: Vec<(String, String)>,
        /// Remove the headers set before.
        #[arg(long, conflicts_with = "headers")]
        clear_headers: bool,
    },
    /// The worker that runs headless browsers for `browser` bindings
    /// (Kitesurf); `kitesurf` unless set.
    Browser {
        #[command(flatten)]
        bucket: BucketArgs,
        /// The worker's name.
        worker: String,
    },
    /// Which workerd the nodes run. `auto` (the default) follows workerd's
    /// releases, V8's security fixes among them: nodes take each new one in
    /// turn, with no downtime, and go back if it fails. `pinned` and `off`
    /// are strongly discouraged: they keep known vulnerabilities running.
    Workerd {
        #[command(flatten)]
        bucket: BucketArgs,
        #[arg(value_enum)]
        mode: WorkerdModeArg,
        /// The version `pinned` runs, e.g. 1.20261216.1.
        #[arg(required_if_eq("mode", "pinned"))]
        version: Option<String>,
    },
    /// Which celeiro the nodes run. `manual` (the default): the cluster
    /// moves to a version when you name it here or in the dashboard; `auto`:
    /// to each release; `off`: never (something else installs celeiro).
    /// Nodes take it in turn, and only forwards.
    Celeiro {
        #[command(flatten)]
        bucket: BucketArgs,
        #[arg(value_enum)]
        mode: CeleiroModeArg,
        /// With `manual`: the version to move to, e.g. 0.6.0.
        version: Option<String>,
    },
    /// A mirror of github.com for both (Artifactory, Nexus), for a cluster
    /// without internet access; `--off` for github.com itself.
    Mirror {
        #[command(flatten)]
        bucket: BucketArgs,
        #[arg(required_unless_present = "off")]
        url: Option<String>,
        #[arg(long, conflicts_with = "url")]
        off: bool,
    },
    /// Whether the system workers celeiro installed follow their releases.
    System {
        #[command(flatten)]
        bucket: BucketArgs,
        #[arg(value_enum)]
        mode: SystemModeArg,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum SystemModeArg {
    Auto,
    Off,
}

#[derive(Subcommand)]
enum SystemCmd {
    /// What celeiro keeps up to date.
    Status {
        #[command(flatten)]
        bucket: BucketArgs,
    },
    /// Deploys the API or the dashboard (from this celeiro's release) or the
    /// browser worker (Kitesurf, from its image), and has celeiro keep it up
    /// to date. An existing worker of that name keeps its hosts, labels,
    /// secrets and vars. The dashboard calls the API: install that first.
    Install {
        #[command(flatten)]
        bucket: BucketArgs,
        #[arg(value_enum)]
        role: system::Role,
        /// The worker's name: api, dash, or the cluster's browser worker.
        #[arg(long)]
        name: Option<String>,
        /// Hostname to route to it (repeatable).
        #[arg(long = "host")]
        hosts: Vec<String>,
        /// A celeiro version for the API and the dashboard, a Kitesurf tag for the
        /// browser worker. Defaults to this celeiro's, and Kitesurf's latest.
        #[arg(long)]
        version: Option<String>,
        /// A package `celeiro deploy --out` wrote, instead of a release.
        #[arg(long, hide = true)]
        package: Option<PathBuf>,
        /// Seals the API's session key, a secret.
        #[command(flatten)]
        kms: KmsArgs,
        /// For the API: the SHA-256, in hex, of a token of your making.
        /// Whoever opens `/setup#token=<token>` on the API's or the
        /// dashboard's host makes the first admin; it works once.
        #[arg(long, env = "CELEIRO_SETUP_TOKEN_SHA256")]
        setup_token_sha256: Option<String>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum WorkerdModeArg {
    Auto,
    Pinned,
    Off,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum CeleiroModeArg {
    Auto,
    Manual,
    Off,
}

fn parse_header(s: &str) -> Result<(String, String), String> {
    s.split_once('=').map(|(k, v)| (k.trim().to_ascii_lowercase(), v.to_string())).ok_or_else(|| "use name=value".into())
}

#[derive(Subcommand)]
enum SecretCmd {
    /// Set a secret, reading its value from stdin (one trailing newline is
    /// dropped). Every node restarts the worker's generation with it.
    Put {
        #[command(flatten)]
        bucket: BucketArgs,
        #[command(flatten)]
        kms: KmsArgs,
        /// The secret's binding name, e.g. API_KEY.
        key: String,
        /// The worker.
        #[arg(long)]
        name: String,
    },
    /// Delete a secret.
    Delete {
        #[command(flatten)]
        bucket: BucketArgs,
        #[command(flatten)]
        kms: KmsArgs,
        key: String,
        #[arg(long)]
        name: String,
    },
    /// List a worker's secret names (never their values).
    List {
        #[command(flatten)]
        bucket: BucketArgs,
        #[arg(long)]
        name: String,
    },
}

/// How nodes find each other in workerd's cluster.
#[derive(Debug, Clone, clap::Args)]
struct ClusterArgs {
    /// Address peers reach this node at. Defaults to the address this node
    /// reaches the bucket from.
    #[arg(long, env = "CELEIRO_CLUSTER_ADVERTISE")]
    cluster_advertise: Option<IpAddr>,
    /// Address the cluster ports listen on. Defaults to the advertised one;
    /// set it when that address is not local (NAT).
    #[arg(long, env = "CELEIRO_CLUSTER_BIND")]
    cluster_bind: Option<IpAddr>,
    /// First of the two cluster ports (generations alternate between them).
    /// Peers must reach both; traffic is unencrypted, so keep it private.
    #[arg(long, env = "CELEIRO_CLUSTER_PORT", default_value_t = 7400)]
    cluster_port: u16,
    /// Secret shared by all nodes, at least 32 bytes. When unset it is
    /// generated once and kept in the bucket at `cluster/key`: whoever can
    /// write the bucket can already run code on every node.
    #[arg(long, env = "CELEIRO_CLUSTER_KEY", hide_env_values = true)]
    cluster_key: Option<String>,
    /// Seconds a stopping workerd gets to hand its Durable Objects to peers.
    #[arg(long, env = "CELEIRO_CLUSTER_STOP_TIMEOUT", default_value_t = 8)]
    cluster_stop_timeout: u64,
}

async fn cluster_config(bucket: &Bucket, args: &ClusterArgs, store: &Store) -> Result<ClusterConfig> {
    let key = match &args.cluster_key {
        Some(k) => k.clone(),
        None => {
            let mut raw = [0u8; 32];
            std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut raw)?;
            let fresh: String = raw.iter().map(|b| format!("{b:02x}")).collect();
            // First node wins; everyone else reads what it wrote.
            if let CondPut::Written { .. } =
                store.put_if_absent("cluster/key", fresh.clone().into()).await?
            {
                tracing::info!("generated the cluster key at cluster/key");
            }
            let stored = store.get("cluster/key").await?.context("cluster/key vanished")?;
            String::from_utf8(stored.to_vec())?.trim().to_string()
        }
    };
    anyhow::ensure!(key.len() >= 32, "the cluster key must be at least 32 bytes");

    let advertise_ip = match args.cluster_advertise {
        Some(ip) => ip,
        None => local_ip_towards(&bucket.endpoint()).await.context(
            "could not work out this node's address; set CELEIRO_CLUSTER_ADVERTISE",
        )?,
    };
    // workerd reads the bucket's endpoint and credentials from the same
    // environment variables celeiro does, inherited.
    let bucket_url = bucket.workerd_url();
    let env = vec![("WORKERD_CLUSTER_KEY".to_string(), key)];
    Ok(ClusterConfig {
        bucket_url,
        env,
        bind_ip: args.cluster_bind.unwrap_or(advertise_ip),
        advertise_ip,
        port: args.cluster_port,
        stop_timeout: Duration::from_secs(args.cluster_stop_timeout.max(1)),
    })
}

/// The bucket endpoint's addresses.
async fn endpoint_ips(e: &str) -> Result<Vec<IpAddr>> {
    Ok(endpoint_addrs(e).await?.into_iter().map(|a| a.ip()).collect())
}

async fn endpoint_addrs(e: &str) -> Result<Vec<SocketAddr>> {
    let rest = e.split_once("://").map_or(e, |(_, r)| r);
    let host = rest.split('/').next().unwrap_or(rest);
    let default_port = if e.starts_with("https") { 443 } else { 80 };
    // `host:port`, `[v6]:port`, `[v6]` or `host`.
    let has_port = host.rsplit_once(':').is_some_and(|(h, p)| p.parse::<u16>().is_ok() && (!h.contains(':') || h.ends_with(']')));
    let with_port = if has_port { host.to_string() } else { format!("{host}:{default_port}") };
    Ok(tokio::net::lookup_host(with_port).await?.collect())
}

/// The local address the kernel picks to reach the bucket (no packet is sent).
async fn local_ip_towards(e: &str) -> Result<IpAddr> {
    let target = *endpoint_addrs(e).await?.first().context("the bucket endpoint did not resolve")?;
    let any = if target.is_ipv6() { IpAddr::from([0u16; 8]) } else { IpAddr::from([0u8; 4]) };
    let sock = std::net::UdpSocket::bind((any, 0))?;
    sock.connect(target)?;
    Ok(sock.local_addr()?.ip())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    match Cli::parse().cmd {
        Cmd::Serve(a) => serve(*a).await,
        Cmd::Deploy(a) => deploy(a).await,
        Cmd::Secret { cmd } => match cmd {
            SecretCmd::Put { bucket, kms, key, name } => {
                let mut value = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut value)?;
                let value = value.strip_suffix('\n').unwrap_or(&value);
                let value = value.strip_suffix('\r').unwrap_or(value);
                let store = Store::connect(&bucket.resolve()?)?.with_kms(kms.resolve()?);
                store.set_secret(&name, &key, Some(value)).await?;
                println!("set secret {key} of {name}");
                Ok(())
            }
            SecretCmd::Delete { bucket, kms, key, name } => {
                let store = Store::connect(&bucket.resolve()?)?.with_kms(kms.resolve()?);
                store.set_secret(&name, &key, None).await?;
                println!("deleted secret {key} of {name}");
                Ok(())
            }
            SecretCmd::List { bucket, name } => {
                let store = Store::connect(&bucket.resolve()?)?;
                let m = store
                    .get_worker(&name)
                    .await?
                    .with_context(|| format!("worker {name} is not deployed"))?;
                for n in m.secrets.iter().flat_map(|r| &r.names) {
                    println!("{n}");
                }
                Ok(())
            }
        },
        Cmd::Var { cmd } => {
            let (store, name, key, value) = match cmd {
                VarCmd::Put { bucket, key, value, json, name } => {
                    let v = match json {
                        true => serde_json::from_str(&value).context("--json: the value is not JSON")?,
                        false => serde_json::Value::String(value),
                    };
                    (Store::connect(&bucket.resolve()?)?, name, key, Some(v))
                }
                VarCmd::Delete { bucket, key, name } => (Store::connect(&bucket.resolve()?)?, name, key, None),
            };
            let set = value.is_some();
            let m = store.set_var(&name, &key, value).await?.with_context(|| format!("worker {name} is not deployed"))?;
            println!("{} var {key} of {name}: version {} is live", if set { "set" } else { "deleted" }, m.version);
            Ok(())
        }
        Cmd::Hyperdrive { cmd } => match cmd {
            HyperdriveCmd::Create { bucket, kms, id, connection_string } => {
                let store = Store::connect(&bucket.resolve()?)?.with_kms(kms.resolve()?);
                let (origin, password) = celeiro_storage::HyperdriveOrigin::parse(&connection_string)?;
                let c = store.put_hyperdrive(&id, origin, Some(&password)).await?;
                println!("Hyperdrive config {id}: {}://{}@{}/{}", c.origin.scheme, c.origin.user, c.origin.address(), c.origin.database);
                Ok(())
            }
            HyperdriveCmd::List { bucket } => {
                for c in Store::connect(&bucket.resolve()?)?.list_hyperdrive().await? {
                    println!("{:<24} {}://{}@{}/{}", c.id, c.origin.scheme, c.origin.user, c.origin.address(), c.origin.database);
                }
                Ok(())
            }
            HyperdriveCmd::Delete { bucket, id } => {
                if !Store::connect(&bucket.resolve()?)?.delete_hyperdrive(&id).await? {
                    anyhow::bail!("no Hyperdrive config {id}");
                }
                println!("deleted Hyperdrive config {id}");
                Ok(())
            }
        },
        Cmd::MtlsCertificate { cmd } => match cmd {
            MtlsCmd::Upload { bucket, kms, name, cert, key } => {
                let store = Store::connect(&bucket.resolve()?)?.with_kms(kms.resolve()?);
                let chain = std::fs::read_to_string(&cert).with_context(|| format!("reading {}", cert.display()))?;
                let private = std::fs::read_to_string(&key).with_context(|| format!("reading {}", key.display()))?;
                let c = store.put_mtls(&name, &chain, &private).await?;
                println!("mTLS certificate {name}: {}, issued by {}", c.subject, c.issuer);
                Ok(())
            }
            MtlsCmd::List { bucket } => {
                for c in Store::connect(&bucket.resolve()?)?.list_mtls().await? {
                    let expires = c.expires.and_then(|t| chrono::DateTime::from_timestamp(t, 0)).map(|t| t.format("%Y-%m-%d").to_string()).unwrap_or_default();
                    println!("{:<24} {:<32} expires {expires}", c.id, c.subject);
                }
                Ok(())
            }
            MtlsCmd::Delete { bucket, name } => {
                if !Store::connect(&bucket.resolve()?)?.delete_mtls(&name).await? {
                    anyhow::bail!("no mTLS certificate {name}");
                }
                println!("deleted mTLS certificate {name}");
                Ok(())
            }
        },
        Cmd::CheckWorkerd { bin } => {
            let bytes = std::fs::read(&bin).with_context(|| format!("reading {}", bin.display()))?;
            let missing = celeiro_runtime::missing_couplings(&bytes);
            for (place, text) in celeiro_runtime::WORKERD_COUPLINGS {
                let ok = !missing.contains(&(*place, *text));
                println!("{}  {place:<44} {text}", if ok { "ok  " } else { "GONE" });
            }
            anyhow::ensure!(missing.is_empty(), "some couplings changed: update celeiro before using this workerd");
            println!("all couplings found");
            Ok(())
        }
        Cmd::UpdateGuard { install_dir } => upgrade::guard(&install_dir),
        Cmd::System { cmd } => match cmd {
            SystemCmd::Status { bucket } => system::status(&Store::connect(&bucket.resolve()?)?).await,
            SystemCmd::Install { bucket, kms, role, name, hosts, version, package, setup_token_sha256 } => {
                let store = Store::connect(&bucket.resolve()?)?.with_kms(kms.resolve()?);
                system::install(&store, role, name, &hosts, version, package, setup_token_sha256).await
            }
        },
        Cmd::Updates { bucket } => {
            let store = Store::connect(&bucket.resolve()?)?;
            let u = store.cluster_settings().await?.updates.unwrap_or_default();
            let mode = |m: serde_json::Value| m.as_str().unwrap_or("?").to_string();
            println!("mirror: {}", u.mirror.as_deref().unwrap_or("none (github.com)"));
            for (name, key, m) in [
                ("workerd", celeiro_storage::WORKERD_TARGET_KEY, mode(serde_json::to_value(u.workerd.mode)?)),
                ("celeiro", celeiro_storage::CELEIRO_TARGET_KEY, mode(serde_json::to_value(u.celeiro.mode)?)),
            ] {
                println!("\n{name}: {m}");
                if name == "workerd" && u.workerd.mode != celeiro_storage::WorkerdMode::Auto {
                    println!("  strongly discouraged: the cluster does not get workerd's security fixes");
                }
                match store.update_target(key).await? {
                    Some(t) => {
                        let since = chrono::DateTime::from_timestamp_millis(t.since_ms as i64).map(|d| d.to_rfc3339()).unwrap_or_default();
                        println!("  target: {} (since {since})", t.version);
                        if let Some(l) = &t.latest {
                            println!("  latest release: {l}");
                        }
                        for (f, sha) in &t.binaries {
                            println!("  {f} sha256 {sha}");
                        }
                        for f in &t.failed {
                            println!("  failed: {} on {}: {}", f.version, f.node, f.error);
                        }
                    }
                    None => println!("  target: none yet"),
                }
            }
            println!();
            for r in celeiro_node::sys::fresh_reports(&store).await? {
                let w = if r.workerd_version.is_empty() { "?" } else { &r.workerd_version };
                println!("node {}: celeiro {} · workerd {w}{}", r.node, r.celeiro_version, if r.self_update { "" } else { " · does not update itself" });
            }
            Ok(())
        }
        Cmd::Settings { cmd } => match cmd {
            SettingsCmd::Browser { bucket, worker } => {
                let store = Store::connect(&bucket.resolve()?)?;
                let mut s = store.cluster_settings().await?;
                s.browser = Some(celeiro_storage::BrowserSettings { worker });
                let s = store.put_cluster_settings(s, None).await?;
                println!("{}", serde_json::to_string_pretty(&s)?);
                Ok(())
            }
            SettingsCmd::Workerd { bucket, mode, version } => {
                let mode = match mode {
                    WorkerdModeArg::Auto => celeiro_storage::WorkerdMode::Auto,
                    WorkerdModeArg::Pinned => celeiro_storage::WorkerdMode::Pinned,
                    WorkerdModeArg::Off => celeiro_storage::WorkerdMode::Off,
                };
                change_updates(bucket, |u| u.workerd = celeiro_storage::WorkerdSettings { mode, version }).await?;
                if mode != celeiro_storage::WorkerdMode::Auto {
                    eprintln!(
                        "warning: strongly discouraged. workerd is updated constantly, V8's security fixes with it, and the cluster should follow: `celeiro settings workerd auto`"
                    );
                }
                Ok(())
            }
            SettingsCmd::Celeiro { bucket, mode, version } => {
                let mode = match mode {
                    CeleiroModeArg::Auto => celeiro_storage::CeleiroMode::Auto,
                    CeleiroModeArg::Manual => celeiro_storage::CeleiroMode::Manual,
                    CeleiroModeArg::Off => celeiro_storage::CeleiroMode::Off,
                };
                change_updates(bucket, |u| u.celeiro = celeiro_storage::CeleiroSettings { mode, version }).await
            }
            SettingsCmd::Mirror { bucket, url, off: _ } => change_updates(bucket, |u| u.mirror = url).await,
            SettingsCmd::System { bucket, mode } => {
                change_updates(bucket, |u| {
                    u.system = match mode {
                        SystemModeArg::Auto => celeiro_storage::SystemMode::Auto,
                        SystemModeArg::Off => celeiro_storage::SystemMode::Off,
                    }
                })
                .await
            }
            SettingsCmd::Show { bucket } => {
                let s = Store::connect(&bucket.resolve()?)?.cluster_settings().await?;
                println!("{}", serde_json::to_string_pretty(&s)?);
                Ok(())
            }
            SettingsCmd::Otlp { bucket, kms, endpoint, off, no_traces, no_logs, no_metrics, metrics_interval, headers, clear_headers } => {
                let store = Store::connect(&bucket.resolve()?)?.with_kms(kms.resolve()?);
                let mut s = store.cluster_settings().await?;
                s.otlp = match (off, endpoint) {
                    (false, Some(endpoint)) => Some(celeiro_storage::OtlpSettings {
                        endpoint,
                        traces: !no_traces,
                        logs: !no_logs,
                        metrics: !no_metrics,
                        metrics_interval_s: metrics_interval,
                        headers: Vec::new(),
                    }),
                    _ => None,
                };
                let headers = match (clear_headers, headers.is_empty()) {
                    (true, _) => Some(Default::default()),
                    (false, true) => None,
                    (false, false) => Some(headers.into_iter().collect()),
                };
                let s = store.put_cluster_settings(s, headers).await?;
                println!("{}", serde_json::to_string_pretty(&s)?);
                Ok(())
            }
        },
        Cmd::List(a) => list(a).await,
        Cmd::Delete { bucket, name } => {
            Store::connect(&bucket.resolve()?)?.delete_worker(&name).await?;
            println!("deleted {name}");
            Ok(())
        }
        Cmd::Drain { data_dir } => control(&data_dir, "/drain").await,
        Cmd::Undrain { data_dir } => control(&data_dir, "/undrain").await,
        Cmd::BucketCheck { bucket } => {
            let results = celeiro_storage::run_conformance(&Store::connect(&bucket.resolve()?)?).await?;
            let mut failed = 0;
            for r in &results {
                println!(
                    "{} {:<44} {}",
                    if r.ok { "ok  " } else { "FAIL" },
                    r.name,
                    if r.ok { "" } else { &r.detail }
                );
                failed += usize::from(!r.ok);
            }
            if failed > 0 {
                anyhow::bail!(
                    "{failed} check(s) failed: this backend cannot run multi-node celeiro"
                );
            }
            println!("all checks passed");
            Ok(())
        }
    }
}

/// Changes `updates` in the cluster's settings, and prints them.
async fn change_updates(bucket: BucketArgs, f: impl FnOnce(&mut celeiro_storage::UpdateSettings)) -> Result<()> {
    let store = Store::connect(&bucket.resolve()?)?;
    let mut s = store.cluster_settings().await?;
    f(s.updates.get_or_insert_with(Default::default));
    let s = store.put_cluster_settings(s, None).await?;
    println!("{}", serde_json::to_string_pretty(&s.updates)?);
    Ok(())
}

/// Runs a node until a stop signal or one of its tasks ends, then stops
/// workerd gracefully.
async fn serve(a: ServeArgs) -> Result<()> {
    let ServeArgs {
        bucket,
        listen,
        ops_listen,
        drain_seconds,
        data_dir,
        workerd_bin,
        workerd_version,
        install_dir,
        api_host,
        dash_host,
        setup_token_sha256,
        update_interval,
        update_soak,
        poll_interval,
        trusted_proxies,
        max_connections,
        node_name,
        heartbeat_interval,
        telemetry,
        docker_socket,
        container_egress_image,
        cluster,
        outbound,
        kms,
    } = a;
    let outbound = outbound.resolve()?;
    let node_name = node_name
        .or_else(|| {
            std::fs::read_to_string("/proc/sys/kernel/hostname")
                .ok()
                .map(|h| h.trim().to_string())
        })
        .unwrap_or_else(|| "unknown".into());
    anyhow::ensure!(
        !node_name.is_empty()
            && node_name.len() <= 63
            && node_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
        "invalid node name {node_name:?}: use letters, digits, '-', '_' and '.'"
    );
    let stats = Arc::new(Stats::default());
    let bucket = bucket.resolve()?;
    let kms = kms.resolve()?;
    match &kms {
        Some(k) => tracing::info!(kms = %k, "secrets are sealed with this KMS's key"),
        None => tracing::warn!("CELEIRO_KMS is unset: workers' sealed secrets will be null"),
    }
    let store = Store::connect(&bucket)?.with_kms(kms);
    let routes: SharedRoutes =
        Arc::new(arc_swap::ArcSwap::from_pointee(RouteTable::default()));
    let data_dir = std::path::absolute(&data_dir)?;
    tokio::fs::create_dir_all(&data_dir).await?;
    let cluster = cluster_config(&bucket, &cluster, &store).await?;
    check_outbound(&outbound, &cluster, &endpoint_ips(&bucket.endpoint()).await.unwrap_or_default(), ops_listen)?;
    tracing::info!(advertise = %cluster.advertise_ip, bind = %cluster.bind_ip, port = cluster.port, bucket = %cluster.bucket_url, "joining workerd cluster");
    let sys_read_socket = data_dir.join("sys-read.sock");
    let sys_admin_socket = data_dir.join("sys-admin.sock");
    let telemetry_socket = telemetry.then(|| data_dir.join("telemetry.sock"));
    let control_socket = data_dir.join("ops.sock");
    let collector = Arc::new(celeiro_node::sys::Telemetry::default());
    let exporter = Arc::new(celeiro_node::otlp::Exporter::new(node_name.clone()));
    // workerd runs inside each generation's dir: a relative path must be
    // made absolute; a bare name still goes through $PATH.
    // Resolved now: `/opt/celeiro/current/workerd` moves when celeiro updates.
    let workerd_bin = if workerd_bin.components().count() > 1 { std::fs::canonicalize(&workerd_bin).or_else(|_| std::path::absolute(&workerd_bin))? } else { workerd_bin };
    let builtin = celeiro_runtime::WorkerdBinary { path: workerd_bin.clone(), version: workerd_version };
    let workerd = celeiro_runtime::WorkerdState::new(builtin.clone());
    let updates = celeiro_runtime::UpdateConfig {
        node: node_name.clone(),
        dir: data_dir.join("workerd"),
        builtin,
        interval: Duration::from_secs(update_interval.max(60)),
        soak: Duration::from_secs(update_soak),
    };
    let restart = Arc::new(tokio::sync::Notify::new());
    let system_interval = updates.interval;
    let system_boot = system::Bootstrap { api_host, dash_host, setup_token_sha256 };
    let upgrader = upgrade::Updater {
        node: node_name.clone(),
        dir: install_dir.map(std::path::absolute).transpose()?,
        interval: updates.interval,
        soak: updates.soak,
        restart: restart.clone(),
    };
    stats.set_self_update(upgrader.dir.is_some());
    match upgrader.boot(&store).await {
        // Started again by systemd, on the version the cluster runs.
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(e) => tracing::error!(error = %format!("{e:#}"), "celeiro update at start failed; serving on this version"),
    }
    celeiro_runtime::updates::boot(&updates, &store, &workerd).await;
    let cfg = RuntimeConfig {
        workerd_bin,
        workerd: Some(workerd.clone()),
        data_dir,
        poll_interval: Duration::from_secs(poll_interval.max(1)),
        cluster,
        sys_read_socket: Some(sys_read_socket.clone()),
        sys_admin_socket: Some(sys_admin_socket.clone()),
        telemetry_socket: telemetry_socket.clone(),
        outbound,
        docker: docker_socket.map(|p| celeiro_runtime::Docker {
            socket: format!("unix:{}", p.display()),
            session: format!("celeiro-{node_name}"),
            egress_image: container_egress_image,
        }),
    };
    // The runtime outlives the signal: it stops workerd gracefully,
    // handing Durable Objects to peers, and only then returns. A background
    // task that ends stops the node the same way.
    let draining = Arc::new(celeiro_node::ops::Draining::default());
    let task_ended = Arc::new(tokio::sync::Notify::new());
    let shutdown = {
        let (draining, stats, task_ended) = (draining.clone(), stats.clone(), task_ended.clone());
        async move {
            tokio::select! {
                _ = shutdown_signal() => {}
                _ = restart.notified() => tracing::info!("restarting on a new celeiro"),
                _ = task_ended.notified() => {}
            }
            draining.start();
            stats.set_health(celeiro_node::stats::Health::Draining);
            if drain_seconds > 0 {
                tracing::info!(seconds = drain_seconds, "draining: /readyz answers 503");
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(drain_seconds)) => {}
                    _ = shutdown_signal() => tracing::info!("second signal: not waiting"),
                }
            }
            tracing::info!("shutting down");
        }
    };
    let probe_ip = cfg.cluster.probe_ip();
    let (ready_tx, ready_rx) = tokio::sync::watch::channel(false);
    let reports = Arc::new(celeiro_node::sys::Reports::new(
        node_name.clone(),
        Duration::from_secs(heartbeat_interval.max(1)),
        stats.clone(),
        collector.clone(),
        exporter.clone(),
    ));
    let runtime = celeiro_runtime::run(cfg, store.clone(), routes.clone(), stats.clone(), ready_tx, shutdown);
    fn task<'a>(name: &'static str, f: impl Future<Output = Result<()>> + 'a) -> LocalBoxFuture<'a, (&'static str, Result<()>)> {
        f.map(move |r| (name, r)).boxed_local()
    }
    let mut tasks: FuturesUnordered<_> = [
        task("router", celeiro_node::router::serve(listen, routes, node_name.clone(), stats.clone(), Arc::new(trusted_proxies), ready_rx.clone(), max_connections)),
        task("health", celeiro_node::ops::watch_health(stats.clone(), draining.clone(), ready_rx.clone(), probe_ip)),
        task("control socket", celeiro_node::ops::serve_control(&control_socket, stats.clone(), draining, ready_rx.clone(), node_name.clone(), probe_ip)),
        task("celeiro updates", async {
            upgrader.run(store.clone(), ready_rx).await;
            std::future::pending().await
        }),
        task("system workers", async {
            system::run(store.clone(), node_name.clone(), system_interval, system_boot).await;
            Ok(())
        }),
        task("ops", celeiro_node::ops::serve(ops_listen, stats.clone(), node_name.clone())),
        task("sys read socket", celeiro_node::sys::serve(&sys_read_socket, store.clone(), false)),
        task("sys admin socket", celeiro_node::sys::serve(&sys_admin_socket, store.clone(), true)),
        task("otlp settings", celeiro_node::otlp::watch(store.clone(), exporter.clone())),
        task("otlp push", celeiro_node::otlp::push(store.clone(), exporter.clone(), reports.clone())),
        task("heartbeat", celeiro_node::sys::heartbeat(store.clone(), reports.clone())),
        task("workerd updates", async {
            celeiro_runtime::updates::run(updates, store.clone(), workerd, std::future::pending::<()>()).await;
            std::future::pending().await
        }),
        task("telemetry", async {
            match &telemetry_socket {
                Some(sock) => celeiro_node::sys::telemetry::serve(sock, collector.clone(), exporter.clone()).await,
                None => std::future::pending().await,
            }
        }),
    ]
    .into_iter()
    .collect();
    // The other tasks keep serving while the runtime drains and hands the
    // Durable Objects over, as on a stop signal.
    tokio::pin!(runtime);
    let mut failed = None;
    let r = loop {
        tokio::select! {
            r = &mut runtime => break r,
            Some((task, r)) = tasks.next() => {
                let e = r.err().unwrap_or_else(|| anyhow::anyhow!("returned"));
                tracing::error!(task, error = %format!("{e:#}"), "a background task ended; stopping the node");
                failed.get_or_insert(e.context(format!("{task} ended")));
                task_ended.notify_one();
            }
        }
    };
    // What the node counted since its last push, before it goes.
    celeiro_node::otlp::push_last(&store, &exporter, &reports).await;
    r.and(failed.map_or(Ok(()), Err))
}

/// Builds and bundles the project, then uploads it and makes it live.
async fn deploy(a: DeployArgs) -> Result<()> {
    let DeployArgs {
        bucket,
        script,
        config,
        name,
        hosts,
        compatibility_date,
        compatibility_flags,
        sys,
        labels,
        new,
        prebuilt,
        out,
    } = a;
    let cfg = find_config(config, prebuilt)?;
    if let Some((c, dir)) = &cfg
        && dir.as_path() != std::env::current_dir()?.as_path()
    {
        match c.prebuilt() {
            Some(_) => eprintln!("deploying the Build Output in {}", dir.display()),
            None => eprintln!("using the config in {}", dir.display()),
        }
    }
    let name = name
        .or_else(|| cfg.as_ref().and_then(|(c, _)| c.name.clone()))
        .context("no worker name: set `name` in the config or pass --name")?;
    validate_worker_name(&name)?;
    if let Some((c, dir)) = &cfg
        && let Some(b) = &c.build
    {
        project::run_build(b, dir)?;
    }
    let script = match (script, &cfg) {
        (Some(s), _) => Some(s),
        (None, Some((c, dir))) => c.main.as_ref().map(|m| dir.join(m)),
        (None, None) => None,
    };
    if script.as_ref().is_some_and(|s| s.extension().is_some_and(|e| e == "py")) {
        anyhow::bail!("Python Workers are not supported by celeiro: main is a .py file");
    }
    let bundle = match (&script, &cfg) {
        (Some(script), Some((c, _))) if c.prebuilt().is_some() => project::prebuilt(script, c.prebuilt().unwrap_or_default())?,
        (Some(script), Some((c, dir))) if c.bundles() => {
            let main = script.strip_prefix(dir).unwrap_or(script);
            project::bundle(dir, main, &c.esbuild, &c.loaders()?)?
        }
        (Some(script), Some((c, _))) => project::unbundled(script, &c.rule_kinds()?)?,
        (Some(script), None) => project::Bundle {
            main_module: script
                .file_name()
                .and_then(|n| n.to_str())
                .context("script path has no file name")?
                .to_string(),
            code: tokio::fs::read(script)
                .await
                .with_context(|| format!("reading {}", script.display()))?,
            modules: Vec::new(),
        },
        // No `main`: a worker of assets alone, as wrangler deploys one.
        (None, Some((c, _))) if c.assets.is_some() => {
            project::Bundle { main_module: String::new(), code: Vec::new(), modules: Vec::new() }
        }
        (None, Some(_)) => anyhow::bail!("no script: the config has neither `main` nor `assets`"),
        (None, None) => anyhow::bail!("no script: pass one, or a config with `main`"),
    };
    let (assets, asset_files) = match &cfg {
        Some((c, dir)) => match &c.assets {
            Some(a) => {
                let (m, files) = project::collect_assets(a, dir)?;
                (Some(m), files)
            }
            None => (None, Vec::new()),
        },
        None => (None, Vec::new()),
    };
    let all_hosts = Wrangler::deploy_hosts(&hosts, cfg.as_ref().map(|(c, _)| c))?;
    let mut manifest = WorkerManifest {
        name,
        version: uuid::Uuid::now_v7().to_string(),
        hosts: all_hosts,
        main_module: bundle.main_module,
        sys,
        modules: bundle.modules.iter().map(|(name, kind, _)| Module { name: name.clone(), kind: *kind }).collect(),
        assets,
        ..Default::default()
    };
    if let Some((c, _)) = &cfg {
        for warning in c.ignored() {
            eprintln!("warning: {warning}");
        }
        c.apply(&mut manifest)?;
    }
    if let Some(d) = compatibility_date {
        manifest.compatibility_date = d;
    }
    for f in compatibility_flags {
        if !manifest.compatibility_flags.contains(&f) {
            manifest.compatibility_flags.push(f);
        }
    }
    let upload = Upload {
        code: bundle.code.into(),
        modules: bundle.modules.into_iter().map(|(n, _, b)| (n, b.into())).collect(),
        assets: asset_files.into_iter().map(|(p, b)| (p, b.into())).collect(),
    };
    if let Some(out) = out {
        std::fs::write(&out, system::Package { manifest, upload }.pack()?).with_context(|| format!("writing {}", out.display()))?;
        println!("wrote {}", out.display());
        return Ok(());
    }
    let store = Store::connect(&bucket.resolve()?)?;
    let mut all_labels = match new {
        true => Default::default(),
        false => store.get_worker(&manifest.name).await?.map(|m| m.labels).unwrap_or_default(),
    };
    for (k, v) in labels {
        if v.is_empty() {
            all_labels.remove(&k);
        } else {
            all_labels.insert(k, v);
        }
    }
    manifest.labels = all_labels;
    if cfg.as_ref().is_some_and(|(c, _)| c.keep_vars) {
        store.keep_live_vars(&mut manifest).await?;
    }
    let mode = if new { DeployMode::Create } else { DeployMode::Upsert };
    let manifest = store.deploy_upload(&manifest, upload, mode).await?;
    let required = cfg.as_ref().and_then(|(c, _)| c.secrets.as_ref()).map(|s| s.required.as_slice()).unwrap_or_default();
    let set: Vec<&String> = manifest.secrets.iter().flat_map(|s| &s.names).collect();
    for missing in required.iter().filter(|r| !set.contains(r)) {
        eprintln!("warning: secret {missing} is required but not set: `celeiro secret put {missing} --name {}`", manifest.name);
    }
    let to = match manifest.hosts.is_empty() {
        true => "no hostname: reached only through service bindings".to_string(),
        false => manifest.hosts.join(", "),
    };
    println!("deployed {} version {} → {to}", manifest.name, manifest.version);
    eprintln!("nodes start it within seconds; `celeiro list` says if workerd refuses it");
    Ok(())
}

/// The config to deploy and the directory its paths are relative to: the
/// file or directory `-c` names, else the current directory's, if any.
///
/// A directory with a `cloudflare.config.ts` is deployed from its Build
/// Output, after `cf build` unless `prebuilt`, as `cf deploy` deploys it;
/// one with a Build Output alone, from that; else from its wrangler config.
fn find_config(config: Option<PathBuf>, prebuilt: bool) -> Result<Option<(Wrangler, PathBuf)>> {
    let dir = match config {
        Some(path) if !path.is_dir() => return Ok(Some(Wrangler::load(&path)?)),
        Some(path) => path,
        None => std::env::current_dir()?,
    };
    let cf = Wrangler::is_cf_project(&dir);
    if cf && !prebuilt {
        project::cf_build(&dir)?;
    }
    if let Some(out) = Wrangler::load_build_output(&dir)? {
        if !out.others.is_empty() {
            eprintln!("warning: deploying the default Worker only; the build also has {}", out.others.join(", "));
        }
        return Ok(Some((out.config, out.dir)));
    }
    if cf {
        anyhow::bail!("{} has a cloudflare.config.ts but no Build Output (.cloudflare/output/v1): run `cf build`", dir.display());
    }
    let found = Wrangler::redirect(&dir)?.is_some()
        || ["wrangler.jsonc", "wrangler.json"].iter().any(|f| dir.join(f).is_file());
    match found {
        true => Ok(Some(Wrangler::load(&dir)?)),
        false if dir == std::env::current_dir()? => Ok(None),
        false => anyhow::bail!("no wrangler.jsonc, wrangler.json or cloudflare.config.ts in {}", dir.display()),
    }
}

async fn list(a: ListArgs) -> Result<()> {
    let ListArgs { bucket, labels } = a;
    let store = Store::connect(&bucket.resolve()?)?;
    let mut workers = store.list_workers().await?;
    workers.retain(|w| labels.iter().all(|(k, v)| w.labels.get(k) == Some(v)));
    if workers.is_empty() {
        println!("no workers deployed");
    }
    let nodes = celeiro_node::sys::fresh_reports(&store).await?;
    for w in workers {
        println!(
            "{:<24} {}  {}  {}",
            w.name,
            w.version,
            w.hosts.join(", "),
            binding_summary(&w).join(" ")
        );
        let refused: Vec<_> = nodes
            .iter()
            .filter_map(|n| n.refused.get(&w.name).filter(|r| r.version == w.version))
            .collect();
        if let Some(r) = refused.first() {
            let serving = match &r.serving {
                Some(v) => format!("they serve version {v}"),
                None => "they do not serve it".to_string(),
            };
            println!("  refused by workerd on {} of {} nodes ({serving}):", refused.len(), nodes.len());
            for line in r.error.lines() {
                println!("    {line}");
            }
        }
    }
    Ok(())
}

/// A worker's bindings, vars, secrets, SYS grant and labels, one word each.
fn binding_summary(w: &WorkerManifest) -> Vec<String> {
    w.r2_buckets
        .iter()
        .map(|b| format!("{}→r2:{}", b.binding, b.bucket))
        .chain(
            w.kv_namespaces
                .iter()
                .map(|b| format!("{}→kv:{}", b.binding, b.namespace)),
        )
        .chain(w.durable_objects.iter().map(|b| {
            format!("{}→do:{}", b.binding, b.class)
                + &b.worker.as_ref().map(|w| format!("@{w}")).unwrap_or_default()
        }))
        .chain(
            w.d1_databases
                .iter()
                .map(|b| format!("{}→d1:{}", b.binding, b.database)),
        )
        .chain(w.queues.iter().map(|b| format!("{}→queue:{}", b.binding, b.queue)))
        .chain(w.queue_consumers.iter().map(|c| format!("consumes:{}", c.queue)))
        .chain(w.crons.iter().map(|c| format!("cron:'{c}'")))
        .chain(w.ratelimits.iter().map(|r| {
            format!("{}→ratelimit:{}:{}/{}s", r.binding, r.namespace, r.limit, r.period)
        }))
        .chain(
            w.workflows
                .iter()
                .map(|f| format!("{}→workflow:{}:{}", f.binding, f.name, f.class)),
        )
        .chain(w.services.iter().map(|b| {
            format!("{}→service:{}", b.binding, b.service)
                + &b.entrypoint.as_ref().map(|e| format!("#{e}")).unwrap_or_default()
        }))
        .chain(w.worker_loaders.iter().map(|b| format!("{}→worker-loader", b.binding)))
        .chain(w.version_metadata.iter().map(|b| format!("{b}→version-metadata")))
        .chain(w.hyperdrive.iter().map(|b| format!("{}→hyperdrive:{}", b.binding, b.id)))
        .chain(w.mtls_certificates.iter().map(|b| format!("{}→mtls:{}", b.binding, b.certificate)))
        .chain(w.analytics_engine_datasets.iter().map(|b| format!("{}→analytics:{}", b.binding, b.dataset)))
        .chain(w.browser.iter().map(|b| format!("{b}→browser")))
        .chain(w.containers.iter().map(|c| format!("{}→container:{}", c.class, c.image)))
        .chain(w.tail_consumers.iter().map(|t| format!("tail→{t}")))
        .chain(w.streaming_tail_consumers.iter().map(|t| format!("streaming-tail→{t}")))
        .chain(w.assets.iter().map(|a| {
            format!("assets:{} files", a.files)
                + &a.binding.as_ref().map(|b| format!(" ({b})")).unwrap_or_default()
        }))
        .chain(w.vars.keys().map(|k| format!("{k}→var")))
        .chain(w.secrets.iter().flat_map(|r| &r.names).map(|k| format!("{k}→secret")))
        .chain(w.sys.map(|a| format!("SYS→{}", a.as_str())))
        .chain(w.labels.iter().map(|(k, v)| format!("{k}={v}")))
        .collect()
}

/// Asks the node running from `data_dir` to drain or undrain, through its
/// control socket, and prints what its /readyz now says.
async fn control(data_dir: &std::path::Path, path: &str) -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let socket = data_dir.join("ops.sock");
    let mut s = tokio::net::UnixStream::connect(&socket).await.with_context(|| {
        format!("no node is running from {} (is CELEIRO_DATA_DIR set as for `celeiro serve`?)", data_dir.display())
    })?;
    s.write_all(format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes())
        .await?;
    let mut raw = String::new();
    s.read_to_string(&mut raw).await?;
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    anyhow::ensure!(
        head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.1 503"),
        "the node refused: {}",
        head.lines().next().unwrap_or("")
    );
    print!("{body}");
    Ok(())
}

/// SIGINT or SIGTERM (what `docker stop` and systemd send).
async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cluster(ip: &str) -> ClusterConfig {
        let ip: IpAddr = ip.parse().unwrap();
        ClusterConfig { bucket_url: String::new(), env: Vec::new(), bind_ip: ip, advertise_ip: ip, port: 7400, stop_timeout: Duration::from_secs(8) }
    }

    #[test]
    fn outbound_check_refuses_only_what_widening_exposes() {
        let ops: SocketAddr = "0.0.0.0:8081".parse().unwrap();
        let public_bucket = ["52.95.110.1".parse().unwrap()];
        let lan_bucket = ["10.42.0.9".parse().unwrap()];
        // workerd's default: a public bucket (S3, GCS, R2) is fine.
        let default = Outbound::default();
        assert!(check_outbound(&default, &cluster("10.42.0.5"), &public_bucket, ops).is_ok());
        assert!(check_outbound(&default, &cluster("10.42.0.5"), &lan_bucket, ops).is_ok());
        // Widened over the cluster's own range: refused, unless denied.
        let wide = Outbound::parse("public,10.0.0.0/8", "", None).unwrap();
        assert!(check_outbound(&wide, &cluster("10.42.0.5"), &public_bucket, ops).is_err());
        assert!(check_outbound(&wide, &cluster("fd63::5"), &lan_bucket, ops).is_err());
        assert!(check_outbound(&wide, &cluster("fd63::5"), &public_bucket, ops).is_ok());
        let carved = Outbound::parse("public,10.0.0.0/8", "10.42.0.0/24", None).unwrap();
        assert!(check_outbound(&carved, &cluster("10.42.0.5"), &lan_bucket, ops).is_ok());
    }
}
