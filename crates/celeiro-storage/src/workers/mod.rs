//! Worker manifests in S3.
//!
//! Layout:
//!   workers/<name>/manifest.json               current version pointer + config
//!   workers/<name>/versions/<version>/<module> uploaded code (main module)
//!   workers/<name>/versions/<version>/modules/<module>  its other modules
//!   workers/<name>/versions/<version>/assets/<path>     its static assets
//!   workers/<name>/versions/<version>/manifest.json  manifest as deployed (for rollback)
//!   hosts/<host>                               which worker owns a hostname
//!   secrets/<name>/<id>.json                   a worker's secret values
//!   nodes/<node>.json                          node heartbeat + stats
//!
//! Code is written before the manifest, so a node never sees a manifest
//! pointing at missing code.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::Store;

mod bindings;
mod deploy;
mod manifest;
mod names;
mod reach;
mod reads;
mod secrets;
mod usage;
mod vars;
mod validate;

pub use bindings::*;
pub use manifest::*;
pub use names::*;
pub use reach::{API_ROLE, SYSTEM_LABEL, admins_only, check_reach};
pub use reads::*;
pub use usage::*;
use validate::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_and_labels() {
        for ok in ["demo.celeiro.example", "192.0.2.10", "a_b.localhost", "[::1]", "[fe80::1]"] {
            assert!(validate_host(ok).is_ok(), "{ok}");
        }
        for bad in ["", "Demo.example", "a.example:8080", "a..b", "a/b", "[::1", "[]", "a b", &"x".repeat(64)] {
            assert!(validate_host(bad).is_err(), "{bad}");
        }
        let labels = |pairs: &[(&str, &str)]| {
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>()
        };
        assert!(validate_labels(&labels(&[("owner", "42"), ("example.com/team", "a b")])).is_ok());
        for bad in [("Owner", "x"), ("-x", "x"), ("", "x"), ("k", "a\nb")] {
            assert!(validate_labels(&labels(&[bad])).is_err(), "{bad:?}");
        }
        assert!(validate_labels(&(0..33).map(|i| (format!("k{i}"), String::new())).collect()).is_err());
        assert_eq!(parse_label("owner=").unwrap(), ("owner".into(), String::new()));
        assert!(parse_label("owner").is_err());
    }

    #[test]
    fn a_worker_without_main_serves_only_assets() {
        let site = WorkerManifest {
            name: "site".into(),
            compatibility_date: "2026-12-01".into(),
            assets: Some(Assets { binding: None, config: serde_json::json!({}), files: 1 }),
            ..Default::default()
        };
        assert!(site.is_assets_only());
        assert!(validate_main(&site).is_ok());
        let none = WorkerManifest { assets: None, ..site.clone() };
        assert!(validate_main(&none).unwrap_err().to_string().contains("has none"));
        let mut vars = site.clone();
        vars.vars.insert("A".into(), "b".into());
        assert_eq!(validate_main(&vars).unwrap_err().to_string(), "vars needs a Worker, but there is no main module");
    }

    #[test]
    fn names() {
        assert!(validate_worker_name("hello-1").is_ok());
        for bad in ["", "-x", "Hello", "a/b", "a.b", &"x".repeat(64)] {
            assert!(validate_worker_name(bad).is_err(), "{bad}");
        }
        assert!(validate_module_name("worker.js").is_ok());
        assert!(validate_module_name("../x.js").is_err());
        let r2 = |b: &str, n: &str| R2BucketBinding { binding: b.into(), bucket: n.into() }.validate();
        assert!(r2("MY_BUCKET", "photos-1").is_ok());
        for (b, n) in [("1X", "photos"), ("X", "ab"), ("X", "Photos"), ("X", "-ab"), ("X-Y", "abc")] {
            assert!(r2(b, n).is_err(), "{b}={n}");
        }
        let kv = |n: &str| KvNamespaceBinding { binding: "KV".into(), namespace: n.into() }.validate();
        for ok in ["sessions", "SESSIONS", "0f2ac74b498b48028cb68387c421e279", "a_b-c"] {
            assert!(kv(ok).is_ok(), "{ok}");
        }
        for bad in ["", "a/b", "a.b", &"x".repeat(65)] {
            assert!(kv(bad).is_err(), "{bad}");
        }
        let d = DurableObjectBinding { binding: "ROOMS".into(), class: "ChatRoom".into(), worker: Some("chat".into()) };
        assert_eq!((d.validate().is_ok(), d.owner("x")), (true, "chat"));
        assert!(DurableObjectBinding { binding: "C".into(), class: "1x".into(), worker: None }.validate().is_err());
        assert!(QueueBinding { binding: "JOBS".into(), queue: "Jobs".into() }.validate().is_err());
        assert!(validate_cron("*/5 * * * *").is_ok());
        assert!(validate_cron("\"; rm").is_err());
        assert_eq!(
            uuid_v7_ms("01a250ec-7ce0-7182-b2f2-6acac8a393fd"),
            Some(0x01a250ec7ce0)
        );
        assert_eq!(uuid_v7_ms("not-a-uuid"), None);
    }
}
