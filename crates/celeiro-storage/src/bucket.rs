//! The bucket, named and reached the way workerd's cluster names and reaches
//! it (`workerd.capnp`, `ClusterOptions.bucket`): `s3://<bucket>/<prefix>`,
//! `gs://<bucket>/<prefix>` or `az://<container>/<prefix>`, with the endpoint
//! and credentials in the environment variables workerd reads, and its
//! defaults. workerd inherits celeiro's environment, so both read the same
//! settings. celeiro keeps its own state under `<prefix>/` and gives workerd
//! `<prefix>/workerd`.
//!
//! S3: `AWS_ENDPOINT_URL` (default `https://s3.<region>.amazonaws.com`),
//! `AWS_REGION` (default `us-east-1`). Keys, first found wins: the file
//! `AWS_CREDENTIALS_FILE` names (`AWS_ACCESS_KEY_ID=`, `AWS_SECRET_ACCESS_KEY=`
//! and `AWS_SESSION_TOKEN=` lines, reread when it changes);
//! `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and `AWS_SESSION_TOKEN`; or
//! the container credentials endpoint of EKS Pod Identity or an ECS task role
//! (`AWS_CONTAINER_CREDENTIALS_RELATIVE_URI` or `_FULL_URI`, with
//! `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE` or `_TOKEN`).
//!
//! Cloud Storage: `https://storage.googleapis.com`, or the emulator
//! `STORAGE_EMULATOR_HOST` names. Tokens come from the service account key
//! `GOOGLE_APPLICATION_CREDENTIALS` names, else from the metadata server of
//! the VM or GKE pod (`GCE_METADATA_HOST` names another). An emulator gets no
//! token unless one of those two is set. Writes are conditional on
//! generations, so a version is a generation there.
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
use object_store::aws::{AmazonS3Builder, AwsCredential, S3ConditionalPut};
use object_store::azure::MicrosoftAzureBuilder;
use object_store::gcp::{GcpCredential, GoogleCloudStorageBuilder};
use object_store::{CredentialProvider, StaticCredentialProvider};

use crate::aws::{Container, KeysFile};

#[derive(Debug, Clone, clap::Args)]
pub struct BucketArgs {
    /// `s3://<bucket>[/<prefix>]`, `gs://<bucket>[/<prefix>]` or
    /// `az://<container>[/<prefix>]`. Endpoint and credentials come from
    /// workerd's own variables (AWS_*, GOOGLE_* and GCE_*, AZURE_*).
    #[arg(long, env = "CELEIRO_BUCKET")]
    pub bucket: String,
}

#[derive(Debug, Clone, PartialEq)]
enum Backend {
    S3 {
        endpoint: Option<String>,
        region: String,
        keys: AwsKeys,
    },
    Gcs {
        /// The emulator's URL, for `STORAGE_EMULATOR_HOST`.
        emulator: Option<String>,
        /// `GOOGLE_APPLICATION_CREDENTIALS`.
        key_file: Option<String>,
        /// No token: an emulator without a credentials source.
        anonymous: bool,
    },
    Azure {
        account: String,
        endpoint: Option<String>,
        key: Option<String>,
        identity: Option<Identity>,
    },
}

/// Where S3 keys come from, in workerd's order of precedence.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum AwsKeys {
    File(String),
    Fixed {
        key_id: String,
        secret: String,
        token: Option<String>,
    },
    /// The container credentials endpoint the environment names.
    Container,
}

impl AwsKeys {
    /// The keys `env` names, as workerd finds them.
    pub(crate) fn from_env(env: &impl Fn(&str) -> Option<String>) -> Result<Self> {
        Ok(if let Some(path) = env("AWS_CREDENTIALS_FILE") {
            AwsKeys::File(path)
        } else if let Some(key_id) = env("AWS_ACCESS_KEY_ID") {
            AwsKeys::Fixed {
                key_id,
                secret: env("AWS_SECRET_ACCESS_KEY").context("set AWS_SECRET_ACCESS_KEY")?,
                token: env("AWS_SESSION_TOKEN"),
            }
        } else if Container::from_env(&|k| env(k))?.is_some() {
            AwsKeys::Container
        } else {
            bail!(
                "set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY or AWS_CREDENTIALS_FILE, \
                 or run on EKS with a Pod Identity association or on ECS with a task role"
            );
        })
    }

    /// A provider of these keys; `vars` holds the container endpoint's settings.
    pub(crate) fn provider(&self, vars: &[(String, String)]) -> Result<Arc<dyn CredentialProvider<Credential = AwsCredential>>> {
        Ok(match self {
            AwsKeys::File(path) => Arc::new(KeysFile::new(path.into())?),
            AwsKeys::Fixed { key_id, secret, token } => Arc::new(StaticCredentialProvider::new(AwsCredential {
                key_id: key_id.clone(),
                secret_key: secret.clone(),
                token: token.clone(),
            })),
            AwsKeys::Container => {
                let var = |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
                Arc::new(Container::from_env(&var)?.context("no container credentials endpoint")?)
            }
        })
    }
}

/// The variables a credential source may read, as set in `var`.
pub(crate) fn credential_vars(var: &impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    VARS.iter()
        .filter_map(|k| Some((k.to_string(), var(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())?)))
        .collect()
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
    /// The environment as read, for credential sources read when connecting.
    vars: Vec<(String, String)>,
    name: String,
    prefix: String,
    backend: Backend,
}

impl BucketArgs {
    pub fn resolve(&self) -> Result<Bucket> {
        Bucket::parse(&self.bucket, |k| std::env::var(k).ok())
    }
}

/// The variables a bucket's credential sources may read.
const VARS: [&str; 6] = [
    "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
    "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
    "AWS_CONTAINER_AUTHORIZATION_TOKEN",
    "GCE_METADATA_HOST",
    "STORAGE_EMULATOR_HOST",
];

impl Bucket {
    fn parse(url: &str, var: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let env = |k: &str| var(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let need = |k: &str| env(k).with_context(|| format!("set {k}"));
        let vars: Vec<(String, String)> =
            VARS.iter().filter_map(|k| Some((k.to_string(), env(k)?))).collect();
        let Some((scheme, rest)) = url.trim().split_once("://") else {
            bail!("CELEIRO_BUCKET must be s3://<bucket>/<prefix>, gs://<bucket>/<prefix> or az://<container>/<prefix>");
        };
        let (name, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        if name.is_empty() {
            bail!("CELEIRO_BUCKET names no bucket: {url}");
        }
        let prefix = prefix.trim_matches('/').to_string();
        let (scheme, backend) = match scheme {
            "s3" => {
                let keys = AwsKeys::from_env(&env)?;
                let backend = Backend::S3 {
                    endpoint: env("AWS_ENDPOINT_URL"),
                    region: env("AWS_REGION").unwrap_or_else(|| "us-east-1".into()),
                    keys,
                };
                ("s3", backend)
            }
            "gs" => {
                let emulator = env("STORAGE_EMULATOR_HOST").map(|h| {
                    if h.contains("://") { h } else { format!("http://{h}") }
                });
                let key_file = env("GOOGLE_APPLICATION_CREDENTIALS");
                let anonymous =
                    emulator.is_some() && key_file.is_none() && env("GCE_METADATA_HOST").is_none();
                ("gs", Backend::Gcs { emulator, key_file, anonymous })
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
            other => bail!("CELEIRO_BUCKET: unsupported scheme {other}://; use s3://, gs:// or az://"),
        };
        Ok(Self {
            scheme,
            vars,
            name: name.to_string(),
            prefix,
            backend,
        })
    }

    /// Whether versions are Cloud Storage generations.
    pub fn is_gcs(&self) -> bool {
        self.scheme == "gs"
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
            Backend::Gcs { emulator, .. } => emulator
                .clone()
                .unwrap_or_else(|| "https://storage.googleapis.com".into()),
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
                keys,
            } => {
                let credentials = keys.provider(&self.vars)?;
                let endpoint = endpoint
                    .clone()
                    .unwrap_or_else(|| format!("https://s3.{region}.amazonaws.com"));
                let b = AmazonS3Builder::new()
                    .with_bucket_name(&self.name)
                    .with_region(region)
                    .with_credentials(credentials)
                    .with_conditional_put(S3ConditionalPut::ETagMatch)
                    .with_allow_http(endpoint.starts_with("http://"))
                    .with_endpoint(endpoint)
                    .with_virtual_hosted_style_request(false);
                Arc::new(b.build().context("building the S3 client")?)
            }
            Backend::Gcs {
                emulator,
                key_file,
                anonymous,
            } => {
                let mut b = GoogleCloudStorageBuilder::new().with_bucket_name(&self.name);
                if let Some(url) = emulator {
                    b = b.with_base_url(url).with_client_options(
                        object_store::ClientOptions::new().with_allow_http(url.starts_with("http://")),
                    );
                }
                if let Some(path) = key_file {
                    // A service account key; a file of another type is an error.
                    b = b.with_service_account_path(path);
                }
                // Else the metadata server, which honours GCE_METADATA_HOST.
                if *anonymous {
                    // An emulator takes no token. object_store's writes ask
                    // for one even when told to skip signing, so they get a
                    // placeholder the emulator ignores.
                    b = b.with_skip_signature(true).with_credentials(Arc::new(
                        StaticCredentialProvider::new(GcpCredential {
                            bearer: "anonymous".into(),
                        }),
                    ));
                }
                Arc::new(b.build().context("building the Cloud Storage client")?)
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
    fn s3_keys_precedence() {
        let keys = |vars: &[(&str, &str)]| match parse("s3://data", vars).unwrap().backend {
            Backend::S3 { keys, .. } => keys,
            _ => unreachable!(),
        };
        let file = [("AWS_CREDENTIALS_FILE", "/run/keys"), ("AWS_ACCESS_KEY_ID", "id")];
        assert_eq!(keys(&file), AwsKeys::File("/run/keys".into()));
        let both = [
            ("AWS_ACCESS_KEY_ID", "id"),
            ("AWS_SECRET_ACCESS_KEY", "secret"),
            ("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "/creds"),
        ];
        assert!(matches!(keys(&both), AwsKeys::Fixed { .. }));
        let eks = [
            ("AWS_CONTAINER_CREDENTIALS_FULL_URI", "http://169.254.170.23/v1/credentials"),
            ("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE", "/var/run/token"),
        ];
        assert_eq!(keys(&eks), AwsKeys::Container);
        assert!(parse("s3://data", &eks).unwrap().object_store().is_ok());
        // A key id without its secret is an error, not a fall-through.
        assert!(parse("s3://data", &[("AWS_ACCESS_KEY_ID", "id")]).is_err());
    }

    #[test]
    fn gcs() {
        let b = parse("gs://data/p", &[]).unwrap();
        assert!(b.is_gcs());
        assert_eq!(b.workerd_url(), "gs://data/p/workerd");
        assert_eq!(b.endpoint(), "https://storage.googleapis.com");
        let emu = parse("gs://data", &[("STORAGE_EMULATOR_HOST", "127.0.0.1:4443")]).unwrap();
        assert_eq!(emu.endpoint(), "http://127.0.0.1:4443");
        assert!(matches!(emu.backend, Backend::Gcs { anonymous: true, .. }));
        assert!(emu.object_store().is_ok());
        let meta = [("STORAGE_EMULATOR_HOST", "127.0.0.1:4443"), ("GCE_METADATA_HOST", "127.0.0.1:8080")];
        assert!(matches!(parse("gs://data", &meta).unwrap().backend, Backend::Gcs { anonymous: false, .. }));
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
        assert!(parse("ftp://box", S3).is_err());
        assert!(parse("box", S3).is_err());
        assert!(parse("s3:///p", S3).is_err());
    }
}
