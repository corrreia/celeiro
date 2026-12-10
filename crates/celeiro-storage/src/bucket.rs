//! The bucket, named and reached the way workerd's cluster names and reaches
//! it (`workerd.capnp`, `ClusterOptions.bucket`): `s3://<bucket>/<prefix>` or
//! `az://<container>/<prefix>`, with the endpoint and credentials in the
//! environment variables workerd reads. workerd inherits celeiro's
//! environment, so both read the same settings. celeiro keeps its own state
//! under `<prefix>/` and gives workerd `<prefix>/workerd`.
//!
//! S3: `AWS_ENDPOINT_URL` (default AWS), `AWS_REGION` (default `us-east-1`),
//! `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`.
//!
//! Azure Blob: `AZURE_STORAGE_ACCOUNT`, `AZURE_STORAGE_SERVICE_ENDPOINT`
//! (default `https://<account>.blob.core.windows.net`; a path is kept, as
//! for Azurite), and `AZURE_STORAGE_KEY`; without a key, AKS Workload
//! Identity (`AZURE_CLIENT_ID`, `AZURE_TENANT_ID`,
//! `AZURE_FEDERATED_TOKEN_FILE`, `AZURE_AUTHORITY_HOST`).
//!
//! As in workerd, a variable set empty counts as unset.

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use object_store::ObjectStore;
use object_store::aws::{AmazonS3Builder, S3ConditionalPut};
use object_store::azure::MicrosoftAzureBuilder;

#[derive(Debug, Clone, clap::Args)]
pub struct BucketArgs {
    /// `s3://<bucket>[/<prefix>]` or `az://<container>[/<prefix>]`. Endpoint
    /// and credentials come from workerd's own variables (AWS_*, AZURE_*).
    #[arg(long, env = "CELEIRO_BUCKET")]
    pub bucket: String,
}

#[derive(Debug, Clone, PartialEq)]
enum Backend {
    S3 {
        endpoint: Option<String>,
        region: String,
        key_id: String,
        secret: String,
        token: Option<String>,
    },
    Azure {
        account: String,
        endpoint: Option<String>,
        key: Option<String>,
        identity: Option<Identity>,
    },
}

/// AKS Workload Identity.
#[derive(Debug, Clone, PartialEq)]
struct Identity {
    client_id: String,
    tenant_id: String,
    token_file: String,
    authority_host: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bucket {
    scheme: &'static str,
    name: String,
    prefix: String,
    backend: Backend,
}

impl BucketArgs {
    pub fn resolve(&self) -> Result<Bucket> {
        Bucket::parse(&self.bucket, |k| std::env::var(k).ok())
    }
}

impl Bucket {
    fn parse(url: &str, var: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let env = |k: &str| var(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let need = |k: &str| env(k).with_context(|| format!("set {k}"));
        let Some((scheme, rest)) = url.trim().split_once("://") else {
            bail!("CELEIRO_BUCKET must be s3://<bucket>/<prefix> or az://<container>/<prefix>");
        };
        let (name, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        if name.is_empty() {
            bail!("CELEIRO_BUCKET names no bucket: {url}");
        }
        let prefix = prefix.trim_matches('/').to_string();
        let (scheme, backend) = match scheme {
            "s3" => {
                if env("AWS_CREDENTIALS_FILE").is_some() {
                    bail!("AWS_CREDENTIALS_FILE is not supported; set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY");
                }
                let backend = Backend::S3 {
                    endpoint: env("AWS_ENDPOINT_URL"),
                    region: env("AWS_REGION").unwrap_or_else(|| "us-east-1".into()),
                    key_id: need("AWS_ACCESS_KEY_ID")?,
                    secret: need("AWS_SECRET_ACCESS_KEY")?,
                    token: env("AWS_SESSION_TOKEN"),
                };
                ("s3", backend)
            }
            "az" => {
                let key = env("AZURE_STORAGE_KEY");
                let identity = match (env("AZURE_CLIENT_ID"), env("AZURE_TENANT_ID"), env("AZURE_FEDERATED_TOKEN_FILE")) {
                    (Some(client_id), Some(tenant_id), Some(token_file)) => Some(Identity {
                        client_id,
                        tenant_id,
                        token_file,
                        authority_host: env("AZURE_AUTHORITY_HOST"),
                    }),
                    _ => None,
                };
                if key.is_none() && identity.is_none() {
                    bail!(
                        "set AZURE_STORAGE_KEY, or run on AKS with Workload Identity \
                         (AZURE_CLIENT_ID, AZURE_TENANT_ID, AZURE_FEDERATED_TOKEN_FILE)"
                    );
                }
                let backend = Backend::Azure {
                    account: need("AZURE_STORAGE_ACCOUNT")?,
                    endpoint: env("AZURE_STORAGE_SERVICE_ENDPOINT"),
                    key,
                    identity,
                };
                ("az", backend)
            }
            other => bail!("CELEIRO_BUCKET: unsupported scheme {other}://; use s3:// or az://"),
        };
        Ok(Self {
            scheme,
            name: name.to_string(),
            prefix,
            backend,
        })
    }

    /// celeiro's own key prefix inside the bucket.
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// The bucket URL workerd's cluster is given: celeiro's, under `workerd`.
    pub fn workerd_url(&self) -> String {
        match self.prefix.as_str() {
            "" => format!("{}://{}/workerd", self.scheme, self.name),
            p => format!("{}://{}/{p}/workerd", self.scheme, self.name),
        }
    }

    /// The storage service's address, to work out which local address reaches it.
    pub fn endpoint(&self) -> String {
        match &self.backend {
            Backend::S3 { endpoint, region, .. } => endpoint
                .clone()
                .unwrap_or_else(|| format!("https://s3.{region}.amazonaws.com")),
            Backend::Azure { account, endpoint, .. } => endpoint
                .clone()
                .unwrap_or_else(|| format!("https://{account}.blob.core.windows.net")),
        }
    }

    pub(crate) fn object_store(&self) -> Result<Arc<dyn ObjectStore>> {
        Ok(match &self.backend {
            Backend::S3 {
                endpoint,
                region,
                key_id,
                secret,
                token,
            } => {
                let mut b = AmazonS3Builder::new()
                    .with_bucket_name(&self.name)
                    .with_region(region)
                    .with_access_key_id(key_id)
                    .with_secret_access_key(secret)
                    .with_conditional_put(S3ConditionalPut::ETagMatch);
                if let Some(t) = token {
                    b = b.with_token(t);
                }
                if let Some(e) = endpoint {
                    b = b
                        .with_endpoint(e)
                        .with_allow_http(e.starts_with("http://"))
                        .with_virtual_hosted_style_request(false);
                }
                Arc::new(b.build().context("building the S3 client")?)
            }
            Backend::Azure {
                account,
                endpoint,
                key,
                identity,
            } => {
                let mut b = MicrosoftAzureBuilder::new()
                    .with_account(account)
                    .with_container_name(&self.name);
                if let Some(e) = endpoint {
                    b = b.with_endpoint(e.clone()).with_allow_http(e.starts_with("http://"));
                }
                match (key, identity) {
                    (Some(k), _) => b = b.with_access_key(k),
                    (None, Some(id)) => {
                        b = b
                            .with_client_id(&id.client_id)
                            .with_tenant_id(&id.tenant_id)
                            .with_federated_token_file(&id.token_file);
                        if let Some(h) = &id.authority_host {
                            b = b.with_authority_host(h);
                        }
                    }
                    (None, None) => unreachable!("checked in parse"),
                }
                Arc::new(b.build().context("building the Azure Blob client")?)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(url: &str, vars: &[(&str, &str)]) -> Result<Bucket> {
        Bucket::parse(url, |k| {
            vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
        })
    }

    const S3: &[(&str, &str)] = &[("AWS_ACCESS_KEY_ID", "id"), ("AWS_SECRET_ACCESS_KEY", "secret")];

    #[test]
    fn urls() {
        let b = parse("s3://data", S3).unwrap();
        assert_eq!((b.prefix(), b.workerd_url().as_str()), ("", "s3://data/workerd"));
        assert_eq!(b.endpoint(), "https://s3.us-east-1.amazonaws.com");
        let b = parse("s3://data/a/b/", S3).unwrap();
        assert_eq!((b.prefix(), b.workerd_url().as_str()), ("a/b", "s3://data/a/b/workerd"));
        let az = [
            ("AZURE_STORAGE_ACCOUNT", "acct"),
            ("AZURE_STORAGE_KEY", "a2V5"),
        ];
        let b = parse("az://box/c", &az).unwrap();
        assert_eq!(b.workerd_url(), "az://box/c/workerd");
        assert_eq!(b.endpoint(), "https://acct.blob.core.windows.net");
        assert!(b.object_store().is_ok());
    }

    #[test]
    fn credentials() {
        assert!(parse("s3://data", &[]).unwrap_err().to_string().contains("AWS_ACCESS_KEY_ID"));
        // Empty is unset.
        let empty = [("AWS_ACCESS_KEY_ID", "id"), ("AWS_SECRET_ACCESS_KEY", " ")];
        assert!(parse("s3://data", &empty).is_err());
        assert!(parse("az://box", &[("AZURE_STORAGE_ACCOUNT", "acct")]).is_err());
        let wi = [
            ("AZURE_STORAGE_ACCOUNT", "acct"),
            ("AZURE_CLIENT_ID", "c"),
            ("AZURE_TENANT_ID", "t"),
            ("AZURE_FEDERATED_TOKEN_FILE", "/var/run/token"),
        ];
        assert!(parse("az://box", &wi).unwrap().object_store().is_ok());
        assert!(parse("gs://box", S3).is_err());
        assert!(parse("box", S3).is_err());
        assert!(parse("s3:///p", S3).is_err());
    }
}
