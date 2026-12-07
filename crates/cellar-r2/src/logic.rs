//! Backend-independent R2 semantics: conditionals and ranges.

use crate::protocol::{Conditional, Etag, R2Error, Range};

/// R2/RFC 7232 precondition evaluation, mirroring Cloudflare's gateway (as
/// ported in Miniflare). `current` is `(etag, uploaded_ms)` if the object exists.
pub fn conditional_passes(cond: &Conditional, current: Option<(&str, u64)>) -> bool {
    let Some((etag, uploaded)) = current else {
        return cond.etag_matches.is_none() && cond.uploaded_after.is_none();
    };
    let trunc = |ms: u64| {
        if cond.seconds_granularity {
            ms / 1000 * 1000
        } else {
            ms
        }
    };

    let if_match = cond
        .etag_matches
        .as_ref()
        .is_none_or(|c| includes_etag(c, etag, Cmp::Strong));
    let if_none_match = cond
        .etag_does_not_match
        .as_ref()
        .is_none_or(|c| !includes_etag(c, etag, Cmp::Weak));
    let last_modified = trunc(uploaded);
    let if_modified_since = cond.uploaded_after.is_none_or(|t| trunc(t) < last_modified)
        || (cond.etag_does_not_match.is_some() && if_none_match);
    let if_unmodified_since = cond
        .uploaded_before
        .is_none_or(|t| last_modified < trunc(t))
        || (cond.etag_matches.is_some() && if_match);

    if_match && if_none_match && if_modified_since && if_unmodified_since
}

#[derive(Clone, Copy, PartialEq)]
enum Cmp {
    Strong,
    Weak,
}

fn includes_etag(conds: &[Etag], etag: &str, cmp: Cmp) -> bool {
    conds.iter().any(|c| match c {
        Etag::Wildcard => true,
        Etag::Strong { value } => value == etag,
        Etag::Weak { value } => value == etag && cmp == Cmp::Weak,
    })
}

/// Turns an R2 range into an HTTP `Range` header value. `Ok(None)` means a
/// zero-length read, which HTTP ranges cannot express.
pub fn range_header(r: &Range) -> Result<Option<String>, R2Error> {
    match (r.offset, r.length, r.suffix) {
        (None, None, Some(s)) => Ok(Some(format!("bytes=-{s}"))),
        (Some(o), None, None) => Ok(Some(format!("bytes={o}-"))),
        (_, Some(0), None) => Ok(None),
        (o, Some(l), None) => {
            let o = o.unwrap_or(0);
            Ok(Some(format!("bytes={o}-{}", o + l - 1)))
        }
        (None, None, None) => Err(R2Error::invalid_range()),
        _ => Err(R2Error::invalid_argument(
            "range: suffix cannot be combined with offset or length",
        )),
    }
}

/// Parses `Content-Range: bytes start-end/total` into an R2 range.
pub fn parse_content_range(v: &str) -> Option<Range> {
    let (start, end) = v
        .strip_prefix("bytes ")?
        .split_once('/')?
        .0
        .split_once('-')?;
    let (start, end): (u64, u64) = (start.parse().ok()?, end.parse().ok()?);
    Some(Range {
        offset: Some(start),
        length: Some(end - start + 1),
        suffix: None,
    })
}

/// R2 object keys: non-empty, at most 1024 bytes.
pub fn validate_key(key: &str) -> Result<(), R2Error> {
    if key.is_empty() || key.len() > crate::protocol::MAX_KEY_SIZE {
        return Err(R2Error::invalid_object_name());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strong(v: &str) -> Etag {
        Etag::Strong { value: v.into() }
    }

    #[test]
    fn conditionals() {
        let none = Conditional::default();
        assert!(conditional_passes(&none, None));
        assert!(conditional_passes(&none, Some(("e", 10))));

        let if_match = Conditional {
            etag_matches: Some(vec![strong("e")]),
            ..Default::default()
        };
        assert!(conditional_passes(&if_match, Some(("e", 10))));
        assert!(!conditional_passes(&if_match, Some(("x", 10))));
        assert!(!conditional_passes(&if_match, None));

        let if_none_match_any = Conditional {
            etag_does_not_match: Some(vec![Etag::Wildcard]),
            ..Default::default()
        };
        assert!(conditional_passes(&if_none_match_any, None));
        assert!(!conditional_passes(&if_none_match_any, Some(("e", 10))));

        let weak = Conditional {
            etag_matches: Some(vec![Etag::Weak { value: "e".into() }]),
            ..Default::default()
        };
        assert!(
            !conditional_passes(&weak, Some(("e", 10))),
            "If-Match uses strong comparison"
        );

        let after = Conditional {
            uploaded_after: Some(5),
            ..Default::default()
        };
        assert!(conditional_passes(&after, Some(("e", 10))));
        assert!(!conditional_passes(&after, Some(("e", 3))));
        assert!(!conditional_passes(&after, None));

        let before = Conditional {
            uploaded_before: Some(5),
            ..Default::default()
        };
        assert!(!conditional_passes(&before, Some(("e", 10))));
        assert!(conditional_passes(&before, Some(("e", 3))));

        let secs = Conditional {
            uploaded_after: Some(1500),
            seconds_granularity: true,
            ..Default::default()
        };
        assert!(!conditional_passes(&secs, Some(("e", 1900))));
    }

    #[test]
    fn ranges() {
        let r = |o, l, s| Range {
            offset: o,
            length: l,
            suffix: s,
        };
        let h = |x| range_header(&x).unwrap();
        assert_eq!(h(r(Some(5), Some(10), None)).as_deref(), Some("bytes=5-14"));
        assert_eq!(h(r(None, Some(3), None)).as_deref(), Some("bytes=0-2"));
        assert_eq!(h(r(Some(7), None, None)).as_deref(), Some("bytes=7-"));
        assert_eq!(h(r(None, None, Some(4))).as_deref(), Some("bytes=-4"));
        assert_eq!(h(r(Some(4), Some(0), None)), None);
        assert!(range_header(&r(Some(1), None, Some(4))).is_err());
        assert_eq!(
            parse_content_range("bytes 5-14/100"),
            Some(r(Some(5), Some(10), None))
        );
    }
}
