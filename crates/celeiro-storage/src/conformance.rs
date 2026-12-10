//! Checks the S3 backend supports what celeiro relies on. Nodes coordinate
//! only through S3, so conditional writes must actually be enforced.

use anyhow::Result;
use bytes::Bytes;

use crate::{CondPut, Store};

#[derive(Debug)]
pub struct CheckResult {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

pub async fn run_conformance(store: &Store) -> Result<Vec<CheckResult>> {
    let base = format!("_celeiro_check/{}", uuid::Uuid::now_v7());
    let k = |s: &str| format!("{base}/{s}");
    let mut out = Vec::new();
    let mut check = |name, ok, detail: String| out.push(CheckResult { name, ok, detail });

    // Basic CRUD.
    store.put(&k("a"), Bytes::from_static(b"hello")).await?;
    let got = store.get(&k("a")).await?;
    check(
        "put/get",
        got.as_deref() == Some(&b"hello"[..]),
        format!("{got:?}"),
    );

    let listed = store.list(&base).await?;
    check(
        "list",
        listed.iter().any(|x| x.ends_with("/a")),
        format!("{listed:?}"),
    );

    store.delete(&k("a")).await?;
    let gone = store.get(&k("a")).await?;
    check("delete", gone.is_none(), format!("{gone:?}"));

    // If-None-Match: *  (lease acquisition).
    let first = store
        .put_if_absent(&k("lease"), Bytes::from_static(b"node-1"))
        .await?;
    check(
        "create-if-absent (new key)",
        matches!(first, CondPut::Written { .. }),
        format!("{first:?}"),
    );
    let second = store
        .put_if_absent(&k("lease"), Bytes::from_static(b"node-2"))
        .await?;
    check(
        "create-if-absent (existing key rejected)",
        second == CondPut::PreconditionFailed,
        format!("{second:?}"),
    );
    let owner = store.get(&k("lease")).await?;
    check(
        "create-if-absent (original kept)",
        owner.as_deref() == Some(&b"node-1"[..]),
        format!("{owner:?}"),
    );

    // If-Match  (lease renewal / compare-and-swap).
    let version = store.get_with_version(&k("lease")).await?.and_then(|(_, v)| v);
    match version {
        Some(version) => {
            let ok = store
                .put_if_match(&k("lease"), Bytes::from_static(b"node-1b"), &version)
                .await?;
            check(
                "if-match (current version)",
                matches!(ok, CondPut::Written { .. }),
                format!("{ok:?}"),
            );
            let stale = store
                .put_if_match(&k("lease"), Bytes::from_static(b"node-3"), &version)
                .await?;
            check(
                "if-match (stale version rejected)",
                stale == CondPut::PreconditionFailed,
                format!("{stale:?}"),
            );
            let v = store.get(&k("lease")).await?;
            check(
                "if-match (value)",
                v.as_deref() == Some(&b"node-1b"[..]),
                format!("{v:?}"),
            );
        }
        None => check("version returned", false, "GET returned no ETag or generation".into()),
    }

    store.delete(&k("lease")).await?;
    Ok(out)
}
