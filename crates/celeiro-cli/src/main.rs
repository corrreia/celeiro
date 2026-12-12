use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use celeiro_router::{RouteTable, SharedRoutes, Stats};
use celeiro_runtime::{ClusterConfig, Outbound, RuntimeConfig};
use celeiro_storage::kms::KmsArgs;
use celeiro_storage::wrangler::Wrangler;
use celeiro_storage::{
    CondPut, DeployMode, Bucket, BucketArgs, Module, Store, SysAccess, Upload, WorkerManifest,
    parse_label, validate_worker_name,
};
use clap::{Parser, Subcommand};

mod project;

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
    Serve(ServeArgs),
    /// Upload a worker and make it live on every node. Its bindings, vars
    /// and compatibility settings come from its wrangler.jsonc, the file
    /// workerd and wrangler read; flags override it, as with `wrangler deploy`.
    /// Runs `build.command`, bundles `main` with esbuild (unless
    /// `"no_bundle": true`) and uploads `assets`, as wrangler does.
    Deploy(DeployArgs),
    /// A worker's secrets: text bindings whose values only the worker sees.
    /// Like `wrangler secret`; they follow the worker across deploys.
    Secret {
        #[command(subcommand)]
        cmd: SecretCmd,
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
    /// /livez and /readyz (this node), /metrics (the whole cluster), for load
    /// balancers and Prometheus. Keep it off the public internet.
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
    /// How often to check the bucket for deploys, in seconds.
    #[arg(long, env = "CELEIRO_POLL_INTERVAL", default_value_t = 2)]
    poll_interval: u64,
    /// Load balancers and proxies whose `x-forwarded-for` is believed for
    /// `cf-connecting-ip`, as addresses or CIDR ranges, comma-separated.
    #[arg(long, env = "CELEIRO_TRUSTED_PROXIES", default_value = "", value_parser = celeiro_router::TrustedProxies::parse)]
    trusted_proxies: celeiro_router::TrustedProxies,
    /// Name of this node, passed to workers as `cf-celeiro-node`. Defaults to the hostname.
    #[arg(long, env = "CELEIRO_NODE_NAME")]
    node_name: Option<String>,
    /// How often this node publishes its health and counters to the bucket, in seconds.
    #[arg(long, env = "CELEIRO_HEARTBEAT_INTERVAL", default_value_t = 10)]
    heartbeat_interval: u64,
    /// Count invocations and binding calls (KV, R2, D1, queues, Durable
    /// Objects) from workerd's traces, for /metrics.
    #[arg(long, env = "CELEIRO_TELEMETRY", default_value_t = true, action = clap::ArgAction::Set)]
    telemetry: bool,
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
    /// The wrangler.jsonc or wrangler.json, or a directory holding one.
    /// Defaults to the current directory's, if it has one.
    #[arg(long, short = 'c')]
    config: Option<PathBuf>,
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
        Cmd::Serve(a) => serve(a).await,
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

/// Runs a node until a stop signal, then stops workerd gracefully.
async fn serve(a: ServeArgs) -> Result<()> {
    let ServeArgs {
        bucket,
        listen,
        ops_listen,
        drain_seconds,
        data_dir,
        workerd_bin,
        poll_interval,
        trusted_proxies,
        node_name,
        heartbeat_interval,
        telemetry,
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
    let collector = Arc::new(celeiro_sys::Telemetry::default());
    let cfg = RuntimeConfig {
        workerd_bin,
        data_dir,
        poll_interval: Duration::from_secs(poll_interval.max(1)),
        cluster,
        sys_read_socket: Some(sys_read_socket.clone()),
        sys_admin_socket: Some(sys_admin_socket.clone()),
        telemetry_socket: telemetry_socket.clone(),
        outbound,
    };
    // The runtime outlives the signal: it stops workerd gracefully,
    // handing Durable Objects to peers, and only then returns.
    let draining = Arc::new(celeiro_ops::Draining::default());
    let shutdown = {
        let (draining, stats) = (draining.clone(), stats.clone());
        async move {
            shutdown_signal().await;
            draining.start();
            stats.set_health(celeiro_router::Health::Draining);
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
    tokio::select! {
        r = celeiro_runtime::run(cfg, store.clone(), routes.clone(), stats.clone(), ready_tx, shutdown) => r,
        r = celeiro_router::serve(listen, routes, node_name.clone(), stats.clone(), Arc::new(trusted_proxies), ready_rx.clone()) => r,
        r = celeiro_ops::watch_health(stats.clone(), draining.clone(), ready_rx.clone(), probe_ip) => r,
        r = celeiro_ops::serve_control(&control_socket, stats.clone(), draining, ready_rx, node_name.clone(), probe_ip) => r,
        r = celeiro_ops::serve(ops_listen, store.clone(), stats.clone(), node_name.clone()) => r,
        r = celeiro_sys::serve(&sys_read_socket, store.clone(), false) => r,
        r = celeiro_sys::serve(&sys_admin_socket, store.clone(), true) => r,
        r = celeiro_sys::heartbeat(store, stats, collector.clone(), node_name, Duration::from_secs(heartbeat_interval.max(1))) => r,
        r = async {
            match &telemetry_socket {
                Some(sock) => celeiro_sys::telemetry::serve(sock, collector.clone()).await,
                None => std::future::pending().await,
            }
        } => r,
    }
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
    } = a;
    let cfg = match config {
        Some(path) => Some(Wrangler::load(&path)?),
        None => {
            let here = std::env::current_dir()?;
            let found = ["wrangler.jsonc", "wrangler.json"].iter().any(|f| here.join(f).is_file());
            found.then(|| Wrangler::load(&here)).transpose()?
        }
    };
    let name = name
        .or_else(|| cfg.as_ref().and_then(|(c, _)| c.name.clone()))
        .context("no worker name: set `name` in the config or pass --name")?;
    validate_worker_name(&name)?;
    if let Some((c, dir)) = &cfg
        && let Some(b) = &c.build
    {
        project::run_build(b, dir)?;
    }
    let script = match script {
        Some(s) => s,
        None => {
            let (c, dir) = cfg.as_ref().context("no script: pass one, or a config with `main`")?;
            dir.join(c.main.as_ref().context("no script: the config has no `main`")?)
        }
    };
    let bundle = match &cfg {
        Some((c, dir)) if c.bundles() => {
            let main = script.strip_prefix(dir).unwrap_or(&script);
            project::bundle(dir, main, c.minify == Some(true), &c.loaders()?)?
        }
        _ => project::Bundle {
            main_module: script
                .file_name()
                .and_then(|n| n.to_str())
                .context("script path has no file name")?
                .to_string(),
            code: tokio::fs::read(&script)
                .await
                .with_context(|| format!("reading {}", script.display()))?,
            modules: Vec::new(),
        },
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
    let store = Store::connect(&bucket.resolve()?)?;
    let mut all_labels = match new {
        true => Default::default(),
        false => store.get_worker(&name).await?.map(|m| m.labels).unwrap_or_default(),
    };
    for (k, v) in labels {
        if v.is_empty() {
            all_labels.remove(&k);
        } else {
            all_labels.insert(k, v);
        }
    }
    let mut manifest = WorkerManifest {
        name,
        version: uuid::Uuid::now_v7().to_string(),
        hosts: all_hosts,
        main_module: bundle.main_module,
        sys,
        labels: all_labels,
        modules: bundle.modules.iter().map(|(name, kind, _)| Module { name: name.clone(), kind: *kind }).collect(),
        assets,
        ..Default::default()
    };
    if let Some((c, _)) = &cfg {
        for field in c.ignored() {
            eprintln!("warning: ignoring `{field}`: it only applies to deploys to Cloudflare");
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
    let mode = if new { DeployMode::Create } else { DeployMode::Upsert };
    let upload = Upload {
        code: bundle.code.into(),
        modules: bundle.modules.into_iter().map(|(n, _, b)| (n, b.into())).collect(),
        assets: asset_files.into_iter().map(|(p, b)| (p, b.into())).collect(),
    };
    let manifest = store.deploy_upload(&manifest, upload, mode).await?;
    let to = match manifest.hosts.is_empty() {
        true => "no hostname: reached only through service bindings".to_string(),
        false => manifest.hosts.join(", "),
    };
    println!("deployed {} version {} → {to}", manifest.name, manifest.version);
    Ok(())
}

async fn list(a: ListArgs) -> Result<()> {
    let ListArgs { bucket, labels } = a;
    let mut workers = Store::connect(&bucket.resolve()?)?.list_workers().await?;
    workers.retain(|w| labels.iter().all(|(k, v)| w.labels.get(k) == Some(v)));
    if workers.is_empty() {
        println!("no workers deployed");
    }
    for w in workers {
        println!(
            "{:<24} {}  {}  {}",
            w.name,
            w.version,
            w.hosts.join(", "),
            binding_summary(&w).join(" ")
        );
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
