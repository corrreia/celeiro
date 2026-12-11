//! HTTP clients for the clouds' key services, as `kms.rs` calls them: Azure
//! Key Vault tokens (a client secret, Workload Identity or the VM's managed
//! identity), Google tokens found as the bucket finds them, and AWS's
//! SigV4-signed JSON APIs with the bucket's key sources.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use object_store::CredentialProvider;
use object_store::aws::{AwsAuthorizer, AwsCredential};
use object_store::gcp::{GcpCredentialProvider, GoogleCloudStorageBuilder};
use serde::Deserialize;
use tokio::sync::Mutex;

pub(crate) fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .expect("an HTTP client")
}

/// The start of an error response's body, for a message.
pub(crate) fn snippet(body: &[u8]) -> String {
    String::from_utf8_lossy(body).chars().take(300).collect()
}

/// Checks a response, mapping a 404 to None.
pub(crate) async fn found(resp: reqwest::Response, what: &str) -> Result<Option<Bytes>> {
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let body = resp.bytes().await?;
    if !status.is_success() {
        bail!("{what}: {status}: {}", snippet(&body));
    }
    Ok(Some(body))
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    /// Seconds; managed identity gives it as a string.
    #[serde(deserialize_with = "number_or_string")]
    expires_in: u64,
}

fn number_or_string<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<u64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum N {
        N(u64),
        S(String),
    }
    match N::deserialize(d)? {
        N::N(n) => Ok(n),
        N::S(s) => s.parse().map_err(serde::de::Error::custom),
    }
}

/// Google's tokens, found as the bucket finds them: Cloud Storage's client,
/// whose tokens are for the cloud-platform scope that Cloud KMS takes.
pub(crate) fn gcp_credentials(env: &dyn Fn(&str) -> Option<String>) -> Result<GcpCredentialProvider> {
    let mut b = GoogleCloudStorageBuilder::new().with_bucket_name("celeiro-secrets");
    if let Some(path) = env("GOOGLE_APPLICATION_CREDENTIALS") {
        b = b.with_service_account_path(path);
    }
    Ok(b.build().context("Google credentials")?.credentials().clone())
}

/// A call to an AWS JSON API (`x-amz-target`), signed with SigV4. Returns
/// the status and body, for the caller to read its errors.
pub(crate) async fn aws_call(
    http: &reqwest::Client,
    credentials: &Arc<dyn CredentialProvider<Credential = AwsCredential>>,
    service: &str,
    region: &str,
    endpoint: &str,
    target: &str,
    body: String,
) -> Result<(reqwest::StatusCode, Bytes)> {
    let mut req = http::Request::builder()
        .method("POST")
        .uri(format!("{}/", endpoint.trim_end_matches('/')))
        .header("content-type", "application/x-amz-json-1.1")
        .header("x-amz-target", target)
        .body(object_store::client::HttpRequestBody::from(body.clone()))?;
    let credential = credentials.get_credential().await?;
    AwsAuthorizer::new(&credential, service, region)
        .try_authorize(&mut req, None)
        .context("signing the request")?;
    let mut out = http.post(req.uri().to_string()).body(body);
    for (k, v) in req.headers() {
        out = out.header(k, v);
    }
    let resp = out.send().await?;
    let status = resp.status();
    Ok((status, resp.bytes().await?))
}

/// How Key Vault calls get their tokens.
pub enum AzureAuth {
    Secret { client_id: String, tenant_id: String, secret: String, authority: String },
    Federated { client_id: String, tenant_id: String, token_file: String, authority: String },
    ManagedIdentity { client_id: Option<String>, endpoint: String },
}

pub struct AzureKeyVault {
    url: String,
    auth: AzureAuth,
    token: Mutex<Option<(String, Instant)>>,
    http: reqwest::Client,
}

const VAULT_SCOPE: &str = "https://vault.azure.net/.default";

impl AzureKeyVault {
    /// `vault` is its name, or its host if that has a dot. Tokens from a
    /// client secret, else Workload Identity, else the VM's managed identity.
    pub(crate) fn new(vault: &str, env: &dyn Fn(&str) -> Option<String>) -> Self {
        let url = if vault.contains('.') {
            format!("https://{vault}")
        } else {
            format!("https://{vault}.vault.azure.net")
        };
        let authority = env("AZURE_AUTHORITY_HOST").unwrap_or_else(|| "https://login.microsoftonline.com".into());
        let auth = match (env("AZURE_CLIENT_ID"), env("AZURE_TENANT_ID")) {
            (Some(client_id), Some(tenant_id)) if env("AZURE_CLIENT_SECRET").is_some() => AzureAuth::Secret {
                client_id,
                tenant_id,
                secret: env("AZURE_CLIENT_SECRET").unwrap_or_default(),
                authority,
            },
            (Some(client_id), Some(tenant_id)) if env("AZURE_FEDERATED_TOKEN_FILE").is_some() => AzureAuth::Federated {
                client_id,
                tenant_id,
                token_file: env("AZURE_FEDERATED_TOKEN_FILE").unwrap_or_default(),
                authority,
            },
            (client_id, _) => AzureAuth::ManagedIdentity {
                client_id,
                endpoint: "http://169.254.169.254/metadata/identity/oauth2/token".into(),
            },
        };
        Self { url, auth, token: Mutex::new(None), http: client() }
    }

    /// A vault at `url` whose managed identity tokens come from `token_endpoint`.
    #[cfg(test)]
    pub(crate) fn for_test(url: String, token_endpoint: String) -> Self {
        Self {
            url,
            auth: AzureAuth::ManagedIdentity { client_id: None, endpoint: token_endpoint },
            token: Mutex::new(None),
            http: client(),
        }
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    /// A POST to the vault, with a token.
    pub(crate) async fn post(&self, url: &str, body: serde_json::Value, what: &str) -> Result<Bytes> {
        let resp = self
            .http
            .post(url)
            .bearer_auth(self.token().await?)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await?;
        found(resp, what).await?.with_context(|| format!("{what}: 404"))
    }

    pub(crate) async fn token(&self) -> Result<String> {
        let mut cached = self.token.lock().await;
        if let Some((t, until)) = cached.as_ref()
            && Instant::now() < *until
        {
            return Ok(t.clone());
        }
        let form = |pairs: &[(&str, &str)]| {
            url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish()
        };
        let req = match &self.auth {
            AzureAuth::Secret { client_id, tenant_id, secret, authority } => self
                .http
                .post(format!("{}/{tenant_id}/oauth2/v2.0/token", authority.trim_end_matches('/')))
                .header("content-type", "application/x-www-form-urlencoded")
                .body(form(&[
                    ("client_id", client_id),
                    ("client_secret", secret),
                    ("scope", VAULT_SCOPE),
                    ("grant_type", "client_credentials"),
                ])),
            AzureAuth::Federated { client_id, tenant_id, token_file, authority } => {
                let assertion = tokio::fs::read_to_string(token_file)
                    .await
                    .with_context(|| format!("reading {token_file}"))?;
                self.http
                    .post(format!("{}/{tenant_id}/oauth2/v2.0/token", authority.trim_end_matches('/')))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(form(&[
                        ("client_id", client_id),
                        ("client_assertion_type", "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"),
                        ("client_assertion", assertion.trim()),
                        ("scope", VAULT_SCOPE),
                        ("grant_type", "client_credentials"),
                    ]))
            }
            AzureAuth::ManagedIdentity { client_id, endpoint } => {
                let mut q = vec![("api-version", "2018-02-01"), ("resource", "https://vault.azure.net")];
                if let Some(id) = client_id {
                    q.push(("client_id", id));
                }
                self.http.get(format!("{endpoint}?{}", form(&q))).header("Metadata", "true")
            }
        };
        let body = found(req.send().await?, "Azure token")
            .await?
            .context("Azure token: 404")?;
        let t: Token = serde_json::from_slice(&body).context("Azure token")?;
        let until = Instant::now() + Duration::from_secs(t.expires_in.saturating_sub(300).max(30));
        *cached = Some((t.access_token.clone(), until));
        Ok(t.access_token)
    }

}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One HTTP exchange on a local port: the request as text, and `reply`.
    pub(crate) async fn serve_once(reply: String) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 16384];
            let mut got = Vec::new();
            loop {
                let n = s.read(&mut buf).await.unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).to_string();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let len = head
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length: ").map(|v| v.parse::<usize>().unwrap()))
                        .unwrap_or(0);
                    if body.len() >= len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            s.write_all(reply.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&got).to_string()
        });
        (url, task)
    }

    pub(crate) fn http_reply(status: &str, body: &str) -> String {
        format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
    }

    #[tokio::test]
    async fn azure_managed_identity_token_then_post() {
        let (token_url, token_req) = serve_once(http_reply("200 OK", r#"{"access_token":"tok","expires_in":"3600"}"#)).await;
        let (vault_url, vault_req) = serve_once(http_reply("200 OK", r#"{"ok":true}"#)).await;
        let v = AzureKeyVault {
            url: vault_url.clone(),
            auth: AzureAuth::ManagedIdentity { client_id: Some("uai".into()), endpoint: token_url },
            token: Mutex::new(None),
            http: client(),
        };
        v.post(&format!("{vault_url}/keys/k/wrapkey"), serde_json::json!({}), "wrap").await.unwrap();
        let t = token_req.await.unwrap();
        assert!(t.contains("resource=https%3A%2F%2Fvault.azure.net") && t.contains("client_id=uai") && t.contains("metadata: true"), "{t}");
        let r = vault_req.await.unwrap();
        assert!(r.starts_with("POST /keys/k/wrapkey") && r.contains("authorization: Bearer tok"), "{r}");
    }

    #[test]
    fn azure_vault_urls() {
        let none = |_: &str| None;
        assert_eq!(AzureKeyVault::new("prod", &none).url(), "https://prod.vault.azure.net");
        assert_eq!(AzureKeyVault::new("v.vault.azure.cn", &none).url(), "https://v.vault.azure.cn");
        let env = |k: &str| match k {
            "AZURE_CLIENT_ID" => Some("c".to_string()),
            "AZURE_TENANT_ID" => Some("t".to_string()),
            "AZURE_FEDERATED_TOKEN_FILE" => Some("/f".to_string()),
            _ => None,
        };
        assert!(matches!(AzureKeyVault::new("v", &env).auth, AzureAuth::Federated { .. }));
        assert!(matches!(AzureKeyVault::new("v", &none).auth, AzureAuth::ManagedIdentity { client_id: None, .. }));
    }
}
