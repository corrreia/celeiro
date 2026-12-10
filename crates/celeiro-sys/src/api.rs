//! JSON over HTTP on a unix socket. Errors are `{"error": "..."}`.
//!
//!   GET    /whoami
//!   GET    /workers                          live manifests
//!   GET    /workers/<name>                   live manifest
//!   GET    /workers/<name>/versions          stored versions, newest first
//!   GET    /workers/<name>/versions/<v>/code source
//!   PUT    /workers/<name>                   deploy a new version   (admin)
//!   GET    /workers/<name>/secrets           secret names (never values)
//!   PUT    /workers/<name>/secrets/<key>     {"value": "..."}       (admin)
//!   DELETE /workers/<name>/secrets/<key>                            (admin)
//!   POST   /workers/<name>/rollback          {"version": "..."}     (admin)
//!   DELETE /workers/<name>                   undeploy               (admin)
//!   GET    /nodes                            node heartbeats
//!   DELETE /nodes/<node>                     forget a node          (admin)
//!   GET    /inventory                        storage per area, database, namespace,
//!                                            queue, bucket and class (cached 60 s)

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::Path;

use anyhow::Result;
use bytes::Bytes;
use celeiro_storage::wrangler::Wrangler;
use celeiro_storage::{Conflict, DeployMode, Store, WorkerManifest, validate_worker_name};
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
        if e.downcast_ref::<Conflict>().is_some() {
            return Self(StatusCode::CONFLICT, msg);
        }
        // Validation failures come back as anyhow errors from celeiro-storage.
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

/// Percent-decoding for query values (`+` is a space).
fn query_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match b[i] {
            b'%' if hex.and_then(|h| u8::from_str_radix(h, 16).ok()).is_some() => {
                out.push(u8::from_str_radix(hex.unwrap_or_default(), 16).unwrap_or_default());
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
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
    /// Hostnames, besides the custom domains in the config's `routes`.
    #[serde(default)]
    hosts: Vec<String>,
    #[serde(default = "default_module")]
    main_module: String,
    /// The worker's wrangler config, as its wrangler.jsonc has it (as JSON):
    /// compatibility settings, bindings and vars. `name` and `main` in it
    /// are ignored: the URL and `main_module` say those.
    config: Value,
    /// Labels to set; null removes one. Others the worker has are kept.
    #[serde(default)]
    labels: BTreeMap<String, Option<String>>,
    /// Only create: 409 if a worker of this name exists or ever existed.
    #[serde(default)]
    create: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretValue {
    value: String,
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
    let query = req.uri().query().unwrap_or("").to_string();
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

        (&Method::GET, ["workers"]) => {
            // ?label=key=value, repeatable: only workers with all of them.
            let wanted: Vec<(String, String)> = query
                .split('&')
                .filter_map(|p| p.strip_prefix("label="))
                .filter_map(|l| query_decode(l).split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
                .collect();
            let mut workers = store.list_workers().await?;
            workers.retain(|w| wanted.iter().all(|(k, v)| w.labels.get(k) == Some(v)));
            ok(workers)
        }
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
            // A SYS deploy never grants SYS: it keeps whatever the CLI granted.
            let current = store.get_worker(&name).await?;
            if spec.create && current.is_some() {
                return Err(ApiError::new(StatusCode::CONFLICT, format!("worker {name} exists")));
            }
            let sys = current.as_ref().and_then(|m| m.sys);
            let mut labels = current.map(|m| m.labels).unwrap_or_default();
            for (k, v) in spec.labels {
                match v {
                    Some(v) => labels.insert(k, v),
                    None => labels.remove(&k),
                };
            }
            let bad = |e: anyhow::Error| ApiError::new(StatusCode::BAD_REQUEST, format!("{e:#}"));
            let config: Wrangler = serde_json::from_value(spec.config)
                .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid config: {e}")))?;
            let mut hosts: Vec<String> = Vec::new();
            for h in spec
                .hosts
                .iter()
                .map(|h| h.to_ascii_lowercase())
                .chain(config.hosts().map_err(bad)?)
            {
                if !hosts.contains(&h) {
                    hosts.push(h);
                }
            }
            let mut manifest = WorkerManifest {
                name,
                version: uuid::Uuid::now_v7().to_string(),
                hosts,
                main_module: spec.main_module,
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
                labels,
                secrets: None,
            };
            config.apply(&mut manifest).map_err(bad)?;
            if manifest.hosts.is_empty() {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "no hostname: give hosts, or custom domains in the config's routes",
                ));
            }
            let mode = if spec.create { DeployMode::Create } else { DeployMode::Upsert };
            let manifest = store
                .deploy_worker(&manifest, Bytes::from(spec.code), mode)
                .await?;
            tracing::info!(worker = %manifest.name, version = %manifest.version, "deployed via SYS");
            ok(manifest)
        }
        (&Method::GET, ["workers", name, "secrets"]) => {
            let m = store.get_worker(name).await?.ok_or_else(|| not_found("worker"))?;
            ok(m.secrets.map(|r| r.names).unwrap_or_default())
        }
        (&Method::PUT, ["workers", name, "secrets", key]) => {
            let SecretValue { value } = body_json(req).await?;
            if store.get_worker(name).await?.is_none() {
                return Err(not_found("worker"));
            }
            let names = store.set_secret(name, key, Some(&value)).await?;
            tracing::info!(worker = %name, secret = %key, "secret set via SYS");
            ok(names)
        }
        (&Method::DELETE, ["workers", name, "secrets", key]) => {
            if store.get_worker(name).await?.is_none() {
                return Err(not_found("worker"));
            }
            let names = store.set_secret(name, key, None).await?;
            tracing::info!(worker = %name, secret = %key, "secret deleted via SYS");
            ok(names)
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
            // Grants and labels follow the worker, not the version.
            target.sys = current.as_ref().and_then(|m| m.sys);
            target.labels = current.map(|m| m.labels).unwrap_or_default();
            let target = store.activate(&target).await?;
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
        (&Method::GET, ["inventory"]) => ok(crate::inventory::get(store).await?),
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
