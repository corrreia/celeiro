//! What workers reach with `fetch()` and `connect()`: workerd's `internet`
//! service, the `globalOutbound` every worker gets by default.
//!
//! Left alone it is workerd's own: `allow = ["public"]`, browser CAs. An
//! operator can widen it (an internal network, an internal CA). `admits`
//! is workerd's filter (`PeerFilter::allows` in
//! `src/workerd/server/server/services/network.rs`), so celeiro can refuse a
//! config that would let workers reach the cluster itself.

use std::fmt::Write as _;
use std::net::IpAddr;

use anyhow::{Context, Result, bail, ensure};

use crate::config::q;

/// The words workerd's `allow` takes besides CIDRs.
const WORDS: [&str; 6] = ["public", "private", "local", "network", "unix", "unix-abstract"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outbound {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    /// Extra CAs, PEM, trusted beside the browser ones.
    pub ca_pem: Option<String>,
}

impl Default for Outbound {
    fn default() -> Self {
        Self { allow: vec!["public".into()], deny: Vec::new(), ca_pem: None }
    }
}

impl Outbound {
    /// From comma-separated `allow` and `deny` lists, as workerd spells them.
    pub fn parse(allow: &str, deny: &str, ca_pem: Option<String>) -> Result<Self> {
        let list = |s: &str| -> Vec<String> {
            s.split(',').map(str::trim).filter(|r| !r.is_empty()).map(String::from).collect()
        };
        let o = Self { allow: list(allow), deny: list(deny), ca_pem };
        for r in &o.allow {
            ensure!(WORDS.contains(&r.as_str()) || Cidr::parse(r).is_ok(), "outbound allow: {r:?} is not a CIDR or one of {WORDS:?}");
        }
        for r in &o.deny {
            // workerd refuses these two in `deny`.
            ensure!(r != "public" && r != "network", "outbound deny: {r:?} cannot be denied; allow less instead");
            ensure!(WORDS.contains(&r.as_str()) || Cidr::parse(r).is_ok(), "outbound deny: {r:?} is not a CIDR or one of {WORDS:?}");
        }
        if let Some(pem) = &o.ca_pem {
            ensure!(pem.contains("-----BEGIN CERTIFICATE-----"), "outbound CA: no PEM certificate found");
        }
        Ok(o)
    }

    /// Whether workerd's filter lets a worker connect to `ip`.
    pub fn admits(&self, ip: IpAddr) -> bool {
        let (local, private, reserved) = (ranges(LOCAL), ranges(PRIVATE), ranges(RESERVED));
        let any = |set: &[Cidr]| set.iter().any(|c| c.covers(ip));
        let (mut public, mut network) = (false, false);
        let mut allow = Vec::new();
        for r in &self.allow {
            match r.as_str() {
                "local" => allow.extend(&local),
                "network" => network = true,
                "private" => allow.extend(private.iter().chain(&local)),
                "public" => public = true,
                "unix" | "unix-abstract" => {}
                cidr => allow.push(Cidr::parse(cidr).expect("checked in parse")),
            }
        }
        let mut deny = Vec::new();
        for r in &self.deny {
            match r.as_str() {
                "local" => deny.extend(&local),
                "private" => deny.extend(&private),
                "unix" | "unix-abstract" => {}
                cidr => deny.push(Cidr::parse(cidr).expect("checked in parse")),
            }
        }
        let mut allowed = (public && !any(&private) && !any(&local) && !any(&reserved))
            || (network && !any(&local) && !any(&reserved));
        let mut specificity = 0;
        for c in allow.iter().filter(|c| c.covers(ip)) {
            allowed = true;
            specificity = specificity.max(c.bits);
        }
        allowed && !deny.iter().any(|c| c.covers(ip) && c.bits >= specificity)
    }

    /// The `internet` service, or nothing when workerd's default will do.
    pub fn service(&self) -> Option<String> {
        if *self == Self::default() {
            return None;
        }
        Some(self.service_named("internet", None))
    }

    /// A network service reaching what `internet` reaches, named `name`,
    /// presenting a client certificate when given `(key file, chain file)`
    /// (embedded from beside the config).
    pub fn service_named(&self, name: &str, keypair: Option<(&str, &str)>) -> String {
        let list = |v: &[String]| v.iter().map(|s| q(s)).collect::<Vec<_>>().join(", ");
        let mut s = format!("    (name = {}, network = (allow = [{}], deny = [{}], tlsOptions = (", q(name), list(&self.allow), list(&self.deny));
        if let Some((key, chain)) = keypair {
            let _ = write!(s, "keypair = (privateKey = embed {}, certificateChain = embed {}), ", q(key), q(chain));
        }
        s.push_str("trustBrowserCas = true");
        if let Some(pem) = &self.ca_pem {
            let _ = write!(s, ", trustedCertificates = [{}]", q(pem));
        }
        s.push_str("))),\n");
        s
    }
}

// workerd's lists (`LOCAL`, `PRIVATE`, `RESERVED` in `services/network.rs`).
const LOCAL: &[&str] = &["127.0.0.0/8", "::1/128", "0.0.0.0/32", "::/128"];
const PRIVATE: &[&str] = &["10.0.0.0/8", "100.64.0.0/10", "169.254.0.0/16", "172.16.0.0/12", "192.168.0.0/16", "fc00::/7", "fe80::/10"];
const RESERVED: &[&str] = &["192.0.0.0/24", "224.0.0.0/4", "240.0.0.0/4", "255.255.255.255/32", "2001::/23", "ff00::/8"];

fn ranges(list: &[&str]) -> Vec<Cidr> {
    list.iter().map(|c| Cidr::parse(c).expect("constant")).collect()
}

#[derive(Debug, Clone, Copy)]
struct Cidr {
    net: IpAddr,
    bits: u8,
}

impl Cidr {
    fn parse(s: &str) -> Result<Self> {
        // workerd wants the prefix length even for one address.
        let (ip, bits) = s.split_once('/').with_context(|| format!("{s:?}: a CIDR needs its /bits"))?;
        let bits = bits.parse::<u8>().with_context(|| format!("{s:?}: bad prefix length"))?;
        let net: IpAddr = ip.parse().with_context(|| format!("{s:?} is not an address"))?;
        if bits > if net.is_ipv4() { 32 } else { 128 } {
            bail!("{s:?}: prefix longer than the address");
        }
        Ok(Self { net, bits })
    }

    /// An IPv4 range also covers the IPv4-mapped IPv6 addresses of its members.
    fn covers(&self, ip: IpAddr) -> bool {
        self.contains(ip) || self.contains(ip.to_canonical())
    }

    fn contains(&self, ip: IpAddr) -> bool {
        let (a, b, len) = match (self.net, ip) {
            (IpAddr::V4(n), IpAddr::V4(i)) => (u128::from(n.to_bits()), u128::from(i.to_bits()), 32),
            (IpAddr::V6(n), IpAddr::V6(i)) => (n.to_bits(), i.to_bits(), 128),
            _ => return false,
        };
        let shift = len - u32::from(self.bits);
        self.bits == 0 || (a >> shift) == (b >> shift)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn default_is_workerds() {
        let o = Outbound::default();
        assert!(o.admits(ip("1.1.1.1")) && o.admits(ip("2606:4700::1111")));
        for blocked in ["10.1.2.3", "192.168.1.1", "127.0.0.1", "169.254.169.254", "fd42::5", "fe80::1", "::1", "::ffff:10.0.0.1"] {
            assert!(!o.admits(ip(blocked)), "{blocked}");
        }
        assert_eq!(o.service(), None);
    }

    #[test]
    fn longest_prefix_wins_and_deny_wins_ties() {
        let o = Outbound::parse("public, 10.0.0.0/8", "10.42.0.0/24, 10.9.9.9/32", None).unwrap();
        assert!(o.admits(ip("10.10.3.7")));
        assert!(!o.admits(ip("10.42.0.5")));
        assert!(!o.admits(ip("::ffff:10.42.0.5")));
        assert!(!o.admits(ip("10.9.9.9")));
        // A wider deny loses to a narrower allow.
        let o = Outbound::parse("10.42.0.5/32", "10.0.0.0/8", None).unwrap();
        assert!(o.admits(ip("10.42.0.5")) && !o.admits(ip("10.42.0.6")));
    }

    #[test]
    fn ipv4_ranges_leave_ipv6_ula_out() {
        let o = Outbound::parse("public, 10.0.0.0/8", "", None).unwrap();
        assert!(!o.admits(ip("fd42::5")));
        let o = Outbound::parse("public, private", "", None).unwrap();
        assert!(o.admits(ip("fd42::5")));
    }

    #[test]
    fn rejects_what_workerd_rejects() {
        assert!(Outbound::parse("internal", "", None).is_err());
        assert!(Outbound::parse("10.0.0.0/33", "", None).is_err());
        assert!(Outbound::parse("10.0.0.1", "", None).is_err());
        assert!(Outbound::parse("public", "public", None).is_err());
        assert!(Outbound::parse("public", "", Some("not a cert".into())).is_err());
    }

    #[test]
    fn renders_the_internet_service() {
        let pem = "-----BEGIN CERTIFICATE-----\nAAA\n-----END CERTIFICATE-----\n";
        let o = Outbound::parse("public,10.0.0.0/8", "10.42.0.0/24", Some(pem.into())).unwrap();
        assert_eq!(
            o.service().unwrap(),
            "    (name = \"internet\", network = (allow = [\"public\", \"10.0.0.0/8\"], deny = [\"10.42.0.0/24\"], tlsOptions = (trustBrowserCas = true, trustedCertificates = [\"-----BEGIN CERTIFICATE-----\\nAAA\\n-----END CERTIFICATE-----\\n\"]))),\n"
        );
    }
}
