//! An S3 endpoint on loopback, backed by Azure Blob Storage.
//!
//! workerd's cluster and celeiro's own storage speak S3; Azure Blob doesn't.
//! This gateway answers the S3 calls they make (path-style, SigV4) with
//! Azure's native equivalents, keeping what matters atomic:
//!
//! | S3 | Azure |
//! |---|---|
//! | PUT with `If-None-Match: *` / `If-Match` | Put Blob with the same conditions (atomic in Azure) |
//! | GET / HEAD (ranges) / DELETE | Get Blob / Get Blob Properties / Delete Blob |
//! | ListObjectsV2 (prefix, delimiter, start-after, tokens) | List Blobs |
//! | multipart: begin, part, complete, abort, list parts | Put Block, Put Block List, Get Block List |
//!
//! Nothing is kept between calls, so a multipart upload begun through one
//! node's gateway can be finished through another's: the upload id carries
//! the object's headers and metadata, and each block id carries its upload,
//! part number and MD5.
//!
//! Azure metadata names must be C# identifiers, so an S3 metadata name is
//! stored hex-encoded (`x-amz-meta-workerd-r2` → `x-ms-meta-m776f…`).
//!
//! Limits: a multipart upload's uncommitted parts are discarded when another
//! upload or a plain PUT to the same key commits first (Azure keeps one
//! block list per blob), and aborting leaves them for Azure to collect
//! (within a week). Requests are buffered in memory (workerd's parts are at
//! most 64 MiB).

pub mod azure;
mod sigv4;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL};
use bytes::Bytes;
use futures::TryStreamExt;
use http_body_util::{BodyExt, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Frame, Incoming};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use md5::Digest as _;
use tokio::net::TcpListener;

pub use azure::AzureConfig;
use azure::{Azure, Call};

type Body = UnsyncBoxBody<Bytes, std::io::Error>;

/// S3's smallest part, except the last.
const MIN_PART: u64 = 5 * 1024 * 1024;
/// Most a request body may hold.
const MAX_BODY: usize = 128 * 1024 * 1024;
/// Content headers stored with an object, as S3 and Azure name them.
const CONTENT_HEADERS: [(&str, &str); 5] = [
    ("content-type", "x-ms-blob-content-type"),
    ("content-encoding", "x-ms-blob-content-encoding"),
    ("content-language", "x-ms-blob-content-language"),
    ("content-disposition", "x-ms-blob-content-disposition"),
    ("cache-control", "x-ms-blob-cache-control"),
];

/// A running gateway: point an S3 client at `endpoint` with these keys.
#[derive(Debug, Clone)]
pub struct Gateway {
    pub endpoint: String,
    pub bucket: String,
    pub key_id: String,
    pub secret: String,
}

/// Binds loopback on an ephemeral port and serves until the process ends.
pub async fn start(cfg: AzureConfig) -> Result<Gateway> {
    let azure = Arc::new(Azure::new(&cfg)?);
    // Create the container if it is missing; credentials that may not do
    // that (a SAS scoped to the container) get a warning, not an error.
    let created = azure
        .send(Call::new("PUT", None).query("restype", "container"))
        .await
        .context("reaching Azure Blob Storage")?;
    match created.status().as_u16() {
        201 => tracing::info!(container = %cfg.container, "created Azure container"),
        409 => {}
        status => tracing::warn!(status, container = %cfg.container, "could not create the Azure container; assuming it exists"),
    }
    let mut raw = [0u8; 32];
    std::io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut raw)?;
    let keys = Arc::new(sigv4::Keys {
        key_id: format!("CELEIRO{}", sigv4::hex(&raw[..8]).to_uppercase()),
        secret: sigv4::hex(&raw[8..]),
    });
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let addr = listener.local_addr()?;
    let gateway = Gateway {
        endpoint: format!("http://{addr}"),
        bucket: cfg.container.clone(),
        key_id: keys.key_id.clone(),
        secret: keys.secret.clone(),
    };
    tracing::info!(%addr, account = %cfg.account, container = %cfg.container, "azure gateway listening");
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let (azure, keys) = (azure.clone(), keys.clone());
            tokio::spawn(async move {
                let svc = service_fn(move |req| {
                    let (azure, keys) = (azure.clone(), keys.clone());
                    async move {
                        Ok::<_, Infallible>(
                            handle(req, &azure, &keys)
                                .await
                                .unwrap_or_else(|e| e.into_response()),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    Ok(gateway)
}

/// An S3 error answer.
#[derive(Debug)]
struct S3Error {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl S3Error {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
    fn into_response(self) -> Response<Body> {
        if self.status.is_server_error() {
            tracing::warn!(code = self.code, message = %self.message, "azure gateway error");
        }
        xml(
            self.status,
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>{}</Code><Message>{}</Message></Error>",
                self.code,
                esc(&self.message)
            ),
        )
    }
}

impl From<anyhow::Error> for S3Error {
    fn from(e: anyhow::Error) -> Self {
        // A connection failure to Azure is worth retrying.
        S3Error::new(StatusCode::SERVICE_UNAVAILABLE, "SlowDown", format!("{e:#}"))
    }
}

type S3Result = Result<Response<Body>, S3Error>;

/// Maps an Azure error answer to S3's.
async fn azure_error(resp: reqwest::Response) -> S3Error {
    let status = resp.status().as_u16();
    let code = resp
        .headers()
        .get("x-ms-error-code")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let body = resp.text().await.unwrap_or_default();
    let msg = format!("azure {status} {code}: {}", first(&body, "Message").unwrap_or_default());
    use StatusCode as S;
    match (status, code.as_str()) {
        (404, "ContainerNotFound") => S3Error::new(S::NOT_FOUND, "NoSuchBucket", msg),
        (404, _) => S3Error::new(S::NOT_FOUND, "NoSuchKey", msg),
        (412, _) | (409, "BlobAlreadyExists") => {
            S3Error::new(S::PRECONDITION_FAILED, "PreconditionFailed", msg)
        }
        (416, _) => S3Error::new(S::RANGE_NOT_SATISFIABLE, "InvalidRange", msg),
        (400, "InvalidBlockList") => S3Error::new(S::BAD_REQUEST, "InvalidPart", msg),
        (403, _) => S3Error::new(S::FORBIDDEN, "AccessDenied", msg),
        (500..=599, _) | (429, _) => S3Error::new(S::SERVICE_UNAVAILABLE, "SlowDown", msg),
        _ => S3Error::new(S::INTERNAL_SERVER_ERROR, "InternalError", msg),
    }
}

async fn handle(req: Request<Incoming>, az: &Azure, keys: &sigv4::Keys) -> S3Result {
    let method = req.method().as_str().to_string();
    let raw_path = req.uri().path().to_string();
    let raw_query = req.uri().query().unwrap_or("").to_string();
    let headers = req.headers().clone();
    let header = |name: &str| -> Option<String> {
        let values: Vec<&str> = headers
            .get_all(name)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        (!values.is_empty()).then(|| values.join(","))
    };
    let meta: Vec<(String, String)> = headers
        .iter()
        .filter_map(|(name, v)| {
            let m = name.as_str().strip_prefix("x-amz-meta-")?;
            Some((m.to_string(), v.to_str().ok()?.to_string()))
        })
        .collect();
    sigv4::verify(keys, &method, &raw_path, &raw_query, &header, std::time::SystemTime::now())
        .map_err(|e| S3Error::new(StatusCode::FORBIDDEN, "SignatureDoesNotMatch", e))?;

    let path = sigv4::decode(&raw_path);
    let path = path.strip_prefix('/').unwrap_or(&path);
    let (bucket, key) = path.split_once('/').unwrap_or((path, ""));
    if bucket != az.container {
        return Err(S3Error::new(StatusCode::NOT_FOUND, "NoSuchBucket", bucket.to_string()));
    }
    let query: Vec<(String, String)> = raw_query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (sigv4::decode(k), sigv4::decode(v))
        })
        .collect();
    let q = |name: &str| query.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());

    let body = if matches!(method.as_str(), "PUT" | "POST") {
        let limited = http_body_util::Limited::new(req.into_body(), MAX_BODY);
        limited
            .collect()
            .await
            .map_err(|_| S3Error::new(StatusCode::BAD_REQUEST, "EntityTooLarge", "body too large"))?
            .to_bytes()
    } else {
        Bytes::new()
    };

    match (method.as_str(), key.is_empty()) {
        ("GET", true) => list(az, &q).await,
        ("POST", true) if q("delete").is_some() => delete_many(az, &body).await,
        ("PUT", false) if q("uploadId").is_some() => {
            let n = q("partNumber")
                .and_then(|n| n.parse::<u32>().ok())
                .filter(|n| (1..=10_000).contains(n))
                .ok_or_else(|| S3Error::new(StatusCode::BAD_REQUEST, "InvalidArgument", "partNumber"))?;
            put_part(az, key, &q("uploadId").unwrap_or_default(), n, body).await
        }
        ("PUT", false) => put(az, key, &header, &meta, body).await,
        ("GET", false) if q("uploadId").is_some() => {
            list_parts(az, key, &q("uploadId").unwrap_or_default()).await
        }
        ("GET" | "HEAD", false) => get(az, key, method == "HEAD", header("range")).await,
        ("DELETE", false) if q("uploadId").is_some() => Ok(empty(StatusCode::NO_CONTENT)),
        ("DELETE", false) => delete(az, key).await,
        ("POST", false) if q("uploads").is_some() => begin(az, key, &header, &meta).await,
        ("POST", false) if q("uploadId").is_some() => {
            complete(az, key, &q("uploadId").unwrap_or_default(), &body).await
        }
        _ => Err(S3Error::new(
            StatusCode::NOT_IMPLEMENTED,
            "NotImplemented",
            format!("{method} {raw_path}?{raw_query}"),
        )),
    }
}

/// A request's content headers and user metadata (`x-amz-meta-*`, by
/// suffix), as Azure headers.
fn described(header: &(dyn Fn(&str) -> Option<String> + Sync), meta: &[(String, String)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = CONTENT_HEADERS
        .iter()
        .filter_map(|(s3, ms)| header(s3).map(|v| (ms.to_string(), v)))
        .collect();
    for (name, v) in meta {
        out.push((format!("x-ms-meta-m{}", sigv4::hex(name.as_bytes())), v.clone()));
    }
    out
}

async fn put(
    az: &Azure,
    key: &str,
    header: &(dyn Fn(&str) -> Option<String> + Sync),
    meta: &[(String, String)],
    body: Bytes,
) -> S3Result {
    let mut call = Call::new("PUT", Some(key))
        .header("x-ms-blob-type", "BlockBlob")
        .body(body);
    for (k, v) in described(header, meta) {
        call = call.header(k, v);
    }
    let guarded = header("if-match").is_some() || header("if-none-match").is_some();
    let md5 = sigv4::hex(&md5::Md5::digest(&call.body));
    if let Some(v) = header("if-match") {
        call = call.header("if-match", azure_etag_for(az, key, &v).await?);
    }
    if let Some(v) = header("if-none-match") {
        call = call.header("if-none-match", v);
    }
    let resp = az.send(call).await?;
    if !resp.status().is_success() {
        // If-Match against a missing blob: the guard failed.
        if guarded && resp.status().as_u16() == 404 {
            return Err(S3Error::new(StatusCode::PRECONDITION_FAILED, "PreconditionFailed", "no such key"));
        }
        return Err(azure_error(resp).await);
    }
    let mut out = empty(StatusCode::OK);
    out.headers_mut()
        .insert("etag", format!("\"{md5}\"").parse().expect("valid header"));
    Ok(out)
}

/// S3's ETag of a blob: the MD5 of its content when Azure recorded one (every
/// single-shot upload), else Azure's own ETag (a multipart upload's).
fn s3_etag(md5_b64: Option<&str>, azure_etag: &str) -> String {
    match md5_b64.and_then(|m| B64.decode(m.trim()).ok()).filter(|m| m.len() == 16) {
        Some(m) => format!("\"{}\"", sigv4::hex(&m)),
        None => format!("\"{}\"", azure_etag.trim_matches('"')),
    }
}

/// The Azure ETag an S3 `If-Match` stands for. An MD5 ETag is matched against
/// the blob's current MD5, and the write is then pinned to that blob's Azure
/// ETag, so it stays atomic: it fails if the blob changes in between.
async fn azure_etag_for(az: &Azure, key: &str, if_match: &str) -> Result<String, S3Error> {
    let want = if_match.trim().trim_matches('"');
    let is_md5 = want.len() == 32 && want.bytes().all(|b| b.is_ascii_hexdigit());
    if !is_md5 || want == "*" {
        return Ok(format!("\"{want}\""));
    }
    let failed = || S3Error::new(StatusCode::PRECONDITION_FAILED, "PreconditionFailed", "etag does not match");
    let props = az.send(Call::new("HEAD", Some(key))).await?;
    if props.status().as_u16() == 404 {
        return Err(failed());
    }
    if !props.status().is_success() {
        return Err(azure_error(props).await);
    }
    let h = |n: &str| props.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
    let current = s3_etag(h("content-md5").as_deref(), &h("etag").unwrap_or_default());
    if current.trim_matches('"') != want.to_ascii_lowercase() {
        return Err(failed());
    }
    h("etag").ok_or_else(failed)
}

async fn get(az: &Azure, key: &str, head: bool, range: Option<String>) -> S3Result {
    let mut range = range;
    // Azure has no suffix ranges ("bytes=-N"): resolve against the size.
    if let Some(r) = range.as_deref().and_then(|r| r.strip_prefix("bytes=-")) {
        let n: u64 = r
            .parse()
            .map_err(|_| S3Error::new(StatusCode::RANGE_NOT_SATISFIABLE, "InvalidRange", "bad range"))?;
        let props = az.send(Call::new("HEAD", Some(key))).await?;
        if !props.status().is_success() {
            return Err(azure_error(props).await);
        }
        let size: u64 = props
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .unwrap_or(0);
        range = match (n, size) {
            (0, _) | (_, 0) => {
                return Err(S3Error::new(StatusCode::RANGE_NOT_SATISFIABLE, "InvalidRange", "empty range"));
            }
            (n, size) => Some(format!("bytes={}-{}", size.saturating_sub(n), size - 1)),
        };
    }
    let mut call = Call::new(if head { "HEAD" } else { "GET" }, Some(key));
    if let Some(r) = &range {
        call = call.header("range", r.clone());
    }
    let resp = az.send(call).await?;
    if !resp.status().is_success() {
        if head {
            // HEAD answers carry no body to map; keep the status.
            return Err(S3Error::new(
                StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                "NoSuchKey",
                "",
            ));
        }
        return Err(azure_error(resp).await);
    }
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::OK);
    let mut headers = Vec::new();
    let md5 = resp
        .headers()
        .get("x-ms-blob-content-md5")
        .or_else(|| (status == StatusCode::OK).then(|| resp.headers().get("content-md5")).flatten())
        .and_then(|v| v.to_str().ok());
    let azure_etag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).unwrap_or("");
    if let Ok(v) = s3_etag(md5, azure_etag).parse() {
        headers.push(("etag".to_string(), v));
    }
    for name in [
        "last-modified",
        "content-length",
        "content-range",
        "content-type",
        "content-encoding",
        "content-language",
        "content-disposition",
        "cache-control",
    ] {
        if let Some(v) = resp.headers().get(name) {
            headers.push((name.to_string(), v.clone()));
        }
    }
    for (name, value) in resp.headers() {
        let Some(hexname) = name.as_str().strip_prefix("x-ms-meta-m") else {
            continue;
        };
        if let Some(meta) = unhex(hexname) {
            headers.push((format!("x-amz-meta-{meta}"), value.clone()));
        }
    }
    let body: Body = if head {
        Full::new(Bytes::new()).map_err(|e| match e {}).boxed_unsync()
    } else {
        let stream = resp
            .bytes_stream()
            .map_ok(Frame::data)
            .map_err(std::io::Error::other);
        BodyExt::boxed_unsync(StreamBody::new(stream))
    };
    let mut out = Response::new(body);
    *out.status_mut() = status;
    for (k, v) in headers {
        if let Ok(name) = hyper::header::HeaderName::from_bytes(k.as_bytes()) {
            out.headers_mut().insert(name, v);
        }
    }
    Ok(out)
}

async fn delete(az: &Azure, key: &str) -> S3Result {
    let resp = az.send(Call::new("DELETE", Some(key))).await?;
    match resp.status().as_u16() {
        200..=299 | 404 => Ok(empty(StatusCode::NO_CONTENT)),
        _ => Err(azure_error(resp).await),
    }
}

/// DeleteObjects: one Delete Blob per key.
async fn delete_many(az: &Azure, body: &[u8]) -> S3Result {
    let text = String::from_utf8_lossy(body);
    let quiet = first(&text, "Quiet").is_some_and(|q| q.trim() == "true");
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?><DeleteResult>");
    for object in elements(&text, "Object") {
        let key = unescape(first(object, "Key").unwrap_or_default());
        match delete(az, &key).await {
            Ok(_) if quiet => {}
            Ok(_) => out.push_str(&format!("<Deleted><Key>{}</Key></Deleted>", esc(&key))),
            Err(e) => out.push_str(&format!(
                "<Error><Key>{}</Key><Code>{}</Code><Message>{}</Message></Error>",
                esc(&key),
                e.code,
                esc(&e.message)
            )),
        }
    }
    out.push_str("</DeleteResult>");
    Ok(xml(StatusCode::OK, out))
}

/// ListObjectsV2 over List Blobs. Azure has no start-after, so it is applied
/// here, reading on until a page has something after it.
async fn list(az: &Azure, q: &(dyn Fn(&str) -> Option<String> + Sync)) -> S3Result {
    let prefix = q("prefix").unwrap_or_default();
    let delimiter = q("delimiter").filter(|d| !d.is_empty());
    let max: u32 = q("max-keys").and_then(|m| m.parse().ok()).unwrap_or(1000).clamp(1, 1000);
    let start_after = q("start-after").filter(|s| !s.is_empty());
    let mut marker = match q("continuation-token") {
        Some(t) => Some(
            String::from_utf8(B64URL.decode(t).map_err(|_| bad_token())?).map_err(|_| bad_token())?,
        ),
        None => None,
    };

    let (mut contents, mut prefixes) = (String::new(), String::new());
    let mut count = 0;
    let next = loop {
        let mut call = Call::new("GET", None)
            .query("restype", "container")
            .query("comp", "list")
            .query("maxresults", max.to_string());
        if !prefix.is_empty() {
            call = call.query("prefix", prefix.clone());
        }
        if let Some(d) = &delimiter {
            call = call.query("delimiter", d.clone());
        }
        if let Some(m) = &marker {
            call = call.query("marker", m.clone());
        }
        let resp = az.send(call).await?;
        if !resp.status().is_success() {
            return Err(azure_error(resp).await);
        }
        let xml_body = resp.text().await.map_err(anyhow::Error::from)?;
        for blob in elements(&xml_body, "Blob") {
            let name = unescape(first(blob, "Name").unwrap_or_default());
            if start_after.as_ref().is_some_and(|s| name.as_str() <= s.as_str()) {
                continue;
            }
            let modified = first(blob, "Last-Modified")
                .and_then(|d| httpdate::parse_http_date(d).ok())
                .map(iso8601)
                .unwrap_or_default();
            contents.push_str(&format!(
                "<Contents><Key>{}</Key><LastModified>{modified}</LastModified><ETag>&quot;{}&quot;</ETag><Size>{}</Size><StorageClass>STANDARD</StorageClass></Contents>",
                esc(&name),
                esc(s3_etag(first(blob, "Content-MD5"), first(blob, "Etag").unwrap_or_default()).trim_matches('"')),
                first(blob, "Content-Length").unwrap_or("0"),
            ));
            count += 1;
        }
        for p in elements(&xml_body, "BlobPrefix") {
            let name = unescape(first(p, "Name").unwrap_or_default());
            if start_after.as_ref().is_some_and(|s| name.as_str() <= s.as_str()) {
                continue;
            }
            prefixes.push_str(&format!("<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>", esc(&name)));
            count += 1;
        }
        let next = first(&xml_body, "NextMarker")
            .filter(|m| !m.is_empty())
            .map(unescape);
        // Keep reading only while start-after has skipped everything so far.
        if count == 0 && next.is_some() && start_after.is_some() {
            marker = next;
            continue;
        }
        break next;
    };
    let truncated = next.is_some();
    let token = next
        .map(|n| format!("<NextContinuationToken>{}</NextContinuationToken>", B64URL.encode(n)))
        .unwrap_or_default();
    Ok(xml(
        StatusCode::OK,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>{}</Name><Prefix>{}</Prefix><KeyCount>{count}</KeyCount><MaxKeys>{max}</MaxKeys>{}<IsTruncated>{truncated}</IsTruncated>{token}{contents}{prefixes}</ListBucketResult>",
            esc(&az.container),
            esc(&prefix),
            delimiter
                .map(|d| format!("<Delimiter>{}</Delimiter>", esc(&d)))
                .unwrap_or_default(),
        ),
    ))
}

fn bad_token() -> S3Error {
    S3Error::new(StatusCode::BAD_REQUEST, "InvalidArgument", "bad continuation token")
}

/// What an upload id carries: a nonce and the object's headers and metadata.
#[derive(serde::Serialize, serde::Deserialize)]
struct Upload {
    n: String,
    h: Vec<(String, String)>,
}

fn parse_upload(id: &str) -> Result<Upload, S3Error> {
    let no = || S3Error::new(StatusCode::NOT_FOUND, "NoSuchUpload", "unknown upload id");
    let raw = B64URL.decode(id).map_err(|_| no())?;
    let up: Upload = serde_json::from_slice(&raw).map_err(|_| no())?;
    if up.n.len() != 16 || !up.n.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(no());
    }
    Ok(up)
}

/// A block id: the same length for every block of a blob, as Azure requires.
fn block_id(nonce: &str, part: u32, md5_hex: &str) -> String {
    B64.encode(format!("{nonce}-{part:05}-{md5_hex}"))
}

async fn begin(
    az: &Azure,
    key: &str,
    header: &(dyn Fn(&str) -> Option<String> + Sync),
    meta: &[(String, String)],
) -> S3Result {
    let mut raw = [0u8; 8];
    std::io::Read::read_exact(
        &mut std::fs::File::open("/dev/urandom").map_err(anyhow::Error::from)?,
        &mut raw,
    )
    .map_err(anyhow::Error::from)?;
    let up = Upload {
        n: sigv4::hex(&raw),
        h: described(header, meta),
    };
    let id = B64URL.encode(serde_json::to_vec(&up).map_err(anyhow::Error::from)?);
    Ok(xml(
        StatusCode::OK,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><InitiateMultipartUploadResult><Bucket>{}</Bucket><Key>{}</Key><UploadId>{id}</UploadId></InitiateMultipartUploadResult>",
            esc(&az.container),
            esc(key)
        ),
    ))
}

async fn put_part(az: &Azure, key: &str, upload: &str, n: u32, body: Bytes) -> S3Result {
    let up = parse_upload(upload)?;
    let md5 = sigv4::hex(&md5::Md5::digest(&body));
    let resp = az
        .send(
            Call::new("PUT", Some(key))
                .query("comp", "block")
                .query("blockid", block_id(&up.n, n, &md5))
                .body(body),
        )
        .await?;
    if !resp.status().is_success() {
        return Err(azure_error(resp).await);
    }
    let mut out = empty(StatusCode::OK);
    out.headers_mut()
        .insert("etag", format!("\"{md5}\"").parse().expect("valid header"));
    Ok(out)
}

/// The upload's uncommitted parts: (part, md5, size).
async fn uncommitted(az: &Azure, key: &str, nonce: &str) -> Result<Vec<(u32, String, u64)>, S3Error> {
    let resp = az
        .send(
            Call::new("GET", Some(key))
                .query("comp", "blocklist")
                .query("blocklisttype", "uncommitted"),
        )
        .await?;
    if resp.status().as_u16() == 404 {
        return Ok(Vec::new());
    }
    if !resp.status().is_success() {
        return Err(azure_error(resp).await);
    }
    let body = resp.text().await.map_err(anyhow::Error::from)?;
    let mut parts = Vec::new();
    for block in elements(&body, "Block") {
        let Some(name) = first(block, "Name").and_then(|n| B64.decode(n).ok()) else {
            continue;
        };
        let name = String::from_utf8_lossy(&name).into_owned();
        let mut it = name.splitn(3, '-');
        let (Some(bn), Some(part), Some(md5)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        if bn != nonce {
            continue;
        }
        let size = first(block, "Size").and_then(|s| s.parse().ok()).unwrap_or(0);
        if let Ok(part) = part.parse() {
            parts.push((part, md5.to_string(), size));
        }
    }
    Ok(parts)
}

async fn list_parts(az: &Azure, key: &str, upload: &str) -> S3Result {
    let up = parse_upload(upload)?;
    let mut parts = uncommitted(az, key, &up.n).await?;
    parts.sort();
    parts.dedup_by_key(|p| p.0);
    let body: String = parts
        .iter()
        .map(|(n, md5, size)| {
            format!("<Part><PartNumber>{n}</PartNumber><ETag>&quot;{md5}&quot;</ETag><Size>{size}</Size></Part>")
        })
        .collect();
    Ok(xml(
        StatusCode::OK,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListPartsResult><Bucket>{}</Bucket><Key>{}</Key><UploadId>{}</UploadId><IsTruncated>false</IsTruncated>{body}</ListPartsResult>",
            esc(&az.container),
            esc(key),
            esc(upload)
        ),
    ))
}

async fn complete(az: &Azure, key: &str, upload: &str, body: &[u8]) -> S3Result {
    let up = parse_upload(upload)?;
    let text = String::from_utf8_lossy(body);
    let mut wanted: Vec<(u32, String)> = Vec::new();
    for part in elements(&text, "Part") {
        let n = first(part, "PartNumber").and_then(|n| n.trim().parse().ok());
        let etag = first(part, "ETag").map(|e| unescape(e).trim_matches('"').to_string());
        match (n, etag) {
            (Some(n), Some(e)) => wanted.push((n, e)),
            _ => return Err(S3Error::new(StatusCode::BAD_REQUEST, "MalformedXML", "bad Part")),
        }
    }
    if wanted.is_empty() {
        return Err(S3Error::new(StatusCode::BAD_REQUEST, "MalformedXML", "no parts"));
    }
    wanted.sort_by_key(|p| p.0);
    let have = uncommitted(az, key, &up.n).await?;
    let last = wanted.len() - 1;
    let mut list = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><BlockList>");
    for (i, (n, etag)) in wanted.iter().enumerate() {
        let Some((_, _, size)) = have.iter().find(|(pn, md5, _)| pn == n && md5 == etag) else {
            return Err(S3Error::new(
                StatusCode::BAD_REQUEST,
                "InvalidPart",
                format!("part {n} was not uploaded with that ETag"),
            ));
        };
        if i < last && *size < MIN_PART {
            return Err(S3Error::new(
                StatusCode::BAD_REQUEST,
                "EntityTooSmall",
                "Your proposed upload is smaller than the minimum allowed object size.",
            ));
        }
        list.push_str(&format!("<Latest>{}</Latest>", block_id(&up.n, *n, etag)));
    }
    list.push_str("</BlockList>");
    let mut call = Call::new("PUT", Some(key))
        .query("comp", "blocklist")
        .body(Bytes::from(list));
    for (k, v) in up.h {
        call = call.header(k, v);
    }
    let resp = az.send(call).await?;
    if !resp.status().is_success() {
        return Err(azure_error(resp).await);
    }
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim_matches('"')
        .to_string();
    let mut out = xml(
        StatusCode::OK,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><CompleteMultipartUploadResult><Bucket>{}</Bucket><Key>{}</Key><ETag>&quot;{}&quot;</ETag></CompleteMultipartUploadResult>",
            esc(&az.container),
            esc(key),
            esc(&etag)
        ),
    );
    copy(&resp, &mut out, "etag", "etag");
    Ok(out)
}

fn copy(from: &reqwest::Response, to: &mut Response<Body>, src: &str, dst: &'static str) {
    if let Some(v) = from.headers().get(src) {
        to.headers_mut().insert(dst, v.clone());
    }
}

fn empty(status: StatusCode) -> Response<Body> {
    let mut r = Response::new(Full::new(Bytes::new()).map_err(|e| match e {}).boxed_unsync());
    *r.status_mut() = status;
    r
}

fn xml(status: StatusCode, body: String) -> Response<Body> {
    let mut r = Response::new(Full::new(Bytes::from(body)).map_err(|e| match e {}).boxed_unsync());
    *r.status_mut() = status;
    r.headers_mut()
        .insert("content-type", "application/xml".parse().expect("valid header"));
    r
}

/// The text of each `<name>…</name>` element (no attributes, no nesting of
/// equal names, as in Azure's and S3's answers).
fn elements<'a>(xml: &'a str, name: &str) -> impl Iterator<Item = &'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let mut rest = xml;
    std::iter::from_fn(move || {
        let start = rest.find(&open)? + open.len();
        let end = start + rest[start..].find(&close)?;
        let text = &rest[start..end];
        rest = &rest[end + close.len()..];
        Some(text)
    })
}

fn first<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    elements(xml, name).next()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn unhex(s: &str) -> Option<String> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect();
    String::from_utf8(bytes?).ok()
}

/// `2026-12-08T00:15:31.000Z`.
fn iso8601(t: std::time::SystemTime) -> String {
    let secs = t
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let s = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.000Z",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(unhex(&sigv4::hex(b"workerd-r2")).as_deref(), Some("workerd-r2"));
        assert_eq!(
            iso8601(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_704_067_200)),
            "2024-01-01T00:00:00.000Z"
        );
        let id = block_id("0123456789abcdef", 7, &"a".repeat(32));
        assert_eq!(id.len(), block_id("0123456789abcdef", 10_000, &"b".repeat(32)).len());
        assert_eq!(unescape(&esc("a<&>\"'")), "a<&>\"'");
    }
}
