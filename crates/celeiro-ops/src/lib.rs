//! The operations port (`CELEIRO_OPS_LISTEN`, `:8081` by default), for load
//! balancers and Prometheus, not for clients:
//!
//!   GET /livez     200 while this process answers: for a liveness probe,
//!                  which restarts the node when it fails
//!   GET /readyz    this node: 200 while it should get traffic, else 503,
//!                  with `{"node", "version", "health", "generation"}`: for
//!                  load balancers and readiness probes. Never use it for
//!                  liveness: a draining or briefly unavailable node would
//!                  be killed for it
//!   GET /metrics   the whole cluster in Prometheus text, the same on every
//!                  node: scrape one address (see [`metrics`])
//!
//! It answers while workerd is down, which is when it matters most.
//!
//! `celeiro drain` and `celeiro undrain` reach the node through a unix
//! socket in the data dir ([`serve_control`]), not this port: only who can
//! open that file (the node's user, root) can take a node out of service.

pub mod metrics;

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use celeiro_router::{Health, Stats};
use celeiro_storage::Store;
use http_body_util::Full;
use hyper::header::CONTENT_TYPE;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, UnixListener};

/// How often the node checks its own workerd.
const CHECK_EVERY: Duration = Duration::from_secs(1);

/// Why the node asks for no new traffic; read by [`watch_health`].
#[derive(Default)]
pub struct Draining {
    /// The node is stopping: for good, `undrain` can't take it back.
    stopping: AtomicBool,
    /// `celeiro drain`, until `celeiro undrain` or a restart.
    held: AtomicBool,
}

impl Draining {
    pub fn start(&self) {
        self.stopping.store(true, Ordering::Relaxed);
    }
    fn hold(&self, on: bool) {
        self.held.store(on, Ordering::Relaxed);
    }
    fn on(&self) -> bool {
        self.stopping.load(Ordering::Relaxed) || self.held.load(Ordering::Relaxed)
    }
}

async fn check(stats: &Stats, draining: &Draining, ready: bool) -> Health {
    let port = Stats::get(&stats.live_port) as u16;
    if draining.on() {
        Health::Draining
    } else if !ready {
        Health::Starting
    } else if Stats::get(&stats.workers_deployed) == 0 {
        Health::Empty
    } else if port != 0
        && celeiro_runtime::cluster_ready(SocketAddr::from(([127, 0, 0, 1], port))).await
    {
        Health::Ready
    } else {
        Health::Unavailable
    }
}

fn update(stats: &Stats, health: Health) {
    if health != stats.health() {
        tracing::info!(?health, "node health changed");
    }
    stats.set_health(health);
}

/// Keeps `stats.health` current: asks the live workerd whether it holds its
/// cluster lease, every [`CHECK_EVERY`].
pub async fn watch_health(
    stats: Arc<Stats>,
    draining: Arc<Draining>,
    ready: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let mut tick = tokio::time::interval(CHECK_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        // Read it first: a borrow held across the probe would block the runtime.
        let r = *ready.borrow();
        let health = check(&stats, &draining, r).await;
        update(&stats, health);
    }
}

pub async fn serve(addr: SocketAddr, store: Store, stats: Arc<Stats>, node: String) -> Result<()> {
    let listener = TcpListener::bind(addr).await?;
    tracing::info!(%addr, "ops listening (/livez, /readyz, /metrics)");
    let node: Arc<str> = node.into();
    loop {
        let (stream, peer) = listener.accept().await?;
        let (store, stats, node) = (store.clone(), stats.clone(), node.clone());
        tokio::spawn(async move {
            let svc =
                service_fn(move |req| handle(req, store.clone(), stats.clone(), node.clone()));
            let conn = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc);
            if let Err(e) = conn.await {
                tracing::debug!(%peer, error = %e, "ops connection closed with error");
            }
        });
    }
}

async fn handle<B>(
    req: Request<B>,
    store: Store,
    stats: Arc<Stats>,
    node: Arc<str>,
) -> Result<Response<Full<Bytes>>, std::convert::Infallible> {
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return Ok(reply(
            StatusCode::METHOD_NOT_ALLOWED,
            "text/plain",
            "GET only\n".into(),
        ));
    }
    Ok(match req.uri().path() {
        "/livez" => reply(StatusCode::OK, "text/plain", "ok\n".into()),
        "/readyz" => readyz(&stats, &node),
        "/metrics" => match metrics::get(&store).await {
            Ok(text) => reply(
                StatusCode::OK,
                "text/plain; version=0.0.4; charset=utf-8",
                text,
            ),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "metrics failed");
                reply(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "text/plain",
                    format!("# celeiro metrics failed: {e:#}\n"),
                )
            }
        },
        _ => reply(
            StatusCode::NOT_FOUND,
            "text/plain",
            "celeiro ops: /livez, /readyz, /metrics\n".into(),
        ),
    })
}

fn readyz(stats: &Stats, node: &str) -> Response<Full<Bytes>> {
    let health = stats.health();
    let body = serde_json::json!({
        "node": node,
        "version": env!("CARGO_PKG_VERSION"),
        "health": health,
        "generation": Stats::get(&stats.generation),
    });
    let code = if health.serving() {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    reply(code, "application/json", format!("{body}\n"))
}

/// The node's control socket, `<data dir>/ops.sock`, mode 0600:
///
///   POST /drain     ask for no new traffic (`/readyz` answers 503) until
///                   `undrain` or a restart; requests still in flight finish
///   POST /undrain   ask for traffic again, unless the node is stopping
///
/// Both answer what `/readyz` would.
pub async fn serve_control(
    socket: &Path,
    stats: Arc<Stats>,
    draining: Arc<Draining>,
    ready: tokio::sync::watch::Receiver<bool>,
    node: String,
) -> Result<()> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    let node: Arc<str> = node.into();
    loop {
        let (stream, _) = listener.accept().await?;
        let (stats, draining, ready, node) =
            (stats.clone(), draining.clone(), ready.clone(), node.clone());
        tokio::spawn(async move {
            let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                let (stats, draining, ready, node) =
                    (stats.clone(), draining.clone(), ready.clone(), node.clone());
                async move {
                    let hold = match (req.method(), req.uri().path()) {
                        (&Method::POST, "/drain") => true,
                        (&Method::POST, "/undrain") => false,
                        _ => {
                            return Ok::<_, std::convert::Infallible>(reply(
                                StatusCode::NOT_FOUND,
                                "text/plain",
                                "POST /drain or /undrain\n".into(),
                            ));
                        }
                    };
                    draining.hold(hold);
                    tracing::info!(
                        drained = hold,
                        "{}",
                        if hold {
                            "drained by request"
                        } else {
                            "undrained by request"
                        }
                    );
                    let r = *ready.borrow();
                    update(&stats, check(&stats, &draining, r).await);
                    Ok(readyz(&stats, &node))
                }
            });
            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await
            {
                tracing::debug!(error = %e, "control connection error");
            }
        });
    }
}

fn reply(code: StatusCode, kind: &'static str, body: String) -> Response<Full<Bytes>> {
    let mut r = Response::new(Full::new(Bytes::from(body)));
    *r.status_mut() = code;
    r.headers_mut()
        .insert(CONTENT_TYPE, hyper::header::HeaderValue::from_static(kind));
    r
}
