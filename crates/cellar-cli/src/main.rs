use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use cellar_router::{RouteTable, SharedRoutes, Stats};
use cellar_runtime::{DEFAULT_COMPATIBILITY_DATE, RuntimeConfig};
use cellar_storage::{
    KvNamespaceBinding, R2BucketBinding, S3Args, Store, SysAccess, WorkerManifest,
    validate_worker_name,
};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "cellar",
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
        #[arg(long, env = "CELLAR_LISTEN", default_value = "0.0.0.0:8080")]
        listen: SocketAddr,
        /// Local scratch space. Disposable: rebuilt from S3 on start.
        #[arg(long, env = "CELLAR_DATA_DIR", default_value = ".cellar")]
        data_dir: PathBuf,
        #[arg(long, env = "CELLAR_WORKERD_BIN", default_value = "workerd")]
        workerd_bin: PathBuf,
        /// How often to check S3 for deploys, in seconds.
        #[arg(long, env = "CELLAR_POLL_INTERVAL", default_value_t = 2)]
        poll_interval: u64,
        /// Name of this node, passed to workers as `cf-cellar-node`. Defaults to the hostname.
        #[arg(long, env = "CELLAR_NODE_NAME")]
        node_name: Option<String>,
        /// How often this node publishes its health and counters to S3, in seconds.
        #[arg(long, env = "CELLAR_HEARTBEAT_INTERVAL", default_value_t = 10)]
        heartbeat_interval: u64,
    },
    /// Upload a worker (single ES module) and make it live on every node.
    Deploy {
        #[command(flatten)]
        s3: S3Args,
        /// Path to the worker's ES module entrypoint.
        script: PathBuf,
        #[arg(long)]
        name: String,
        /// Hostname to route to this worker (repeatable).
        #[arg(long = "host", required = true)]
        hosts: Vec<String>,
        #[arg(long, default_value = DEFAULT_COMPATIBILITY_DATE)]
        compatibility_date: String,
        #[arg(long = "compatibility-flag")]
        compatibility_flags: Vec<String>,
        /// R2 bucket binding as BINDING=bucket (repeatable).
        #[arg(long = "r2", value_parser = R2BucketBinding::parse)]
        r2_buckets: Vec<R2BucketBinding>,
        /// KV namespace binding as BINDING=namespace (repeatable).
        #[arg(long = "kv", value_parser = KvNamespaceBinding::parse)]
        kv_namespaces: Vec<KvNamespaceBinding>,
        /// Give the worker cellar's own API as `env.SYS` (read or admin).
        #[arg(long, value_enum)]
        sys: Option<SysAccess>,
    },
    /// List deployed workers.
    List {
        #[command(flatten)]
        s3: S3Args,
    },
    /// Remove a worker from every node.
    Delete {
        #[command(flatten)]
        s3: S3Args,
        name: String,
    },
    /// Verify the S3 backend supports what cellar needs (incl. conditional writes).
    S3Check {
        #[command(flatten)]
        s3: S3Args,
    },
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
            data_dir,
            workerd_bin,
            poll_interval,
            node_name,
            heartbeat_interval,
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
            let store = Store::connect(&s3)?;
            let routes: SharedRoutes =
                Arc::new(arc_swap::ArcSwap::from_pointee(RouteTable::default()));
            let data_dir = std::path::absolute(&data_dir)?;
            tokio::fs::create_dir_all(&data_dir).await?;
            let r2_socket = data_dir.join("r2.sock");
            let r2 = Arc::new(cellar_blob::S3Backend::new(&s3, "r2"));
            let kv_socket = data_dir.join("kv.sock");
            let kv = Arc::new(cellar_blob::S3Backend::new(&s3, "kv"));
            let sys_read_socket = data_dir.join("sys-read.sock");
            let sys_admin_socket = data_dir.join("sys-admin.sock");
            let cfg = RuntimeConfig {
                workerd_bin,
                data_dir,
                poll_interval: Duration::from_secs(poll_interval.max(1)),
                drain_grace: Duration::from_secs(10),
                r2_socket: Some(r2_socket.clone()),
                kv_socket: Some(kv_socket.clone()),
                sys_read_socket: Some(sys_read_socket.clone()),
                sys_admin_socket: Some(sys_admin_socket.clone()),
            };
            tokio::select! {
                r = cellar_runtime::run(cfg, store.clone(), routes.clone(), stats.clone()) => r,
                r = cellar_router::serve(listen, routes, node_name.clone(), stats.clone()) => r,
                r = cellar_sys::serve(&sys_read_socket, store.clone(), false) => r,
                r = cellar_sys::serve(&sys_admin_socket, store.clone(), true) => r,
                r = cellar_sys::heartbeat(store, stats, node_name, Duration::from_secs(heartbeat_interval.max(1))) => r,
                r = cellar_r2::serve(&r2_socket, r2) => r,
                r = cellar_kv::serve(&kv_socket, kv) => r,
                _ = shutdown_signal() => { tracing::info!("shutting down"); Ok(()) }
            }
        }
        Cmd::Deploy {
            s3,
            script,
            name,
            hosts,
            compatibility_date,
            compatibility_flags,
            r2_buckets,
            kv_namespaces,
            sys,
        } => {
            validate_worker_name(&name)?;
            let code = tokio::fs::read(&script)
                .await
                .with_context(|| format!("reading {}", script.display()))?;
            let main_module = script
                .file_name()
                .and_then(|n| n.to_str())
                .context("script path has no file name")?
                .to_string();
            let manifest = WorkerManifest {
                name,
                version: uuid::Uuid::now_v7().to_string(),
                hosts,
                main_module,
                compatibility_date,
                compatibility_flags,
                r2_buckets,
                kv_namespaces,
                sys,
            };
            Store::connect(&s3)?
                .deploy_worker(&manifest, code.into())
                .await?;
            println!(
                "deployed {} version {} → {}",
                manifest.name,
                manifest.version,
                manifest.hosts.join(", ")
            );
            Ok(())
        }
        Cmd::List { s3 } => {
            let workers = Store::connect(&s3)?.list_workers().await?;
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
                    .chain(w.sys.map(|a| format!("SYS→{}", a.as_str())))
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
            Store::connect(&s3)?.delete_worker(&name).await?;
            println!("deleted {name}");
            Ok(())
        }
        Cmd::S3Check { s3 } => {
            let results = cellar_storage::run_conformance(&Store::connect(&s3)?).await?;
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
                    "{failed} check(s) failed: this backend cannot run multi-node cellar"
                );
            }
            println!("all checks passed");
            Ok(())
        }
    }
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
