//! `celeirod serve`: the node's composition root.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use celeiro_node::router::{RouteTable, SharedRoutes};
use celeiro_node::stats::Stats;
use celeiro_runtime::{ClusterConfig, Outbound, RuntimeConfig};
use celeiro_storage::kms::KmsArgs;
use celeiro_storage::{Bucket, BucketArgs, CondPut, Store};
use futures::{FutureExt, StreamExt, future::LocalBoxFuture, stream::FuturesUnordered};

use crate::{system, upgrade};

#[derive(clap::Args)]
pub struct ServeArgs {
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
    /// `<dir>/current/celeirod` is what systemd runs (deploy/celeiro.service).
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
    /// (`celeirod system install api`, done once by the first node).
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
    /// Seconds over which nodes, in turn by name, start the generation for
    /// a deploy, so Durable Objects move off one node at a time. 0: at once.
    #[arg(long, env = "CELEIRO_SWAP_SPREAD", default_value_t = 10)]
    swap_spread: u64,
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

/// Runs a node until a stop signal or one of its tasks ends, then stops
/// workerd gracefully.
pub async fn serve(a: ServeArgs) -> Result<()> {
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
        swap_spread,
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
        swap_spread: Duration::from_secs(swap_spread),
        node: node_name.clone(),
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
