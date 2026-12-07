//! The R2 backend service workerd calls for `r2Bucket` bindings. Listens on
//! a unix socket that only workerd can reach; the bucket comes from a header
//! workerd injects per binding (see cellar-runtime's config rendering), so a
//! worker cannot pick another bucket.

use std::convert::Infallible;
use std::io;
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use bytes::{Bytes, BytesMut};
use futures::{StreamExt, TryStreamExt};
use http_body_util::{BodyExt, Empty, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderValue};
use hyper::service::service_fn;
use hyper::{Method, Request, Response};
use hyper_util::rt::TokioIo;
use tokio::net::UnixListener;
use tokio::sync::mpsc;

use crate::logic::{conditional_passes, parse_content_range, range_header, validate_key};
use crate::protocol::*;
use cellar_blob::{Backend, BackendError, BodyIn, BodyOut, ListParams, ObjectMeta, WriteCond};

/// Header workerd injects to tell us which bucket a binding targets.
pub const BUCKET_HEADER: &str = "cellar-r2-bucket";

type OutBody = UnsyncBoxBody<Bytes, io::Error>;

pub async fn serve<B: Backend>(socket: &Path, backend: Arc<B>) -> Result<()> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    tracing::info!(socket = %socket.display(), "r2 service listening");
    loop {
        let (stream, _) = listener.accept().await?;
        let backend = backend.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req| {
                let backend = backend.clone();
                async move {
                    Ok::<_, Infallible>(handle(req, &*backend).await.unwrap_or_else(error_response))
                }
            });
            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await
            {
                tracing::debug!(error = %e, "r2 connection error");
            }
        });
    }
}

/// An error, optionally with the object's metadata attached (412 on get).
struct Failure(R2Error, Option<Box<ObjectResponse>>);

impl From<R2Error> for Failure {
    fn from(e: R2Error) -> Self {
        Failure(e, None)
    }
}

impl From<BackendError> for Failure {
    fn from(e: BackendError) -> Self {
        Failure(e.into(), None)
    }
}

type HResult = Result<Response<OutBody>, Failure>;

async fn handle<B: Backend>(req: Request<Incoming>, backend: &B) -> HResult {
    let bucket = req
        .headers()
        .get(BUCKET_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .ok_or_else(|| R2Error::invalid_argument("missing bucket"))?;

    match *req.method() {
        Method::GET => {
            let raw = req
                .headers()
                .get(HEADER_REQUEST)
                .ok_or_else(|| R2Error::invalid_argument("missing request"))?;
            let parsed: R2Request = serde_json::from_slice(raw.as_bytes())
                .map_err(|e| R2Error::invalid_argument(format!("bad request: {e}")))?;
            match parsed {
                R2Request::Head(r) => head(backend, &bucket, r).await,
                R2Request::Get(r) => get(backend, &bucket, r).await,
                R2Request::List(r) => list(backend, &bucket, r).await,
                _ => Err(R2Error::invalid_argument("method not allowed with GET").into()),
            }
        }
        Method::PUT => {
            let meta_size: usize = header_num(&req, HEADER_METADATA_SIZE)
                .ok_or_else(|| R2Error::invalid_argument("missing metadata size"))?;
            let total: Option<u64> = header_num(&req, CONTENT_LENGTH.as_str());
            let (json, value) = split_body(req.into_body(), meta_size).await?;
            let value_len = total.map(|t| t.saturating_sub(meta_size as u64));
            let parsed: R2Request = serde_json::from_slice(&json)
                .map_err(|e| R2Error::invalid_argument(format!("bad request: {e}")))?;
            let body = |rx| BodyIn {
                rx,
                len: value_len.unwrap_or(0),
            };
            match parsed {
                R2Request::Put(r) => {
                    value_len
                        .ok_or_else(|| R2Error::invalid_argument("put requires a known length"))?;
                    put(backend, &bucket, r, body(value)).await
                }
                R2Request::Delete(r) => delete(backend, &bucket, r).await,
                R2Request::CreateMultipartUpload(r) => {
                    validate_key(&r.object)?;
                    let upload_id = backend
                        .create_multipart(&bucket, &r.object, r.http_fields, r.custom_fields)
                        .await?;
                    Ok(json_response(&CreateMultipartResponse { upload_id }))
                }
                R2Request::UploadPart(r) => {
                    value_len.ok_or_else(|| {
                        R2Error::invalid_argument("uploadPart requires a known length")
                    })?;
                    let etag = backend
                        .upload_part(&bucket, &r.object, &r.upload_id, r.part_number, body(value))
                        .await?;
                    Ok(json_response(&UploadPartResponse { etag }))
                }
                R2Request::CompleteMultipartUpload(r) => {
                    let parts = r.parts.into_iter().map(|p| (p.part, p.etag)).collect();
                    let meta = backend
                        .complete_multipart(&bucket, &r.object, &r.upload_id, parts)
                        .await?;
                    Ok(json_response(&object_response(&meta, None)))
                }
                R2Request::AbortMultipartUpload(r) => {
                    backend
                        .abort_multipart(&bucket, &r.object, &r.upload_id)
                        .await?;
                    Ok(empty())
                }
                R2Request::Unsupported => Err(R2Error::unsupported("this R2 method").into()),
                _ => Err(R2Error::invalid_argument("method not allowed with PUT").into()),
            }
        }
        _ => Err(R2Error::invalid_argument("unsupported HTTP method").into()),
    }
}

async fn head<B: Backend>(backend: &B, bucket: &str, r: HeadRequest) -> HResult {
    validate_key(&r.object)?;
    let meta = backend
        .head(bucket, &r.object)
        .await?
        .ok_or_else(R2Error::no_such_key)?;
    Ok(json_response(&object_response(&meta, None)))
}

async fn get<B: Backend>(backend: &B, bucket: &str, r: GetRequest) -> HResult {
    validate_key(&r.object)?;
    let (range, zero_len) = match (&r.range, &r.range_header) {
        (Some(range), _) => match range_header(range)? {
            Some(h) => (Some(h), false),
            None => (None, true),
        },
        (None, Some(h)) => (Some(h.clone()), false),
        (None, None) => (None, false),
    };

    // Preconditions are evaluated against a HEAD, then the read is pinned to
    // that etag; if the object changed in between, re-evaluate.
    for _ in 0..3 {
        let mut checked: Option<ObjectMeta> = None;
        if let Some(cond) = &r.only_if {
            let meta = backend
                .head(bucket, &r.object)
                .await?
                .ok_or_else(R2Error::no_such_key)?;
            if !conditional_passes(cond, Some((&meta.etag, meta.uploaded_ms))) {
                return Err(Failure(
                    R2Error::precondition_failed(),
                    Some(Box::new(object_response(&meta, None))),
                ));
            }
            checked = Some(meta);
        }

        if zero_len {
            let meta = match checked {
                Some(m) => m,
                None => backend
                    .head(bucket, &r.object)
                    .await?
                    .ok_or_else(R2Error::no_such_key)?,
            };
            let offset = r.range.and_then(|x| x.offset).unwrap_or(0);
            let resp = object_response(
                &meta,
                Some(Range {
                    offset: Some(offset),
                    length: Some(0),
                    suffix: None,
                }),
            );
            return Ok(json_response(&resp));
        }

        let if_match = checked.map(|m| m.etag);
        let pinned = if_match.is_some();
        match backend
            .get(bucket, &r.object, range.clone(), if_match)
            .await
        {
            Ok(res) => {
                let resp_range = if range.is_some() {
                    res.content_range.as_deref().and_then(parse_content_range)
                } else {
                    None
                };
                let body_len = resp_range.and_then(|x| x.length).unwrap_or(res.meta.size);
                let meta_json = serde_json::to_vec(&object_response(&res.meta, resp_range))
                    .map_err(|_| R2Error::internal())?;
                return Ok(meta_then_body(meta_json, body_len, res.body));
            }
            Err(BackendError::PreconditionFailed) if pinned => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(R2Error::precondition_failed().into())
}

async fn put<B: Backend>(backend: &B, bucket: &str, r: PutRequest, body: BodyIn) -> HResult {
    validate_key(&r.object)?;
    // Arbitrary R2 conditions are checked against the current state, then the
    // write is made conditional on that exact state, so it stays atomic.
    let cond = match &r.only_if {
        None => WriteCond::Always,
        Some(c) => {
            let current = backend.head(bucket, &r.object).await?;
            if !conditional_passes(
                c,
                current.as_ref().map(|m| (m.etag.as_str(), m.uploaded_ms)),
            ) {
                return Err(R2Error::precondition_failed().into());
            }
            match current {
                Some(m) => WriteCond::IfMatch(m.etag),
                None => WriteCond::IfAbsent,
            }
        }
    };
    let meta = backend
        .put(
            bucket,
            &r.object,
            body,
            r.http_fields,
            r.custom_fields,
            r.md5,
            cond,
        )
        .await?;
    Ok(json_response(&object_response(&meta, None)))
}

async fn delete<B: Backend>(backend: &B, bucket: &str, r: DeleteRequest) -> HResult {
    let keys = match r {
        DeleteRequest::One { object } => vec![object],
        DeleteRequest::Many { objects } => objects,
    };
    for k in &keys {
        validate_key(k)?;
    }
    let results: Vec<_> = futures::stream::iter(keys)
        .map(|k| async move { backend.delete(bucket, &k).await })
        .buffer_unordered(16)
        .collect()
        .await;
    for r in results {
        r?;
    }
    Ok(empty())
}

async fn list<B: Backend>(backend: &B, bucket: &str, r: ListRequest) -> HResult {
    let mut limit = r.limit.unwrap_or(MAX_LIST_KEYS);
    if limit == 0 || limit > MAX_LIST_KEYS {
        return Err(R2Error::invalid_max_keys().into());
    }
    let want_http = r.include.contains(&0);
    let want_custom = r.include.contains(&1);
    if want_http || want_custom {
        // Listing doesn't return metadata, so each object costs a HEAD; R2
        // also returns fewer results when metadata is requested.
        limit = limit.min(100);
    }
    let page = backend
        .list(
            bucket,
            ListParams {
                prefix: r.prefix.unwrap_or_default(),
                delimiter: r.delimiter.filter(|d| !d.is_empty()),
                start_after: r.start_after,
                cursor: r.cursor,
                limit,
            },
        )
        .await?;

    let objects: Vec<ObjectMeta> = if want_http || want_custom {
        let heads: Vec<_> = futures::stream::iter(page.objects)
            .map(|o| async move { backend.head(bucket, &o.key).await.map(|h| h.unwrap_or(o)) })
            .buffered(16)
            .try_collect()
            .await?;
        heads
    } else {
        page.objects
    };

    let objects = objects
        .iter()
        .map(|m| {
            let mut o = object_response(m, None);
            if !want_http {
                o.http_fields = None;
            }
            if !want_custom {
                o.custom_fields = None;
            }
            o
        })
        .collect();
    Ok(json_response(&ListResponse {
        objects,
        truncated: page.cursor.is_some(),
        cursor: page.cursor,
        delimited_prefixes: page.prefixes,
    }))
}

fn object_response(m: &ObjectMeta, range: Option<Range>) -> ObjectResponse {
    let is_md5 = m.etag.len() == 32 && m.etag.bytes().all(|b| b.is_ascii_hexdigit());
    ObjectResponse {
        name: m.key.clone(),
        version: m.etag.clone(),
        size: m.size,
        etag: m.etag.clone(),
        uploaded: m.uploaded_ms,
        http_fields: m.http.clone(),
        custom_fields: m.custom.clone(),
        range,
        checksums: Checksums {
            md5: is_md5.then(|| m.etag.clone()),
        },
    }
}

fn header_num<T: std::str::FromStr>(req: &Request<Incoming>, name: &str) -> Option<T> {
    req.headers().get(name)?.to_str().ok()?.parse().ok()
}

/// Reads the `meta_size`-byte JSON prefix, then streams the rest through a channel.
async fn split_body(
    mut body: Incoming,
    meta_size: usize,
) -> Result<(Bytes, mpsc::Receiver<io::Result<Bytes>>), R2Error> {
    let mut buf = BytesMut::with_capacity(meta_size);
    while buf.len() < meta_size {
        match body.frame().await {
            Some(Ok(f)) => {
                if let Ok(d) = f.into_data() {
                    buf.extend_from_slice(&d);
                }
            }
            Some(Err(e)) => return Err(R2Error::invalid_argument(format!("reading body: {e}"))),
            None => return Err(R2Error::invalid_argument("body shorter than metadata size")),
        }
    }
    let rest = buf.split_off(meta_size).freeze();
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(async move {
        if !rest.is_empty() && tx.send(Ok(rest)).await.is_err() {
            return;
        }
        while let Some(frame) = body.frame().await {
            let item = match frame {
                Ok(f) => match f.into_data() {
                    Ok(d) => Ok(d),
                    Err(_) => continue,
                },
                Err(e) => Err(io::Error::other(e)),
            };
            let stop = item.is_err();
            if tx.send(item).await.is_err() || stop {
                return;
            }
        }
    });
    Ok((buf.freeze(), rx))
}

fn json_response<T: serde::Serialize>(v: &T) -> Response<OutBody> {
    let json = serde_json::to_vec(v).expect("serializable");
    let len = json.len();
    let mut r = Response::new(
        Full::new(Bytes::from(json))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    let h = r.headers_mut();
    h.insert(HEADER_METADATA_SIZE, len.into());
    h.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    r
}

fn meta_then_body(meta: Vec<u8>, body_len: u64, body: BodyOut) -> Response<OutBody> {
    let meta_len = meta.len();
    let stream = futures::stream::once(async move { Ok(Bytes::from(meta)) })
        .chain(body)
        .map_ok(Frame::data);
    let mut r = Response::new(StreamBody::new(stream).boxed_unsync());
    let h = r.headers_mut();
    h.insert(HEADER_METADATA_SIZE, meta_len.into());
    h.insert(CONTENT_LENGTH, (meta_len as u64 + body_len).into());
    r
}

fn empty() -> Response<OutBody> {
    Response::new(Empty::new().map_err(|never| match never {}).boxed_unsync())
}

fn error_response(Failure(err, object): Failure) -> Response<OutBody> {
    let mut r = match object {
        Some(o) => json_response(&*o),
        None => empty(),
    };
    *r.status_mut() =
        hyper::StatusCode::from_u16(err.status).unwrap_or(hyper::StatusCode::INTERNAL_SERVER_ERROR);
    if let Ok(v) = HeaderValue::from_str(&err.header_json()) {
        r.headers_mut().insert(HEADER_ERROR, v);
    }
    r
}
