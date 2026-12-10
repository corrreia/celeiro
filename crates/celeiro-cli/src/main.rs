use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use celeiro_router::{RouteTable, SharedRoutes, Stats};
use celeiro_runtime::{ClusterConfig, RuntimeConfig};
use celeiro_storage::wrangler::Wrangler;
use celeiro_storage::{
    CondPut, DeployMode, S3Args, S3Target, Store, SysAccess, WorkerManifest, parse_label,
    validate_worker_name,
};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "celeiro",
    version,
    about = "Self-hosted Cloudflare Workers on workerd + S3"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a node. All nodes are identical; start as many as you like
    /// against the same bucket.
    Serve {
        #[command(flatten)]
        s3: S3Args,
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
        /// Local scratch space. Disposable: rebuilt from S3 on start.
        #[arg(long, env = "CELEIRO_DATA_DIR", default_value = ".celeiro")]
        data_dir: PathBuf,
        #[arg(long, env = "CELEIRO_WORKERD_BIN", default_value = "workerd")]
        workerd_bin: PathBuf,
        /// How often to check S3 for deploys, in seconds.
        #[arg(long, env = "CELEIRO_POLL_INTERVAL", default_value_t = 2)]
        poll_interval: u64,
        /// Load balancers and proxies whose `x-forwarded-for` is believed for
        /// `cf-connecting-ip`, as addresses or CIDR ranges, comma-separated.
        #[arg(long, env = "CELEIRO_TRUSTED_PROXIES", default_value = "", value_parser = celeiro_router::TrustedProxies::parse)]
        trusted_proxies: celeiro_router::TrustedProxies,
        /// Name of this node, passed to workers as `cf-celeiro-node`. Defaults to the hostname.
        #[arg(long, env = "CELEIRO_NODE_NAME")]
        node_name: Option<String>,
        /// How often this node publishes its health and counters to S3, in seconds.
        #[arg(long, env = "CELEIRO_HEARTBEAT_INTERVAL", default_value_t = 10)]
        heartbeat_interval: u64,
        /// Count invocations and binding calls (KV, R2, D1, queues, Durable
        /// Objects) from workerd's traces, for /metrics.
        #[arg(long, env = "CELEIRO_TELEMETRY", default_value_t = true, action = clap::ArgAction::Set)]
        telemetry: bool,
        #[command(flatten)]
        cluster: ClusterArgs,
    },
    /// Upload a worker and make it live on every node. Its bindings, vars
    /// and compatibility settings come from its wrangler.jsonc, the file
    /// workerd and wrangler read; flags override it, as with `wrangler deploy`.
    Deploy {
        #[command(flatten)]
        s3: S3Args,
        /// The worker's ES module. Defaults to `main` in the config.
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
    },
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
    List {
        #[command(flatten)]
        s3: S3Args,
        /// Only workers with this label, as key=value (repeatable: all must match).
        #[arg(long = "label", value_parser = parse_label)]
        labels: Vec<(String, String)>,
    },
    /// Remove a worker from every node.
    Delete {
        #[command(flatten)]
        s3: S3Args,
        name: String,
    },
    /// Verify the S3 backend supports what celeiro needs (incl. conditional writes).
    S3Check {
        #[command(flatten)]
        s3: S3Args,
    },
}

#[derive(Subcommand)]
enum SecretCmd {
    /// Set a secret, reading its value from stdin (one trailing newline is
    /// dropped). Every node restarts the worker's generation with it.
    Put {
        #[command(flatten)]
        s3: S3Args,
        /// The secret's binding name, e.g. API_KEY.
        key: String,
        /// The worker.
        #[arg(long)]
        name: String,
    },
    /// Delete a secret.
    Delete {
        #[command(flatten)]
        s3: S3Args,
        key: String,
        #[arg(long)]
        name: String,
    },
    /// List a worker's secret names (never their values).
    List {
        #[command(flatten)]
        s3: S3Args,
        #[arg(long)]
        name: String,
    },
}

/// How nodes find each other in workerd's cluster.
#[derive(Debug, Clone, clap::Args)]
struct ClusterArgs {
    /// Address peers reach this node at. Defaults to the address this node
    /// reaches S3 from.
    #[arg(long, env = "CELEIRO_CLUSTER_ADVERTISE")]
    cluster_advertise: Option<IpAddr>,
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

async fn cluster_config(s3: &S3Target, args: &ClusterArgs, store: &Store) -> Result<ClusterConfig> {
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
        None => local_ip_towards(s3.upstream.as_deref()).await.context(
            "could not work out this node's address; set CELEIRO_CLUSTER_ADVERTISE",
        )?,
    };
    let prefix = s3.prefix.trim_matches('/');
    let bucket_url = if prefix.is_empty() {
        format!("s3://{}/workerd", s3.bucket)
    } else {
        format!("s3://{}/{prefix}/workerd", s3.bucket)
    };
    let mut env = vec![
        ("AWS_REGION".to_string(), s3.region.clone()),
        ("AWS_ACCESS_KEY_ID".to_string(), s3.access_key_id.clone()),
        ("AWS_SECRET_ACCESS_KEY".to_string(), s3.secret_access_key.clone()),
        ("WORKERD_CLUSTER_KEY".to_string(), key),
    ];
    if let Some(e) = &s3.endpoint {
        env.push(("AWS_ENDPOINT_URL".into(), e.clone()));
    }
    Ok(ClusterConfig {
        bucket_url,
        env,
        bind_ip: IpAddr::from([0, 0, 0, 0]),
        advertise_ip,
        port: args.cluster_port,
        stop_timeout: Duration::from_secs(args.cluster_stop_timeout.max(1)),
    })
}

/// The local address the kernel picks to reach the S3 endpoint (no packet is sent).
async fn local_ip_towards(endpoint: Option<&str>) -> Result<IpAddr> {
    let target = match endpoint {
        Some(e) => {
            let rest = e.split_once("://").map_or(e, |(_, r)| r);
            let host = rest.split('/').next().unwrap_or(rest);
            let default_port = if e.starts_with("https") { 443 } else { 80 };
            let with_port = if host.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) {
                host.to_string()
            } else {
                format!("{host}:{default_port}")
            };
            tokio::net::lookup_host(with_port)
                .await?
                .next()
                .context("S3 endpoint did not resolve")?
        }
        None => SocketAddr::from(([1, 1, 1, 1], 443)),
    };
    let sock = std::net::UdpSocket::bind(("0.0.0.0", 0))?;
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
        Cmd::Serve {
            s3,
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
        } => {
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
            let s3 = s3.resolve().await?;
            let store = Store::connect(&s3)?;
            let routes: SharedRoutes =
                Arc::new(arc_swap::ArcSwap::from_pointee(RouteTable::default()));
            let data_dir = std::path::absolute(&data_dir)?;
            tokio::fs::create_dir_all(&data_dir).await?;
            let cluster = cluster_config(&s3, &cluster, &store).await?;
            tracing::info!(advertise = %cluster.advertise_ip, port = cluster.port, bucket = %cluster.bucket_url, "joining workerd cluster");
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
            let (ready_tx, ready_rx) = tokio::sync::watch::channel(false);
            tokio::select! {
                r = celeiro_runtime::run(cfg, store.clone(), routes.clone(), stats.clone(), ready_tx, shutdown) => r,
                r = celeiro_router::serve(listen, routes, node_name.clone(), stats.clone(), Arc::new(trusted_proxies), ready_rx.clone()) => r,
                r = celeiro_ops::watch_health(stats.clone(), draining.clone(), ready_rx.clone()) => r,
                r = celeiro_ops::serve_control(&control_socket, stats.clone(), draining, ready_rx, node_name.clone()) => r,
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
        Cmd::Deploy {
            s3,
            script,
            config,
            name,
            hosts,
            compatibility_date,
            compatibility_flags,
            sys,
            labels,
            new,
        } => {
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
            let script = match script {
                Some(s) => s,
                None => {
                    let (c, dir) = cfg.as_ref().context("no script: pass one, or a config with `main`")?;
                    dir.join(c.main.as_ref().context("no script: the config has no `main`")?)
                }
            };
            let code = tokio::fs::read(&script)
                .await
                .with_context(|| format!("reading {}", script.display()))?;
            let main_module = script
                .file_name()
                .and_then(|n| n.to_str())
                .context("script path has no file name")?
                .to_string();
            let mut all_hosts: Vec<String> = Vec::new();
            for h in hosts.iter().map(|h| h.to_ascii_lowercase()).chain(
                cfg.as_ref().map(|(c, _)| c.hosts()).transpose()?.into_iter().flatten(),
            ) {
                if !all_hosts.contains(&h) {
                    all_hosts.push(h);
                }
            }
            anyhow::ensure!(!all_hosts.is_empty(), "no hostname: pass --host or add a custom domain to `routes`");
            let store = Store::connect(&s3.resolve().await?)?;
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
                main_module,
                compatibility_date: String::new(),
                compatibility_flags: Vec::new(),
                r2_buckets: Vec::new(),
                kv_namespaces: Vec::new(),
                durable_objects: Vec::new(),
                d1_databases: Vec::new(),
                queues: Vec::new(),
                queue_consumers: Vec::new(),
                crons: Vec::new(),
                ratelimits: Vec::new(),
                workflows: Vec::new(),
                vars: Default::default(),
                sys,
                labels: all_labels,
                secrets: None,
            };
            if let Some((c, _)) = &cfg {
                for field in c.ignored() {
                    eprintln!("warning: ignoring `{field}`: it only applies to deploys to Cloudflare");
                }
                if c.bundles() {
                    eprintln!(
                        "warning: celeiro does not bundle: {} is uploaded as one module (set \"no_bundle\": true to say so)",
                        manifest.main_module
                    );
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
            let manifest = store.deploy_worker(&manifest, code.into(), mode).await?;
            println!(
                "deployed {} version {} → {}",
                manifest.name,
                manifest.version,
                manifest.hosts.join(", ")
            );
            Ok(())
        }
        Cmd::Secret { cmd } => match cmd {
            SecretCmd::Put { s3, key, name } => {
                let mut value = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut value)?;
                let value = value.strip_suffix('\n').unwrap_or(&value);
                let value = value.strip_suffix('\r').unwrap_or(value);
                let store = Store::connect(&s3.resolve().await?)?;
                store.set_secret(&name, &key, Some(value)).await?;
                println!("set secret {key} of {name}");
                Ok(())
            }
            SecretCmd::Delete { s3, key, name } => {
                let store = Store::connect(&s3.resolve().await?)?;
                store.set_secret(&name, &key, None).await?;
                println!("deleted secret {key} of {name}");
                Ok(())
            }
            SecretCmd::List { s3, name } => {
                let store = Store::connect(&s3.resolve().await?)?;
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
        Cmd::List { s3, labels } => {
            let mut workers = Store::connect(&s3.resolve().await?)?.list_workers().await?;
            workers.retain(|w| labels.iter().all(|(k, v)| w.labels.get(k) == Some(v)));
            if workers.is_empty() {
                println!("no workers deployed");
            }
            for w in workers {
                let bindings: Vec<String> = w
                    .r2_buckets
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
                    .chain(w.vars.keys().map(|k| format!("{k}→var")))
                    .chain(w.secrets.iter().flat_map(|r| &r.names).map(|k| format!("{k}→secret")))
                    .chain(w.sys.map(|a| format!("SYS→{}", a.as_str())))
                    .chain(w.labels.iter().map(|(k, v)| format!("{k}={v}")))
                    .collect();
                println!(
                    "{:<24} {}  {}  {}",
                    w.name,
                    w.version,
                    w.hosts.join(", "),
                    bindings.join(" ")
                );
            }
            Ok(())
        }
        Cmd::Delete { s3, name } => {
            Store::connect(&s3.resolve().await?)?.delete_worker(&name).await?;
            println!("deleted {name}");
            Ok(())
        }
        Cmd::Drain { data_dir } => control(&data_dir, "/drain").await,
        Cmd::Undrain { data_dir } => control(&data_dir, "/undrain").await,
        Cmd::S3Check { s3 } => {
            let results = celeiro_storage::run_conformance(&Store::connect(&s3.resolve().await?)?).await?;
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

/// SIGINT or SIGTERM (what `docker stop` and systemd send).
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

async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}
