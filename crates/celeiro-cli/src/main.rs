use std::path::PathBuf;

use anyhow::{Context, Result};
use celeiro_storage::kms::KmsArgs;
use celeiro_storage::{BucketArgs, Store, WorkerManifest, parse_label};
use clap::{Parser, Subcommand};

mod deploy;
mod project;
mod serve;
mod system;
mod upgrade;

#[derive(Parser)]
#[command(
    name = "celeirod",
    version,
    about = "Self-hosted Cloudflare Workers on workerd + a bucket: a node, and the bucket it keeps"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a node. All nodes are identical; start as many as you like
    /// against the same bucket.
    Serve(Box<serve::ServeArgs>),
    /// Upload a worker and make it live on every node. Its bindings, vars
    /// and compatibility settings come from its wrangler.jsonc, the file
    /// workerd and wrangler read; flags override it, as with `wrangler deploy`.
    /// Runs `build.command`, bundles `main` with esbuild (unless
    /// `"no_bundle": true`) and uploads `assets`, as wrangler does. A project
    /// with a cloudflare.config.ts is built with `cf build` and deployed from
    /// its Build Output, as `cf deploy` does.
    Deploy(deploy::DeployArgs),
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
    /// `celeirod undrain` or a restart. Requests in flight finish.
    Drain {
        /// The running node's data dir.
        #[arg(long, env = "CELEIRO_DATA_DIR", default_value = ".celeiro")]
        data_dir: PathBuf,
    },
    /// On a node: ask for traffic again after `celeirod drain`.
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
        /// A package `celeirod deploy --out` wrote, instead of a release.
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

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    match Cli::parse().cmd {
        Cmd::Serve(a) => serve::serve(*a).await,
        Cmd::Deploy(a) => deploy::deploy(a).await,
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
                        "warning: strongly discouraged. workerd is updated constantly, V8's security fixes with it, and the cluster should follow: `celeirod settings workerd auto`"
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
        format!("no node is running from {} (is CELEIRO_DATA_DIR set as for `celeirod serve`?)", data_dir.display())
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

#[cfg(test)]
mod tests {
    use clap::Parser;

    #[test]
    fn deploy_out_needs_no_bucket() {
        // How the release packages the API and the dashboard: no bucket there.
        assert!(super::Cli::try_parse_from(["celeirod", "deploy", "-c", "system/api", "--out", "api.tar.gz"]).is_ok());
    }
}
