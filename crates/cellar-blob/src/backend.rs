//! Storage behind the R2 binding. S3 today; Azure Blob can implement the
//! same trait later (it has native string-prefix listing and conditional
//! writes, which is what this needs).

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use base64::Engine as _;
use bytes::Bytes;
use futures::stream::BoxStream;
use hyper::body::{Body, Frame, SizeHint};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::sync::mpsc;

/// Upload body handed to a backend. A channel (rather than a boxed stream)
/// so it is `Sync`, which the AWS SDK requires.
pub struct BodyIn {
    pub rx: mpsc::Receiver<io::Result<Bytes>>,
    pub len: u64,
}

impl Body for BodyIn {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        self.rx.poll_recv(cx).map(|o| o.map(|r| r.map(Frame::data)))
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.len)
    }
}

pub type BodyOut = BoxStream<'static, io::Result<Bytes>>;

#[derive(Debug, Clone)]
pub struct ObjectMeta {
    pub key: String,
    pub size: u64,
    /// Unquoted.
    pub etag: String,
    pub uploaded_ms: u64,
    /// `None` when the backend did not fetch it (plain listings).
    pub http: Option<HttpFields>,
    pub custom: Option<Vec<Record>>,
}

pub struct GetResult {
    pub meta: ObjectMeta,
    /// `Content-Range` of a ranged read.
    pub content_range: Option<String>,
    pub body: BodyOut,
}

#[derive(Debug, Clone)]
pub enum WriteCond {
    Always,
    IfAbsent,
    IfMatch(String),
}

#[derive(Debug, Default, Clone)]
pub struct ListParams {
    pub prefix: String,
    pub delimiter: Option<String>,
    pub start_after: Option<String>,
    pub cursor: Option<String>,
    pub limit: u32,
}

#[derive(Debug, Default)]
pub struct ListPage {
    pub objects: Vec<ObjectMeta>,
    pub prefixes: Vec<String>,
    pub cursor: Option<String>,
}

#[derive(Debug)]
pub enum BackendError {
    NotFound,
    PreconditionFailed,
    InvalidRange,
    NoSuchUpload,
    InvalidPart,
    EntityTooSmall,
    BadDigest,
    /// The store rejects this key (e.g. RustFS/MinIO refuse `..` segments).
    InvalidKey,
    Other(anyhow::Error),
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
/// R2-style HTTP metadata; KV leaves it empty.
pub struct HttpFields {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_disposition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_encoding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<String>,
    #[serde(
        default,
        deserialize_with = "opt_u64",
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_expiry: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Record {
    pub k: String,
    pub v: String,
}

/// capnp JSON encodes 64-bit ints as strings; accept both.
pub fn opt_u64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum N {
        Num(u64),
        Str(String),
    }
    match Option::<N>::deserialize(d)? {
        None => Ok(None),
        Some(N::Num(n)) => Ok(Some(n)),
        Some(N::Str(s)) => s.parse().map(Some).map_err(serde::de::Error::custom),
    }
}

pub type BResult<T> = Result<T, BackendError>;

pub trait Backend: Send + Sync + 'static {
    fn head(
        &self,
        bucket: &str,
        key: &str,
    ) -> impl Future<Output = BResult<Option<ObjectMeta>>> + Send;
    /// `range` is an HTTP Range header value; `if_match` guards against the
    /// object changing between a precondition check and the read.
    fn get(
        &self,
        bucket: &str,
        key: &str,
        range: Option<String>,
        if_match: Option<String>,
    ) -> impl Future<Output = BResult<GetResult>> + Send;
    #[allow(clippy::too_many_arguments)]
    fn put(
        &self,
        bucket: &str,
        key: &str,
        body: BodyIn,
        http: HttpFields,
        custom: Vec<Record>,
        md5_b64: Option<String>,
        cond: WriteCond,
    ) -> impl Future<Output = BResult<ObjectMeta>> + Send;
    fn delete(&self, bucket: &str, key: &str) -> impl Future<Output = BResult<()>> + Send;
    fn list(
        &self,
        bucket: &str,
        params: ListParams,
    ) -> impl Future<Output = BResult<ListPage>> + Send;
    fn create_multipart(
        &self,
        bucket: &str,
        key: &str,
        http: HttpFields,
        custom: Vec<Record>,
    ) -> impl Future<Output = BResult<String>> + Send;
    fn upload_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        part: u32,
        body: BodyIn,
    ) -> impl Future<Output = BResult<String>> + Send;
    fn complete_multipart(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        parts: Vec<(u32, String)>,
    ) -> impl Future<Output = BResult<ObjectMeta>> + Send;
    fn abort_multipart(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
    ) -> impl Future<Output = BResult<()>> + Send;
}

/// R2 metadata that has no native object-store field (custom metadata keys
/// are arbitrary strings, which neither S3 nor Azure metadata keys allow),
/// stored as one base64url JSON value under [`META_KEY`]. The key has no
/// '-' or '_' so it is valid on S3, Azure, and through proxies.
pub const META_KEY: &str = "r2meta";

#[derive(Debug, Default, Serialize, Deserialize)]
struct PackedMeta {
    #[serde(default, rename = "c", skip_serializing_if = "Vec::is_empty")]
    custom: Vec<(String, String)>,
    #[serde(default, rename = "e", skip_serializing_if = "Option::is_none")]
    cache_expiry: Option<u64>,
}

pub fn pack_meta(custom: &[Record], cache_expiry: Option<u64>) -> Option<String> {
    if custom.is_empty() && cache_expiry.is_none() {
        return None;
    }
    let packed = PackedMeta {
        custom: custom.iter().map(|r| (r.k.clone(), r.v.clone())).collect(),
        cache_expiry,
    };
    Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&packed).ok()?))
}

/// Returns (custom fields, cache expiry). Garbage decodes as empty.
pub fn unpack_meta(v: Option<&str>) -> (Vec<Record>, Option<u64>) {
    let packed: PackedMeta = v
        .and_then(|v| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(v)
                .ok()
        })
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    (
        packed
            .custom
            .into_iter()
            .map(|(k, v)| Record { k, v })
            .collect(),
        packed.cache_expiry,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_roundtrip() {
        let custom = vec![Record {
            k: "Hello-World".into(),
            v: "ünïcode ✓".into(),
        }];
        let packed = pack_meta(&custom, Some(42)).unwrap();
        assert!(packed.is_ascii());
        assert_eq!(unpack_meta(Some(&packed)), (custom, Some(42)));
        assert_eq!(pack_meta(&[], None), None);
        assert_eq!(unpack_meta(Some("!!garbage")), (vec![], None));
    }
}
