//! Bindings on S3: one object = one S3 object at `<prefix><root>/<bucket>/<key>`
//! (root is `r2` or `kv`), so data stays readable by any S3 tool. HTTP
//! metadata uses native S3 headers; custom metadata is packed into one
//! user-metadata value.

use std::io;

use anyhow::anyhow;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::{
    BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
};
use aws_sdk_s3::error::{DisplayErrorContext, ProvideErrorMetadata, SdkError};
use aws_sdk_s3::primitives::{ByteStream, DateTime};
use aws_sdk_s3::types::{CompletedMultipartUpload, CompletedPart};
use cellar_storage::S3Args;
use futures::StreamExt;

use crate::backend::*;

pub struct S3Backend {
    client: Client,
    bucket: String,
    prefix: String,
}

impl S3Backend {
    /// `root` separates binding types in the bucket, e.g. `r2` or `kv`.
    pub fn new(args: &S3Args, root: &str) -> Self {
        let mut cfg = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new(args.region.clone()))
            .credentials_provider(Credentials::new(
                &args.access_key_id,
                &args.secret_access_key,
                None,
                None,
                "cellar",
            ))
            // Trailing CRC checksums are not supported by every S3-compatible store.
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired);
        if let Some(endpoint) = &args.endpoint {
            cfg = cfg.endpoint_url(endpoint).force_path_style(true);
        }
        let prefix = match args.prefix.trim_matches('/') {
            "" => format!("{root}/"),
            p => format!("{p}/{root}/"),
        };
        Self {
            client: Client::from_conf(cfg.build()),
            bucket: args.bucket.clone(),
            prefix,
        }
    }

    fn base(&self, bucket: &str) -> String {
        format!("{}{bucket}/", self.prefix)
    }

    fn key(&self, bucket: &str, key: &str) -> String {
        format!("{}{bucket}/{key}", self.prefix)
    }
}

fn unquote(etag: Option<&str>) -> String {
    etag.unwrap_or_default().trim_matches('"').to_string()
}

fn millis(t: Option<&DateTime>) -> u64 {
    t.and_then(|t| t.to_millis().ok())
        .map(|m| m.max(0) as u64)
        .unwrap_or(0)
}

fn http_fields(
    content_type: Option<&str>,
    content_language: Option<&str>,
    content_disposition: Option<&str>,
    content_encoding: Option<&str>,
    cache_control: Option<&str>,
    cache_expiry: Option<u64>,
) -> HttpFields {
    let s = |v: Option<&str>| v.map(str::to_string);
    HttpFields {
        content_type: s(content_type),
        content_language: s(content_language),
        content_disposition: s(content_disposition),
        content_encoding: s(content_encoding),
        cache_control: s(cache_control),
        cache_expiry,
    }
}

fn map_err<E: ProvideErrorMetadata + std::error::Error + Send + Sync + 'static>(
    e: SdkError<E, aws_sdk_s3::config::http::HttpResponse>,
) -> BackendError {
    let status = e.raw_response().map(|r| r.status().as_u16());
    let code = e.code().map(str::to_string);
    let message = e.message().unwrap_or_default().to_ascii_lowercase();
    match (status, code.as_deref()) {
        (_, Some("XMinioInvalidObjectName" | "KeyTooLongError")) => BackendError::InvalidKey,
        (_, Some("InvalidArgument"))
            if message.contains("object key") || message.contains("object name") =>
        {
            BackendError::InvalidKey
        }
        (_, Some("NoSuchUpload")) => BackendError::NoSuchUpload,
        (_, Some("InvalidPart" | "InvalidPartOrder")) => BackendError::InvalidPart,
        (_, Some("EntityTooSmall")) => BackendError::EntityTooSmall,
        (_, Some("BadDigest" | "InvalidDigest")) => BackendError::BadDigest,
        (_, Some("NoSuchKey")) | (Some(404), _) => BackendError::NotFound,
        // 409 = concurrent conditional writes on AWS: someone else won.
        (Some(412 | 409), _) => BackendError::PreconditionFailed,
        (Some(416), _) => BackendError::InvalidRange,
        _ => BackendError::Other(anyhow!("{}", DisplayErrorContext(e))),
    }
}

fn byte_stream(body: BodyIn) -> ByteStream {
    ByteStream::from_body_1_x(body)
}

impl Backend for S3Backend {
    async fn head(&self, bucket: &str, key: &str) -> BResult<Option<ObjectMeta>> {
        match self
            .client
            .head_object()
            .bucket(&self.bucket)
            .key(self.key(bucket, key))
            .send()
            .await
        {
            Ok(o) => {
                let (custom, expiry) = unpack_meta(
                    o.metadata()
                        .and_then(|m| m.get(META_KEY))
                        .map(String::as_str),
                );
                Ok(Some(ObjectMeta {
                    key: key.to_string(),
                    size: o.content_length().unwrap_or(0).max(0) as u64,
                    etag: unquote(o.e_tag()),
                    uploaded_ms: millis(o.last_modified()),
                    http: Some(http_fields(
                        o.content_type(),
                        o.content_language(),
                        o.content_disposition(),
                        o.content_encoding(),
                        o.cache_control(),
                        expiry,
                    )),
                    custom: Some(custom),
                }))
            }
            Err(e) => match map_err(e) {
                BackendError::NotFound => Ok(None),
                e => Err(e),
            },
        }
    }

    async fn get(
        &self,
        bucket: &str,
        key: &str,
        range: Option<String>,
        if_match: Option<String>,
    ) -> BResult<GetResult> {
        let o = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(self.key(bucket, key))
            .set_range(range)
            .set_if_match(if_match.map(|e| format!("\"{e}\"")))
            .send()
            .await
            .map_err(map_err)?;
        let (custom, expiry) = unpack_meta(
            o.metadata()
                .and_then(|m| m.get(META_KEY))
                .map(String::as_str),
        );
        let content_range = o.content_range().map(str::to_string);
        let size = match content_range.as_deref().and_then(|r| r.rsplit_once('/')) {
            Some((_, total)) => total.parse().unwrap_or(0),
            None => o.content_length().unwrap_or(0).max(0) as u64,
        };
        let meta = ObjectMeta {
            key: key.to_string(),
            size,
            etag: unquote(o.e_tag()),
            uploaded_ms: millis(o.last_modified()),
            http: Some(http_fields(
                o.content_type(),
                o.content_language(),
                o.content_disposition(),
                o.content_encoding(),
                o.cache_control(),
                expiry,
            )),
            custom: Some(custom),
        };
        let body = futures::stream::unfold(o.body, |mut b| async move {
            b.next().await.map(|r| (r.map_err(io::Error::other), b))
        })
        .boxed();
        Ok(GetResult {
            meta,
            content_range,
            body,
        })
    }

    async fn put(
        &self,
        bucket: &str,
        key: &str,
        body: BodyIn,
        http: HttpFields,
        custom: Vec<Record>,
        md5_b64: Option<String>,
        cond: WriteCond,
    ) -> BResult<ObjectMeta> {
        let size = body.len;
        let (if_match, if_none_match) = match cond {
            WriteCond::Always => (None, None),
            WriteCond::IfAbsent => (None, Some("*".to_string())),
            WriteCond::IfMatch(e) => (Some(format!("\"{e}\"")), None),
        };
        let o = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(self.key(bucket, key))
            .content_length(size as i64)
            .body(byte_stream(body))
            .set_content_md5(md5_b64)
            .set_content_type(http.content_type.clone())
            .set_content_language(http.content_language.clone())
            .set_content_disposition(http.content_disposition.clone())
            .set_content_encoding(http.content_encoding.clone())
            .set_cache_control(http.cache_control.clone())
            .set_metadata(
                pack_meta(&custom, http.cache_expiry).map(|v| [(META_KEY.to_string(), v)].into()),
            )
            .set_if_match(if_match)
            .set_if_none_match(if_none_match)
            .customize()
            // The body is a stream, so it can't be hashed up front for SigV4.
            .disable_payload_signing()
            .send()
            .await
            .map_err(map_err)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Ok(ObjectMeta {
            key: key.to_string(),
            size,
            etag: unquote(o.e_tag()),
            uploaded_ms: now,
            http: Some(http),
            custom: Some(custom),
        })
    }

    async fn delete(&self, bucket: &str, key: &str) -> BResult<()> {
        match self
            .client
            .delete_object()
            .bucket(&self.bucket)
            .key(self.key(bucket, key))
            .send()
            .await
            .map_err(map_err)
        {
            Ok(_) | Err(BackendError::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn list(&self, bucket: &str, p: ListParams) -> BResult<ListPage> {
        let base = self.base(bucket);
        let o = self
            .client
            .list_objects_v2()
            .bucket(&self.bucket)
            .prefix(format!("{base}{}", p.prefix))
            .set_delimiter(p.delimiter)
            .set_start_after(p.start_after.map(|s| format!("{base}{s}")))
            .set_continuation_token(p.cursor)
            .max_keys(p.limit as i32)
            .send()
            .await
            .map_err(map_err)?;
        let strip = |k: &str| k.strip_prefix(&base).unwrap_or(k).to_string();
        Ok(ListPage {
            objects: o
                .contents()
                .iter()
                .map(|c| ObjectMeta {
                    key: strip(c.key().unwrap_or_default()),
                    size: c.size().unwrap_or(0).max(0) as u64,
                    etag: unquote(c.e_tag()),
                    uploaded_ms: millis(c.last_modified()),
                    http: None,
                    custom: None,
                })
                .collect(),
            prefixes: o
                .common_prefixes()
                .iter()
                .filter_map(|c| c.prefix())
                .map(strip)
                .collect(),
            cursor: if o.is_truncated() == Some(true) {
                o.next_continuation_token().map(str::to_string)
            } else {
                None
            },
        })
    }

    async fn create_multipart(
        &self,
        bucket: &str,
        key: &str,
        http: HttpFields,
        custom: Vec<Record>,
    ) -> BResult<String> {
        let o = self
            .client
            .create_multipart_upload()
            .bucket(&self.bucket)
            .key(self.key(bucket, key))
            .set_content_type(http.content_type)
            .set_content_language(http.content_language)
            .set_content_disposition(http.content_disposition)
            .set_content_encoding(http.content_encoding)
            .set_cache_control(http.cache_control)
            .set_metadata(
                pack_meta(&custom, http.cache_expiry).map(|v| [(META_KEY.to_string(), v)].into()),
            )
            .send()
            .await
            .map_err(map_err)?;
        o.upload_id()
            .map(str::to_string)
            .ok_or_else(|| BackendError::Other(anyhow!("no upload id returned")))
    }

    async fn upload_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        part: u32,
        body: BodyIn,
    ) -> BResult<String> {
        let len = body.len;
        let o = self
            .client
            .upload_part()
            .bucket(&self.bucket)
            .key(self.key(bucket, key))
            .upload_id(upload_id)
            .part_number(part as i32)
            .content_length(len as i64)
            .body(byte_stream(body))
            .customize()
            .disable_payload_signing()
            .send()
            .await
            .map_err(map_err)?;
        Ok(unquote(o.e_tag()))
    }

    async fn complete_multipart(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        mut parts: Vec<(u32, String)>,
    ) -> BResult<ObjectMeta> {
        parts.sort_by_key(|(n, _)| *n);
        let parts = parts
            .into_iter()
            .map(|(n, etag)| {
                CompletedPart::builder()
                    .part_number(n as i32)
                    .e_tag(format!("\"{}\"", etag.trim_matches('"')))
                    .build()
            })
            .collect();
        self.client
            .complete_multipart_upload()
            .bucket(&self.bucket)
            .key(self.key(bucket, key))
            .upload_id(upload_id)
            .multipart_upload(
                CompletedMultipartUpload::builder()
                    .set_parts(Some(parts))
                    .build(),
            )
            .send()
            .await
            .map_err(map_err)?;
        self.head(bucket, key)
            .await?
            .ok_or(BackendError::Other(anyhow!(
                "object missing after completing upload"
            )))
    }

    async fn abort_multipart(&self, bucket: &str, key: &str, upload_id: &str) -> BResult<()> {
        match self
            .client
            .abort_multipart_upload()
            .bucket(&self.bucket)
            .key(self.key(bucket, key))
            .upload_id(upload_id)
            .send()
            .await
            .map_err(map_err)
        {
            // Aborting twice, or after completion, is a no-op in R2.
            Ok(_) | Err(BackendError::NoSuchUpload | BackendError::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }
}
