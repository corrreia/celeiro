//! JSON over HTTP on a unix socket. Errors are `{"error": "..."}`.
//!
//!   GET    /whoami
//!   GET    /workers                          live manifests
//!   GET    /workers/<name>                   live manifest
//!   GET    /workers/<name>/versions          stored versions, newest first
//!   GET    /workers/<name>/versions/<v>/code source
//!   PUT    /workers/<name>                   deploy a new version   (admin)
//!   POST   /workers/<name>/rollback          {"version": "..."}     (admin)
//!   DELETE /workers/<name>                   undeploy               (admin)
//!   GET    /nodes                            node heartbeats
//!   DELETE /nodes/<node>                     forget a node          (admin)

use std::convert::Infallible;
use std::path::Path;

use anyhow::Result;
use bytes::Bytes;
use cellar_storage::{
    D1Binding, DurableObjectBinding, KvNamespaceBinding, QueueBinding, QueueConsumer, R2BucketBinding, Store, WorkerManifest, validate_worker_name,
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::{CONTENT_TYPE, HeaderValue};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::UnixListener;

use crate::heartbeat::{NodeReport, node_key, now_ms};

/// Deploy bodies carry the code; same cap as a Cloudflare worker upload.
const MAX_BODY: usize = 10 * 1024 * 1024;
/// Default compatibility date for deploys that don't name one.
const DEFAULT_COMPATIBILITY_DATE: &str = "2026-12-01";

pub async fn serve(socket: &Path, store: Store, admin: bool) -> Result<()> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    tracing::info!(socket = %socket.display(), admin, "sys service listening");
    loop {
        let (stream, _) = listener.accept().await?;
        let store = store.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req| {
                let store = store.clone();
                async move {
                    Ok::<_, Infallible>(match handle(req, &store, admin).await {
                        Ok(r) => r,
                        Err(e) => e.into_response(),
                    })
                }
            });
            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await
            {
                tracing::debug!(error = %e, "sys connection error");
            }
        });
    }
}

struct ApiError(StatusCode, String);

impl ApiError {
    fn new(status: StatusCode, msg: impl Into<String>) -> Self {
        Self(status, msg.into())
    }
    fn into_response(self) -> Response<Full<Bytes>> {
        respond(self.0, &json!({ "error": self.1 }))
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        let msg = format!("{e:#}");
        // Validation failures come back as anyhow errors from cellar-storage.
        let status = if msg.starts_with("invalid ")
            || msg.contains("defined twice")
            || msg.contains("reserved")
        {
            StatusCode::BAD_REQUEST
        } else {
            tracing::warn!(error = %msg, "sys request failed");
            StatusCode::INTERNAL_SERVER_ERROR
        };
        Self(status, msg)
    }
}

type ApiResult = Result<Response<Full<Bytes>>, ApiError>;

fn respond(status: StatusCode, v: &Value) -> Response<Full<Bytes>> {
    let mut r = Response::new(Full::new(Bytes::from(
        serde_json::to_vec(v).unwrap_or_default(),
    )));
    *r.status_mut() = status;
    r.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    r
}

fn ok(v: impl serde::Serialize) -> ApiResult {
    Ok(respond(
        StatusCode::OK,
        &serde_json::to_value(v).map_err(anyhow::Error::from)?,
    ))
}

fn not_found(what: &str) -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, format!("{what} not found"))
}

fn decode(seg: &str) -> String {
    // Names are [a-z0-9-] and versions are UUIDs: nothing to percent-decode
    // in valid input, so anything encoded is rejected by validation later.
    seg.to_string()
}

async fn body_json<T: for<'de> Deserialize<'de>>(req: Request<Incoming>) -> Result<T, ApiError> {
    let bytes = Limited::new(req.into_body(), MAX_BODY)
        .collect()
        .await
        .map_err(|e| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, format!("reading body: {e}")))?
        .to_bytes();
    serde_json::from_slice(&bytes)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid JSON body: {e}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeploySpec {
    code: String,
    hosts: Vec<String>,
    #[serde(default = "default_module")]
    main_module: String,
    #[serde(default)]
    compatibility_date: Option<String>,
    #[serde(default)]
    compatibility_flags: Vec<String>,
    #[serde(default)]
    r2_buckets: Vec<R2BucketBinding>,
    #[serde(default)]
    kv_namespaces: Vec<KvNamespaceBinding>,
    #[serde(default)]
    durable_objects: Vec<DurableObjectBinding>,
    #[serde(default)]
    d1_databases: Vec<D1Binding>,
    #[serde(default)]
    queues: Vec<QueueBinding>,
    #[serde(default)]
    queue_consumers: Vec<QueueConsumer>,
    #[serde(default)]
    crons: Vec<String>,
}

fn default_module() -> String {
    "worker.js".into()
}

#[derive(Deserialize)]
struct Rollback {
    version: String,
}

async fn handle(req: Request<Incoming>, store: &Store, admin: bool) -> ApiResult {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let segs: Vec<String> = path.trim_matches('/').split('/').map(decode).collect();
    let segs: Vec<&str> = segs.iter().map(String::as_str).collect();
    let write = !matches!(method, Method::GET | Method::HEAD);
    if write && !admin {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "this SYS binding is read-only",
        ));
    }

    match (&method, segs.as_slice()) {
        (&Method::GET, ["whoami"]) => ok(json!({ "access": if admin { "admin" } else { "read" } })),

        (&Method::GET, ["workers"]) => ok(store.list_workers().await?),
        (&Method::GET, ["workers", name]) => {
            validate_worker_name(name)?;
            ok(store
                .get_worker(name)
                .await?
                .ok_or_else(|| not_found("worker"))?)
        }
        (&Method::GET, ["workers", name, "versions"]) => {
            let live = store.get_worker(name).await?.map(|m| m.version);
            let versions = store.list_versions(name).await?;
            ok(versions
                .into_iter()
                .map(|v| {
                    let is_live = live.as_deref() == Some(v.id.as_str());
                    json!({ "id": v.id, "created_ms": v.created_ms, "main_module": v.main_module, "live": is_live })
                })
                .collect::<Vec<_>>())
        }
        (&Method::GET, ["workers", name, "versions", version, "code"]) => {
            let code = store
                .version_code(name, version)
                .await?
                .ok_or_else(|| not_found("version"))?;
            let mut r = Response::new(Full::new(code));
            r.headers_mut().insert(
                CONTENT_TYPE,
                HeaderValue::from_static("text/javascript; charset=utf-8"),
            );
            Ok(r)
        }
        (&Method::PUT, ["workers", name]) => {
            validate_worker_name(name)?;
            let name = name.to_string();
            let spec: DeploySpec = body_json(req).await?;
            if spec.hosts.is_empty() {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "hosts must not be empty",
                ));
            }
            // A SYS deploy never grants SYS: it keeps whatever the CLI granted.
            let sys = store.get_worker(&name).await?.and_then(|m| m.sys);
            let manifest = WorkerManifest {
                name,
                version: uuid::Uuid::now_v7().to_string(),
                hosts: spec.hosts,
                main_module: spec.main_module,
                compatibility_date: spec
                    .compatibility_date
                    .unwrap_or_else(|| DEFAULT_COMPATIBILITY_DATE.into()),
                compatibility_flags: spec.compatibility_flags,
                r2_buckets: spec.r2_buckets,
                kv_namespaces: spec.kv_namespaces,
                durable_objects: spec.durable_objects,
                d1_databases: spec.d1_databases,
                queues: spec.queues,
                queue_consumers: spec.queue_consumers,
                crons: spec.crons,
                sys,
            };
            store
                .deploy_worker(&manifest, Bytes::from(spec.code))
                .await?;
            tracing::info!(worker = %manifest.name, version = %manifest.version, "deployed via SYS");
            ok(manifest)
        }
        (&Method::POST, ["workers", name, "rollback"]) => {
            validate_worker_name(name)?;
            let name = name.to_string();
            let Rollback { version } = body_json(req).await?;
            let current = store.get_worker(&name).await?;
            let mut target = store
                .version_manifest(&name, &version)
                .await?
                .ok_or_else(|| not_found("version"))?;
            // Grants follow the worker, not the version.
            target.sys = current.and_then(|m| m.sys);
            store.activate(&target).await?;
            tracing::info!(worker = %name, %version, "rolled back via SYS");
            ok(target)
        }
        (&Method::DELETE, ["workers", name]) => {
            validate_worker_name(name)?;
            if store.get_worker(name).await?.is_none() {
                return Err(not_found("worker"));
            }
            store.delete_worker(name).await?;
            tracing::info!(worker = %name, "deleted via SYS");
            ok(json!({ "deleted": name }))
        }

        (&Method::GET, ["nodes"]) => {
            let now = now_ms();
            let mut out = Vec::new();
            for key in store.list("nodes/").await? {
                let Some(raw) = store.get(&key).await? else {
                    continue;
                };
                let Ok(report) = serde_json::from_slice::<NodeReport>(&raw) else {
                    continue;
                };
                let age_ms = now.saturating_sub(report.updated_ms);
                // Three missed heartbeats.
                let stale = age_ms > report.interval_s.max(1) * 3000;
                let mut v = serde_json::to_value(&report).map_err(anyhow::Error::from)?;
                v["age_ms"] = json!(age_ms);
                v["stale"] = json!(stale);
                out.push(v);
            }
            ok(out)
        }
        (&Method::DELETE, ["nodes", node]) => {
            if node.is_empty()
                || !node
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            {
                return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid node name"));
            }
            store.delete(&node_key(node)).await?;
            ok(json!({ "forgotten": node }))
        }

        _ => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            format!("no SYS route {method} {path}"),
        )),
    }
}
