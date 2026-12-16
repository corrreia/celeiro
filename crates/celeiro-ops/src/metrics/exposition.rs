//! Metric families (counters, gauges, histograms) and their OTLP/JSON form.
//! Nothing here knows about celeiro.

use super::*;
use serde_json::json;

pub(super) fn f(b: bool) -> f64 {
    if b { 1.0 } else { 0.0 }
}

pub(super) fn with(base: &Labels, more: &[(&'static str, &str)]) -> Labels {
    let mut l = base.clone();
    l.extend(more.iter().map(|(k, v)| (*k, v.to_string())));
    l
}

/// A key that tells label sets apart.
pub(super) fn labels(l: &[(&str, String)]) -> String {
    serde_json::to_string(l).unwrap_or_default()
}

fn num(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

enum Point {
    Value(Labels, f64),
    /// Cumulative bucket counts over [`LATENCY_BUCKETS_MS`] (one more for
    /// +Inf when full), the sum in seconds and the count.
    Histogram(Labels, Vec<u64>, f64, u64),
}

struct Family {
    kind: &'static str,
    help: String,
    points: Vec<Point>,
}

/// Families in the order they were first added.
#[derive(Default)]
pub struct Metrics {
    order: Vec<String>,
    families: HashMap<String, Family>,
}

impl Metrics {
    fn family(&mut self, name: &str, kind: &'static str, help: &str) -> &mut Family {
        self.families.entry(name.to_string()).or_insert_with(|| {
            self.order.push(name.to_string());
            Family {
                kind,
                help: help.to_string(),
                points: Vec::new(),
            }
        })
    }

    /// A counter (named `..._total`) or a gauge.
    pub(super) fn add(
        &mut self,
        name: &str,
        kind: &'static str,
        help: &str,
        l: &[(&'static str, String)],
        value: f64,
    ) {
        self.family(name, kind, help)
            .points
            .push(Point::Value(l.to_vec(), num(value)));
    }

    /// A histogram from cumulative bucket counts and a sum in ms.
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
        self.family(name, "histogram", help).points.push(Point::Histogram(
            l.clone(),
            buckets.to_vec(),
            num(sum_ms / 1000.0),
            count,
        ));
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// The families as OTLP/JSON metrics. Counters become cumulative
    /// monotonic sums named without `_total` (Prometheus' OTLP ingestion
    /// adds it back), counted since `start_ns`.
    pub fn to_otlp(&self, now_ns: u128, start_ns: u128) -> Vec<Value> {
        let (now, start) = (now_ns.to_string(), start_ns.to_string());
        let attrs = |l: &Labels| -> Value {
            l.iter()
                .map(|(k, v)| json!({ "key": k, "value": { "stringValue": v } }))
                .collect()
        };
        self.order
            .iter()
            .map(|name| {
                let fam = &self.families[name];
                let points: Vec<Value> = fam
                    .points
                    .iter()
                    .map(|p| match p {
                        Point::Value(l, v) if fam.kind == "counter" => {
                            json!({ "attributes": attrs(l), "startTimeUnixNano": start, "timeUnixNano": now, "asDouble": v })
                        }
                        Point::Value(l, v) => {
                            json!({ "attributes": attrs(l), "timeUnixNano": now, "asDouble": v })
                        }
                        Point::Histogram(l, b, sum, count) => {
                            let bounds: Vec<f64> = LATENCY_BUCKETS_MS
                                .iter()
                                .take(b.len())
                                .map(|ms| *ms as f64 / 1000.0)
                                .collect();
                            // Cumulative to per-bucket, then what is past the last bound.
                            let mut prev = 0;
                            let mut counts: Vec<String> = b
                                .iter()
                                .take(bounds.len())
                                .map(|c| {
                                    let d = c.saturating_sub(prev);
                                    prev = (*c).max(prev);
                                    d.to_string()
                                })
                                .collect();
                            counts.push(count.saturating_sub(prev).to_string());
                            json!({ "attributes": attrs(l), "startTimeUnixNano": start, "timeUnixNano": now,
                                    "count": count.to_string(), "sum": sum, "bucketCounts": counts, "explicitBounds": bounds })
                        }
                    })
                    .collect();
                match fam.kind {
                    "counter" => json!({
                        "name": name.strip_suffix("_total").unwrap_or(name), "description": fam.help,
                        "sum": { "aggregationTemporality": 2, "isMonotonic": true, "dataPoints": points }
                    }),
                    "histogram" => json!({
                        "name": name, "description": fam.help,
                        "histogram": { "aggregationTemporality": 2, "dataPoints": points }
                    }),
                    _ => json!({ "name": name, "description": fam.help, "gauge": { "dataPoints": points } }),
                }
            })
            .collect()
    }
}
