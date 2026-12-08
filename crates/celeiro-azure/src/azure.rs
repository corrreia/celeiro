//! A minimal Azure Blob client: just the calls the S3 gateway needs, signed
//! with the account's Shared Key or carrying a SAS token.

use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use bytes::Bytes;
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Azure Storage REST version the requests are written for.
const API_VERSION: &str = "2023-11-03";

#[derive(Debug, Clone)]
pub struct AzureConfig {
    /// Storage account name.
    pub account: String,
    /// Container holding everything (the S3 "bucket").
    pub container: String,
    /// Blob endpoint. Defaults to `https://<account>.blob.core.windows.net`;
    /// for Azurite, `http://127.0.0.1:10000/devstoreaccount1`.
    pub endpoint: Option<String>,
    /// Base64 account key (Shared Key auth).
    pub key: Option<String>,
    /// SAS token (`sv=...&sig=...`), instead of a key.
    pub sas: Option<String>,
}

enum Auth {
    Key(Vec<u8>),
    Sas(String),
}

pub struct Azure {
    http: reqwest::Client,
    /// Endpoint without a trailing slash.
    base: String,
    account: String,
    pub container: String,
    auth: Auth,
}

/// One request to send: method, blob key (None for the container), query
/// pairs (decoded), extra headers and body.
pub struct Call<'a> {
    pub method: &'a str,
    pub blob: Option<&'a str>,
    pub query: Vec<(&'a str, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl<'a> Call<'a> {
    pub fn new(method: &'a str, blob: Option<&'a str>) -> Self {
        Self {
            method,
            blob,
            query: Vec::new(),
            headers: Vec::new(),
            body: Bytes::new(),
        }
    }
    pub fn query(mut self, k: &'a str, v: impl Into<String>) -> Self {
        self.query.push((k, v.into()));
        self
    }
    pub fn header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into().to_ascii_lowercase(), v.into()));
        self
    }
    pub fn body(mut self, body: Bytes) -> Self {
        self.body = body;
        self
    }
}

impl Azure {
    pub fn new(cfg: &AzureConfig) -> Result<Self> {
        let auth = match (&cfg.key, &cfg.sas) {
            (Some(k), _) => Auth::Key(B64.decode(k.trim()).context("Azure key is not base64")?),
            (None, Some(s)) => Auth::Sas(s.trim().trim_start_matches('?').to_string()),
            (None, None) => bail!("set an Azure account key or a SAS token"),
        };
        let base = cfg
            .endpoint
            .clone()
            .unwrap_or_else(|| format!("https://{}.blob.core.windows.net", cfg.account))
            .trim_end_matches('/')
            .to_string();
        Ok(Self {
            http: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .build()?,
            base,
            account: cfg.account.clone(),
            container: cfg.container.clone(),
            auth,
        })
    }

    pub async fn send(&self, call: Call<'_>) -> Result<reqwest::Response> {
        let mut path = format!("/{}", encode(&self.container, false));
        if let Some(blob) = call.blob {
            path.push('/');
            path.push_str(&encode(blob, false));
        }
        let mut query: Vec<String> = call
            .query
            .iter()
            .map(|(k, v)| format!("{}={}", encode(k, true), encode(v, true)))
            .collect();
        if let Auth::Sas(sas) = &self.auth {
            query.push(sas.clone());
        }
        let url = if query.is_empty() {
            format!("{}{path}", self.base)
        } else {
            format!("{}{path}?{}", self.base, query.join("&"))
        };

        let mut headers = call.headers;
        headers.push(("x-ms-date".into(), httpdate::fmt_http_date(SystemTime::now())));
        headers.push(("x-ms-version".into(), API_VERSION.into()));
        if let Auth::Key(key) = &self.auth {
            // The canonical resource uses the path as sent, under the account:
            // /<account>/<container>/<blob> (Azurite's path holds the account too).
            let url_path = url
                .split_once("://")
                .and_then(|(_, r)| r.find('/').map(|i| &r[i..]))
                .unwrap_or("/");
            let url_path = url_path.split('?').next().unwrap_or("/");
            let sig = shared_key_signature(
                key,
                &self.account,
                call.method,
                url_path,
                &call.query,
                &headers,
                call.body.len(),
            );
            headers.push(("authorization".into(), format!("SharedKey {}:{sig}", self.account)));
        }

        let method = reqwest::Method::from_bytes(call.method.as_bytes())?;
        let mut req = self.http.request(method, &url);
        for (k, v) in &headers {
            req = req.header(k, v);
        }
        if call.method == "PUT" || !call.body.is_empty() {
            req = req.body(call.body);
        }
        Ok(req.send().await?)
    }
}

/// Shared Key signature over the request (Azure's "Blob, Queue and File
/// services" string-to-sign).
fn shared_key_signature(
    key: &[u8],
    account: &str,
    method: &str,
    url_path: &str,
    query: &[(&str, String)],
    headers: &[(String, String)],
    body_len: usize,
) -> String {
    let h = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    let length = if body_len == 0 {
        String::new()
    } else {
        body_len.to_string()
    };
    let mut ms: Vec<(String, String)> = headers
        .iter()
        .filter(|(k, _)| k.starts_with("x-ms-"))
        .map(|(k, v)| (k.clone(), v.trim().to_string()))
        .collect();
    ms.sort();
    let canonical_headers: String = ms.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let mut q: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect();
    q.sort();
    let mut resource = format!("/{account}{url_path}");
    for (k, v) in &q {
        resource.push_str(&format!("\n{k}:{v}"));
    }
    let to_sign = format!(
        "{method}\n{}\n{}\n{length}\n{}\n{}\n\n{}\n{}\n{}\n{}\n{}\n{canonical_headers}{resource}",
        h("content-encoding"),
        h("content-language"),
        h("content-md5"),
        h("content-type"),
        h("if-modified-since"),
        h("if-match"),
        h("if-none-match"),
        h("if-unmodified-since"),
        h("range"),
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("hmac accepts any key");
    mac.update(to_sign.as_bytes());
    B64.encode(mac.finalize().into_bytes())
}

/// Percent-encodes all but unreserved characters (and `/` unless `slash`).
pub fn encode(value: &str, slash: bool) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) || (b == b'/' && !slash) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The canonical form Azure documents: empty standard headers, sorted
    /// x-ms headers, the resource with sorted lowercase query parameters.
    #[test]
    fn signature_layout() {
        let headers = vec![
            ("x-ms-version".to_string(), API_VERSION.to_string()),
            ("x-ms-date".to_string(), "Mon, 01 Jan 2024 00:00:00 GMT".to_string()),
            ("content-type".to_string(), "text/plain".to_string()),
        ];
        let a = shared_key_signature(b"k", "acct", "PUT", "/c/b", &[("comp", "block".into())], &headers, 3);
        let b = shared_key_signature(b"k", "acct", "PUT", "/c/b", &[("comp", "block".into())], &headers, 4);
        assert_ne!(a, b, "length is signed");
        assert_eq!(encode("a b/c+d", false), "a%20b/c%2Bd");
        assert_eq!(encode("a/b", true), "a%2Fb");
    }
}
