//! KV keys are arbitrary UTF-8 (often URLs, with `//`), which filesystem-
//! backed stores like RustFS and MinIO reject as object keys. Keys are stored
//! base32hex-encoded (RFC 4648 §7, lowercase, unpadded): the alphabet is in
//! ASCII order, so the encoding preserves byte order and prefixes, which is
//! all KV listing needs. A 512-byte key becomes 820 chars, within S3's 1024.
//!
//! Filesystem-backed stores also cap each path segment (255 bytes), so a `/`
//! goes after every [`SEGMENT`] chars. Every key is split at the same
//! offsets, which keeps order and prefixes intact.

const ALPHABET: &[u8; 32] = b"0123456789abcdefghijklmnopqrstuv";
const SEGMENT: usize = 200;

/// The object key for a KV key.
pub fn encode(key: &str) -> String {
    segment(&encode_raw(key))
}

/// Inverse of [`encode`].
pub fn decode(s: &str) -> Option<String> {
    decode_raw(&s.replace('/', ""))
}

fn segment(e: &str) -> String {
    let mut out = String::with_capacity(e.len() + e.len() / SEGMENT);
    for (i, c) in e.chars().enumerate() {
        if i > 0 && i % SEGMENT == 0 {
            out.push('/');
        }
        out.push(c);
    }
    out
}

fn encode_raw(key: &str) -> String {
    let bytes = key.as_bytes();
    let mut out = String::with_capacity(bytes.len().div_ceil(5) * 8);
    let (mut buf, mut bits) = (0u64, 0u32);
    for &b in bytes {
        buf = (buf << 8) | b as u64;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buf >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn decode_raw(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len() * 5 / 8);
    let (mut buf, mut bits) = (0u64, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'v' => c - b'a' + 10,
            _ => return None,
        };
        buf = (buf << 5) | v as u64;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    String::from_utf8(out).ok()
}

/// The longest encoded prefix shared by every key starting with `prefix`:
/// the last character of a partial group mixes in bits of the next byte, so
/// only whole 5-bit characters are kept. Callers filter results by the real
/// prefix afterwards.
pub fn encoded_prefix(prefix: &str) -> String {
    let full_chars = prefix.len() * 8 / 5;
    let mut e = encode_raw(prefix);
    e.truncate(full_chars);
    segment(&e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        for k in [
            "",
            "a",
            "ab",
            "abc",
            "abcd",
            "abcde",
            "https://example.com//x?y#z",
            "ünï ✓",
            &"x".repeat(512),
        ] {
            assert_eq!(decode(&encode(k)).as_deref(), Some(k), "{k}");
        }
        assert!(encode(&"x".repeat(512)).len() <= 825);
        assert!(encode(&"x".repeat(512)).split('/').all(|s| s.len() <= 200));
        assert!(encode("a/../b").bytes().all(|b| b.is_ascii_alphanumeric()));
    }

    #[test]
    fn preserves_order_and_prefixes() {
        let mut keys = vec![
            "b",
            "a",
            "ab",
            "a\u{0}",
            "aa",
            "https://x",
            "https://x/1",
            "~",
            "é",
            "A",
        ];
        let mut enc: Vec<String> = keys.iter().map(|k| encode(k)).collect();
        keys.sort();
        enc.sort();
        let dec: Vec<String> = enc.iter().map(|e| decode(e).unwrap()).collect();
        assert_eq!(dec, keys);

        let long = "y".repeat(300);
        let long_prefix = &long[..130]; // encodes past the first segment boundary
        assert!(encode(&long).starts_with(&encoded_prefix(long_prefix)));
        let mut seg_keys = vec![
            long.clone(),
            "y".repeat(125),
            "y".repeat(126),
            format!("{}z", "y".repeat(124)),
        ];
        let mut seg_enc: Vec<String> = seg_keys.iter().map(|k| encode(k)).collect();
        seg_keys.sort();
        seg_enc.sort();
        assert_eq!(
            seg_enc
                .iter()
                .map(|e| decode(e).unwrap())
                .collect::<Vec<_>>(),
            seg_keys
        );

        for (k, p) in [
            ("https://x/1", "https://"),
            ("abcdef", "abc"),
            ("ab", "a"),
            ("abcde", "abcde"),
        ] {
            assert!(encode(k).starts_with(&encoded_prefix(p)), "{k} / {p}");
        }
    }
}
