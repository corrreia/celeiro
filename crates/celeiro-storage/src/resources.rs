//! Resources of the cluster that Workers bind by id, as Cloudflare keeps them
//! per account: Hyperdrive configs and mTLS certificates. Their credentials
//! are sealed (`kms.rs`) and only nodes read them back.
//!
//!   hyperdrive/<id>.json       a Hyperdrive config: its origin, without the password
//!   hyperdrive/<id>.password   the origin's password, sealed
//!   mtls/<id>.json             an mTLS certificate: its chain, without the key
//!   mtls/<id>.key              the certificate's private key, sealed

use anyhow::{Result, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::Store;
use crate::workers::validate_store_name;

/// Where a Hyperdrive config connects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HyperdriveOrigin {
    /// `postgresql` or `mysql`.
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HyperdriveConfig {
    pub id: String,
    pub origin: HyperdriveOrigin,
    pub created_ms: u64,
    #[serde(default)]
    pub modified_ms: u64,
}

impl HyperdriveOrigin {
    /// Reads `postgres://user:password@host:port/database` (or `postgresql:`,
    /// `mysql:`) into an origin and its password, as `wrangler hyperdrive
    /// create --connection-string` does.
    pub fn parse(connection_string: &str) -> Result<(Self, String)> {
        let u = url::Url::parse(connection_string).map_err(|e| anyhow::anyhow!("invalid connection string: {e}"))?;
        let scheme = match u.scheme() {
            "postgres" | "postgresql" => "postgresql",
            "mysql" => "mysql",
            other => bail!("invalid connection string: scheme {other}: — postgres, postgresql or mysql"),
        };
        let decode = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
        let origin = HyperdriveOrigin {
            scheme: scheme.into(),
            host: u.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']').into(),
            port: u.port().unwrap_or(if scheme == "mysql" { 3306 } else { 5432 }),
            database: decode(u.path().trim_start_matches('/')),
            user: decode(u.username()),
        };
        origin.validate()?;
        Ok((origin, decode(u.password().unwrap_or_default())))
    }

    pub fn validate(&self) -> Result<()> {
        if !matches!(self.scheme.as_str(), "postgresql" | "mysql") {
            bail!("invalid scheme {:?}: postgresql or mysql", self.scheme);
        }
        let host_ok = !self.host.is_empty()
            && self.host.len() <= 253
            && self.host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.:_".contains(&b));
        if !host_ok {
            bail!("invalid host {:?}", self.host);
        }
        if self.port == 0 {
            bail!("invalid port 0");
        }
        for (what, v) in [("database", &self.database), ("user", &self.user)] {
            if v.is_empty() || v.len() > 128 || v.chars().any(char::is_control) {
                bail!("invalid {what} {v:?}");
            }
        }
        Ok(())
    }

    /// The address workerd connects to.
    pub fn address(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// An mTLS client certificate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MtlsCertificate {
    pub id: String,
    /// PEM, the leaf first.
    pub certificate_chain: String,
    /// The leaf's subject and issuer, as `CN=...` when they have one.
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub issuer: String,
    /// The leaf's notAfter, in seconds since the epoch.
    #[serde(default)]
    pub expires: Option<i64>,
    pub created_ms: u64,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn hyperdrive_key(id: &str) -> String {
    format!("hyperdrive/{id}.json")
}
fn hyperdrive_password_key(id: &str) -> String {
    format!("hyperdrive/{id}.password")
}
fn mtls_key(id: &str) -> String {
    format!("mtls/{id}.json")
}
fn mtls_private_key(id: &str) -> String {
    format!("mtls/{id}.key")
}

/// The ids under `prefix`, from keys ending in `suffix`.
fn ids(keys: Vec<String>, prefix: &str, suffix: &str) -> Vec<String> {
    let mut out: Vec<String> = keys
        .into_iter()
        .filter_map(|k| k.strip_prefix(prefix).and_then(|r| r.strip_suffix(suffix)).map(str::to_owned))
        .collect();
    out.sort();
    out
}

impl Store {
    pub async fn list_hyperdrive(&self) -> Result<Vec<HyperdriveConfig>> {
        let mut out = Vec::new();
        for id in ids(self.list("hyperdrive/").await?, "hyperdrive/", ".json") {
            if let Some(c) = self.get_hyperdrive(&id).await? {
                out.push(c);
            }
        }
        Ok(out)
    }

    pub async fn get_hyperdrive(&self, id: &str) -> Result<Option<HyperdriveConfig>> {
        validate_store_name("Hyperdrive config", id)?;
        self.get_json(&hyperdrive_key(id)).await
    }

    /// Creates or replaces a Hyperdrive config. `password` replaces the one
    /// stored when given; a new config needs one.
    pub async fn put_hyperdrive(&self, id: &str, origin: HyperdriveOrigin, password: Option<&str>) -> Result<HyperdriveConfig> {
        validate_store_name("Hyperdrive config", id)?;
        origin.validate()?;
        let current = self.get_hyperdrive(id).await?;
        if current.is_none() && password.is_none() {
            bail!("Hyperdrive config {id}: a new config needs the origin's password");
        }
        if let Some(p) = password {
            if p.len() > 1024 {
                bail!("invalid password: at most 1024 bytes");
            }
            let key = hyperdrive_password_key(id);
            let sealed = self.seal(&key, p.as_bytes()).await?;
            self.put(&key, sealed).await?;
        }
        let now = now_ms();
        let c = HyperdriveConfig {
            id: id.into(),
            origin,
            created_ms: current.map_or(now, |c| c.created_ms),
            modified_ms: now,
        };
        self.put(&hyperdrive_key(id), serde_json::to_vec_pretty(&c)?.into()).await?;
        self.bump_generation().await;
        Ok(c)
    }

    /// The origin's password, for the nodes that connect to it.
    pub async fn hyperdrive_password(&self, id: &str) -> Result<String> {
        let key = hyperdrive_password_key(id);
        let Some(raw) = self.get(&key).await? else { bail!("Hyperdrive config {id} has no password") };
        let sealed = crate::kms::Sealed::parse(&raw).ok_or_else(|| anyhow::anyhow!("{key} is not sealed"))?;
        Ok(String::from_utf8(self.open(&key, &sealed).await?)?)
    }

    /// Deletes a config no live worker binds.
    pub async fn delete_hyperdrive(&self, id: &str) -> Result<bool> {
        if self.get_hyperdrive(id).await?.is_none() {
            return Ok(false);
        }
        if let Some(w) = self.list_workers().await?.into_iter().find(|w| w.hyperdrive.iter().any(|b| b.id == id)) {
            return Err(crate::Conflict(format!("Hyperdrive config {id} is bound by worker {}", w.name)).into());
        }
        self.delete(&hyperdrive_password_key(id)).await?;
        self.delete(&hyperdrive_key(id)).await?;
        self.bump_generation().await;
        Ok(true)
    }

    pub async fn list_mtls(&self) -> Result<Vec<MtlsCertificate>> {
        let mut out = Vec::new();
        for id in ids(self.list("mtls/").await?, "mtls/", ".json") {
            if let Some(c) = self.get_mtls(&id).await? {
                out.push(c);
            }
        }
        Ok(out)
    }

    pub async fn get_mtls(&self, id: &str) -> Result<Option<MtlsCertificate>> {
        validate_store_name("mTLS certificate", id)?;
        self.get_json(&mtls_key(id)).await
    }

    /// Stores a client certificate and its private key, both PEM.
    pub async fn put_mtls(&self, id: &str, certificate_chain: &str, private_key: &str) -> Result<MtlsCertificate> {
        validate_store_name("mTLS certificate", id)?;
        let ders = pem_blocks(certificate_chain, "CERTIFICATE");
        let Some(leaf) = ders.first() else { bail!("invalid certificate: no PEM CERTIFICATE block") };
        if pem_blocks(private_key, "PRIVATE KEY").is_empty()
            && pem_blocks(private_key, "RSA PRIVATE KEY").is_empty()
            && pem_blocks(private_key, "EC PRIVATE KEY").is_empty()
        {
            bail!("invalid private key: no PEM PRIVATE KEY block");
        }
        let info = cert_info(leaf);
        let key = mtls_private_key(id);
        let sealed = self.seal(&key, private_key.as_bytes()).await?;
        self.put(&key, sealed).await?;
        let c = MtlsCertificate {
            id: id.into(),
            certificate_chain: certificate_chain.trim().to_string() + "\n",
            subject: info.as_ref().map(|i| i.subject.clone()).unwrap_or_default(),
            issuer: info.as_ref().map(|i| i.issuer.clone()).unwrap_or_default(),
            expires: info.and_then(|i| i.not_after),
            created_ms: now_ms(),
        };
        self.put(&mtls_key(id), serde_json::to_vec_pretty(&c)?.into()).await?;
        self.bump_generation().await;
        Ok(c)
    }

    pub async fn mtls_private_key(&self, id: &str) -> Result<String> {
        let key = mtls_private_key(id);
        let Some(raw) = self.get(&key).await? else { bail!("mTLS certificate {id} has no private key") };
        let sealed = crate::kms::Sealed::parse(&raw).ok_or_else(|| anyhow::anyhow!("{key} is not sealed"))?;
        Ok(String::from_utf8(self.open(&key, &sealed).await?)?)
    }

    pub async fn delete_mtls(&self, id: &str) -> Result<bool> {
        if self.get_mtls(id).await?.is_none() {
            return Ok(false);
        }
        if let Some(w) = self
            .list_workers()
            .await?
            .into_iter()
            .find(|w| w.mtls_certificates.iter().any(|b| b.certificate == id))
        {
            return Err(crate::Conflict(format!("mTLS certificate {id} is bound by worker {}", w.name)).into());
        }
        self.delete(&mtls_private_key(id)).await?;
        self.delete(&mtls_key(id)).await?;
        self.bump_generation().await;
        Ok(true)
    }
}

/// The DER of each PEM block labelled `label`.
fn pem_blocks(pem: &str, label: &str) -> Vec<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let mut out = Vec::new();
    let mut rest = pem;
    while let Some(i) = rest.find(&begin) {
        let after = &rest[i + begin.len()..];
        let Some(j) = after.find(&end) else { break };
        let b64: String = after[..j].chars().filter(|c| !c.is_whitespace()).collect();
        if let Ok(der) = base64::engine::general_purpose::STANDARD.decode(b64) {
            out.push(der);
        }
        rest = &after[j + end.len()..];
    }
    out
}

struct CertInfo {
    subject: String,
    issuer: String,
    not_after: Option<i64>,
}

/// A DER element: its tag, and its contents.
fn der(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (first as usize, rest)
    } else {
        let n = (first & 0x7f) as usize;
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        (rest[..n].iter().fold(0usize, |a, &b| (a << 8) | b as usize), &rest[n..])
    };
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

/// The common name of an X.501 Name, else its first printable value.
fn name(mut seq: &[u8]) -> String {
    let mut first = None;
    while let Some((_, set, rest)) = der(seq) {
        seq = rest;
        let Some((_, atv, _)) = der(set) else { continue };
        let Some((_, oid, rest)) = der(atv) else { continue };
        let Some((_, value, _)) = der(rest) else { continue };
        let value = String::from_utf8_lossy(value).into_owned();
        if oid == [0x55, 0x04, 0x03] {
            return format!("CN={value}");
        }
        first.get_or_insert(value);
    }
    first.unwrap_or_default()
}

/// `YYMMDDhhmmssZ` (UTCTime) or `YYYYMMDDhhmmssZ` (GeneralizedTime).
fn time(tag: u8, v: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(v).ok()?;
    let full = match tag {
        0x17 => {
            let yy: i32 = s.get(..2)?.parse().ok()?;
            format!("{}{s}", if yy >= 50 { 19 } else { 20 })
        }
        0x18 => s.to_string(),
        _ => return None,
    };
    chrono::NaiveDateTime::parse_from_str(full.trim_end_matches('Z'), "%Y%m%d%H%M%S").ok().map(|t| t.and_utc().timestamp())
}

fn cert_info(cert: &[u8]) -> Option<CertInfo> {
    let (_, cert, _) = der(cert)?;
    let (_, tbs, _) = der(cert)?;
    let mut rest = tbs;
    let (tag, _, r) = der(rest)?;
    if tag == 0xa0 {
        rest = r; // explicit version
    }
    let (_, _, r) = der(rest)?; // serial
    let (_, _, r) = der(r)?; // signature algorithm
    let (_, issuer, r) = der(r)?;
    let (_, validity, r) = der(r)?;
    let (_, subject, _) = der(r)?;
    let (_, _, v) = der(validity)?; // notBefore
    let (tag, after, _) = der(v)?;
    Some(CertInfo { subject: name(subject), issuer: name(issuer), not_after: time(tag, after) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_strings() {
        let (o, p) = HyperdriveOrigin::parse("postgres://app:s%40cret@db.internal:6543/shop").unwrap();
        assert_eq!((o.scheme.as_str(), o.host.as_str(), o.port, o.database.as_str(), o.user.as_str()), ("postgresql", "db.internal", 6543, "shop", "app"));
        assert_eq!(p, "s@cret");
        assert_eq!(o.address(), "db.internal:6543");
        let (o, _) = HyperdriveOrigin::parse("mysql://root:x@[fd00::5]/app").unwrap();
        assert_eq!((o.port, o.address().as_str()), (3306, "[fd00::5]:3306"));
        for bad in ["http://a:b@c/d", "postgres://a:b@/d", "postgres://a:b@c/", "nonsense"] {
            assert!(HyperdriveOrigin::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_a_certificate() {
        let pem = "-----BEGIN CERTIFICATE-----
MIIBZjCCAQygAwIBAgIUZ3whweeEQPHAhEzIuvA7D/BM1RkwCgYIKoZIzj0EAwIw
GTEXMBUGA1UEAwwOY2xpZW50LmV4YW1wbGUwHhcNMjYxMjE2MjM1NzMxWhcNMzYx
MjEzMjM1NzMxWjAZMRcwFQYDVQQDDA5jbGllbnQuZXhhbXBsZTBZMBMGByqGSM49
AgEGCCqGSM49AwEHA0IABGO/7vXcKJuQyMVVcYX871Sj9w1Pb2iUM9ZMuwwyhh+O
Yx6seKIap5K/z0lzazf2INHqa4GKcXupdMnXUI49uOCjMjAwMB0GA1UdDgQWBBTB
fh6Bp12UGJDJ1oNptK5DqwyLJjAPBgNVHRMBAf8EBTADAQH/MAoGCCqGSM49BAMC
A0gAMEUCIQCPFSlTPTeZmTg8Te3uETtjdVn0lGlhrp6vqz2zvSkjXQIgYdODhT48
SWDGzzzV6Xg7dR0NS796lgv612+iXHCPYHo=
-----END CERTIFICATE-----";
        let ders = pem_blocks(pem, "CERTIFICATE");
        assert_eq!(ders.len(), 1);
        let info = cert_info(&ders[0]).unwrap();
        assert_eq!((info.subject.as_str(), info.issuer.as_str()), ("CN=client.example", "CN=client.example"));
        assert_eq!(info.not_after, Some(2112825451));
        assert_eq!(time(0x18, b"20361213235731Z"), Some(2112825451));
    }
}
