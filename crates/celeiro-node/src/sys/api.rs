//! JSON over HTTP on a unix socket. Errors are `{"error": "..."}`.
//!
//!   GET    /whoami
//!   GET    /workers                          live manifests
//!   GET    /workers/<name>                   live manifest
//!   GET    /workers/<name>/versions          stored versions, newest first
//!   GET    /workers/<name>/versions/<v>/code source
//!   PUT    /workers/<name>                   deploy a new version   (admin):
//!                                            JSON, one module; or multipart/form-data,
//!                                            a project's modules and assets
//!   GET    /workers/<name>/secrets           secret names (never values)
//!   PUT    /workers/<name>/secrets/<key>     {"value": "..."}       (admin)
//!   DELETE /workers/<name>/secrets/<key>                            (admin)
//!   PUT    /workers/<name>/vars/<key>        {"value": ...}: a new version (admin)
//!   DELETE /workers/<name>/vars/<key>        a new version without it (admin)
//!   POST   /workers/<name>/rollback          {"version": "..."}     (admin)
//!   DELETE /workers/<name>                   undeploy               (admin)
//!   GET    /settings                         the cluster's settings (header names only)
//!   PUT    /settings                         {"otlp": {...}, "otlp_headers": {...}} (admin)
//!   GET    /updates                          {settings, workerd, celeiro}: the versions the cluster runs
//!   GET    /nodes                            node heartbeats
//!   DELETE /nodes/<node>                     forget a node          (admin)
//!   GET    /inventory                        storage per area, database, namespace,
//!                                            queue, bucket and class (cached 60 s)

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use bytes::Bytes;
use celeiro_storage::wrangler::Wrangler;
use celeiro_storage::{
    Assets, ClusterSettings, Conflict, DeployMode, HyperdriveOrigin, MAX_ASSET_BYTES, MAX_ASSET_FILES, MAX_MODULES, Module, ModuleKind, Store, Upload, WorkerManifest, validate_file_path,
    validate_worker_name,
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::{CONTENT_TYPE, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::sys::heartbeat::{NodeReport, node_key, now_ms};
use crate::unix_http;

/// Deploy bodies carry the code; same cap as a Cloudflare worker upload.
const MAX_BODY: usize = 10 * 1024 * 1024;
/// A multipart deploy carries the project's assets too. The node holds it
/// in memory until it is in the bucket.
const MAX_UPLOAD: usize = 256 * 1024 * 1024;

pub async fn serve(socket: &Path, store: Store, admin: bool) -> Result<()> {
    let listener = unix_http::bind(socket, None)?;
    tracing::info!(socket = %socket.display(), admin, "sys service listening");
    unix_http::serve(listener, "sys", move |req| {
        let store = store.clone();
        async move { handle(req, &store, admin).await.unwrap_or_else(ApiError::into_response) }
    })
    .await
}

#[derive(Debug)]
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
    unix_http::reply(status, "application/json", serde_json::to_vec(v).unwrap_or_default())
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

/// A var's value: a string is a text var, anything else a JSON one.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VarValue {
    value: Value,
}

/// A Hyperdrive config to create or change.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HyperdriveSpec {
    connection_string: Option<String>,
    origin: Option<HyperdriveOrigin>,
    password: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MtlsSpec {
    certificate: String,
    private_key: String,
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
        (&Method::PUT, ["workers", name]) => match multipart_boundary(&req) {
            Some(boundary) => upload(store, name, req, boundary).await,
            None => deploy(store, name, req).await,
        },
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
        (&Method::PUT, ["workers", name, "vars", key]) => {
            let VarValue { value } = body_json(req).await?;
            let m = store.set_var(name, key, Some(value)).await?.ok_or_else(|| not_found("worker"))?;
            tracing::info!(worker = %name, var = %key, version = %m.version, "var set via SYS");
            ok(m)
        }
        (&Method::DELETE, ["workers", name, "vars", key]) => {
            let m = store.set_var(name, key, None).await?.ok_or_else(|| not_found("worker"))?;
            tracing::info!(worker = %name, var = %key, version = %m.version, "var deleted via SYS");
            ok(m)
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

        (&Method::GET, ["settings"]) => ok(store.cluster_settings().await?),
        (&Method::GET, ["updates"]) => ok(json!({
            "settings": store.cluster_settings().await?.updates.unwrap_or_default(),
            "workerd": store.update_target(celeiro_storage::WORKERD_TARGET_KEY).await?,
            "celeiro": store.update_target(celeiro_storage::CELEIRO_TARGET_KEY).await?,
            "system": {
                "dashboard": store.update_target(&celeiro_storage::system_key("dashboard")).await?,
                "browser": store.update_target(&celeiro_storage::system_key("browser")).await?,
            },
        })),
        (&Method::PUT, ["settings"]) => {
            // The settings, and `otlp_headers` beside them: header values go
            // in, sealed, and never come out.
            let mut v: Value = body_json(req).await?;
            let headers = match v.as_object_mut().and_then(|o| o.remove("otlp_headers")) {
                None | Some(Value::Null) => None,
                Some(h) => Some(serde_json::from_value::<BTreeMap<String, String>>(h).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid otlp_headers: {e}")))?),
            };
            let settings: ClusterSettings = serde_json::from_value(v).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid settings: {e}")))?;
            let saved = store.put_cluster_settings(settings, headers).await?;
            tracing::info!("cluster settings changed via SYS");
            ok(saved)
        }
        (&Method::GET, ["hyperdrive"]) => ok(store.list_hyperdrive().await?),
        (&Method::GET, ["hyperdrive", id]) => ok(store.get_hyperdrive(id).await?.ok_or_else(|| not_found("Hyperdrive config"))?),
        (&Method::PUT, ["hyperdrive", id]) => {
            let spec: HyperdriveSpec = body_json(req).await?;
            let (origin, password) = match (spec.connection_string, spec.origin) {
                (Some(c), None) => {
                    let (o, p) = HyperdriveOrigin::parse(&c)?;
                    (o, Some(p))
                }
                (None, Some(o)) => (o, spec.password),
                _ => return Err(ApiError::new(StatusCode::BAD_REQUEST, "give connection_string, or origin (and password)")),
            };
            let c = store.put_hyperdrive(id, origin, password.as_deref()).await?;
            tracing::info!(hyperdrive = %id, "Hyperdrive config set via SYS");
            ok(c)
        }
        (&Method::DELETE, ["hyperdrive", id]) => {
            if !store.delete_hyperdrive(id).await? {
                return Err(not_found("Hyperdrive config"));
            }
            tracing::info!(hyperdrive = %id, "Hyperdrive config deleted via SYS");
            ok(json!({ "deleted": id }))
        }
        (&Method::GET, ["mtls"]) => ok(store.list_mtls().await?),
        (&Method::PUT, ["mtls", id]) => {
            let MtlsSpec { certificate, private_key } = body_json(req).await?;
            let c = store.put_mtls(id, &certificate, &private_key).await?;
            tracing::info!(certificate = %id, "mTLS certificate uploaded via SYS");
            ok(c)
        }
        (&Method::DELETE, ["mtls", id]) => {
            if !store.delete_mtls(id).await? {
                return Err(not_found("mTLS certificate"));
            }
            tracing::info!(certificate = %id, "mTLS certificate deleted via SYS");
            ok(json!({ "deleted": id }))
        }
        (&Method::GET, ["nodes"]) => nodes(store).await,
        (&Method::GET, ["inventory"]) => ok(crate::sys::inventory::get(store).await?),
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

/// What both kinds of deploy say about the worker besides its files.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadSpec {
    /// The part holding the main module; none for a worker of assets alone.
    #[serde(default)]
    main_module: String,
    config: Value,
    /// Over the config's, as Cloudflare's upload metadata has them.
    compatibility_date: Option<String>,
    compatibility_flags: Option<Vec<String>>,
    #[serde(default)]
    hosts: Vec<String>,
    #[serde(default)]
    labels: BTreeMap<String, Option<String>>,
    #[serde(default)]
    create: bool,
}

fn bad(e: anyhow::Error) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, format!("{e:#}"))
}

/// The manifest of a deploy through SYS, from its config, and whether it
/// only creates. A SYS deploy never grants SYS: it keeps whatever the CLI
/// granted. `files` says the request carries the project's files, so the
/// config may name `assets`.
async fn manifest_of(store: &Store, name: &str, spec: UploadSpec, files: bool) -> Result<(WorkerManifest, Wrangler, DeployMode), ApiError> {
    validate_worker_name(name)?;
    let current = store.get_worker(name).await?;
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
    let mut config = spec.config;
    if let (Some(d), Some(c)) = (spec.compatibility_date, config.as_object_mut()) {
        c.insert("compatibility_date".into(), d.into());
    }
    if let (Some(f), Some(c)) = (spec.compatibility_flags, config.as_object_mut()) {
        c.insert("compatibility_flags".into(), f.into());
    }
    let config: Wrangler =
        serde_json::from_value(config).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid config: {e}")))?;
    let hosts = Wrangler::deploy_hosts(&spec.hosts, Some(&config)).map_err(bad)?;
    let mut manifest = WorkerManifest {
        name: name.to_string(),
        version: uuid::Uuid::now_v7().to_string(),
        hosts,
        main_module: spec.main_module,
        sys,
        labels,
        ..Default::default()
    };
    if let Some(f) = config.project_fields().into_iter().find(|f| !files || *f != "assets") {
        let how = if files { "run the build before the upload, and leave the field out" } else { "deploy it with `celeiro deploy`" };
        return Err(ApiError::new(StatusCode::BAD_REQUEST, format!("{f} needs the project's files: {how}")));
    }
    config.apply(&mut manifest).map_err(bad)?;
    if config.keep_vars {
        store.keep_live_vars(&mut manifest).await?;
    }
    let mode = if spec.create { DeployMode::Create } else { DeployMode::Upsert };
    Ok((manifest, config, mode))
}

/// `PUT /workers/<name>`, JSON: a deploy from a config and one bundled module.
async fn deploy(store: &Store, name: &str, req: Request<Incoming>) -> ApiResult {
    let spec: DeploySpec = body_json(req).await?;
    let code = Bytes::from(spec.code);
    let spec = UploadSpec {
        main_module: spec.main_module,
        config: spec.config,
        compatibility_date: None,
        compatibility_flags: None,
        hosts: spec.hosts,
        labels: spec.labels,
        create: spec.create,
    };
    let (manifest, _, mode) = manifest_of(store, name, spec, false).await?;
    let manifest = store.deploy_worker(&manifest, code, mode).await?;
    tracing::info!(worker = %manifest.name, version = %manifest.version, "deployed via SYS");
    ok(manifest)
}

/// The boundary of a multipart/form-data request, if it is one.
fn multipart_boundary(req: &Request<Incoming>) -> Option<String> {
    multer::parse_boundary(req.headers().get(CONTENT_TYPE)?.to_str().ok()?).ok()
}

/// A part of a multipart deploy.
enum Part {
    Metadata(Bytes),
    Asset(String, Bytes),
    Module(String, Bytes),
}

async fn parts(body: Bytes, boundary: String) -> Result<Vec<Part>, ApiError> {
    let invalid = |e: multer::Error| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid multipart body: {e}"));
    let stream = futures::stream::once(async move { Ok::<_, std::convert::Infallible>(body) });
    let mut form = multer::Multipart::new(stream, boundary);
    let mut out = Vec::new();
    while let Some(field) = form.next_field().await.map_err(invalid)? {
        let name = field.name().unwrap_or_default().to_string();
        let file = field.file_name().map(str::to_string);
        let bytes = field.bytes().await.map_err(invalid)?;
        out.push(match (name.as_str(), file) {
            ("metadata", _) => Part::Metadata(bytes),
            ("assets", Some(path)) => Part::Asset(path, bytes),
            ("assets", None) => return Err(ApiError::new(StatusCode::BAD_REQUEST, "an assets part needs a filename: the file's path")),
            ("", _) => return Err(ApiError::new(StatusCode::BAD_REQUEST, "a part without a name")),
            _ => Part::Module(name, bytes),
        });
    }
    Ok(out)
}

/// `PUT /workers/<name>`, multipart/form-data: a deploy of a project's
/// files, as Cloudflare takes a script upload. The `metadata` part is JSON
/// (`main_module`, `config`: the wrangler.jsonc as an object, and `hosts`,
/// `labels`, `create`); a part named `assets` is an asset file, its filename
/// the file's path in the assets directory; every other part is a module,
/// named by its path, its kind by the config's `rules` and wrangler's
/// defaults, as under `"no_bundle": true`.
async fn upload(store: &Store, name: &str, req: Request<Incoming>, boundary: String) -> ApiResult {
    let body = Limited::new(req.into_body(), MAX_UPLOAD)
        .collect()
        .await
        .map_err(|e| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, format!("reading body: {e}")))?
        .to_bytes();
    let mut spec: Option<UploadSpec> = None;
    let mut modules = Vec::new();
    let mut assets = Vec::new();
    for part in parts(body, boundary).await? {
        match part {
            Part::Metadata(b) => {
                spec = Some(serde_json::from_slice(&b).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid metadata: {e}")))?)
            }
            Part::Asset(path, b) => assets.push((path, b)),
            Part::Module(name, b) => modules.push((name, b)),
        }
    }
    let spec = spec.ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "no metadata part"))?;
    let (mut manifest, config, mode) = manifest_of(store, name, spec, true).await?;
    let code = match modules.iter().position(|(n, _)| *n == manifest.main_module) {
        Some(i) => modules.swap_remove(i).1,
        // No main module: a worker of assets alone, as wrangler deploys one.
        None if manifest.main_module.is_empty() && config.assets.is_some() => Bytes::new(),
        None => return Err(ApiError::new(StatusCode::BAD_REQUEST, format!("no part named {:?}, the main module", manifest.main_module))),
    };
    if modules.len() > MAX_MODULES {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, format!("{} modules beside main; at most {MAX_MODULES}", modules.len())));
    }
    if assets.len() > MAX_ASSET_FILES {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, format!("assets: {} files; at most {MAX_ASSET_FILES}", assets.len())));
    }
    let rules = config.rule_kinds().map_err(bad)?;
    modules.sort_by(|a, b| a.0.cmp(&b.0));
    for (n, _) in &modules {
        validate_file_path("module name", n).map_err(bad)?;
        let kind = ModuleKind::of_name(n, &rules)
            .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, format!("module {n}: no rule gives a file of this extension a type")))?;
        manifest.modules.push(Module { name: n.clone(), kind });
    }
    match &config.assets {
        Some(a) => {
            let text = |f: &str| assets.iter().find(|(p, _)| p == f).map(|(_, b)| String::from_utf8_lossy(b).into_owned());
            let service = a.service_config(text("_headers"), text("_redirects"), text(".assetsignore")).map_err(bad)?;
            manifest.assets = Some(Assets { binding: a.binding.clone(), config: service, files: assets.len() });
        }
        None if !assets.is_empty() => return Err(ApiError::new(StatusCode::BAD_REQUEST, "asset files, but the config has no assets")),
        None => {}
    }
    assets.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, b) in &assets {
        validate_file_path("asset path", path).map_err(bad)?;
        if b.len() > MAX_ASSET_BYTES {
            return Err(ApiError::new(StatusCode::BAD_REQUEST, format!("asset {path}: {} bytes; at most {MAX_ASSET_BYTES}", b.len())));
        }
    }
    let manifest = store.deploy_upload(&manifest, Upload { code, modules, assets }, mode).await?;
    tracing::info!(worker = %manifest.name, version = %manifest.version, modules = manifest.modules.len(), "deployed via SYS");
    ok(manifest)
}

/// `GET /nodes`: every node's last heartbeat, with how old it is.
async fn nodes(store: &Store) -> ApiResult {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn form(parts: &[(&str, Option<&str>, &str)]) -> Bytes {
        let mut s = String::new();
        for (name, file, body) in parts {
            let file = file.map(|f| format!("; filename=\"{f}\"")).unwrap_or_default();
            s += &format!("--b\r\ncontent-disposition: form-data; name=\"{name}\"{file}\r\n\r\n{body}\r\n");
        }
        Bytes::from(s + "--b--\r\n")
    }

    #[tokio::test]
    async fn a_multipart_deploy_is_metadata_modules_and_assets() {
        let body = form(&[
            ("metadata", None, "{}"),
            ("index.js", Some("index.js"), "export default {}"),
            ("chunks/a.mjs", Some("chunks/a.mjs"), "export {}"),
            ("assets", Some("img/a.svg"), "<svg/>"),
        ]);
        let parts = parts(body, "b".into()).await.unwrap();
        let seen: Vec<String> = parts
            .iter()
            .map(|p| match p {
                Part::Metadata(b) => format!("metadata {}", b.len()),
                Part::Module(n, b) => format!("module {n} {}", b.len()),
                Part::Asset(n, b) => format!("asset {n} {}", b.len()),
            })
            .collect();
        assert_eq!(seen, ["metadata 2", "module index.js 17", "module chunks/a.mjs 9", "asset img/a.svg 6"]);

        let no_path = parts_err(form(&[("assets", None, "x")])).await;
        assert!(no_path.contains("needs a filename"), "{no_path}");
        let cut = parts_err(Bytes::from("--b\r\ncontent-disposition: form-data; name=\"a\"\r\n\r\nx")).await;
        assert!(cut.contains("invalid multipart body"), "{cut}");
    }

    async fn parts_err(body: Bytes) -> String {
        match parts(body, "b".into()).await {
            Ok(_) => "no error".into(),
            Err(e) => e.1,
        }
    }
}
