//! Updates: which workerd and which celeiro the cluster runs. Both come from
//! their GitHub releases (or a mirror of github.com).
//!
//!   cluster/settings.json   `updates`: how each follows its releases
//!   cluster/workerd.json    the workerd the cluster moves to
//!   cluster/celeiro.json    the celeiro the cluster moves to
//!
//! A record holds the version the cluster moves to, when that began, each
//! binary's SHA-256 as the first node found it, and the versions that failed.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::{CondPut, Store};

pub const WORKERD_TARGET_KEY: &str = "cluster/workerd.json";
pub const CELEIRO_TARGET_KEY: &str = "cluster/celeiro.json";
/// A system worker celeiro keeps up to date: `cluster/system/<role>.json`
/// (`dashboard`, `browser`). Its record is how celeiro knows it manages it.
pub fn system_key(role: &str) -> String {
    format!("cluster/system/{role}.json")
}
/// Failures kept in a record, newest first.
const MAX_FAILURES: usize = 20;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateSettings {
    #[serde(default)]
    pub workerd: WorkerdSettings,
    #[serde(default)]
    pub celeiro: CeleiroSettings,
    /// Whether the system workers celeiro installed (`celeirod system
    /// install`) follow their releases: the dashboard each celeiro, the
    /// browser worker each Kitesurf.
    #[serde(default, skip_serializing_if = "is_default")]
    pub system: SystemMode,
    /// Stands in for `https://github.com` for both (a proxy such as
    /// Artifactory or Nexus, for a cluster without internet access): it must
    /// serve `<owner>/<repo>/releases/latest` and `…/releases/download/…`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<String>,
}

/// How the cluster picks its workerd.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerdSettings {
    #[serde(default)]
    pub mode: WorkerdMode,
    /// The version `pinned` runs, as workerd's releases name it: `1.20261216.1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerdMode {
    /// Follow workerd's latest release.
    #[default]
    Auto,
    /// Run `version`.
    Pinned,
    /// Run the workerd each node was installed with.
    Off,
}

/// How the cluster picks its celeiro.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CeleiroSettings {
    #[serde(default)]
    pub mode: CeleiroMode,
    /// The version `manual` moves to, once chosen: `0.6.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CeleiroMode {
    /// Move to each new release.
    Auto,
    /// Move to `version` when an admin picks it.
    #[default]
    Manual,
    /// Never: something else installs celeiro.
    Off,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemMode {
    #[default]
    Auto,
    Off,
}

fn is_default<T: Default + PartialEq>(t: &T) -> bool {
    *t == T::default()
}

impl UpdateSettings {
    pub fn validate(&mut self) -> Result<()> {
        match (&self.workerd.mode, &self.workerd.version) {
            (WorkerdMode::Pinned, None) => bail!("a pinned workerd needs a version"),
            (_, Some(v)) if WorkerdVersion::parse(v).is_none() => bail!("invalid workerd version {v:?}: like 1.20261216.1"),
            _ => {}
        }
        if let Some(v) = &mut self.celeiro.version {
            *v = v.trim_start_matches('v').to_string();
            if CeleiroVersion::parse(v).is_none() {
                bail!("invalid celeiro version {v:?}: like 0.6.0");
            }
        }
        if let Some(m) = &mut self.mirror {
            *m = m.trim_end_matches('/').to_string();
            let u = url::Url::parse(m).map_err(|e| anyhow::anyhow!("invalid mirror {m:?}: {e}"))?;
            if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() || u.query().is_some() {
                bail!("invalid mirror {m:?}: an http(s) URL without a query");
            }
        }
        Ok(())
    }
}

/// A workerd release, `1.YYYYMMDD.N`, ordered by date then number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct WorkerdVersion(u32, u32, u32);

impl WorkerdVersion {
    pub fn parse(s: &str) -> Option<Self> {
        let [a, b, c] = numbers(s)?;
        (s.split('.').nth(1)?.len() == 8).then_some(Self(a, b, c))
    }
}

/// A celeiro release, `MAJOR.MINOR.PATCH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CeleiroVersion(u32, u32, u32);

impl CeleiroVersion {
    pub fn parse(s: &str) -> Option<Self> {
        let [a, b, c] = numbers(s)?;
        Some(Self(a, b, c))
    }
}

fn numbers(s: &str) -> Option<[u32; 3]> {
    let mut it = s.split('.');
    let mut out = [0; 3];
    for o in &mut out {
        let p = it.next()?;
        if p.is_empty() || p.len() > 9 || !p.bytes().all(|x| x.is_ascii_digit()) {
            return None;
        }
        *o = p.parse().ok()?;
    }
    it.next().is_none().then_some(out)
}

/// `cluster/workerd.json` and `cluster/celeiro.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateTarget {
    /// The version the cluster moves to, or runs.
    pub version: String,
    /// When the cluster chose it.
    pub since_ms: u64,
    /// The version the cluster ran before: where a new node goes when
    /// `version` failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The latest release, as the first node last found it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    /// SHA-256 by binary or file (`workerd-linux-64`,
    /// `celeiro-linux-amd64.tar.gz`), as the first node found it. Every other node checks its download against it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub binaries: BTreeMap<String, String>,
    /// For a system worker: the worker it is deployed as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    /// Versions no node may take again, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<UpdateFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateFailure {
    pub version: String,
    pub node: String,
    pub error: String,
    pub at_ms: u64,
}

impl UpdateTarget {
    pub fn has_failed(&self, version: &str) -> bool {
        self.failed.iter().any(|f| f.version == version)
    }
}

impl Store {
    pub async fn update_target(&self, key: &str) -> Result<Option<UpdateTarget>> {
        self.get_json(key).await
    }

    /// Changes the record at `key` with `f`, retrying when another node
    /// wrote it in between. `f` returns false to leave it as it is.
    pub async fn change_update_target(&self, key: &str, mut f: impl FnMut(&mut UpdateTarget) -> bool) -> Result<UpdateTarget> {
        for _ in 0..8 {
            let current = self.get_with_version(key).await?;
            let (mut t, version) = match &current {
                Some((raw, v)) => (serde_json::from_slice::<UpdateTarget>(raw)?, v.clone()),
                None => (UpdateTarget::default(), None),
            };
            if !f(&mut t) {
                return Ok(t);
            }
            t.failed.truncate(MAX_FAILURES);
            let data = Bytes::from(serde_json::to_vec_pretty(&t)?);
            let written = match (&current, version) {
                (None, _) => self.put_if_absent(key, data).await?,
                (Some(_), Some(v)) => self.put_if_match(key, data, &v).await?,
                (Some(_), None) => {
                    self.put(key, data).await?;
                    CondPut::Written { version: None }
                }
            };
            if matches!(written, CondPut::Written { .. }) {
                return Ok(t);
            }
        }
        bail!("{key} keeps changing; try again")
    }

    /// Marks `version` failed, so no node takes it again.
    pub async fn fail_update(&self, key: &str, version: &str, node: &str, error: &str, at_ms: u64) -> Result<()> {
        let error: String = error.chars().take(2000).collect();
        self.change_update_target(key, |t| {
            if t.has_failed(version) {
                return false;
            }
            t.failed.insert(0, UpdateFailure { version: version.into(), node: node.into(), error: error.clone(), at_ms });
            true
        })
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        let v = |s| WorkerdVersion::parse(s).unwrap();
        assert!(v("1.20261216.1") > v("1.20261209.1"));
        assert!(v("1.20261216.2") > v("1.20261216.1"));
        assert!(v("2.20200101.0") > v("1.20261216.9"));
        for bad in ["", "1.2026121.1", "1.20261216", "1.20261216.1.0", "1.2026121x.1", "v1.20261216.1"] {
            assert!(WorkerdVersion::parse(bad).is_none(), "{bad}");
        }
        let c = |s| CeleiroVersion::parse(s).unwrap();
        assert!(c("0.10.0") > c("0.9.3"));
        assert!(CeleiroVersion::parse("0.6").is_none());
    }

    #[test]
    fn settings() {
        let mut s: UpdateSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.workerd.mode, WorkerdMode::Auto);
        assert_eq!(s.celeiro.mode, CeleiroMode::Manual);
        assert!(s.validate().is_ok());
        let mut p = UpdateSettings { workerd: WorkerdSettings { mode: WorkerdMode::Pinned, version: None }, ..s.clone() };
        assert!(p.validate().is_err());
        p.workerd.version = Some("1.20261216.1".into());
        assert!(p.validate().is_ok());
        let mut c = UpdateSettings { celeiro: CeleiroSettings { mode: CeleiroMode::Manual, version: Some("v0.6.0".into()) }, ..s.clone() };
        assert!(c.validate().is_ok());
        assert_eq!(c.celeiro.version.as_deref(), Some("0.6.0"));
        assert!(UpdateSettings { mirror: Some("github.example.com".into()), ..s.clone() }.validate().is_err());
        let mut m = UpdateSettings { mirror: Some("https://artifacts.example.com/github/".into()), ..s };
        assert!(m.validate().is_ok());
        assert_eq!(m.mirror.as_deref(), Some("https://artifacts.example.com/github"));
    }
}
