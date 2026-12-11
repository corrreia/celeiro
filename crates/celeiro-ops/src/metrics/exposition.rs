//! Prometheus' text format: families, labels, counters, gauges and histograms.
//! Nothing here knows about celeiro.

use super::*;

pub(super) fn f(b: bool) -> f64 {
    if b { 1.0 } else { 0.0 }
}

pub(super) fn with(base: &Labels, more: &[(&'static str, &str)]) -> Labels {
    let mut l = base.clone();
    l.extend(more.iter().map(|(k, v)| (*k, v.to_string())));
    l
}

fn esc(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

pub(super) fn labels(l: &[(&str, String)]) -> String {
    let inner: Vec<String> = l
        .iter()
        .map(|(k, v)| format!("{k}=\"{}\"", esc(v)))
        .collect();
    format!("{{{}}}", inner.join(","))
}

fn num(v: f64) -> String {
    if v.is_finite() {
        v.to_string()
    } else {
        "0".into()
    }
}

#[derive(Default)]
struct Family {
    kind: &'static str,
    help: String,
    lines: Vec<String>,
}

/// Lines of one family stay together, whatever order they come in.
#[derive(Default)]
pub(super) struct Exposition {
    order: Vec<String>,
    families: HashMap<String, Family>,
}

impl Exposition {
    pub(super) fn add(
        &mut self,
        name: &str,
        kind: &'static str,
        help: &str,
        l: &[(&str, String)],
        value: f64,
    ) {
        self.raw(
            name,
            kind,
            help,
            format!("{name}{} {}", labels(l), num(value)),
        );
    }

    pub(super) fn raw(&mut self, family: &str, kind: &'static str, help: &str, line: String) {
        let fam = self.families.entry(family.to_string()).or_insert_with(|| {
            self.order.push(family.to_string());
            Family {
                kind,
                help: help.to_string(),
                lines: Vec::new(),
            }
        });
        fam.lines.push(line);
    }

    /// A histogram from cumulative bucket counts (the last is +Inf) and a sum in ms.
    pub(super) fn histogram(
        &mut self,
        name: &str,
        help: &str,
        l: &Labels,
        buckets: &[u64],
        sum_ms: f64,
        count: u64,
    ) {
        if buckets.is_empty() {
            return;
        }
        for (i, c) in buckets.iter().enumerate() {
            let le = match LATENCY_BUCKETS_MS.get(i) {
                Some(ms) => num(*ms as f64 / 1000.0),
                None => "+Inf".into(),
            };
            let line = format!("{name}_bucket{} {c}", labels(&with(l, &[("le", &le)])));
            self.raw(name, "histogram", help, line);
        }
        self.raw(
            name,
            "histogram",
            help,
            format!("{name}_sum{} {}", labels(l), num(sum_ms / 1000.0)),
        );
        self.raw(
            name,
            "histogram",
            help,
            format!("{name}_count{} {count}", labels(l)),
        );
    }
}

impl std::fmt::Display for Exposition {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for name in &self.order {
            let fam = &self.families[name];
            writeln!(out, "# HELP {name} {}", fam.help)?;
            writeln!(out, "# TYPE {name} {}", fam.kind)?;
            for l in &fam.lines {
                writeln!(out, "{l}")?;
            }
        }
        Ok(())
    }
}
