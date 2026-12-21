//! Where workerd's cluster keeps a Durable Object in the bucket, computed
//! the way workerd does (`server/cluster/lib.rs`, `server/actor-id-impl.c++`),
//! so storage can be attributed to a D1 database, KV namespace, queue or
//! class without asking workerd.
//!
//!   workerd/v1/do/<namespace_hash(uniqueKey)>/<object_id(uniqueKey, name)>/…

use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

/// A namespace's directory: the first 16 bytes of a labelled SHA-256 of its
/// tenant (empty) and `uniqueKey`, in base64url.
pub fn namespace_hash(unique_key: &str) -> String {
    let mut h = Sha256::new();
    for part in ["workerd cluster namespace v1", "", unique_key] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&h.finalize()[..16])
}

/// `idFromName(name)` in a namespace, as the hex string `id.toString()` gives.
pub fn object_id(unique_key: &str, name: &str) -> String {
    let key = Sha256::digest(unique_key.as_bytes());
    let mac = |data: &[u8]| {
        let mut m = Hmac::<Sha256>::new_from_slice(&key).expect("any key length");
        m.update(data);
        m.finalize().into_bytes()
    };
    let first = mac(name.as_bytes());
    let second = mac(&first[..16]);
    let mut out = String::with_capacity(64);
    for b in first[..16].iter().chain(&second[..16]) {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Values from a live workerd 1.20261203.1 cluster.
    #[test]
    fn matches_workerd() {
        assert_eq!(namespace_hash("celeiro.kv"), "7SpuT-3nyMMBnqlxDF-QMg");
        assert_eq!(namespace_hash("celeiro.d1"), "ZjsGcV3IvPJrOXEm6z_jKw");
        assert_eq!(namespace_hash("demo-Visits"), "F2-luLh-ZgnithqzYYXXXQ");
        assert_eq!(
            object_id("celeiro.d1", "demo"),
            "cdd5f14085755f82c287d115a2049ee2e4886a2686c3b3c10c55a087a2fc9321"
        );
        assert_eq!(
            object_id("demo-Visits", "all"),
            "e51467bd864936cfc6be55b1529a79085857462bf36dfaf1ee57341d3c6245d9"
        );
        assert!(object_id("celeiro.queues", "demo-uploads#212").starts_with("ff07bf38"));
    }
}
