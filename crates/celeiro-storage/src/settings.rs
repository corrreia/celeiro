//! The cluster's settings that can change while it runs, kept in the bucket
//! so every node reads the same ones and any client (the CLI, SYS, so the
//! dashboard) can change them. What a node needs before it can read the
//! bucket stays in its environment.
//!
//!   cluster/settings.json       the settings
//!   cluster/otlp-headers.json   the OTLP exporter's headers, sealed (`kms.rs`)
//!   cluster/workerd.json        the workerd the cluster moves to (`updates.rs`)
//!   cluster/celeiro.json        the celeiro the cluster moves to (`updates.rs`)

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::Store;

pub const SETTINGS_KEY: &str = "cluster/settings.json";
const OTLP_HEADERS_KEY: &str = "cluster/otlp-headers.json";
const MAX_HEADERS: usize = 16;

/// The worker `browser` bindings use unless the cluster's settings name another.
pub const DEFAULT_BROWSER_WORKER: &str = "kitesurf";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterSettings {
    /// Where every node pushes OpenTelemetry; none when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otlp: Option<OtlpSettings>,
    /// The worker that runs headless browsers for `browser` bindings
    /// (Kitesurf); `kitesurf` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<BrowserSettings>,
    /// How workerd and celeiro follow their releases (`updates.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<crate::UpdateSettings>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserSettings {
    pub worker: String,
}

/// An OTLP/HTTP collector, as `OTEL_EXPORTER_OTLP_ENDPOINT` names one:
/// signals go to `<endpoint>/v1/traces`, `/v1/logs` and `/v1/metrics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OtlpSettings {
    pub endpoint: String,
    /// workerd's spans: one per invocation and per binding call.
    #[serde(default = "yes")]
    pub traces: bool,
    /// The invocations' `console` calls and uncaught exceptions.
    #[serde(default = "yes")]
    pub logs: bool,
    /// celeiro's metrics: each node pushes its own, one node the cluster's.
    #[serde(default = "yes")]
    pub metrics: bool,
    /// Seconds between metric pushes.
    #[serde(default = "metrics_interval")]
    pub metrics_interval_s: u64,
    /// Names of the headers sent along (credentials); their values are
    /// sealed apart and never read back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<String>,
}

fn yes() -> bool {
    true
}
fn metrics_interval() -> u64 {
    30
}

impl OtlpSettings {
    pub fn validate(&self) -> Result<()> {
        let u = url::Url::parse(&self.endpoint).map_err(|e| anyhow::anyhow!("invalid OTLP endpoint {:?}: {e}", self.endpoint))?;
        if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() || u.query().is_some() {
            bail!("invalid OTLP endpoint {:?}: an http(s) URL without a query", self.endpoint);
        }
        if !(5..=3600).contains(&self.metrics_interval_s) {
            bail!("invalid metrics_interval_s: 5 to 3600 seconds");
        }
        Ok(())
    }
}

fn validate_header(name: &str, value: &str) -> Result<()> {
    let ok = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    if !ok {
        bail!("invalid header name {name:?}");
    }
    if value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) || value.len() > 4096 {
        bail!("invalid value for header {name}");
    }
    Ok(())
}

impl Store {
    pub async fn cluster_settings(&self) -> Result<ClusterSettings> {
        Ok(self.get_json(SETTINGS_KEY).await?.unwrap_or_default())
    }

    /// Replaces the settings. `headers` replaces the OTLP headers when given
    /// (empty removes them) and keeps those set before otherwise; the names
    /// in `s.otlp.headers` are ignored for theirs.
    pub async fn put_cluster_settings(&self, mut s: ClusterSettings, headers: Option<BTreeMap<String, String>>) -> Result<ClusterSettings> {
        let current = self.cluster_settings().await?;
        if let Some(b) = &s.browser {
            crate::workers::validate_worker_name(&b.worker)?;
        }
        if let Some(u) = &mut s.updates {
            u.validate()?;
        }
        if let Some(o) = &mut s.otlp {
            o.endpoint = o.endpoint.trim_end_matches('/').to_string();
            o.validate()?;
            o.headers = match &headers {
                Some(h) => h.keys().cloned().collect(),
                None => current.otlp.as_ref().map(|c| c.headers.clone()).unwrap_or_default(),
            };
        }
        match (&s.otlp, headers) {
            (Some(_), Some(h)) if !h.is_empty() => {
                if h.len() > MAX_HEADERS {
                    bail!("invalid headers: at most {MAX_HEADERS}");
                }
                for (k, v) in &h {
                    validate_header(k, v)?;
                }
                let sealed = self.seal(OTLP_HEADERS_KEY, &serde_json::to_vec(&h)?).await?;
                self.put(OTLP_HEADERS_KEY, sealed).await?;
            }
            (None, _) | (Some(_), Some(_)) => {
                self.delete(OTLP_HEADERS_KEY).await?;
            }
            (Some(_), None) => {}
        }
        self.put(SETTINGS_KEY, serde_json::to_vec_pretty(&s)?.into()).await?;
        self.bump_generation().await;
        Ok(s)
    }

    /// The OTLP headers' values, for the nodes that send them.
    pub async fn otlp_headers(&self) -> Result<BTreeMap<String, String>> {
        let Some(raw) = self.get(OTLP_HEADERS_KEY).await? else {
            return Ok(BTreeMap::new());
        };
        let sealed = crate::kms::Sealed::parse(&raw).ok_or_else(|| anyhow::anyhow!("{OTLP_HEADERS_KEY} is not sealed"))?;
        Ok(serde_json::from_slice(&self.open(OTLP_HEADERS_KEY, &sealed).await?)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn otlp_settings() {
        let s: OtlpSettings = serde_json::from_str(r#"{"endpoint":"https://otel.example.com:4318"}"#).unwrap();
        assert!(s.traces && s.logs && s.metrics && s.metrics_interval_s == 30);
        assert!(s.validate().is_ok());
        for bad in ["otel.example.com", "ftp://x", "http://x?a=b"] {
            assert!(OtlpSettings { endpoint: bad.into(), ..s.clone() }.validate().is_err(), "{bad}");
        }
        assert!(validate_header("authorization", "Bearer x").is_ok());
        assert!(validate_header("bad header", "x").is_err());
        assert!(validate_header("x", "a\nb").is_err());
    }
}
