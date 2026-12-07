//! The KV backend service workerd calls for `kvNamespace` bindings.
//!
//! Protocol (workerd `src/workerd/api/kv.c++`):
//!   GET    /<key>?urlencoded=true[&cache_ttl=N]     value; CF-KV-Metadata, CF-Expiration headers
//!   PUT    /<key>?urlencoded=true[&expiration=|&expiration_ttl=]  body = value, CF-KV-Metadata header
//!   DELETE /<key>?urlencoded=true
//!   GET    /?key_count_limit=&prefix=&cursor=     {keys, list_complete, cursor, cacheStatus}
//!   POST   /bulk/get  {keys, type, withMetadata}  {key: value | {value, metadata}}
//! Errors are a non-2xx status; workerd shows the reason phrase to the worker.

use std::convert::Infallible;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use bytes::{Bytes, BytesMut};
use cellar_blob::{
    Backend, BackendError, BodyIn, HttpFields, ListParams, ObjectMeta, Record, WriteCond,
};
use futures::{StreamExt, TryStreamExt};
use http_body_util::{BodyExt, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{CONTENT_TYPE, HeaderValue};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::UnixListener;
use tokio::sync::mpsc;

use crate::keys;

/// Header workerd injects to tell us which namespace a binding targets.
pub const NAMESPACE_HEADER: &str = "cellar-kv-namespace";

const HEADER_METADATA: &str = "cf-kv-metadata";
const HEADER_EXPIRATION: &str = "cf-expiration";
const MAX_KEY_BYTES: usize = 512;
const MAX_VALUE_BYTES: usize = 25 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 1024;
const MAX_LIST_KEYS: u32 = 1000;
const MAX_BULK_KEYS: usize = 100;
const MIN_TTL_SECS: u64 = 60;
const MIN_CACHE_TTL_SECS: u64 = 30;

// Packed into the object's custom metadata (see cellar_blob::pack_meta).
const META_FIELD: &str = "m";
const EXPIRATION_FIELD: &str = "x";

type OutBody = UnsyncBoxBody<Bytes, io::Error>;

#[derive(Debug)]
struct KvError(StatusCode, String);

impl KvError {
    fn bad(msg: impl Into<String>) -> Self {
        KvError(StatusCode::BAD_REQUEST, msg.into())
    }
}

impl From<BackendError> for KvError {
    fn from(e: BackendError) -> Self {
        match e {
            BackendError::NotFound => KvError(StatusCode::NOT_FOUND, "Not Found".into()),
            BackendError::InvalidKey => KvError::bad("Invalid key name"),
            BackendError::Other(e) => {
                tracing::error!(error = %format!("{e:#}"), "kv backend error");
                KvError(StatusCode::INTERNAL_SERVER_ERROR, "Internal Error".into())
            }
            other => {
                tracing::error!(error = ?other, "unexpected kv backend error");
                KvError(StatusCode::INTERNAL_SERVER_ERROR, "Internal Error".into())
            }
        }
    }
}

type KResult<T> = Result<T, KvError>;

pub async fn serve<B: Backend>(socket: &Path, backend: Arc<B>) -> Result<()> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    tracing::info!(socket = %socket.display(), "kv service listening");
    loop {
        let (stream, _) = listener.accept().await?;
        let backend = backend.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req| {
                let backend = backend.clone();
                async move {
                    Ok::<_, Infallible>(handle(req, backend).await.unwrap_or_else(error_response))
                }
            });
            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await
            {
                tracing::debug!(error = %e, "kv connection error");
            }
        });
    }
}

async fn handle<B: Backend>(req: Request<Incoming>, backend: Arc<B>) -> KResult<Response<OutBody>> {
    let ns = req
        .headers()
        .get(NAMESPACE_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .ok_or_else(|| KvError::bad("missing namespace"))?;
    let path = req.uri().path().to_string();
    let query = parse_query(req.uri().query().unwrap_or(""));
    let q = |name: &str| {
        query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };

    match (req.method().clone(), path.as_str()) {
        (Method::GET, "/") => {
            list(
                &*backend,
                &ns,
                q("key_count_limit"),
                q("prefix"),
                q("cursor"),
            )
            .await
        }
        (Method::POST, "/bulk/get") => {
            let body = read_limited(req.into_body(), 1024 * 1024).await?;
            bulk_get(&*backend, &ns, &body).await
        }
        (method, p) => {
            let raw = p.strip_prefix('/').unwrap_or(p);
            let key = if q("urlencoded").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
                percent_decode(raw, false)
                    .ok_or_else(|| KvError::bad("Could not URL-decode key name"))?
            } else {
                raw.to_string()
            };
            validate_key(&key)?;
            match method {
                Method::GET => {
                    validate_cache_ttl(q("cache_ttl"))?;
                    get(backend, &ns, &key).await
                }
                Method::PUT => {
                    let metadata = req
                        .headers()
                        .get(HEADER_METADATA)
                        .map(|v| v.as_bytes().to_vec());
                    let expiration = expiration(q("expiration"), q("expiration_ttl"))?;
                    let value = read_limited(req.into_body(), MAX_VALUE_BYTES).await?;
                    put(&*backend, &ns, &key, value, metadata, expiration).await
                }
                Method::DELETE => {
                    backend.delete(&ns, &keys::encode(&key)).await?;
                    Ok(text(StatusCode::OK, ""))
                }
                _ => Err(KvError(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "Method Not Allowed".into(),
                )),
            }
        }
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

struct Entry {
    metadata: Option<String>,
    expiration: Option<u64>,
}

fn entry_of(meta: &ObjectMeta) -> Entry {
    let field = |name: &str| {
        meta.custom
            .as_ref()?
            .iter()
            .find(|r| r.k == name)
            .map(|r| r.v.clone())
    };
    Entry {
        metadata: field(META_FIELD),
        expiration: field(EXPIRATION_FIELD).and_then(|v| v.parse().ok()),
    }
}

fn expired(e: &Entry) -> bool {
    e.expiration.is_some_and(|x| x <= now_secs())
}

/// Expired entries are removed lazily, when read or listed.
fn reap<B: Backend>(backend: Arc<B>, ns: String, enc_key: String) {
    tokio::spawn(async move {
        if let Err(e) = backend.delete(&ns, &enc_key).await {
            tracing::debug!(error = ?e, "failed to delete expired kv entry");
        }
    });
}

async fn get<B: Backend>(backend: Arc<B>, ns: &str, key: &str) -> KResult<Response<OutBody>> {
    let enc = keys::encode(key);
    let res = backend.get(ns, &enc, None, None).await?;
    let entry = entry_of(&res.meta);
    if expired(&entry) {
        reap(backend, ns.to_string(), enc);
        return Err(KvError(StatusCode::NOT_FOUND, "Not Found".into()));
    }
    let mut r = Response::new(StreamBody::new(res.body.map_ok(Frame::data)).boxed_unsync());
    if let Some(m) = entry
        .metadata
        .and_then(|m| HeaderValue::from_bytes(m.as_bytes()).ok())
    {
        r.headers_mut().insert(HEADER_METADATA, m);
    }
    if let Some(x) = entry.expiration {
        r.headers_mut().insert(HEADER_EXPIRATION, x.into());
    }
    Ok(r)
}

async fn put<B: Backend>(
    backend: &B,
    ns: &str,
    key: &str,
    value: Bytes,
    metadata: Option<Vec<u8>>,
    expiration: Option<u64>,
) -> KResult<Response<OutBody>> {
    let mut custom = Vec::new();
    if let Some(m) = metadata {
        if m.len() > MAX_METADATA_BYTES {
            return Err(KvError(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "Metadata length of {} exceeds limit of {MAX_METADATA_BYTES}.",
                    m.len()
                ),
            ));
        }
        let m = String::from_utf8(m).map_err(|_| KvError::bad("Metadata must be UTF-8 JSON"))?;
        serde_json::from_str::<Value>(&m)
            .map_err(|_| KvError::bad("Metadata must be valid JSON"))?;
        custom.push(Record {
            k: META_FIELD.into(),
            v: m,
        });
    }
    if let Some(x) = expiration {
        custom.push(Record {
            k: EXPIRATION_FIELD.into(),
            v: x.to_string(),
        });
    }
    let len = value.len() as u64;
    let (tx, rx) = mpsc::channel(1);
    let _ = tx.send(Ok(value)).await;
    drop(tx);
    backend
        .put(
            ns,
            &keys::encode(key),
            BodyIn { rx, len },
            HttpFields::default(),
            custom,
            None,
            WriteCond::Always,
        )
        .await?;
    Ok(text(StatusCode::OK, ""))
}

async fn list<B: Backend>(
    backend: &B,
    ns: &str,
    limit: Option<&str>,
    prefix: Option<&str>,
    cursor: Option<&str>,
) -> KResult<Response<OutBody>> {
    let limit: u32 = match limit {
        None => MAX_LIST_KEYS,
        Some(l) => l.parse().ok().filter(|l| (1..=MAX_LIST_KEYS).contains(l)).ok_or_else(|| {
            KvError::bad(format!("Invalid key_count_limit of {l}. Please specify an integer between 1 and {MAX_LIST_KEYS}."))
        })?,
    };
    let prefix = prefix.unwrap_or("");
    if prefix.len() > MAX_KEY_BYTES {
        return Err(KvError(
            StatusCode::URI_TOO_LONG,
            "Prefix exceeds key length limit".into(),
        ));
    }
    let page = backend
        .list(
            ns,
            ListParams {
                prefix: keys::encoded_prefix(prefix),
                cursor: cursor.map(str::to_string),
                limit,
                ..Default::default()
            },
        )
        .await?;

    // Listing returns no metadata, so each key costs a HEAD (in parallel).
    let candidates: Vec<(String, String)> = page
        .objects
        .into_iter()
        .filter_map(|o| {
            keys::decode(&o.key)
                .filter(|k| k.starts_with(prefix))
                .map(|k| (o.key, k))
        })
        .collect();
    let heads: Vec<_> = futures::stream::iter(candidates)
        .map(|(enc, key)| async move { backend.head(ns, &enc).await.map(|m| (enc, key, m)) })
        .buffered(32)
        .try_collect()
        .await?;

    let now = now_secs();
    let mut out = Vec::with_capacity(heads.len());
    for (_enc, key, meta) in heads {
        let Some(meta) = meta else { continue };
        let e = entry_of(&meta);
        if e.expiration.is_some_and(|x| x <= now) {
            continue;
        }
        let mut item = json!({ "name": key });
        if let Some(x) = e.expiration {
            item["expiration"] = x.into();
        }
        if let Some(m) = e.metadata {
            // workerd expects metadata as a JSON string here.
            item["metadata"] = m.into();
        }
        out.push(item);
    }
    let mut result =
        json!({ "keys": out, "list_complete": page.cursor.is_none(), "cacheStatus": null });
    if let Some(c) = page.cursor {
        result["cursor"] = c.into();
    }
    Ok(json_response(&result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BulkRequest {
    keys: Vec<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    with_metadata: bool,
    cache_ttl: Option<String>,
}

async fn bulk_get<B: Backend>(backend: &B, ns: &str, body: &[u8]) -> KResult<Response<OutBody>> {
    let req: BulkRequest = serde_json::from_slice(body)
        .map_err(|e| KvError::bad(format!("Invalid bulk request: {e}")))?;
    let as_json = match req.kind.as_deref() {
        None | Some("text") => false,
        Some("json") => true,
        Some(t) => {
            return Err(KvError::bad(format!(
                "\"{t}\" is not a valid type. Use \"json\" or \"text\""
            )));
        }
    };
    if req.keys.is_empty() {
        return Err(KvError::bad("You must request a minimum of 1 key"));
    }
    if req.keys.len() > MAX_BULK_KEYS {
        return Err(KvError::bad(format!(
            "You can request a maximum of {MAX_BULK_KEYS} keys"
        )));
    }
    validate_cache_ttl(req.cache_ttl.as_deref())?;
    for k in &req.keys {
        validate_key(k)?;
    }

    let fetched: Vec<(String, Option<(Bytes, Entry)>)> = futures::stream::iter(req.keys)
        .map(|key| async move {
            match backend.get(ns, &keys::encode(&key), None, None).await {
                Ok(res) => {
                    let entry = entry_of(&res.meta);
                    if expired(&entry) {
                        return Ok((key, None));
                    }
                    let bytes: BytesMut = res
                        .body
                        .try_fold(BytesMut::new(), |mut acc, b| async move {
                            acc.extend_from_slice(&b);
                            Ok(acc)
                        })
                        .await
                        .map_err(|e| BackendError::Other(e.into()))?;
                    Ok((key, Some((bytes.freeze(), entry))))
                }
                Err(BackendError::NotFound) => Ok((key, None)),
                Err(e) => Err(e),
            }
        })
        .buffered(16)
        .try_collect()
        .await?;

    let total: usize = fetched
        .iter()
        .filter_map(|(_, v)| v.as_ref())
        .map(|(b, _)| b.len())
        .sum();
    if total > MAX_VALUE_BYTES {
        return Err(KvError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Total size of request exceeds the limit of 25MB".into(),
        ));
    }

    let mut obj = serde_json::Map::new();
    for (key, found) in fetched {
        let v = match found {
            None => Value::Null,
            Some((bytes, entry)) => {
                let text = String::from_utf8_lossy(&bytes);
                let value = if as_json {
                    serde_json::from_str(&text).map_err(|_| {
                        KvError::bad(
                            "At least one of the requested keys corresponds to a non-json value",
                        )
                    })?
                } else {
                    Value::String(text.into_owned())
                };
                if req.with_metadata {
                    let metadata = entry
                        .metadata
                        .and_then(|m| serde_json::from_str(&m).ok())
                        .unwrap_or(Value::Null);
                    json!({ "value": value, "metadata": metadata })
                } else {
                    value
                }
            }
        };
        obj.insert(key, v);
    }
    Ok(json_response(&Value::Object(obj)))
}

fn validate_key(key: &str) -> KResult<()> {
    if key.is_empty() {
        return Err(KvError::bad("Key names must not be empty"));
    }
    if key == "." || key == ".." {
        return Err(KvError::bad(format!(
            "Illegal key name \"{key}\". Please use a different name."
        )));
    }
    if key.len() > MAX_KEY_BYTES {
        return Err(KvError(
            StatusCode::URI_TOO_LONG,
            format!(
                "UTF-8 encoded length of {} exceeds key length limit of {MAX_KEY_BYTES}.",
                key.len()
            ),
        ));
    }
    Ok(())
}

fn validate_cache_ttl(v: Option<&str>) -> KResult<()> {
    match v {
        Some(t) if t.parse::<u64>().map_or(true, |t| t < MIN_CACHE_TTL_SECS) => Err(KvError::bad(
            format!("Invalid cache_ttl of {t}. Cache TTL must be at least {MIN_CACHE_TTL_SECS}."),
        )),
        _ => Ok(()),
    }
}

/// Absolute expiration in seconds, from `expiration` or `expiration_ttl`.
fn expiration(abs: Option<&str>, ttl: Option<&str>) -> KResult<Option<u64>> {
    let now = now_secs();
    if let Some(t) = ttl {
        let t: u64 = t.parse().ok().filter(|t| *t > 0).ok_or_else(|| {
            KvError::bad(format!(
                "Invalid expiration_ttl of {t}. Please specify integer greater than 0."
            ))
        })?;
        if t < MIN_TTL_SECS {
            return Err(KvError::bad(format!(
                "Invalid expiration_ttl of {t}. Expiration TTL must be at least {MIN_TTL_SECS}."
            )));
        }
        return Ok(Some(now + t));
    }
    if let Some(x) = abs {
        let x: u64 = x.parse().ok().filter(|x| *x > now).ok_or_else(|| {
            KvError::bad(format!("Invalid expiration of {x}. Please specify integer greater than the current number of seconds since the UNIX epoch."))
        })?;
        if x < now + MIN_TTL_SECS {
            return Err(KvError::bad(format!(
                "Invalid expiration of {x}. Expiration times must be at least {MIN_TTL_SECS} seconds in the future."
            )));
        }
        return Ok(Some(x));
    }
    Ok(None)
}

async fn read_limited(mut body: Incoming, max: usize) -> KResult<Bytes> {
    let mut buf = BytesMut::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| KvError::bad(format!("reading body: {e}")))?;
        if let Ok(d) = frame.into_data() {
            buf.extend_from_slice(&d);
            if buf.len() > max {
                return Err(KvError(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("Value length exceeds limit of {max}."),
                ));
            }
        }
    }
    Ok(buf.freeze())
}

fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .filter_map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            Some((percent_decode(k, true)?, percent_decode(v, true)?))
        })
        .collect()
}

/// `%XX` decoding; in query strings `+` is a space.
fn percent_decode(s: &str, plus_is_space: bool) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn json_response(v: &Value) -> Response<OutBody> {
    let mut r = Response::new(
        Full::new(Bytes::from(v.to_string()))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    r.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    r
}

fn text(status: StatusCode, msg: &str) -> Response<OutBody> {
    let mut r = Response::new(
        Full::new(Bytes::from(msg.to_string()))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    *r.status_mut() = status;
    r
}

fn error_response(KvError(status, msg): KvError) -> Response<OutBody> {
    let mut r = text(status, &msg);
    // workerd surfaces the reason phrase in the error thrown to the worker.
    if let Ok(reason) =
        hyper::ext::ReasonPhrase::try_from(msg.replace(['\r', '\n'], " ").into_bytes())
    {
        r.extensions_mut().insert(reason);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_and_path_decoding() {
        let q = parse_query("prefix=a+b%2Fc&cursor=x%3D&urlencoded=true");
        assert_eq!(q[0], ("prefix".into(), "a b/c".into()));
        assert_eq!(q[1], ("cursor".into(), "x=".into()));
        assert_eq!(
            percent_decode("a+b%20c%F0%9F%98%80", false).as_deref(),
            Some("a+b c😀")
        );
        assert_eq!(percent_decode("%zz", false), None);
    }

    #[test]
    fn expirations() {
        let now = now_secs();
        assert_eq!(expiration(None, None).unwrap(), None);
        let x = expiration(None, Some("120")).unwrap().unwrap();
        assert!(x >= now + 120 && x <= now + 121);
        assert!(expiration(None, Some("59")).is_err());
        assert!(expiration(None, Some("abc")).is_err());
        assert!(expiration(Some(&(now + 30).to_string()), None).is_err());
        assert!(expiration(Some(&(now + 600).to_string()), None).is_ok());
    }

    #[test]
    fn key_validation() {
        assert!(validate_key("ok").is_ok());
        assert!(validate_key("").is_err());
        assert!(validate_key("..").is_err());
        assert!(validate_key(&"x".repeat(513)).is_err());
        assert!(validate_cache_ttl(Some("29")).is_err());
        assert!(validate_cache_ttl(Some("30")).is_ok());
    }
}
