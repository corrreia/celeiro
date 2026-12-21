//! Public HTTP ingress. Every node runs this and accepts any request: the
//! Host header picks a worker, and the request is proxied to the local
//! workerd socket serving it.
//!
//! The client's address reaches the worker as `cf-connecting-ip`, as on
//! Cloudflare. It is the TCP peer's, unless the peer is one of the operator's
//! trusted proxies ([`TrustedProxies`]): then it is the last address in
//! `x-forwarded-for` that no trusted proxy added.

pub mod stats;
pub use stats::{Health, LATENCY_BUCKETS_MS, Refused, Stats, WorkerStats, add_buckets, observe_latency};

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use arc_swap::ArcSwap;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::body::Incoming;
use hyper::header::{HOST, HeaderValue};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::{TcpListener, UnixStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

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

/// The load balancers and proxies in front of the nodes, whose
/// `x-forwarded-for` is believed. Empty by default: then a client can't
/// choose its own `cf-connecting-ip`.
#[derive(Debug, Clone, Default)]
pub struct TrustedProxies(Vec<(IpAddr, u8)>);

impl TrustedProxies {
    /// Parses a comma-separated list of addresses and CIDR ranges, e.g.
    /// `10.0.0.0/8,192.168.1.10,fd00::/8`.
    pub fn parse(s: &str) -> Result<Self> {
        let mut out = Vec::new();
        for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (ip, bits) = match part.split_once('/') {
                Some((ip, bits)) => (ip, Some(bits)),
                None => (part, None),
            };
            let ip: IpAddr = ip
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid trusted proxy {part:?}"))?;
            let max = if ip.is_ipv4() { 32 } else { 128 };
            let bits = match bits {
                Some(b) => b
                    .parse::<u8>()
                    .ok()
                    .filter(|b| *b <= max)
                    .ok_or_else(|| anyhow::anyhow!("invalid prefix length in {part:?}"))?,
                None => max,
            };
            out.push((ip, bits));
        }
        Ok(Self(out))
    }

    fn contains(&self, ip: IpAddr) -> bool {
        let ip = canonical(ip);
        self.0.iter().any(|(net, bits)| match (canonical(*net), ip) {
            (IpAddr::V4(n), IpAddr::V4(a)) => prefix(&n.octets(), &a.octets(), *bits),
            (IpAddr::V6(n), IpAddr::V6(a)) => prefix(&n.octets(), &a.octets(), *bits),
            _ => false,
        })
    }

    /// The client's address for a request from `peer` with these
    /// `x-forwarded-for` values.
    fn client(&self, peer: IpAddr, forwarded: &[&str]) -> IpAddr {
        if !self.contains(peer) {
            return peer;
        }
        let hops = forwarded
            .iter()
            .flat_map(|v| v.split(','))
            .map(str::trim)
            .collect::<Vec<_>>();
        let mut client = peer;
        for hop in hops.iter().rev() {
            match hop.parse::<IpAddr>() {
                Ok(ip) => {
                    client = ip;
                    if !self.contains(ip) {
                        break;
                    }
                }
                // Garbage a client wrote: stop at the last good address.
                Err(_) => break,
            }
        }
        client
    }
}

/// An IPv4-mapped IPv6 address as IPv4, as dual-stack sockets report them.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

fn prefix(net: &[u8], addr: &[u8], bits: u8) -> bool {
    let (whole, rest) = ((bits / 8) as usize, bits % 8);
    if net[..whole] != addr[..whole] {
        return false;
    }
    rest == 0 || {
        let mask = 0xffu8 << (8 - rest);
        net[whole] & mask == addr[whole] & mask
    }
}

/// How long a client has to send a request's headers. A kept-alive
/// connection waiting for its next request gets as long, then is closed.
const HEADER_TIMEOUT: Duration = Duration::from_secs(30);

/// How long an accept loop waits when the node is out of file descriptors
/// or memory.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// The next connection from `accept`. A connection that broke before it was
/// accepted is skipped. Running out of file descriptors or memory waits
/// 100 ms and tries again, so a node short of them slows down instead of
/// stopping. Any other error is returned.
pub async fn accept<T, F>(mut accept: impl FnMut() -> F) -> std::io::Result<T>
where
    F: Future<Output = std::io::Result<T>>,
{
    loop {
        let e = match accept().await {
            Ok(conn) => return Ok(conn),
            Err(e) => e,
        };
        match e.raw_os_error() {
            Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM) => {
                tracing::warn!(error = %e, "accept failed; trying again in 100 ms");
                tokio::time::sleep(ACCEPT_RETRY).await;
            }
            // accept(2) reports these for the connection it dequeued.
            Some(
                libc::ECONNABORTED
                | libc::EPROTO
                | libc::EPERM
                | libc::EINTR
                | libc::ENETDOWN
                | libc::ENETUNREACH
                | libc::EHOSTDOWN
                | libc::EHOSTUNREACH
                | libc::ENOPROTOOPT,
            ) => tracing::debug!(error = %e, "connection broke before accept"),
            _ => return Err(e),
        }
    }
}

/// Serves clients on `addr` once workerd serves. Past `max_connections`
/// open connections, WebSockets included, a new one is answered 503 and
/// closed.
pub async fn serve(
    addr: SocketAddr,
    routes: SharedRoutes,
    node: String,
    stats: Arc<Stats>,
    trusted: Arc<TrustedProxies>,
    mut ready: tokio::sync::watch::Receiver<bool>,
    max_connections: usize,
) -> Result<()> {
    let node = HeaderValue::from_str(&node).unwrap_or(HeaderValue::from_static("unknown"));
    // Listen only once workerd serves: a refused connection sends clients to
    // another node (browsers try the next address), a 404 would not.
    tracing::info!("router waiting for the first generation");
    let _ = ready.wait_for(|r| *r).await;
    let listener = TcpListener::bind(addr).await?;
    tracing::info!(%addr, max_connections, "router listening");
    serve_on(listener, routes, node, stats, trusted, max_connections, HEADER_TIMEOUT).await
}

async fn serve_on(
    listener: TcpListener,
    routes: SharedRoutes,
    node: HeaderValue,
    stats: Arc<Stats>,
    trusted: Arc<TrustedProxies>,
    max_connections: usize,
    header_timeout: Duration,
) -> Result<()> {
    let open = Arc::new(Semaphore::new(max_connections));
    loop {
        let (stream, peer) = accept(|| listener.accept()).await?;
        let slot = open.clone().try_acquire_owned().ok().map(Arc::new);
        let routes = routes.clone();
        let node = node.clone();
        let stats = stats.clone();
        let trusted = trusted.clone();
        tokio::spawn(async move {
            let mut http = hyper::server::conn::http1::Builder::new();
            http.timer(TokioTimer::new()).header_read_timeout(header_timeout);
            let io = TokioIo::new(stream);
            let conn = match slot {
                Some(slot) => {
                    let svc = service_fn(move |req| {
                        handle(req, routes.clone(), peer, node.clone(), stats.clone(), trusted.clone(), slot.clone())
                    });
                    http.serve_connection(io, svc).with_upgrades().await
                }
                None => {
                    let svc = service_fn(|_| async {
                        Ok::<_, hyper::Error>(text(StatusCode::SERVICE_UNAVAILABLE, "celeiro: too many connections\n".into()))
                    });
                    http.keep_alive(false).serve_connection(io, svc).await
                }
            };
            if let Err(e) = conn {
                tracing::debug!(%peer, error = %e, "connection closed with error");
            }
        });
    }
}

/// `slot` is the connection's place under the cap: a WebSocket keeps it.
async fn handle(
    mut req: Request<Incoming>,
    routes: SharedRoutes,
    peer: SocketAddr,
    node: HeaderValue,
    stats: Arc<Stats>,
    trusted: Arc<TrustedProxies>,
    slot: Arc<OwnedSemaphorePermit>,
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

    let forwarded: Vec<&str> = req
        .headers()
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    let client = trusted.client(peer.ip(), &forwarded);
    if let Ok(ip) = HeaderValue::from_str(&canonical(client).to_string()) {
        req.headers_mut().insert("cf-connecting-ip", ip);
    }
    req.headers_mut().insert(NODE_HEADER, node);

    match forward(req, &socket, slot).await {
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

/// Sends `req` to the worker. An upgrade the worker accepts (a WebSocket)
/// joins the client's connection to workerd's until either side closes, and
/// keeps `slot` until then.
async fn forward(mut req: Request<Incoming>, socket: &PathBuf, slot: Arc<OwnedSemaphorePermit>) -> Result<Response<Body>> {
    let stream = UnixStream::connect(socket).await?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(async move {
        if let Err(e) = conn.with_upgrades().await {
            tracing::debug!(error = %e, "upstream connection error");
        }
    });
    let upgrade = req.headers().contains_key(hyper::header::UPGRADE).then(|| hyper::upgrade::on(&mut req));
    let mut resp = sender.send_request(req).await?;
    if let Some(client) = upgrade
        && resp.status() == StatusCode::SWITCHING_PROTOCOLS
    {
        let upstream = hyper::upgrade::on(&mut resp);
        tokio::spawn(async move {
            let joined = async {
                let (client, upstream) = tokio::try_join!(client, upstream)?;
                let (mut c, mut u) = (TokioIo::new(client), TokioIo::new(upstream));
                tokio::io::copy_bidirectional(&mut c, &mut u).await?;
                anyhow::Ok(())
            };
            if let Err(e) = joined.await {
                tracing::debug!(error = %e, "upgraded connection closed with error");
            }
            drop(slot);
        });
    }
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
    use std::io::Error;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    #[test]
    fn host_normalization() {
        assert_eq!(normalize_host("Hello.Localhost:8080"), "hello.localhost");
        assert_eq!(normalize_host("example.com"), "example.com");
        assert_eq!(normalize_host("[::1]:80"), "[::1]");
    }

    #[test]
    fn client_address_behind_trusted_proxies() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let none = TrustedProxies::default();
        assert_eq!(none.client(ip("10.0.0.5"), &["6.6.6.6"]), ip("10.0.0.5"), "untrusted peer");
        let t = TrustedProxies::parse("10.0.0.0/8, 192.168.1.10").unwrap();
        assert_eq!(t.client(ip("10.1.2.3"), &["1.2.3.4"]), ip("1.2.3.4"));
        // A client's own header comes first; the proxy appends the real peer.
        assert_eq!(t.client(ip("10.1.2.3"), &["6.6.6.6, 1.2.3.4"]), ip("1.2.3.4"));
        assert_eq!(t.client(ip("10.1.2.3"), &["1.2.3.4", "192.168.1.10"]), ip("1.2.3.4"));
        assert_eq!(t.client(ip("10.1.2.3"), &[]), ip("10.1.2.3"));
        assert_eq!(t.client(ip("10.1.2.3"), &["nonsense"]), ip("10.1.2.3"));
        assert_eq!(t.client(ip("::ffff:10.1.2.3"), &["1.2.3.4"]), ip("1.2.3.4"));
        assert_eq!(t.client(ip("11.0.0.1"), &["1.2.3.4"]), ip("11.0.0.1"));
        assert!(TrustedProxies::parse("10.0.0.0/33").is_err());
        assert!(TrustedProxies::parse("fd00::/8").unwrap().contains(ip("fd12::1")));
    }

    #[test]
    fn lookup_ignores_case_and_port() {
        let mut t = RouteTable::default();
        t.insert("Hello.localhost", "hello", "/s/0.sock".into());
        assert!(t.lookup("hello.LOCALHOST:8080").is_some());
        assert!(t.lookup("other.localhost").is_none());
    }

    /// A router with no workers, on a free port.
    async fn router(max_connections: usize, header_timeout: Duration) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let node = HeaderValue::from_static("test");
        tokio::spawn(serve_on(listener, Arc::default(), node, Arc::default(), Arc::default(), max_connections, header_timeout));
        addr
    }

    /// The response's status line, or what a closed connection gives.
    async fn get(c: &mut TcpStream) -> String {
        let _ = c.write_all(b"GET / HTTP/1.1\r\nhost: nowhere\r\nconnection: close\r\n\r\n").await;
        let mut out = Vec::new();
        let _ = c.read_to_end(&mut out).await;
        String::from_utf8_lossy(&out).lines().next().unwrap_or("").to_string()
    }

    #[tokio::test]
    async fn closes_a_connection_that_sends_no_headers() {
        let timeout = Duration::from_millis(300);
        let addr = router(10, timeout).await;
        let started = Instant::now();
        let mut c = TcpStream::connect(addr).await.unwrap();
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), c.read_to_end(&mut out))
            .await
            .expect("the router still holds the connection after 5 s")
            .unwrap();
        assert!(started.elapsed() >= timeout, "closed after {:?}", started.elapsed());
    }

    #[tokio::test]
    async fn closes_an_idle_kept_alive_connection() {
        let addr = router(10, Duration::from_millis(300)).await;
        let mut c = TcpStream::connect(addr).await.unwrap();
        c.write_all(b"GET / HTTP/1.1\r\nhost: nowhere\r\n\r\n").await.unwrap();
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), c.read_to_end(&mut out))
            .await
            .expect("the router still holds the connection after 5 s")
            .unwrap();
        assert!(out.starts_with(b"HTTP/1.1 404 Not Found"));
    }

    #[tokio::test]
    async fn answers_503_past_the_connection_cap() {
        let addr = router(1, Duration::from_secs(5)).await;
        let mut first = TcpStream::connect(addr).await.unwrap();
        let mut second = TcpStream::connect(addr).await.unwrap();
        assert_eq!(get(&mut second).await, "HTTP/1.1 503 Service Unavailable");
        assert_eq!(get(&mut first).await, "HTTP/1.1 404 Not Found");
        // The first one's place frees once it has closed.
        let freed = async {
            loop {
                let status = get(&mut TcpStream::connect(addr).await.unwrap()).await;
                if status != "HTTP/1.1 503 Service Unavailable" {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let status = tokio::time::timeout(Duration::from_secs(2), freed).await.expect("still 503");
        assert_eq!(status, "HTTP/1.1 404 Not Found");
    }

    #[tokio::test]
    async fn accept_waits_out_a_lack_of_descriptors() {
        let mut next = vec![
            Ok(7),
            Err(Error::from_raw_os_error(libc::EMFILE)),
            Err(Error::from_raw_os_error(libc::ECONNABORTED)),
        ];
        let started = Instant::now();
        assert_eq!(accept(|| std::future::ready(next.pop().unwrap())).await.unwrap(), 7);
        assert!(started.elapsed() >= ACCEPT_RETRY);
        let broken = accept(|| std::future::ready(Err::<(), _>(Error::from_raw_os_error(libc::EBADF))));
        assert_eq!(broken.await.unwrap_err().raw_os_error(), Some(libc::EBADF));
    }
}
