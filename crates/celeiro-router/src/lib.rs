//! Public HTTP ingress. Every node runs this and accepts any request: the
//! Host header picks a worker, and the request is proxied to the local
//! workerd socket serving it.

pub mod stats;
pub use stats::{Health, LATENCY_BUCKETS_MS, Stats, WorkerStats};

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use arc_swap::ArcSwap;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::body::Incoming;
use hyper::header::{HOST, HeaderValue};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, UnixStream};

type Body = BoxBody<Bytes, hyper::Error>;

/// Where a host's requests go.
#[derive(Debug, Clone)]
pub struct Route {
    pub worker: Arc<str>,
    pub socket: PathBuf,
}

/// Host → workerd unix socket serving that host.
#[derive(Debug, Default, Clone)]
pub struct RouteTable {
    hosts: HashMap<String, Route>,
}

impl RouteTable {
    pub fn insert(&mut self, host: &str, worker: &str, socket: PathBuf) {
        self.hosts.insert(
            host.to_ascii_lowercase(),
            Route {
                worker: worker.into(),
                socket,
            },
        );
    }

    pub fn lookup(&self, host: &str) -> Option<&Route> {
        self.hosts.get(&normalize_host(host))
    }

    pub fn len(&self) -> usize {
        self.hosts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }
}

/// Swapped atomically by the runtime whenever workerd is reloaded.
pub type SharedRoutes = Arc<ArcSwap<RouteTable>>;

/// Lowercase and strip any port (`Example.com:8080` → `example.com`).
fn normalize_host(host: &str) -> String {
    let host = host.trim();
    let without_port = if host.starts_with('[') {
        host.split_once(']')
            .map(|(h, _)| &host[..h.len() + 1])
            .unwrap_or(host)
    } else {
        host.rsplit_once(':')
            .filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit()))
            .map(|(h, _)| h)
            .unwrap_or(host)
    };
    without_port.to_ascii_lowercase()
}

/// Header telling the worker which node served the request.
pub const NODE_HEADER: &str = "cf-celeiro-node";

pub async fn serve(
    addr: SocketAddr,
    routes: SharedRoutes,
    node: String,
    stats: Arc<Stats>,
    mut ready: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let node = HeaderValue::from_str(&node).unwrap_or(HeaderValue::from_static("unknown"));
    // Listen only once workerd serves: a refused connection sends clients to
    // another node (browsers try the next address), a 404 would not.
    tracing::info!("router waiting for the first generation");
    let _ = ready.wait_for(|r| *r).await;
    let listener = TcpListener::bind(addr).await?;
    tracing::info!(%addr, "router listening");
    loop {
        let (stream, peer) = listener.accept().await?;
        let routes = routes.clone();
        let node = node.clone();
        let stats = stats.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req| {
                handle(req, routes.clone(), peer, node.clone(), stats.clone())
            });
            let conn = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc);
            if let Err(e) = conn.await {
                tracing::debug!(%peer, error = %e, "connection closed with error");
            }
        });
    }
}

async fn handle(
    mut req: Request<Incoming>,
    routes: SharedRoutes,
    peer: SocketAddr,
    node: HeaderValue,
    stats: Arc<Stats>,
) -> Result<Response<Body>, hyper::Error> {
    let started = Instant::now();
    let host = req
        .headers()
        .get(HOST)
        .and_then(|h| h.to_str().ok())
        .or_else(|| req.uri().host())
        .unwrap_or("")
        .to_string();

    let Some(Route { worker, socket }) = routes.load().lookup(&host).cloned() else {
        stats
            .unrouted
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Ok(text(
            StatusCode::NOT_FOUND,
            format!("celeiro: no worker for host {host:?}\n"),
        ));
    };

    if let Ok(ip) = HeaderValue::from_str(&peer.ip().to_string()) {
        req.headers_mut().insert("cf-connecting-ip", ip);
    }
    req.headers_mut().insert(NODE_HEADER, node);

    match forward(req, &socket).await {
        Ok(resp) => {
            stats.record(&worker, resp.status().as_u16(), started.elapsed(), false);
            Ok(resp)
        }
        Err(e) => {
            tracing::warn!(%host, socket = %socket.display(), error = %e, "upstream error");
            stats.record(&worker, 502, started.elapsed(), true);
            Ok(text(
                StatusCode::BAD_GATEWAY,
                "celeiro: worker unavailable\n".into(),
            ))
        }
    }
}

async fn forward(req: Request<Incoming>, socket: &PathBuf) -> Result<Response<Body>> {
    let stream = UnixStream::connect(socket).await?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            tracing::debug!(error = %e, "upstream connection error");
        }
    });
    let resp = sender.send_request(req).await?;
    Ok(resp.map(|b| b.boxed()))
}

fn text(status: StatusCode, msg: String) -> Response<Body> {
    let body = Full::new(Bytes::from(msg))
        .map_err(|never| match never {})
        .boxed();
    let mut r = Response::new(body);
    *r.status_mut() = status;
    r.headers_mut().insert(
        "content-type",
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_normalization() {
        assert_eq!(normalize_host("Hello.Localhost:8080"), "hello.localhost");
        assert_eq!(normalize_host("example.com"), "example.com");
        assert_eq!(normalize_host("[::1]:80"), "[::1]");
    }

    #[test]
    fn lookup_ignores_case_and_port() {
        let mut t = RouteTable::default();
        t.insert("Hello.localhost", "hello", "/s/0.sock".into());
        assert!(t.lookup("hello.LOCALHOST:8080").is_some());
        assert!(t.lookup("other.localhost").is_none());
    }
}
