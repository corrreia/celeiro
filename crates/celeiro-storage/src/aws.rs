//! S3 keys from where workerd takes them when they are not in the
//! environment (`server/cluster/s3.rs`, `aws_auth.rs`): the file
//! `AWS_CREDENTIALS_FILE` names, reread when it changes, or a container
//! credentials endpoint, EKS Pod Identity's or ECS's, whose keys are
//! replaced before they expire.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use object_store::CredentialProvider;
use object_store::aws::AwsCredential;
use serde::Deserialize;
use tokio::sync::Mutex;

/// ECS's credentials endpoint, which `AWS_CONTAINER_CREDENTIALS_RELATIVE_URI`
/// is a path on.
const ECS_ENDPOINT: &str = "http://169.254.170.2";
/// The hosts a full URL may name over plain HTTP besides loopback: ECS's
/// endpoint and EKS Pod Identity's, IPv4 and IPv6.
const LINK_LOCAL_HOSTS: [&str; 3] = ["169.254.170.2", "169.254.170.23", "[fd00:ec2::23]"];
/// Keys are replaced this long before they expire.
const EARLY: Duration = Duration::from_secs(5 * 60);

fn store_error(e: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> object_store::Error {
    object_store::Error::Generic {
        store: "S3",
        source: e.into(),
    }
}

/// `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and `AWS_SESSION_TOKEN`
/// lines, as an env file writes them; as workerd parses them.
fn parse_keys_file(text: &str) -> Option<AwsCredential> {
    let (mut key_id, mut secret_key, mut token) = (String::new(), String::new(), None);
    for line in text.lines() {
        let line = line.trim().trim_start_matches("export ");
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches(['\'', '"']).to_owned();
        match name.trim() {
            "AWS_ACCESS_KEY_ID" => key_id = value,
            "AWS_SECRET_ACCESS_KEY" => secret_key = value,
            "AWS_SESSION_TOKEN" => token = Some(value),
            _ => {}
        }
    }
    (!key_id.is_empty() && !secret_key.is_empty()).then_some(AwsCredential {
        key_id,
        secret_key,
        token: token.filter(|t| !t.is_empty()),
    })
}

/// Keys from a file, reread when its modification time changes.
#[derive(Debug)]
pub(crate) struct KeysFile {
    path: PathBuf,
    cache: Mutex<(Option<SystemTime>, Arc<AwsCredential>)>,
}

impl KeysFile {
    pub(crate) fn new(path: PathBuf) -> Result<Self> {
        let (modified, keys) = Self::read(&path)?;
        Ok(Self {
            path,
            cache: Mutex::new((modified, Arc::new(keys))),
        })
    }

    fn read(path: &std::path::Path) -> Result<(Option<SystemTime>, AwsCredential)> {
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let keys = parse_keys_file(&text).with_context(|| format!("{}: no credentials", path.display()))?;
        Ok((modified, keys))
    }
}

#[async_trait]
impl CredentialProvider for KeysFile {
    type Credential = AwsCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<AwsCredential>> {
        let mut cache = self.cache.lock().await;
        let modified = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if modified != cache.0 {
            // A file caught mid-replacement keeps the keys in use.
            if let Ok((modified, keys)) = Self::read(&self.path) {
                *cache = (modified, Arc::new(keys));
            }
        }
        Ok(cache.1.clone())
    }
}

#[derive(Debug)]
enum Authorization {
    None,
    /// Reread for every request: the platform replaces it.
    File(PathBuf),
    Value(String),
}

/// Temporary keys from a container credentials endpoint.
#[derive(Debug)]
pub(crate) struct Container {
    url: String,
    authorization: Authorization,
    client: reqwest::Client,
    cache: Mutex<Option<(Instant, Arc<AwsCredential>)>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Answer {
    access_key_id: String,
    secret_access_key: String,
    token: Option<String>,
    expiration: String,
}

/// Whether `url` may carry a token: https, or http to a loopback address or
/// one of the platforms' link-local endpoints.
fn check_url(url: &str) -> Result<()> {
    let parsed = reqwest::Url::parse(url).with_context(|| format!("AWS_CONTAINER_CREDENTIALS_FULL_URI {url:?}"))?;
    let host = match parsed.host() {
        Some(url::Host::Ipv6(ip)) => format!("[{ip}]"),
        Some(h) => h.to_string(),
        None => String::new(),
    };
    let loopback = match parsed.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(d)) => d == "localhost",
        None => false,
    };
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if loopback || LINK_LOCAL_HOSTS.contains(&host.as_str()) => Ok(()),
        _ => bail!(
            "AWS_CONTAINER_CREDENTIALS_FULL_URI {url:?} must be https, or http on a loopback \
             address or the EKS or ECS credentials endpoint"
        ),
    }
}

impl Container {
    /// The endpoint the environment names, as workerd reads it; None when
    /// it names none.
    pub(crate) fn from_env(env: &dyn Fn(&str) -> Option<String>) -> Result<Option<Self>> {
        let url = match (
            env("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"),
            env("AWS_CONTAINER_CREDENTIALS_FULL_URI"),
        ) {
            (Some(path), _) if path.starts_with('/') => format!("{ECS_ENDPOINT}{path}"),
            (Some(path), _) => bail!("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI {path:?} must start with /"),
            (None, Some(url)) => {
                check_url(&url)?;
                url
            }
            (None, None) => return Ok(None),
        };
        let authorization = match (
            env("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE"),
            env("AWS_CONTAINER_AUTHORIZATION_TOKEN"),
        ) {
            (Some(path), _) => Authorization::File(PathBuf::from(path)),
            (None, Some(value)) => Authorization::Value(value),
            (None, None) => Authorization::None,
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .no_proxy()
            .build()
            .context("building the credentials client")?;
        Ok(Some(Self {
            url,
            authorization,
            client,
            cache: Mutex::new(None),
        }))
    }

    async fn fetch(&self) -> Result<(Instant, AwsCredential)> {
        let mut request = self.client.get(&self.url);
        let token = match &self.authorization {
            Authorization::None => None,
            Authorization::File(path) => Some(
                std::fs::read_to_string(path)
                    .with_context(|| format!("reading {}", path.display()))?
                    .trim()
                    .to_string(),
            ),
            Authorization::Value(v) => Some(v.clone()),
        };
        if let Some(token) = token {
            request = request.header("authorization", token);
        }
        let response = request.send().await.context("asking the container credentials endpoint")?;
        let status = response.status();
        let body = response.bytes().await?;
        if !status.is_success() {
            let first = String::from_utf8_lossy(&body).lines().next().unwrap_or("").to_string();
            bail!("the container credentials endpoint answered {status}: {first}");
        }
        let answer: Answer = serde_json::from_slice(&body).context("unexpected credentials answer")?;
        if answer.access_key_id.is_empty() || answer.secret_access_key.is_empty() {
            bail!("the credentials answer has an empty AccessKeyId or SecretAccessKey");
        }
        let expiration = chrono::DateTime::parse_from_rfc3339(&answer.expiration)
            .with_context(|| format!("the answer's Expiration {:?} is not a time", answer.expiration))?;
        let lifetime = (expiration.to_utc() - chrono::Utc::now())
            .to_std()
            .ok()
            .filter(|d| !d.is_zero())
            .with_context(|| format!("the answer's keys expired at {}", answer.expiration))?;
        let keys = AwsCredential {
            key_id: answer.access_key_id,
            secret_key: answer.secret_access_key,
            token: answer.token.filter(|t| !t.is_empty()),
        };
        Ok((Instant::now() + lifetime.saturating_sub(EARLY.min(lifetime / 2)), keys))
    }
}

#[async_trait]
impl CredentialProvider for Container {
    type Credential = AwsCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<AwsCredential>> {
        let mut cache = self.cache.lock().await;
        if let Some((renew, keys)) = &*cache
            && Instant::now() < *renew
        {
            return Ok(keys.clone());
        }
        match self.fetch().await {
            Ok((renew, keys)) => {
                let keys = Arc::new(keys);
                *cache = Some((renew, keys.clone()));
                Ok(keys)
            }
            Err(e) => Err(store_error(format!("{e:#}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_file() {
        let k = parse_keys_file("export AWS_ACCESS_KEY_ID='a'\nAWS_SECRET_ACCESS_KEY = \"b\"\n# x\nAWS_SESSION_TOKEN=\n").unwrap();
        assert_eq!((k.key_id.as_str(), k.secret_key.as_str(), k.token), ("a", "b", None));
        assert!(parse_keys_file("AWS_ACCESS_KEY_ID=a").is_none());
    }

    #[test]
    fn container_urls() {
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
        };
        let c = Container::from_env(&env(&[("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "/v2/creds")]))
            .unwrap()
            .unwrap();
        assert_eq!(c.url, "http://169.254.170.2/v2/creds");
        assert!(Container::from_env(&env(&[("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "v2")])).is_err());
        for ok in ["http://169.254.170.23/v1/credentials", "http://127.0.0.1:9/x", "https://creds.example/x"] {
            assert!(check_url(ok).is_ok(), "{ok}");
        }
        assert!(check_url("http://creds.example/x").is_err());
        assert!(Container::from_env(&env(&[])).unwrap().is_none());
    }
}
