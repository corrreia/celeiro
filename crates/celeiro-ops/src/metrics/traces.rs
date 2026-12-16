//! Series counted from workerd's traces: invocations and binding calls,
//! counted by each node.

use super::*;

/// Sums series that share labels once the detailed ones are dropped.
#[derive(Default)]
struct Totals {
    series: BTreeMap<(&'static str, String), (Labels, Series)>,
}

impl Totals {
    pub(super) fn add(&mut self, key: &'static str, l: Labels, s: &Series) {
        let (_, t) = self
            .series
            .entry((key, labels(&l)))
            .or_insert_with(|| (l, Series::default()));
        t.n += s.n;
        t.err += s.err;
        t.ms += s.ms;
        add_buckets(&mut t.b, &s.b);
        for (k, v) in &s.x {
            *t.x.entry(k.clone()).or_default() += v;
        }
    }

    pub(super) fn of(&self, key: &'static str) -> impl Iterator<Item = &(Labels, Series)> {
        self.series
            .iter()
            .filter(move |((k, _), _)| *k == key)
            .map(|(_, v)| v)
    }
}

/// Whether an operation reads or writes, for read and write latency.
pub(super) fn access(kind: &str, op: &str) -> &'static str {
    match kind {
        "kv" if matches!(op, "get" | "getWithMetadata" | "list") => "read",
        "kv" => "write",
        "r2" if matches!(op, "GetObject" | "HeadObject" | "ListObjects") => "read",
        "r2" => "write",
        _ => match op {
            "get" | "list" | "getAlarm" => "read",
            "put" | "delete" | "deleteAll" | "setAlarm" | "deleteAlarm" | "transaction" => "write",
            _ => "other",
        },
    }
}

/// One trace family: a counter, an error counter, a duration histogram.
pub(super) fn family(m: &mut Metrics, base: &str, what: &str, l: &Labels, s: &Series) {
    if s.n == 0 && s.b.is_empty() {
        return;
    }
    m.add(
        &format!("{base}_total"),
        "counter",
        &format!("{what}."),
        l,
        s.n as f64,
    );
    m.add(
        &format!("{base}_errors_total"),
        "counter",
        &format!("{what} that failed."),
        l,
        s.err as f64,
    );
    m.histogram(
        &format!("{base}_duration_seconds"),
        &format!("Duration of {}.", what.to_lowercase()),
        l,
        &s.b,
        s.ms,
        s.n,
    );
}

pub(super) fn traces(m: &mut Metrics, n: &NodeReport, node: &Labels, user: &HashSet<String>) {
    let t = &n.telemetry;
    m.add(
        "celeiro_telemetry_enabled",
        "gauge",
        "1 if the node counts workerd's traces.",
        node,
        f(t.enabled),
    );
    m.add(
        "celeiro_telemetry_spans_total",
        "counter",
        "Spans workerd exported to the node.",
        node,
        t.spans as f64,
    );
    m.add(
        "celeiro_telemetry_dropped_series_total",
        "counter",
        "Spans not counted because the node keeps too many series.",
        node,
        t.dropped_series as f64,
    );
    let o = &n.otlp;
    m.add("celeiro_otlp_enabled", "gauge", "1 if the cluster's settings name an OTLP collector.", node, f(o.enabled));
    for (result, v) in [("sent", o.sent), ("failed", o.failed), ("dropped", o.dropped)] {
        m.add(
            "celeiro_otlp_exports_total",
            "counter",
            "OTLP exports to the cluster's collector, by result: sent, failed (refused or unreachable) or dropped (too many on their way).",
            &with(node, &[("result", result)]),
            v as f64,
        );
    }
    // Deployed workers, or celeiro's own services behind them (D1, KV, queues, Workflows...).
    let system = |l: &BTreeMap<String, String>| -> String {
        let svc = l.get("service").map(String::as_str).unwrap_or("");
        (!user.contains(svc)).to_string()
    };
    let get = |l: &BTreeMap<String, String>, k: &str| l.get(k).cloned().unwrap_or_default();

    let mut sum = Totals::default();
    for o in &t.series {
        let l = &o.l;
        match o.f.as_str() {
            "invocation" => sum.add(
                "invocation",
                vec![("handler", get(l, "handler")), ("system", system(l))],
                &o.s,
            ),
            "cron" if user.contains(get(l, "service").as_str()) => sum.add("cron", vec![], &o.s),
            "queue_batch" => sum.add("queue_batch", vec![], &o.s),
            "queue_send" => sum.add("queue_send", vec![], &o.s),
            "kv" => {
                let op = get(l, "op");
                let acc = access("kv", &op).to_string();
                sum.add(
                    "kv",
                    vec![("op", op), ("access", acc), ("cache", get(l, "cache"))],
                    &o.s,
                )
            }
            "r2" => {
                let op = get(l, "op");
                let acc = access("r2", &op).to_string();
                sum.add("r2", vec![("op", op), ("access", acc)], &o.s)
            }
            "d1" => sum.add("d1", vec![("op", get(l, "op"))], &o.s),
            "d1_db" => sum.add("d1_query", vec![("method", get(l, "method"))], &o.s),
            "do_storage" => {
                let op = get(l, "op");
                let acc = access("do", &op).to_string();
                sum.add(
                    "do",
                    vec![("op", op), ("access", acc), ("system", system(l))],
                    &o.s,
                )
            }
            "subrequest" => sum.add("subrequest", vec![], &o.s),
            _ => {}
        }
    }
    let out = |m: &mut Metrics, key: &'static str, base: &str, what: &str| {
        for (l, s) in sum.of(key) {
            let mut all = node.clone();
            all.extend(l.iter().cloned());
            family(m, base, what, &all, s);
        }
    };
    out(
        m,
        "invocation",
        "celeiro_invocations",
        "Invocations by handler (fetch, jsrpc, queue, scheduled, alarm); system: celeiro's own services",
    );
    out(m, "cron", "celeiro_cron_runs", "Cron trigger runs");
    out(
        m,
        "queue_batch",
        "celeiro_queue_batches",
        "Queue batches delivered to consumers",
    );
    out(
        m,
        "queue_send",
        "celeiro_queue_sends",
        "Queue sends by producers",
    );
    out(m, "kv", "celeiro_kv_operations", "KV operations");
    out(m, "r2", "celeiro_r2_operations", "R2 operations");
    out(
        m,
        "d1",
        "celeiro_d1_calls",
        "D1 calls from workers (all, run, first, raw, batch, exec)",
    );
    out(
        m,
        "d1_query",
        "celeiro_d1_queries",
        "Requests D1 databases served, by method",
    );
    out(
        m,
        "do",
        "celeiro_do_storage_operations",
        "Durable Object storage operations; access: read, write",
    );
    out(
        m,
        "subrequest",
        "celeiro_subrequests",
        "Outgoing fetch() subrequests",
    );

    let x = |key: &'static str, k: &str| -> f64 {
        sum.of(key)
            .map(|(_, s)| s.x.get(k).copied().unwrap_or(0.0))
            .sum()
    };
    if sum.of("queue_batch").next().is_some() {
        m.add(
            "celeiro_queue_messages_delivered_total",
            "counter",
            "Messages delivered to consumers, in batches.",
            node,
            x("queue_batch", "messages"),
        );
    }
    let (bytes, help) = (
        "celeiro_r2_bytes_total",
        "Object bytes uploaded (in) and downloaded (out).",
    );
    m.add(
        bytes,
        "counter",
        help,
        &with(node, &[("direction", "in")]),
        x("r2", "bytes_in"),
    );
    m.add(
        bytes,
        "counter",
        help,
        &with(node, &[("direction", "out")]),
        x("r2", "bytes_out"),
    );
    m.add(
        "celeiro_d1_rows_read_total",
        "counter",
        "Rows D1 queries read, as the D1 binding reports them.",
        node,
        x("d1", "rows_read"),
    );
    m.add(
        "celeiro_d1_rows_written_total",
        "counter",
        "Rows D1 queries wrote, as the D1 binding reports them.",
        node,
        x("d1", "rows_written"),
    );

    let mut active: BTreeMap<String, f64> =
        [("false".to_string(), 0.0), ("true".to_string(), 0.0)].into();
    for g in &t.gauges {
        if g.f == "do_active" {
            *active.entry(system(&g.l)).or_default() += g.v;
        }
    }
    for (sys, v) in active {
        m.add(
            "celeiro_do_active_objects",
            "gauge",
            "Durable Objects invoked on the node in the last five minutes.",
            &with(node, &[("system", &sys)]),
            v,
        );
    }
}
