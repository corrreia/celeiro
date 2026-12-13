//! Secrets at rest. Every worker secret's value sits in the bucket sealed
//! with AES-256-GCM under the cluster's data key. The data key is
//! itself sealed by a master key that never leaves the KMS `CELEIRO_KMS`
//! names, and kept at `secrets/key.json`. A node unseals the data key once,
//! when it first needs it, and keeps it in memory only. Reading a secret
//! takes the bucket and the KMS both.
//!
//! Each value is sealed together with where it belongs (its worker), so a
//! value moved elsewhere in the bucket does not open.
//!
//! - `local`: the master key is `CELEIRO_KMS_KEY`, 32 bytes in base64
//!   (`openssl rand -base64 32`). For development and clusters without a KMS.
//! - `aws-kms://<region>/<key>`: AWS KMS; the key by id, ARN or `alias/...`.
//!   The bucket's key sources; `AWS_ENDPOINT_URL_KMS` names another endpoint.
//! - `gcp-kms://projects/<p>/locations/<l>/keyRings/<r>/cryptoKeys/<k>`:
//!   Cloud KMS, with the bucket's token sources.
//! - `azure-keyvault-key://<vault>/<key>`: an RSA key in Azure Key Vault
//!   (RSA-OAEP-256). Tokens from `AZURE_CLIENT_ID`, `AZURE_TENANT_ID` and
//!   `AZURE_CLIENT_SECRET` or `AZURE_FEDERATED_TOKEN_FILE`, else the VM's
//!   managed identity.
//!
//! workerd keeps no secret at rest (it reads them from its environment), so
//! all of this is celeiro's.

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL};
use bytes::Bytes;
use object_store::CredentialProvider;
use object_store::aws::AwsCredential;
use object_store::gcp::GcpCredentialProvider;
use serde::{Deserialize, Serialize};

use crate::Store;
use crate::bucket::{AwsKeys, credential_vars};
use crate::cloud::{AzureKeyVault, aws_call, client, found, gcp_credentials, snippet};

/// Where the sealed data key is kept.
pub const DATA_KEY: &str = "secrets/key.json";

/// What the data key is sealed with, when the KMS takes context.
const DATA_KEY_CONTEXT: &str = "celeiro secrets key";

#[derive(Debug, Clone, Default, clap::Args)]
pub struct KmsArgs {
    /// The KMS whose master key seals the cluster's secrets: `local`
    /// (`CELEIRO_KMS_KEY`), `aws-kms://<region>/<key>`,
    /// `gcp-kms://projects/.../cryptoKeys/<k>` or
    /// `azure-keyvault-key://<vault>/<key>`.
    #[arg(long = "kms", env = "CELEIRO_KMS")]
    pub kms: Option<String>,
}

impl KmsArgs {
    /// None when unset: secrets cannot then be read or written.
    pub fn resolve(&self) -> Result<Option<Arc<Kms>>> {
        match self.kms.as_deref().map(str::trim) {
            None | Some("") => Ok(None),
            Some(url) => Ok(Some(Arc::new(Kms::parse(url, |k| std::env::var(k).ok())?))),
        }
    }
}

pub enum Kms {
    Local([u8; 32]),
    Aws(AwsKms),
    Gcp(GcpKms),
    Azure(AzureKms),
}

pub struct AwsKms {
    region: String,
    key: String,
    endpoint: String,
    credentials: Arc<dyn CredentialProvider<Credential = AwsCredential>>,
    http: reqwest::Client,
}

impl AwsKms {
    /// Whether CELEIRO_KMS's key is `arn`, the key a data key was sealed by:
    /// the same ARN or key id. An alias cannot be told apart without asking
    /// KMS, so it is taken to name it.
    fn names(&self, arn: &str) -> bool {
        let k = self.key.as_str();
        k == arn || k.starts_with("alias/") || k.contains(":alias/") || arn.ends_with(&format!(":key/{k}"))
    }
}

pub struct GcpKms {
    name: String,
    base: String,
    credentials: GcpCredentialProvider,
    http: reqwest::Client,
}

pub struct AzureKms {
    vault: AzureKeyVault,
    key: String,
}

impl std::fmt::Display for Kms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local(_) => write!(f, "local"),
            Self::Aws(a) => write!(f, "aws-kms://{}/{}", a.region, a.key),
            Self::Gcp(g) => write!(f, "gcp-kms://{}", g.name),
            Self::Azure(a) => write!(f, "azure-keyvault-key://{}/{}", a.vault.url().trim_start_matches("https://"), a.key),
        }
    }
}

/// Its name only: no key material in logs.
impl std::fmt::Debug for Kms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Kms({self})")
    }
}

/// The data key as `secrets/key.json` holds it.
#[derive(Serialize, Deserialize)]
struct SealedKey {
    /// The KMS that sealed it, as `CELEIRO_KMS` named it.
    kms: String,
    /// The KMS's name for the key version that sealed it, when it needs it
    /// to unseal (Key Vault's `kid`, AWS's key ARN).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    sealed: String,
}

fn scheme(kms: &str) -> &str {
    kms.split_once("://").map_or(kms, |(s, _)| s)
}

impl Kms {
    pub fn parse(url: &str, var: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let env = |k: &str| var(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let url = url.trim().trim_end_matches('/');
        if url == "local" {
            let key = env("CELEIRO_KMS_KEY").context("CELEIRO_KMS=local takes its key from CELEIRO_KMS_KEY (openssl rand -base64 32)")?;
            let key: [u8; 32] = B64
                .decode(key)
                .ok()
                .and_then(|k| k.try_into().ok())
                .context("CELEIRO_KMS_KEY: not 32 bytes in base64 (openssl rand -base64 32)")?;
            return Ok(Self::Local(key));
        }
        let (scheme, rest) = url.split_once("://").with_context(|| {
            format!("CELEIRO_KMS: {url:?} is not local, aws-kms://, gcp-kms:// or azure-keyvault-key://")
        })?;
        Ok(match scheme {
            "aws-kms" => {
                let Some((region, key)) = rest.split_once('/').filter(|(r, k)| !r.is_empty() && !k.is_empty()) else {
                    bail!("CELEIRO_KMS: name the region and key: aws-kms://<region>/<key id, ARN or alias/...>");
                };
                let keys = AwsKeys::from_env(&env)?;
                Self::Aws(AwsKms {
                    region: region.to_string(),
                    key: key.to_string(),
                    endpoint: env("AWS_ENDPOINT_URL_KMS").unwrap_or_else(|| format!("https://kms.{region}.amazonaws.com")),
                    credentials: keys.provider(&credential_vars(&var))?,
                    http: client(),
                })
            }
            "gcp-kms" => {
                let parts: Vec<&str> = rest.split('/').collect();
                let ok = parts.len() == 8
                    && parts.iter().step_by(2).copied().eq(["projects", "locations", "keyRings", "cryptoKeys"])
                    && parts.iter().all(|p| !p.is_empty());
                if !ok {
                    bail!("CELEIRO_KMS: gcp-kms://projects/<p>/locations/<l>/keyRings/<r>/cryptoKeys/<k>");
                }
                Self::Gcp(GcpKms {
                    name: rest.to_string(),
                    base: "https://cloudkms.googleapis.com".into(),
                    credentials: gcp_credentials(&env)?,
                    http: client(),
                })
            }
            "azure-keyvault-key" => {
                let Some((vault, key)) = rest.split_once('/').filter(|(v, k)| {
                    !v.is_empty() && !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                }) else {
                    bail!("CELEIRO_KMS: name the vault and key: azure-keyvault-key://<vault>/<key>");
                };
                Self::Azure(AzureKms { vault: AzureKeyVault::new(vault, &env), key: key.to_string() })
            }
            other => bail!("CELEIRO_KMS: unknown KMS {other}://; use local, aws-kms://, gcp-kms:// or azure-keyvault-key://"),
        })
    }

    async fn seal_key(&self, key: &[u8]) -> Result<SealedKey> {
        let (key_id, sealed) = match self {
            Self::Local(master) => (None, seal_with(&aead_key(master)?, DATA_KEY_CONTEXT, key)?),
            Self::Aws(a) => {
                #[derive(Deserialize)]
                struct Out {
                    #[serde(rename = "CiphertextBlob")]
                    blob: String,
                    #[serde(rename = "KeyId")]
                    key: String,
                }
                let body = serde_json::json!({
                    "KeyId": a.key,
                    "Plaintext": B64.encode(key),
                    "EncryptionContext": { "purpose": DATA_KEY_CONTEXT },
                });
                let out: Out = serde_json::from_slice(&a.call("TrentService.Encrypt", body).await?)?;
                (Some(out.key), out.blob)
            }
            Self::Gcp(g) => {
                #[derive(Deserialize)]
                struct Out {
                    ciphertext: String,
                }
                let body = serde_json::json!({
                    "plaintext": B64.encode(key),
                    "additionalAuthenticatedData": B64.encode(DATA_KEY_CONTEXT),
                });
                let out: Out = serde_json::from_slice(&g.call("encrypt", body).await?)?;
                (None, out.ciphertext)
            }
            Self::Azure(a) => {
                #[derive(Deserialize)]
                struct Out {
                    kid: String,
                    value: String,
                }
                let url = format!("{}/keys/{}/wrapkey?api-version=7.4", a.vault.url(), a.key);
                let body = serde_json::json!({ "alg": "RSA-OAEP-256", "value": B64URL.encode(key) });
                let out: Out = serde_json::from_slice(&a.vault.post(&url, body, "Key Vault wrapkey").await?)?;
                (Some(out.kid), out.value)
            }
        };
        Ok(SealedKey { kms: self.to_string(), key: key_id, sealed })
    }

    async fn unseal_key(&self, k: &SealedKey) -> Result<Vec<u8>> {
        if scheme(&k.kms) != scheme(&self.to_string()) {
            bail!("{DATA_KEY} is sealed by {}, but CELEIRO_KMS is {self}", k.kms);
        }
        match self {
            // Not DoesNotOpen: a wrong master key is not a damaged value.
            Self::Local(master) => open_with(&aead_key(master)?, DATA_KEY_CONTEXT, &k.sealed)
                .map_err(|_| anyhow::anyhow!("CELEIRO_KMS_KEY is not the key that sealed the cluster's secrets")),
            Self::Aws(a) => {
                #[derive(Deserialize)]
                struct Out {
                    #[serde(rename = "Plaintext")]
                    plain: String,
                }
                // Decrypt with the key that sealed it, as recorded (an alias
                // may since name another key), but only if CELEIRO_KMS names
                // that key: KMS would otherwise unseal with any key these
                // credentials may use.
                if let Some(key) = &k.key
                    && !a.names(key)
                {
                    bail!("{DATA_KEY} is sealed by {key}, but CELEIRO_KMS names {}", a.key);
                }
                let mut body = serde_json::json!({
                    "CiphertextBlob": k.sealed,
                    "EncryptionContext": { "purpose": DATA_KEY_CONTEXT },
                });
                if let Some(key) = &k.key {
                    body["KeyId"] = key.clone().into();
                }
                let out: Out = serde_json::from_slice(&a.call("TrentService.Decrypt", body).await?)?;
                Ok(B64.decode(out.plain)?)
            }
            Self::Gcp(g) => {
                #[derive(Deserialize)]
                struct Out {
                    plaintext: String,
                }
                let body = serde_json::json!({
                    "ciphertext": k.sealed,
                    "additionalAuthenticatedData": B64.encode(DATA_KEY_CONTEXT),
                });
                let out: Out = serde_json::from_slice(&g.call("decrypt", body).await?)?;
                Ok(B64.decode(out.plaintext)?)
            }
            Self::Azure(a) => {
                #[derive(Deserialize)]
                struct Out {
                    value: String,
                }
                let kid = k.key.as_deref().context("Key Vault gave no key version")?;
                // The bucket names the key version; the token goes only to
                // this vault's key.
                let own = format!("{}/keys/{}/", a.vault.url(), a.key);
                if !kid.starts_with(&own) || kid[own.len()..].contains(['/', '?', '#']) {
                    bail!("{DATA_KEY} names key {kid}, not a version of {own}");
                }
                let body = serde_json::json!({ "alg": "RSA-OAEP-256", "value": k.sealed });
                let url = format!("{kid}/unwrapkey?api-version=7.4");
                let out: Out = serde_json::from_slice(&a.vault.post(&url, body, "Key Vault unwrapkey").await?)?;
                Ok(B64URL.decode(out.value)?)
            }
        }
    }
}

impl AwsKms {
    async fn call(&self, target: &str, body: serde_json::Value) -> Result<Bytes> {
        let (status, bytes) =
            aws_call(&self.http, &self.credentials, "kms", &self.region, &self.endpoint, target, body.to_string()).await?;
        if !status.is_success() {
            bail!("AWS KMS {target}: {status}: {}", snippet(&bytes));
        }
        Ok(bytes)
    }
}

impl GcpKms {
    async fn call(&self, verb: &str, body: serde_json::Value) -> Result<Bytes> {
        let token = self.credentials.get_credential().await?;
        let resp = self
            .http
            .post(format!("{}/v1/{}:{verb}", self.base, self.name))
            .bearer_auth(&token.bearer)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await?;
        found(resp, &format!("Cloud KMS {verb}")).await?.with_context(|| format!("Cloud KMS {verb}: no key {}", self.name))
    }
}

fn aead_key(key: &[u8]) -> Result<LessSafeKey> {
    let k = UnboundKey::new(&AES_256_GCM, key).map_err(|_| anyhow::anyhow!("not a 256-bit key"))?;
    Ok(LessSafeKey::new(k))
}

/// `nonce || ciphertext || tag`, in base64.
fn seal_with(key: &LessSafeKey, context: &str, plain: &[u8]) -> Result<String> {
    let mut nonce = [0u8; NONCE_LEN];
    aws_lc_rs::rand::fill(&mut nonce).map_err(|_| anyhow::anyhow!("no randomness"))?;
    let mut out = plain.to_vec();
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(context.as_bytes()), &mut out)
        .map_err(|_| anyhow::anyhow!("sealing failed"))?;
    let mut all = nonce.to_vec();
    all.extend_from_slice(&out);
    Ok(B64.encode(all))
}

/// A sealed value that does not open with the data key: sealed by another
/// key, moved from where it belongs, or changed.
#[derive(Debug)]
pub struct DoesNotOpen;

impl std::fmt::Display for DoesNotOpen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "does not open: another key, or it was moved or changed")
    }
}

impl std::error::Error for DoesNotOpen {}

fn open_with(key: &LessSafeKey, context: &str, sealed: &str) -> Result<Vec<u8>> {
    let all = B64.decode(sealed).context("not base64")?;
    if all.len() < NONCE_LEN {
        bail!("too short");
    }
    let (nonce, rest) = all.split_at(NONCE_LEN);
    let mut buf = rest.to_vec();
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| anyhow::anyhow!("bad nonce"))?;
    let plain = key
        .open_in_place(nonce, Aad::from(context.as_bytes()), &mut buf)
        .map_err(|_| DoesNotOpen)?;
    Ok(plain.to_vec())
}

/// A sealed value as the bucket holds it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sealed {
    v: u32,
    sealed: String,
}

impl Sealed {
    /// Some if `raw` is a sealed value.
    pub(crate) fn parse(raw: &[u8]) -> Option<Self> {
        serde_json::from_slice::<Self>(raw).ok().filter(|s| s.v == 1)
    }
}

/// The KMS a store seals with, and the data key once unsealed.
pub(crate) struct Keyring {
    kms: Arc<Kms>,
    key: tokio::sync::OnceCell<LessSafeKey>,
}

impl Keyring {
    pub(crate) fn new(kms: Arc<Kms>) -> Self {
        Self { kms, key: tokio::sync::OnceCell::new() }
    }
}

impl Store {
    /// Seals and opens secrets with `kms`'s master key.
    pub fn with_kms(mut self, kms: Option<Arc<Kms>>) -> Self {
        self.keyring = kms.map(|k| Arc::new(Keyring::new(k)));
        self
    }

    async fn data_key(&self) -> Result<&LessSafeKey> {
        let ring = self
            .keyring
            .as_ref()
            .context("secrets are sealed with the cluster's key: set CELEIRO_KMS (docs/running.md)")?;
        ring.key
            .get_or_try_init(|| async {
                let key = match self.get(DATA_KEY).await? {
                    Some(raw) => self.unseal_data_key(&ring.kms, &raw).await?,
                    None => {
                        let mut key = [0u8; 32];
                        aws_lc_rs::rand::fill(&mut key).map_err(|_| anyhow::anyhow!("no randomness"))?;
                        let sealed = serde_json::to_vec_pretty(&ring.kms.seal_key(&key).await?)?;
                        match self.put_if_absent(DATA_KEY, sealed.into()).await? {
                            crate::CondPut::Written { .. } => {
                                tracing::info!(kms = %ring.kms, "created the cluster's secrets key");
                                key.to_vec()
                            }
                            // Another writer made it first: use theirs.
                            crate::CondPut::PreconditionFailed => {
                                let raw = self.get(DATA_KEY).await?.context("secrets key vanished")?;
                                self.unseal_data_key(&ring.kms, &raw).await?
                            }
                        }
                    }
                };
                aead_key(&key)
            })
            .await
    }

    async fn unseal_data_key(&self, kms: &Kms, raw: &[u8]) -> Result<Vec<u8>> {
        let sealed: SealedKey = serde_json::from_slice(raw).with_context(|| format!("reading {DATA_KEY}"))?;
        kms.unseal_key(&sealed).await.with_context(|| format!("unsealing {DATA_KEY} with {kms}"))
    }

    /// `plain` sealed for `context`, where it belongs.
    pub(crate) async fn seal(&self, context: &str, plain: &[u8]) -> Result<Bytes> {
        let sealed = seal_with(self.data_key().await?, context, plain)?;
        Ok(serde_json::to_vec(&Sealed { v: 1, sealed })?.into())
    }

    pub(crate) async fn open(&self, context: &str, s: &Sealed) -> Result<Vec<u8>> {
        open_with(self.data_key().await?, context, &s.sealed).with_context(|| format!("secret {context}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local() -> Kms {
        let key = B64.encode([7u8; 32]);
        Kms::parse("local", move |k| (k == "CELEIRO_KMS_KEY").then(|| key.clone())).unwrap()
    }

    #[test]
    fn parses() {
        let none = |_: &str| None;
        assert!(Kms::parse("local", none).is_err(), "no key");
        assert!(Kms::parse("local", |_| Some("c2hvcnQ=".into())).is_err(), "short key");
        assert_eq!(local().to_string(), "local");
        let aws = |k: &str| match k {
            "AWS_ACCESS_KEY_ID" => Some("id".to_string()),
            "AWS_SECRET_ACCESS_KEY" => Some("s".to_string()),
            _ => None,
        };
        let a = Kms::parse("aws-kms://eu-west-1/alias/celeiro", aws).unwrap();
        assert_eq!(a.to_string(), "aws-kms://eu-west-1/alias/celeiro");
        let Kms::Aws(a) = a else { panic!() };
        assert_eq!(a.endpoint, "https://kms.eu-west-1.amazonaws.com");
        assert!(Kms::parse("aws-kms://eu-west-1", aws).is_err());
        assert!(Kms::parse("gcp-kms://projects/p/locations/l/keyRings/r", none).is_err());
        assert!(Kms::parse("gcp-kms://projects/p/locations/l/keyRings/r/cryptoKeys/k/x", none).is_err());
        let a = Kms::parse("azure-keyvault-key://prod/celeiro", none).unwrap();
        assert_eq!(a.to_string(), "azure-keyvault-key://prod.vault.azure.net/celeiro");
        assert!(Kms::parse("azure-keyvault-key://prod", none).is_err());
        assert!(Kms::parse("vault://x", none).is_err());
    }

    #[test]
    fn sealed_values_open_only_where_they_belong() {
        let key = aead_key(&[1u8; 32]).unwrap();
        let s = seal_with(&key, "secrets/a/1", b"1234").unwrap();
        assert_eq!(open_with(&key, "secrets/a/1", &s).unwrap(), b"1234");
        assert!(open_with(&key, "secrets/b/1", &s).is_err(), "moved to another worker");
        assert!(open_with(&aead_key(&[2u8; 32]).unwrap(), "secrets/a/1", &s).is_err(), "another key");
        assert_ne!(s, seal_with(&key, "secrets/a/1", b"1234").unwrap(), "fresh nonce each time");
    }

    #[tokio::test]
    async fn local_kms_seals_the_data_key() {
        let kms = local();
        let sealed = kms.seal_key(&[9u8; 32]).await.unwrap();
        assert_eq!(sealed.kms, "local");
        assert_eq!(kms.unseal_key(&sealed).await.unwrap(), [9u8; 32]);
        let other = Kms::Local([8u8; 32]);
        assert!(other.unseal_key(&sealed).await.is_err());
        let aws_sealed = SealedKey { kms: "aws-kms://r/k".into(), key: None, sealed: sealed.sealed.clone() };
        assert!(kms.unseal_key(&aws_sealed).await.unwrap_err().to_string().contains("CELEIRO_KMS is local"));
    }

    use crate::cloud::tests::{http_reply, serve_once};

    #[tokio::test]
    async fn aws_kms_signs_and_binds_the_context() {
        let (url, req) = serve_once(http_reply("200 OK", r#"{"CiphertextBlob":"YmxvYg==","KeyId":"arn:aws:kms:eu-west-1:1:key/k"}"#)).await;
        let kms = Kms::Aws(AwsKms {
            region: "eu-west-1".into(),
            key: "alias/celeiro".into(),
            endpoint: url,
            credentials: Arc::new(object_store::StaticCredentialProvider::new(AwsCredential {
                key_id: "AKID".into(),
                secret_key: "s".into(),
                token: None,
            })),
            http: client(),
        });
        let sealed = kms.seal_key(&[1u8; 32]).await.unwrap();
        assert_eq!((sealed.key.as_deref(), sealed.sealed.as_str()), (Some("arn:aws:kms:eu-west-1:1:key/k"), "YmxvYg=="));
        let r = req.await.unwrap();
        assert!(r.contains("x-amz-target: TrentService.Encrypt") && r.contains("/eu-west-1/kms/aws4_request"), "{r}");
        assert!(r.contains(r#""KeyId":"alias/celeiro""#) && r.contains(DATA_KEY_CONTEXT), "{r}");

        let Kms::Aws(mut a) = kms else { panic!() };
        let (url, req) = serve_once(http_reply("200 OK", &format!(r#"{{"Plaintext":"{}"}}"#, B64.encode([1u8; 32])))).await;
        a.endpoint = url;
        assert_eq!(Kms::Aws(a).unseal_key(&sealed).await.unwrap(), [1u8; 32]);
        let r = req.await.unwrap();
        assert!(r.contains("TrentService.Decrypt") && r.contains(r#""KeyId":"arn:aws:kms:eu-west-1:1:key/k""#), "{r}");
    }

    #[tokio::test]
    async fn aws_kms_refuses_a_data_key_sealed_by_another_key() {
        let aws = |key: &str| {
            Kms::Aws(AwsKms {
                region: "eu-west-1".into(),
                key: key.into(),
                // Never called: the check comes first.
                endpoint: "http://127.0.0.1:9".into(),
                credentials: Arc::new(object_store::StaticCredentialProvider::new(AwsCredential {
                    key_id: "AKID".into(),
                    secret_key: "s".into(),
                    token: None,
                })),
                http: client(),
            })
        };
        let sealed = SealedKey { kms: "aws-kms://eu-west-1/k".into(), key: Some("arn:aws:kms:eu-west-1:1:key/k".into()), sealed: "YmxvYg==".into() };
        for other in ["other", "arn:aws:kms:eu-west-1:1:key/other"] {
            let e = aws(other).unseal_key(&sealed).await.unwrap_err().to_string();
            assert!(e.contains("sealed by arn:aws:kms:eu-west-1:1:key/k, but CELEIRO_KMS names"), "{e}");
        }
        for same in ["k", "arn:aws:kms:eu-west-1:1:key/k", "alias/celeiro", "arn:aws:kms:eu-west-1:1:alias/celeiro"] {
            let Kms::Aws(a) = aws(same) else { panic!() };
            assert!(a.names("arn:aws:kms:eu-west-1:1:key/k"), "{same}");
        }
    }

    #[tokio::test]
    async fn gcp_kms_encrypts_with_the_key() {
        let (url, req) = serve_once(http_reply("200 OK", r#"{"name":"k","ciphertext":"Y2lwaGVy"}"#)).await;
        let name = "projects/p/locations/global/keyRings/r/cryptoKeys/k";
        let kms = Kms::Gcp(GcpKms {
            name: name.into(),
            base: url,
            credentials: Arc::new(object_store::StaticCredentialProvider::new(object_store::gcp::GcpCredential {
                bearer: "tok".into(),
            })),
            http: client(),
        });
        let sealed = kms.seal_key(&[2u8; 32]).await.unwrap();
        assert_eq!(sealed.sealed, "Y2lwaGVy");
        let r = req.await.unwrap();
        assert!(r.starts_with(&format!("POST /v1/{name}:encrypt")) && r.contains("authorization: Bearer tok"), "{r}");
        assert!(r.contains(&B64.encode(DATA_KEY_CONTEXT)), "{r}");
    }

    #[tokio::test]
    async fn azure_unwraps_only_its_own_key() {
        let (token_url, _) = serve_once(http_reply("200 OK", r#"{"access_token":"tok","expires_in":"3600"}"#)).await;
        let (vault_url, req) = serve_once(http_reply("200 OK", &format!(r#"{{"kid":"x","value":"{}"}}"#, B64URL.encode([3u8; 32])))).await;
        let kms = Kms::Azure(AzureKms { vault: AzureKeyVault::for_test(vault_url.clone(), token_url), key: "celeiro".into() });
        let own = SealedKey {
            kms: "azure-keyvault-key://v/celeiro".into(),
            key: Some(format!("{vault_url}/keys/celeiro/abc123")),
            sealed: "d3JhcHBlZA".into(),
        };
        assert_eq!(kms.unseal_key(&own).await.unwrap(), [3u8; 32]);
        let r = req.await.unwrap();
        assert!(r.starts_with("POST /keys/celeiro/abc123/unwrapkey?api-version=7.4") && r.contains("authorization: Bearer tok"), "{r}");
        assert!(r.contains("RSA-OAEP-256"), "{r}");
        for kid in ["https://evil.example/keys/celeiro/1", &format!("{vault_url}/keys/other/1"), &format!("{vault_url}/keys/celeiro/1/x")] {
            let elsewhere = SealedKey { key: Some(kid.to_string()), ..SealedKey { kms: own.kms.clone(), key: None, sealed: own.sealed.clone() } };
            assert!(kms.unseal_key(&elsewhere).await.is_err(), "{kid}");
        }
    }

    #[test]
    fn sealed_and_legacy_values_differ() {
        assert!(Sealed::parse(br#"{"v":1,"sealed":"AAAA"}"#).is_some());
        assert!(Sealed::parse(br#"{"v":"1","sealed":"x"}"#).is_none(), "a legacy map of strings");
        assert!(Sealed::parse(br#"{"API_KEY":"x"}"#).is_none());
    }
}
