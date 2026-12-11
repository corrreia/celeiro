//! Name rules: workers, hosts, labels, bindings, resources and files.

use super::*;

/// Cloudflare's rule for Workflow names.
pub fn validate_workflow_name(name: &str) -> Result<()> {
    let ok_first = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut chars = name.chars();
    let ok = name.len() <= 64
        && chars.next().is_some_and(ok_first)
        && chars.all(|c| ok_first(c) || c == '-');
    if !ok {
        bail!(
            "invalid workflow name {name:?}: 1-64 chars, starting with a letter, digit or '_', \
             then letters, digits, '_' and '-'"
        );
    }
    Ok(())
}

/// A module name or asset path: `/`-separated segments of letters, digits,
/// `-`, `_`, `.`, `~`, `@`, `+` and spaces, none of them `.` or `..`.
pub fn validate_file_path(what: &str, p: &str) -> Result<()> {
    let ok = !p.is_empty()
        && p.len() <= 512
        && p.split('/').all(|s| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~@+ ()[],=!$&'".contains(&b))
        });
    if !ok {
        bail!("invalid {what} {p:?}");
    }
    Ok(())
}

/// Cron expressions in Cloudflare's dialect; workerd's cron Worker checks the
/// grammar, this only keeps them to the characters it uses.
pub fn validate_cron(expr: &str) -> Result<()> {
    let ok = !expr.trim().is_empty()
        && expr.len() <= 100
        && expr
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" */,-#?".contains(&b));
    if !ok {
        bail!("invalid cron expression {expr:?}");
    }
    Ok(())
}

pub(super) fn validate_resource_name(kind: &str, name: &str) -> Result<()> {
    validate_bucket_name(name)
        .map_err(|_| anyhow::anyhow!("invalid {kind} name {name:?}: use 3-63 chars of a-z, 0-9 and '-'"))
}

/// The name of a KV namespace, D1 database or rate limit namespace. workerd
/// hashes it into a Durable Object id, so it is never a path: 1-64 chars of
/// letters, digits, '-' and '_' (wrangler's binding-name fallback included).
pub(super) fn validate_store_name(kind: &str, name: &str) -> Result<()> {
    let ok = (1..=64).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if !ok {
        bail!("invalid {kind} {name:?}: use 1-64 chars of letters, digits, '-' and '_'");
    }
    Ok(())
}

pub(super) fn validate_class_name(name: &str) -> Result<()> {
    validate_binding_name(name).map_err(|_| anyhow::anyhow!("invalid class name {name:?}"))
}

/// Bindings become JS property names on `env`.
pub fn validate_binding_name(name: &str) -> Result<()> {
    let mut chars = name.chars();
    let ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok {
        bail!("invalid binding name {name:?}: use a JS identifier (letters, digits, _)");
    }
    Ok(())
}

/// R2's bucket naming rule: 3-63 chars of a-z, 0-9, '-', not starting/ending with '-'.
pub fn validate_bucket_name(name: &str) -> Result<()> {
    let ok = (3..=63).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if !ok {
        bail!("invalid bucket name {name:?}: use 3-63 chars of a-z, 0-9 and '-'");
    }
    Ok(())
}

/// Worker names end up in S3 keys, file paths and workerd config, so keep them boring.
pub fn validate_worker_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 63
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-');
    if !ok {
        bail!("invalid worker name {name:?}: use 1-63 chars of a-z, 0-9 and '-'");
    }
    Ok(())
}

/// A hostname as the router matches it: lowercase, no port. DNS names, IPv4
/// addresses and bracketed IPv6 addresses.
pub fn validate_host(host: &str) -> Result<()> {
    let ok = if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        !inner.is_empty()
            && inner.len() <= 45
            && inner.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase() || matches!(b, b':' | b'.'))
    } else {
        !host.is_empty()
            && host.len() <= 253
            && host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
            })
    };
    if !ok {
        bail!("invalid host {host:?}: use a lowercase hostname or IP address, without a port");
    }
    Ok(())
}

/// Labels: up to 32; keys like `owner` or `example.com/team`, values up to
/// 256 printable characters.
pub fn validate_labels(labels: &BTreeMap<String, String>) -> Result<()> {
    if labels.len() > 32 {
        bail!("invalid labels: at most 32");
    }
    for (k, v) in labels {
        let key_ok = (1..=63).contains(&k.len())
            && k.bytes().next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && k.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.' | b'/')
            });
        if !key_ok {
            bail!("invalid label key {k:?}: use 1-63 chars of a-z, 0-9, '-', '_', '.', '/'");
        }
        if v.len() > 256 || v.chars().any(char::is_control) {
            bail!("invalid label value for {k}: at most 256 printable characters");
        }
    }
    Ok(())
}

/// Parses `key=value`; an empty value (`key=`) means "remove the label".
pub fn parse_label(s: &str) -> Result<(String, String)> {
    let (k, v) = s
        .split_once('=')
        .with_context(|| format!("invalid label {s:?}: use key=value"))?;
    Ok((k.to_string(), v.to_string()))
}

pub(super) fn validate_module_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !name.starts_with('.');
    if !ok {
        bail!("invalid module name {name:?}");
    }
    Ok(())
}

/// `YYYY-MM-DD`. There is no default: a Worker's behaviour depends on it.
pub fn validate_compatibility_date(d: &str) -> Result<()> {
    let b = d.as_bytes();
    let ok = b.len() == 10
        && b.iter()
            .enumerate()
            .all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() });
    if !ok {
        bail!("invalid or missing compatibility date {d:?}: set compatibility_date (YYYY-MM-DD)");
    }
    Ok(())
}
