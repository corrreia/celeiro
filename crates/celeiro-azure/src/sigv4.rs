//! Checks the SigV4 signature of a request to the gateway, so that only the
//! holders of its per-process key (celeiro and the workerd it runs) can use it.
//! The payload hash is taken as the client declares it: the point is who
//! sent the request, and it arrives over loopback.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

pub struct Keys {
    pub key_id: String,
    pub secret: String,
}

/// Verifies `authorization` for the request. `headers` must hold every
/// header by lowercase name.
pub fn verify(
    keys: &Keys,
    method: &str,
    raw_path: &str,
    raw_query: &str,
    header: &dyn Fn(&str) -> Option<String>,
    now: std::time::SystemTime,
) -> Result<(), &'static str> {
    let auth = header("authorization").ok_or("missing Authorization")?;
    let rest = auth
        .strip_prefix("AWS4-HMAC-SHA256 ")
        .ok_or("unsupported signature")?;
    let mut credential = None;
    let mut signed = None;
    let mut signature = None;
    for part in rest.split(',') {
        let (k, v) = part.trim().split_once('=').ok_or("bad Authorization")?;
        match k {
            "Credential" => credential = Some(v),
            "SignedHeaders" => signed = Some(v),
            "Signature" => signature = Some(v),
            _ => {}
        }
    }
    let (credential, signed, signature) = (
        credential.ok_or("no Credential")?,
        signed.ok_or("no SignedHeaders")?,
        signature.ok_or("no Signature")?,
    );
    let mut cred = credential.splitn(2, '/');
    let key_id = cred.next().unwrap_or("");
    let scope = cred.next().ok_or("bad Credential")?;
    if key_id != keys.key_id {
        return Err("unknown access key");
    }
    let mut scope_parts = scope.split('/');
    let date = scope_parts.next().unwrap_or("");
    let region = scope_parts.next().ok_or("bad scope")?;

    let amz_date = header("x-amz-date").ok_or("missing x-amz-date")?;
    let sent = parse_amz_date(&amz_date).ok_or("bad x-amz-date")?;
    let skew = now
        .duration_since(sent)
        .or_else(|e| Ok::<_, ()>(e.duration()))
        .unwrap_or_default();
    if skew.as_secs() > 15 * 60 || !amz_date.starts_with(date) {
        return Err("request time too skewed");
    }

    let mut canonical_headers = String::new();
    for name in signed.split(';') {
        let value = header(name).ok_or("signed header missing")?;
        let value: Vec<&str> = value.split_whitespace().collect();
        canonical_headers.push_str(&format!("{name}:{}\n", value.join(" ")));
    }
    let payload = header("x-amz-content-sha256").unwrap_or_else(|| "UNSIGNED-PAYLOAD".into());
    let canonical = format!(
        "{method}\n{raw_path}\n{}\n{canonical_headers}\n{signed}\n{payload}",
        canonical_query(raw_query)
    );
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let mut key = format!("AWS4{}", keys.secret).into_bytes();
    for part in [date, region, "s3", "aws4_request"] {
        key = hmac(&key, part.as_bytes());
    }
    let expected = hex(&hmac(&key, to_sign.as_bytes()));
    let matches = expected.len() == signature.len()
        && expected
            .bytes()
            .zip(signature.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0;
    if matches {
        Ok(())
    } else {
        Err("signature does not match")
    }
}

/// Query pairs decoded, re-encoded the SigV4 way, and sorted.
fn canonical_query(raw: &str) -> String {
    let mut pairs: Vec<(String, String)> = raw
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (
                crate::azure::encode(&decode(k), true),
                crate::azure::encode(&decode(v), true),
            )
        })
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Percent-decoding (`+` stays `+`, as in SigV4).
pub fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        if let Some(v) = hex.filter(|_| b[i] == b'%').and_then(|h| u8::from_str_radix(h, 16).ok()) {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("hmac accepts any key");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `YYYYMMDDTHHMMSSZ`.
fn parse_amz_date(s: &str) -> Option<std::time::SystemTime> {
    let b = s.as_bytes();
    if b.len() != 16 || b[8] != b'T' || b[15] != b'Z' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(4..6)?, n(6..8)?, n(9..11)?, n(11..13)?, n(13..15)?);
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + h * 3600 + mi * 60 + se;
    Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(u64::try_from(secs).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_queries() {
        let t = parse_amz_date("20240101T000000Z").unwrap();
        assert_eq!(t.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), 1_704_067_200);
        assert_eq!(canonical_query("prefix=a%2Fb&list-type=2"), "list-type=2&prefix=a%2Fb");
        assert_eq!(canonical_query("uploads"), "uploads=");
        assert_eq!(decode("a%2Fb%20c"), "a/b c");
        assert_eq!(decode("%é%"), "%é%", "no panic on non-ASCII after %");
    }

    /// The example from AWS's SigV4 documentation (GET Object with a range).
    #[test]
    fn aws_documented_example() {
        let keys = Keys {
            key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        };
        let headers = [
            ("host", "examplebucket.s3.amazonaws.com"),
            ("range", "bytes=0-9"),
            ("x-amz-content-sha256", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
            ("x-amz-date", "20130524T000000Z"),
            ("authorization", "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"),
        ];
        let h = |n: &str| headers.iter().find(|(k, _)| *k == n).map(|(_, v)| v.to_string());
        let now = parse_amz_date("20130524T000100Z").unwrap();
        assert_eq!(verify(&keys, "GET", "/test.txt", "", &h, now), Ok(()));
        assert!(verify(&keys, "GET", "/test2.txt", "", &h, now).is_err());
    }
}
