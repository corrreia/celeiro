//! workerd's internal R2 binding protocol (see workerd `src/workerd/api/r2-api.capnp`
//! and `r2-rpc.c++`).
//!
//! - head/get/list: `GET` with the request JSON in the `cf-r2-request` header.
//! - everything else: `PUT` whose body is `<request JSON><value bytes>`, with the
//!   JSON length in `cf-r2-metadata-size`.
//! - responses: `cf-r2-metadata-size: N`, body = N bytes of JSON then the value.
//! - errors: status + `cf-r2-error: {"version":1,"v4code":..,"message":..}`.
//!
//! capnp's JSON codec encodes 64-bit integers as strings, so those accept both.

use serde::{Deserialize, Deserializer, Serialize};

pub const HEADER_REQUEST: &str = "cf-r2-request";
pub const HEADER_METADATA_SIZE: &str = "cf-r2-metadata-size";
pub const HEADER_ERROR: &str = "cf-r2-error";

pub const MAX_LIST_KEYS: u32 = 1000;
pub const MAX_KEY_SIZE: usize = 1024;

#[derive(Debug, Deserialize)]
#[serde(tag = "method", rename_all = "camelCase")]
pub enum R2Request {
    Head(HeadRequest),
    Get(GetRequest),
    Put(PutRequest),
    List(ListRequest),
    Delete(DeleteRequest),
    CreateMultipartUpload(CreateMultipartRequest),
    UploadPart(UploadPartRequest),
    CompleteMultipartUpload(CompleteMultipartRequest),
    AbortMultipartUpload(AbortMultipartRequest),
    // Bucket admin methods exist in the schema but aren't reachable from a bucket binding.
    #[serde(other)]
    Unsupported,
}

#[derive(Debug, Deserialize)]
pub struct HeadRequest {
    pub object: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetRequest {
    pub object: String,
    pub range: Option<Range>,
    pub range_header: Option<String>,
    pub only_if: Option<Conditional>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub struct Range {
    #[serde(default, deserialize_with = "opt_u64", skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
    #[serde(default, deserialize_with = "opt_u64", skip_serializing_if = "Option::is_none")]
    pub length: Option<u64>,
    #[serde(default, deserialize_with = "opt_u64", skip_serializing_if = "Option::is_none")]
    pub suffix: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Etag {
    Strong { value: String },
    Weak { value: String },
    Wildcard,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conditional {
    pub etag_matches: Option<Vec<Etag>>,
    pub etag_does_not_match: Option<Vec<Etag>>,
    #[serde(default, deserialize_with = "opt_u64")]
    pub uploaded_before: Option<u64>,
    #[serde(default, deserialize_with = "opt_u64")]
    pub uploaded_after: Option<u64>,
    #[serde(default)]
    pub seconds_granularity: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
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
    #[serde(default, deserialize_with = "opt_u64", skip_serializing_if = "Option::is_none")]
    pub cache_expiry: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Record {
    pub k: String,
    pub v: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutRequest {
    pub object: String,
    #[serde(default)]
    pub custom_fields: Vec<Record>,
    #[serde(default)]
    pub http_fields: HttpFields,
    pub only_if: Option<Conditional>,
    /// base64, unlike the other digests.
    pub md5: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListRequest {
    pub limit: Option<u32>,
    pub prefix: Option<String>,
    pub cursor: Option<String>,
    pub delimiter: Option<String>,
    pub start_after: Option<String>,
    /// 0 = httpMetadata, 1 = customMetadata
    #[serde(default)]
    pub include: Vec<u16>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum DeleteRequest {
    One { object: String },
    Many { objects: Vec<String> },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateMultipartRequest {
    pub object: String,
    #[serde(default)]
    pub custom_fields: Vec<Record>,
    #[serde(default)]
    pub http_fields: HttpFields,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadPartRequest {
    pub object: String,
    pub upload_id: String,
    pub part_number: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteMultipartRequest {
    pub object: String,
    pub upload_id: String,
    pub parts: Vec<PublishedPart>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PublishedPart {
    pub etag: String,
    pub part: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbortMultipartRequest {
    pub object: String,
    pub upload_id: String,
}

/// R2HeadResponse: describes one object.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectResponse {
    pub name: String,
    pub version: String,
    pub size: u64,
    pub etag: String,
    pub uploaded: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_fields: Option<HttpFields>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_fields: Option<Vec<Record>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<Range>,
    pub checksums: Checksums,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Checksums {
    #[serde(rename = "0", skip_serializing_if = "Option::is_none")]
    pub md5: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListResponse {
    pub objects: Vec<ObjectResponse>,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub delimited_prefixes: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateMultipartResponse {
    pub upload_id: String,
}

#[derive(Debug, Serialize)]
pub struct UploadPartResponse {
    pub etag: String,
}

/// An error as workerd expects it. `v4code`s match R2's public error codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct R2Error {
    pub status: u16,
    pub v4code: u32,
    pub message: String,
}

impl R2Error {
    fn new(status: u16, v4code: u32, message: impl Into<String>) -> Self {
        Self { status, v4code, message: message.into() }
    }
    pub fn internal() -> Self {
        Self::new(500, 10001, "We encountered an internal error. Please try again.")
    }
    pub fn no_such_key() -> Self {
        Self::new(404, 10007, "The specified key does not exist.")
    }
    pub fn entity_too_small() -> Self {
        Self::new(400, 10011, "Your proposed upload is smaller than the minimum allowed object size.")
    }
    pub fn invalid_object_name() -> Self {
        Self::new(400, 10020, "The specified object name is not valid.")
    }
    pub fn invalid_max_keys() -> Self {
        Self::new(400, 10022, "MaxKeys params must be positive integer <= 1000.")
    }
    pub fn no_such_upload() -> Self {
        Self::new(400, 10024, "The specified multipart upload does not exist.")
    }
    pub fn invalid_part() -> Self {
        Self::new(400, 10025, "One or more of the specified parts could not be found.")
    }
    pub fn invalid_argument(msg: impl Into<String>) -> Self {
        Self::new(400, 10029, msg)
    }
    pub fn precondition_failed() -> Self {
        Self::new(412, 10031, "At least one of the pre-conditions you specified did not hold.")
    }
    pub fn bad_digest() -> Self {
        Self::new(400, 10037, "The MD5 checksum you specified did not match what we received.")
    }
    pub fn invalid_range() -> Self {
        Self::new(416, 10039, "The requested range is not satisfiable")
    }
    pub fn unsupported(what: &str) -> Self {
        Self::new(501, 10001, format!("cellar does not support {what} yet"))
    }

    pub fn header_json(&self) -> String {
        serde_json::json!({ "version": 1, "v4code": self.v4code, "message": self.message }).to_string()
    }
}

fn opt_u64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_workerd_requests() {
        let r: R2Request = serde_json::from_str(
            r#"{"version":1,"method":"get","object":"a/b","range":{"offset":"5","length":"10"},
                "onlyIf":{"etagMatches":[{"value":"abc","type":"strong"}],"uploadedBefore":"1700000000000"}}"#,
        )
        .unwrap();
        let R2Request::Get(g) = r else { panic!() };
        assert_eq!(g.range, Some(Range { offset: Some(5), length: Some(10), suffix: None }));
        let c = g.only_if.unwrap();
        assert_eq!(c.etag_matches.unwrap(), vec![Etag::Strong { value: "abc".into() }]);
        assert_eq!(c.uploaded_before, Some(1_700_000_000_000));

        let r: R2Request = serde_json::from_str(r#"{"version":1,"method":"delete","objects":["a","b"]}"#).unwrap();
        assert!(matches!(r, R2Request::Delete(DeleteRequest::Many { .. })));
        let r: R2Request = serde_json::from_str(r#"{"version":1,"method":"delete","object":"a"}"#).unwrap();
        assert!(matches!(r, R2Request::Delete(DeleteRequest::One { .. })));

        let r: R2Request = serde_json::from_str(
            r#"{"version":1,"method":"put","object":"k","customFields":[{"k":"a","v":"1"}],
                "httpFields":{"contentType":"text/plain","cacheExpiry":"123"},"onlyIf":{"etagDoesNotMatch":[{"type":"wildcard"}]}}"#,
        )
        .unwrap();
        let R2Request::Put(p) = r else { panic!() };
        assert_eq!(p.http_fields.cache_expiry, Some(123));
        assert_eq!(p.custom_fields[0].k, "a");

        let r: R2Request = serde_json::from_str(r#"{"version":1,"method":"listBucket"}"#).unwrap();
        assert!(matches!(r, R2Request::Unsupported));
    }
}
