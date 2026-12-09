//! The operations port (`CELEIRO_OPS_LISTEN`, `:8081` by default), for load
//! balancers and Prometheus, not for clients:
//!
//!   GET /healthz   this node: 200 while it should get traffic, else 503,
//!                  with `{"node", "health", "generation"}`
//!   GET /metrics   the whole cluster in Prometheus text, the same on every
//!                  node: scrape one address (see [`metrics`])
//!
//! It answers while workerd is down, which is when it matters most.

pub mod metrics;

use std::net::SocketAddr;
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
use tokio::net::TcpListener;

/// How often the node checks its own workerd.
const CHECK_EVERY: Duration = Duration::from_secs(1);

/// Set once the node starts stopping; read by [`watch_health`].
#[derive(Default)]
pub struct Draining(AtomicBool);

impl Draining {
    pub fn start(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    fn on(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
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
        let port = Stats::get(&stats.live_port) as u16;
        let health = if draining.on() {
            Health::Draining
        } else if !*ready.borrow() {
            Health::Starting
        } else if Stats::get(&stats.workers_deployed) == 0 {
            Health::Empty
        } else if port != 0
            && celeiro_runtime::cluster_ready(SocketAddr::from(([127, 0, 0, 1], port))).await
        {
            Health::Ready
        } else {
            Health::Unavailable
        };
        if health != stats.health() {
            tracing::info!(?health, "node health changed");
        }
        stats.set_health(health);
    }
}

pub async fn serve(addr: SocketAddr, store: Store, stats: Arc<Stats>, node: String) -> Result<()> {
    let listener = TcpListener::bind(addr).await?;
    tracing::info!(%addr, "ops listening (/healthz, /metrics)");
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
        "/healthz" => {
            let health = stats.health();
            let body = serde_json::json!({
                "node": &*node,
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
            "celeiro ops: /healthz, /metrics\n".into(),
        ),
    })
}

fn reply(code: StatusCode, kind: &'static str, body: String) -> Response<Full<Bytes>> {
    let mut r = Response::new(Full::new(Bytes::from(body)));
    *r.status_mut() = code;
    r.headers_mut()
        .insert(CONTENT_TYPE, hyper::header::HeaderValue::from_static(kind));
    r
}
