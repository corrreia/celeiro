//! Generates workerd's capnp config for a set of workers.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Result, bail};
use cellar_storage::{SysAccess, WorkerManifest};

/// A worker as materialized on disk for one generation.
pub struct LocalWorker<'a> {
    pub manifest: &'a WorkerManifest,
    /// Module path relative to the config file.
    pub module_path: String,
    /// Absolute path of the unix socket workerd listens on for this worker.
    pub socket: &'a Path,
}

/// Header carrying the bucket name to cellar's R2 service.
pub const R2_BUCKET_HEADER: &str = "cellar-r2-bucket";
/// Header carrying the namespace name to cellar's KV service.
pub const KV_NAMESPACE_HEADER: &str = "cellar-kv-namespace";

/// Sockets of cellar's binding services.
#[derive(Debug, Default, Clone, Copy)]
pub struct BindingSockets<'a> {
    pub r2: Option<&'a Path>,
    pub kv: Option<&'a Path>,
    /// SYS API socket that refuses writes.
    pub sys_read: Option<&'a Path>,
    /// SYS API socket that allows deploys.
    pub sys_admin: Option<&'a Path>,
}

/// File name of the `cellar:sys` wrapper module inside a generation dir.
pub const SYS_MODULE_FILE: &str = "cellar-sys.js";
/// Source of the `cellar:sys` wrapper module.
pub const SYS_MODULE_SOURCE: &str = include_str!("sys.js");

fn sys_service(access: SysAccess) -> String {
    format!("cellar-sys:{}", access.as_str())
}

fn r2_service(bucket: &str) -> String {
    format!("cellar-r2:{bucket}")
}

fn kv_service(ns: &str) -> String {
    format!("cellar-kv:{ns}")
}

/// One external service per bucket/namespace, all on the binding type's
/// socket; workerd injects the name as a header, so a worker can only reach
/// what it is bound to.
fn render_binding_services(
    out: &mut String,
    names: Vec<&str>,
    socket: Option<&Path>,
    kind: &str,
    header: &str,
    service: fn(&str) -> String,
) -> Result<()> {
    let mut names = names;
    names.sort_unstable();
    names.dedup();
    if names.is_empty() {
        return Ok(());
    }
    let Some(sock) = socket.and_then(|p| p.to_str()) else {
        bail!("{kind} bindings need the {kind} service socket")
    };
    for n in names {
        cellar_storage::validate_bucket_name(n)?;
        writeln!(
            out,
            "    (name = {}, external = (address = {}, http = (injectRequestHeaders = [(name = {}, value = {})]))),",
            q(&service(n)),
            q(&format!("unix:{sock}")),
            q(header),
            q(n)
        )?;
    }
    Ok(())
}

pub fn render(workers: &[LocalWorker<'_>], sockets_for: BindingSockets<'_>) -> Result<String> {
    let mut services = String::new();
    let mut sockets = String::new();
    let mut defs = String::new();

    let buckets = workers
        .iter()
        .flat_map(|w| w.manifest.r2_buckets.iter().map(|b| b.bucket.as_str()))
        .collect();
    render_binding_services(
        &mut services,
        buckets,
        sockets_for.r2,
        "R2",
        R2_BUCKET_HEADER,
        r2_service,
    )?;
    let namespaces = workers
        .iter()
        .flat_map(|w| {
            w.manifest
                .kv_namespaces
                .iter()
                .map(|b| b.namespace.as_str())
        })
        .collect();
    render_binding_services(
        &mut services,
        namespaces,
        sockets_for.kv,
        "KV",
        KV_NAMESPACE_HEADER,
        kv_service,
    )?;

    let mut grants: Vec<SysAccess> = workers.iter().filter_map(|w| w.manifest.sys).collect();
    grants.sort_by_key(|a| a.as_str());
    grants.dedup();
    for access in &grants {
        let sock = match access {
            SysAccess::Read => sockets_for.sys_read,
            SysAccess::Admin => sockets_for.sys_admin,
        };
        let Some(sock) = sock.and_then(|p| p.to_str()) else {
            bail!("SYS bindings need the SYS service sockets")
        };
        writeln!(
            services,
            "    (name = {}, external = (address = {}, http = ())),",
            q(&sys_service(*access)),
            q(&format!("unix:{sock}"))
        )?;
    }

    for (i, w) in workers.iter().enumerate() {
        let m = w.manifest;
        validate_date(&m.compatibility_date)?;
        for f in &m.compatibility_flags {
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                bail!("worker {}: invalid compatibility flag {f:?}", m.name);
            }
        }
        let Some(socket) = w.socket.to_str() else {
            bail!("non-utf8 socket path")
        };

        writeln!(services, "    (name = {}, worker = .w{i}),", q(&m.name))?;
        writeln!(
            sockets,
            "    (name = {}, address = {}, http = (), service = {}),",
            q(&format!("s{i}")),
            q(&format!("unix:{socket}")),
            q(&m.name)
        )?;
        let flags: Vec<String> = m.compatibility_flags.iter().map(|f| q(f)).collect();
        let mut bindings = Vec::new();
        for b in &m.r2_buckets {
            cellar_storage::validate_binding_name(&b.binding)?;
            bindings.push(format!(
                "(name = {}, r2Bucket = {})",
                q(&b.binding),
                q(&r2_service(&b.bucket))
            ));
        }
        for b in &m.kv_namespaces {
            cellar_storage::validate_binding_name(&b.binding)?;
            bindings.push(format!(
                "(name = {}, kvNamespace = {})",
                q(&b.binding),
                q(&kv_service(&b.namespace))
            ));
        }
        if let Some(access) = m.sys {
            if m.r2_buckets.iter().any(|b| b.binding == "SYS")
                || m.kv_namespaces.iter().any(|b| b.binding == "SYS")
            {
                bail!("worker {}: binding name SYS is reserved", m.name);
            }
            bindings.push(format!(
                "(name = \"SYS\", wrapped = (moduleName = \"cellar:sys\", innerBindings = [(name = \"api\", service = {})]))",
                q(&sys_service(access))
            ));
        }
        write!(
            defs,
            "\nconst w{i} :Workerd.Worker = (\n  modules = [ (name = {}, esModule = embed {}) ],\n  compatibilityDate = {},\n  compatibilityFlags = [{}],\n  bindings = [{}],\n);\n",
            q(&m.main_module),
            q(&w.module_path),
            q(&m.compatibility_date),
            flags.join(", "),
            bindings.join(", ")
        )?;
    }

    let extensions = if grants.is_empty() {
        String::new()
    } else {
        format!(
            "  extensions = [ (modules = [ (name = \"cellar:sys\", internal = true, esModule = embed {}) ]) ],\n",
            q(SYS_MODULE_FILE)
        )
    };
    Ok(format!(
        "# generated by cellar — do not edit\nusing Workerd = import \"/workerd/workerd.capnp\";\n\nconst config :Workerd.Config = (\n  services = [\n{services}  ],\n  sockets = [\n{sockets}  ],\n{extensions});\n{defs}"
    ))
}

fn q(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn validate_date(d: &str) -> Result<()> {
    let b = d.as_bytes();
    let ok = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if !ok {
        bail!("invalid compatibility date {d:?}, expected YYYY-MM-DD");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn manifest(name: &str) -> WorkerManifest {
        WorkerManifest {
            name: name.into(),
            version: "v1".into(),
            hosts: vec![format!("{name}.localhost")],
            main_module: "worker.js".into(),
            compatibility_date: "2026-12-01".into(),
            compatibility_flags: vec!["nodejs_compat".into()],
            r2_buckets: vec![],
            kv_namespaces: vec![],
            sys: None,
        }
    }

    #[test]
    fn renders_one_service_and_socket_per_worker() {
        let (a, b) = (manifest("a"), manifest("b"));
        let (sa, sb) = (PathBuf::from("/d/s/0.sock"), PathBuf::from("/d/s/1.sock"));
        let out = render(
            &[
                LocalWorker {
                    manifest: &a,
                    module_path: "workers/a/worker.js".into(),
                    socket: &sa,
                },
                LocalWorker {
                    manifest: &b,
                    module_path: "workers/b/worker.js".into(),
                    socket: &sb,
                },
            ],
            BindingSockets::default(),
        )
        .unwrap();
        assert!(out.contains(r#"(name = "a", worker = .w0),"#));
        assert!(out.contains(r#"address = "unix:/d/s/1.sock", http = (), service = "b""#));
        assert!(out.contains(r#"esModule = embed "workers/b/worker.js""#));
        assert!(out.contains(r#"compatibilityFlags = ["nodejs_compat"]"#));
    }

    #[test]
    fn rejects_bad_input() {
        let mut m = manifest("a");
        m.compatibility_date = "tomorrow".into();
        let s = PathBuf::from("/s");
        assert!(
            render(
                &[LocalWorker {
                    manifest: &m,
                    module_path: "x".into(),
                    socket: &s
                }],
                BindingSockets::default()
            )
            .is_err()
        );
        let mut m = manifest("a");
        m.compatibility_flags = vec!["x\"]".into()];
        assert!(
            render(
                &[LocalWorker {
                    manifest: &m,
                    module_path: "x".into(),
                    socket: &s
                }],
                BindingSockets::default()
            )
            .is_err()
        );
        let mut m = manifest("a");
        m.r2_buckets = vec![cellar_storage::R2BucketBinding {
            binding: "B".into(),
            bucket: "photos".into(),
        }];
        assert!(
            render(
                &[LocalWorker {
                    manifest: &m,
                    module_path: "x".into(),
                    socket: &s
                }],
                BindingSockets::default()
            )
            .is_err(),
            "r2 needs a socket"
        );
    }

    #[test]
    fn renders_r2_bindings() {
        let mut a = manifest("a");
        a.r2_buckets = vec![cellar_storage::R2BucketBinding {
            binding: "PHOTOS".into(),
            bucket: "photos".into(),
        }];
        let mut b = manifest("b");
        b.r2_buckets = vec![cellar_storage::R2BucketBinding {
            binding: "P".into(),
            bucket: "photos".into(),
        }];
        let s = PathBuf::from("/d/s/0.sock");
        let r2 = PathBuf::from("/d/r2.sock");
        let out = render(
            &[
                LocalWorker {
                    manifest: &a,
                    module_path: "a.js".into(),
                    socket: &s,
                },
                LocalWorker {
                    manifest: &b,
                    module_path: "b.js".into(),
                    socket: &s,
                },
            ],
            BindingSockets {
                r2: Some(&r2),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            out.matches("external = ").count(),
            1,
            "one service per bucket:\n{out}"
        );
        assert!(
            out.contains(
                r#"injectRequestHeaders = [(name = "cellar-r2-bucket", value = "photos")]"#
            )
        );
        assert!(out.contains(r#"bindings = [(name = "PHOTOS", r2Bucket = "cellar-r2:photos")]"#));
    }

    #[test]
    fn renders_kv_bindings() {
        let mut a = manifest("a");
        a.kv_namespaces = vec![cellar_storage::KvNamespaceBinding {
            binding: "CACHE".into(),
            namespace: "sessions".into(),
        }];
        let s = PathBuf::from("/d/s/0.sock");
        let kv = PathBuf::from("/d/kv.sock");
        let w = [LocalWorker {
            manifest: &a,
            module_path: "a.js".into(),
            socket: &s,
        }];
        assert!(
            render(&w, BindingSockets::default()).is_err(),
            "kv needs a socket"
        );
        let out = render(
            &w,
            BindingSockets {
                kv: Some(&kv),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(out.contains(r#"address = "unix:/d/kv.sock", http = (injectRequestHeaders = [(name = "cellar-kv-namespace", value = "sessions")])"#), "{out}");
        assert!(
            out.contains(r#"bindings = [(name = "CACHE", kvNamespace = "cellar-kv:sessions")]"#)
        );
    }

    #[test]
    fn renders_sys_only_for_granted_workers() {
        let mut dash = manifest("dash");
        dash.sys = Some(SysAccess::Admin);
        let mut metrics = manifest("metrics");
        metrics.sys = Some(SysAccess::Read);
        let app = manifest("app");
        let s = PathBuf::from("/d/s/0.sock");
        let (rd, ad) = (
            PathBuf::from("/d/sys-read.sock"),
            PathBuf::from("/d/sys-admin.sock"),
        );
        let w = [
            LocalWorker {
                manifest: &dash,
                module_path: "a.js".into(),
                socket: &s,
            },
            LocalWorker {
                manifest: &metrics,
                module_path: "b.js".into(),
                socket: &s,
            },
            LocalWorker {
                manifest: &app,
                module_path: "c.js".into(),
                socket: &s,
            },
        ];
        assert!(
            render(&w, BindingSockets::default()).is_err(),
            "sys needs sockets"
        );
        let out = render(
            &w,
            BindingSockets {
                sys_read: Some(&rd),
                sys_admin: Some(&ad),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(out.contains(r#"(name = "cellar-sys:admin", external = (address = "unix:/d/sys-admin.sock", http = ())),"#), "{out}");
        assert!(out.contains(r#"(name = "cellar-sys:read", external = (address = "unix:/d/sys-read.sock", http = ())),"#));
        assert!(out.contains(r#"esModule = embed "cellar-sys.js""#));
        assert!(out.contains(r#"service = "cellar-sys:admin")]))"#));
        assert_eq!(
            out.matches("wrapped = ").count(),
            2,
            "app gets no SYS:\n{out}"
        );

        let no_sys = render(&w[2..], BindingSockets::default()).unwrap();
        assert!(!no_sys.contains("extensions"));
    }

    #[test]
    fn quoting() {
        assert_eq!(q(r#"a"b\c"#), r#""a\"b\\c""#);
    }
}
