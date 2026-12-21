//! HTTP/1 on a unix socket, as SYS, the trace collector and the ops control
//! socket serve it: one task per connection, one handler per request.

use std::convert::Infallible;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::Result;
use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::header::{CONTENT_TYPE, HeaderValue};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::UnixListener;

pub type Reply = Response<Full<Bytes>>;

/// Listens on `socket`, replacing a socket left by an earlier run; `mode`
/// restricts who may connect.
pub fn bind(socket: &Path, mode: Option<u32>) -> Result<UnixListener> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    if let Some(mode) = mode {
        std::fs::set_permissions(socket, std::fs::Permissions::from_mode(mode))?;
    }
    Ok(listener)
}

/// Answers every request on `listener` with `handle` until the process ends.
/// `what` names the server in connection errors.
pub async fn serve<F, Fut>(listener: UnixListener, what: &'static str, handle: F) -> Result<()>
where
    F: Fn(Request<Incoming>) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Reply> + Send + 'static,
{
    loop {
        let (stream, _) = celeiro_router::accept(|| listener.accept()).await?;
        let handle = handle.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req| {
                let reply = handle(req);
                async move { Ok::<_, Infallible>(reply.await) }
            });
            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await
            {
                tracing::debug!(error = %e, "{what} connection error");
            }
        });
    }
}

/// A response with `body` of type `kind`.
pub fn reply(status: StatusCode, kind: &'static str, body: impl Into<Bytes>) -> Reply {
    let mut r = Response::new(Full::new(body.into()));
    *r.status_mut() = status;
    r.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static(kind));
    r
}
