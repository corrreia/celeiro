//! workerd's traces, turned into counters.
//!
//! The config points workerd's `tracing.otlp` at a unix socket served here.
//! workerd exports a span for every invocation and for every binding call it
//! makes (KV, R2, D1, queues, Durable Object storage, subrequests); this
//! module keeps counts, errors and duration histograms of them, which the
//! heartbeat publishes with the node's other counters. Spans themselves are
//! not kept.
//!
//! Span names and attributes are workerd's (schema of workerd 1.20261203):
//! invocations carry `cloudflare.handler_type` and `cloudflare.outcome`,
//! binding calls are `kv_*`, `r2_*`, `d1_*`, `queue_send`,
//! `durable_object_storage_*`, and subrequests are `fetch`.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use bytes::Bytes;
use celeiro_router::LATENCY_BUCKETS_MS;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::UnixListener;

/// workerd batches up to 1 MiB per POST; leave room.
const MAX_BODY: usize = 16 * 1024 * 1024;
/// More series than this are dropped (and counted), so a worker with
/// unbounded label values can't grow the heartbeat without limit.
const MAX_SERIES: usize = 5000;
/// A Durable Object counts as active for this long after its last invocation.
const ACTIVE_WINDOW: Duration = Duration::from_secs(300);

/// Count, errors and a duration histogram, plus named sums (rows, bytes).
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct Series {
    pub n: u64,
    #[serde(default)]
    pub err: u64,
    #[serde(default)]
    pub ms: f64,
    /// Cumulative counts per bucket of [`LATENCY_BUCKETS_MS`]; the last is +Inf.
    #[serde(default)]
    pub b: Vec<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub x: BTreeMap<String, f64>,
}

impl Series {
    fn observe(&mut self, ms: f64, err: bool) {
        if self.b.is_empty() {
            self.b = vec![0; LATENCY_BUCKETS_MS.len() + 1];
        }
        self.n += 1;
        self.err += u64::from(err);
        self.ms += ms;
        for (i, le) in LATENCY_BUCKETS_MS.iter().enumerate() {
            if ms <= *le as f64 {
                self.b[i] += 1;
            }
        }
        *self.b.last_mut().unwrap() += 1;
    }
}

type Labels = Vec<(&'static str, String)>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SeriesOut {
    /// Family: invocation, cron, queue_batch, kv, r2, d1, d1_db, queue_send,
    /// do_storage, subrequest.
    pub f: String,
    pub l: BTreeMap<String, String>,
    #[serde(flatten)]
    pub s: Series,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GaugeOut {
    /// Family: d1_db_size, do_active.
    pub f: String,
    pub l: BTreeMap<String, String>,
    pub v: f64,
}

/// What the heartbeat publishes. Counters are cumulative since the process started.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TelemetryReport {
    pub enabled: bool,
    pub spans: u64,
    pub exports: u64,
    pub dropped_series: u64,
    pub bad_exports: u64,
    pub series: Vec<SeriesOut>,
    pub gauges: Vec<GaugeOut>,
}

#[derive(Default)]
struct Inner {
    series: BTreeMap<(&'static str, Labels), Series>,
    gauges: BTreeMap<(&'static str, Labels), f64>,
    /// (service, class, object id) → last invocation.
    active: HashMap<(String, String, String), Instant>,
}

#[derive(Default)]
pub struct Telemetry {
    enabled: std::sync::atomic::AtomicBool,
    inner: Mutex<Inner>,
    spans: AtomicU64,
    exports: AtomicU64,
    dropped: AtomicU64,
    bad: AtomicU64,
}

impl Telemetry {
    pub fn report(&self) -> TelemetryReport {
        let mut inner = self.inner.lock().unwrap();
        let now = Instant::now();
        inner
            .active
            .retain(|_, t| now.duration_since(*t) < ACTIVE_WINDOW);
        let mut active: BTreeMap<(String, String), f64> = BTreeMap::new();
        for (svc, class, _) in inner.active.keys() {
            *active.entry((svc.clone(), class.clone())).or_default() += 1.0;
        }
        let labels = |l: &Labels| l.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        let mut gauges: Vec<GaugeOut> = inner
            .gauges
            .iter()
            .map(|((f, l), v)| GaugeOut {
                f: f.to_string(),
                l: labels(l),
                v: *v,
            })
            .collect();
        gauges.extend(active.into_iter().map(|((service, class), v)| GaugeOut {
            f: "do_active".into(),
            l: BTreeMap::from([("service".into(), service), ("class".into(), class)]),
            v,
        }));
        TelemetryReport {
            enabled: self.enabled.load(Ordering::Relaxed),
            spans: self.spans.load(Ordering::Relaxed),
            exports: self.exports.load(Ordering::Relaxed),
            dropped_series: self.dropped.load(Ordering::Relaxed),
            bad_exports: self.bad.load(Ordering::Relaxed),
            series: inner
                .series
                .iter()
                .map(|((f, l), s)| SeriesOut {
                    f: f.to_string(),
                    l: labels(l),
                    s: s.clone(),
                })
                .collect(),
            gauges,
        }
    }

    /// Takes one OTLP/JSON `ExportTraceServiceRequest`.
    pub fn ingest(&self, body: &Value) {
        self.exports.fetch_add(1, Ordering::Relaxed);
        let mut inner = self.inner.lock().unwrap();
        let mut n = 0;
        for rs in arr(body, "resourceSpans") {
            let resource = attrs(rs.get("resource").unwrap_or(&Value::Null));
            let Some(service) = resource.get("service.name").map(|v| v.to_string()) else {
                continue;
            };
            for ss in arr(rs, "scopeSpans") {
                for span in arr(ss, "spans") {
                    n += 1;
                    self.span(&mut inner, &service, span);
                }
            }
        }
        self.spans.fetch_add(n, Ordering::Relaxed);
    }

    fn span(&self, inner: &mut Inner, service: &str, span: &Value) {
        let name = span.get("name").and_then(Value::as_str).unwrap_or("");
        let a = attrs(span);
        let get = |k: &str| a.get(k).map(String::as_str).unwrap_or("");
        let num = |k: &str| a.get(k).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        let ms = duration_ms(span);
        let failed = span.pointer("/status/code").and_then(Value::as_u64) == Some(2);
        let svc = || service.to_string();

        if let Some(handler) = a.get("cloudflare.handler_type") {
            let object = a.get("cloudflare.durable_object.id");
            let class = match object {
                Some(_) => get("cloudflare.entrypoint").to_string(),
                None => String::new(),
            };
            let err = failed || get("cloudflare.outcome") != "ok";
            if let Some(id) = object {
                inner
                    .active
                    .insert((svc(), class.clone(), id.clone()), Instant::now());
            }
            self.observe(
                inner,
                "invocation",
                vec![
                    ("service", svc()),
                    ("handler", handler.clone()),
                    ("class", class.clone()),
                ],
                ms,
                err,
                &[],
            );
            match handler.as_str() {
                "scheduled" => self.observe(
                    inner,
                    "cron",
                    vec![("service", svc()), ("cron", get("faas.cron").to_string())],
                    ms,
                    err,
                    &[],
                ),
                "queue" => self.observe(
                    inner,
                    "queue_batch",
                    vec![
                        ("service", svc()),
                        ("queue", get("cloudflare.queue.name").to_string()),
                    ],
                    ms,
                    err,
                    &[("messages", num("cloudflare.queue.batch_size"))],
                ),
                "jsrpc" if class == "D1Database" => {
                    if let Some(id) = object {
                        self.observe(
                            inner,
                            "d1_db",
                            vec![
                                ("object", id.clone()),
                                ("method", get("jsrpc.method").to_string()),
                            ],
                            ms,
                            err,
                            &[],
                        );
                    }
                }
                _ => {}
            }
            return;
        }

        if let Some(op) = name.strip_prefix("kv_") {
            let cache = get("cloudflare.kv.response.cache_status").to_ascii_lowercase();
            let labels = vec![
                ("service", svc()),
                ("binding", get("cloudflare.binding.name").to_string()),
                ("op", op.to_string()),
                ("cache", cache),
            ];
            self.observe(inner, "kv", labels, ms, failed, &[]);
        } else if name.starts_with("r2_") {
            let op = get("cloudflare.r2.operation").to_string();
            let err = failed || get("cloudflare.r2.response.success") == "false";
            let out = if op == "GetObject" {
                num("cloudflare.r2.response.size")
            } else {
                0.0
            };
            let labels = vec![
                ("service", svc()),
                ("binding", get("cloudflare.binding.name").to_string()),
                ("op", op),
            ];
            self.observe(
                inner,
                "r2",
                labels,
                ms,
                err,
                &[
                    ("bytes_in", num("cloudflare.r2.request.size")),
                    ("bytes_out", out),
                ],
            );
        } else if let Some(op) = name.strip_prefix("d1_") {
            let extra = [
                ("rows_read", num("cloudflare.d1.response.rows_read")),
                ("rows_written", num("cloudflare.d1.response.rows_written")),
            ];
            self.observe(
                inner,
                "d1",
                vec![("service", svc()), ("op", op.to_string())],
                ms,
                failed,
                &extra,
            );
        } else if name.starts_with("queue_send") {
            self.observe(
                inner,
                "queue_send",
                vec![("service", svc()), ("op", name.to_string())],
                ms,
                failed,
                &[],
            );
        } else if let Some(op) = name.strip_prefix("durable_object_storage_") {
            let class = get("cloudflare.entrypoint").to_string();
            let object = get("cloudflare.durable_object.id").to_string();
            if class == "D1Database" && !object.is_empty() {
                // The database's own reads and writes, and its size.
                if op == "getDatabaseSize" {
                    let v = num("cloudflare.durable_object.response.db_size");
                    self.gauge(inner, "d1_db_size", vec![("object", object.clone())], v);
                }
                let rows = [
                    (
                        "rows_read",
                        num("cloudflare.durable_object.response.rows_read"),
                    ),
                    (
                        "rows_written",
                        num("cloudflare.durable_object.response.rows_written"),
                    ),
                ];
                if rows.iter().any(|(_, v)| *v > 0.0) {
                    self.add(
                        inner,
                        "d1_db",
                        vec![("object", object), ("method", String::new())],
                        &rows,
                    );
                }
            }
            self.observe(
                inner,
                "do_storage",
                vec![("service", svc()), ("class", class), ("op", op.to_string())],
                ms,
                failed,
                &[],
            );
        } else if name == "fetch" {
            let status = num("http.response.status_code");
            self.observe(
                inner,
                "subrequest",
                vec![("service", svc())],
                ms,
                failed || status >= 500.0,
                &[],
            );
        }
    }

    fn slot<'a>(&self, inner: &'a mut Inner, f: &'static str, l: Labels) -> Option<&'a mut Series> {
        let key = (f, l);
        if !inner.series.contains_key(&key) && inner.series.len() >= MAX_SERIES {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        Some(inner.series.entry(key).or_default())
    }

    fn observe(
        &self,
        inner: &mut Inner,
        f: &'static str,
        l: Labels,
        ms: f64,
        err: bool,
        extra: &[(&str, f64)],
    ) {
        if let Some(s) = self.slot(inner, f, l) {
            s.observe(ms, err);
            for (k, v) in extra {
                *s.x.entry(k.to_string()).or_default() += v;
            }
        }
    }

    /// Sums without counting a call.
    fn add(&self, inner: &mut Inner, f: &'static str, l: Labels, extra: &[(&str, f64)]) {
        if let Some(s) = self.slot(inner, f, l) {
            for (k, v) in extra {
                *s.x.entry(k.to_string()).or_default() += v;
            }
        }
    }

    fn gauge(&self, inner: &mut Inner, f: &'static str, l: Labels, v: f64) {
        if inner.gauges.len() < MAX_SERIES || inner.gauges.contains_key(&(f, l.clone())) {
            inner.gauges.insert((f, l), v);
        }
    }
}

fn arr<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v.get(k)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// OTLP attributes as strings: `{"key": k, "value": {"stringValue" | "intValue" | …: v}}`.
fn attrs(v: &Value) -> HashMap<String, String> {
    arr(v, "attributes")
        .iter()
        .filter_map(|a| {
            let k = a.get("key")?.as_str()?;
            let v = a.get("value")?.as_object()?.values().next()?;
            let s = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            Some((k.to_string(), s))
        })
        .collect()
}

fn duration_ms(span: &Value) -> f64 {
    let t = |k: &str| match span.get(k) {
        Some(Value::String(s)) => s.parse::<u64>().ok(),
        Some(Value::Number(n)) => n.as_u64(),
        _ => None,
    };
    match (t("startTimeUnixNano"), t("endTimeUnixNano")) {
        (Some(s), Some(e)) if e >= s => (e - s) as f64 / 1e6,
        _ => 0.0,
    }
}

/// Serves OTLP/HTTP JSON on `socket` until the process ends.
pub async fn serve(socket: &Path, telemetry: std::sync::Arc<Telemetry>) -> Result<()> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    telemetry.enabled.store(true, Ordering::Relaxed);
    tracing::info!(socket = %socket.display(), "telemetry collector listening");
    loop {
        let (stream, _) = listener.accept().await?;
        let telemetry = telemetry.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req: Request<Incoming>| {
                let telemetry = telemetry.clone();
                async move { Ok::<_, Infallible>(handle(req, &telemetry).await) }
            });
            if let Err(e) = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), svc)
                .await
            {
                tracing::debug!(error = %e, "telemetry connection error");
            }
        });
    }
}

async fn handle(req: Request<Incoming>, telemetry: &Telemetry) -> Response<Full<Bytes>> {
    let reply = |status: StatusCode, body: &'static str| {
        let mut r = Response::new(Full::new(Bytes::from_static(body.as_bytes())));
        *r.status_mut() = status;
        r.headers_mut().insert(
            hyper::header::CONTENT_TYPE,
            hyper::header::HeaderValue::from_static("application/json"),
        );
        r
    };
    let path = req.uri().path().to_string();
    let body = match Limited::new(req.into_body(), MAX_BODY).collect().await {
        Ok(b) => b.to_bytes(),
        Err(_) => return reply(StatusCode::PAYLOAD_TOO_LARGE, "{}"),
    };
    match path.as_str() {
        "/v1/traces" => match serde_json::from_slice::<Value>(&body) {
            Ok(v) => {
                telemetry.ingest(&v);
                reply(StatusCode::OK, "{}")
            }
            Err(_) => {
                telemetry.bad.fetch_add(1, Ordering::Relaxed);
                reply(StatusCode::BAD_REQUEST, "{}")
            }
        },
        // Logs stay in workerd's own output (the node's journal).
        "/v1/logs" => reply(StatusCode::OK, "{}"),
        _ => reply(StatusCode::NOT_FOUND, "{}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn span(name: &str, attrs: &[(&str, Value)], ms: u64, error: bool) -> Value {
        let attributes: Vec<Value> = attrs
            .iter()
            .map(|(k, v)| {
                let value = match v {
                    Value::String(s) => json!({ "stringValue": s }),
                    Value::Bool(b) => json!({ "boolValue": b }),
                    Value::Number(n) if n.is_f64() => json!({ "doubleValue": n }),
                    Value::Number(n) => json!({ "intValue": n.to_string() }),
                    _ => json!({}),
                };
                json!({ "key": k, "value": value })
            })
            .collect();
        let mut s = json!({
            "name": name, "attributes": attributes,
            "startTimeUnixNano": "1000000000", "endTimeUnixNano": (1_000_000_000 + ms * 1_000_000).to_string(),
        });
        if error {
            s["status"] = json!({ "code": 2, "message": "boom" });
        }
        s
    }

    fn export(service: &str, spans: Vec<Value>) -> Value {
        json!({ "resourceSpans": [{
            "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": service } }] },
            "scopeSpans": [{ "spans": spans }],
        }]})
    }

    fn find<'a>(r: &'a TelemetryReport, f: &str, l: &[(&str, &str)]) -> &'a Series {
        &r.series
            .iter()
            .find(|s| {
                s.f == f
                    && l.iter()
                        .all(|(k, v)| s.l.get(*k).map(String::as_str) == Some(*v))
            })
            .unwrap_or_else(|| panic!("no {f} {l:?} in {:#?}", r.series))
            .s
    }

    #[test]
    fn counts_invocations_and_bindings() {
        let t = Telemetry::default();
        t.ingest(&export(
            "demo",
            vec![
                span(
                    "GET",
                    &[
                        ("cloudflare.handler_type", json!("fetch")),
                        ("cloudflare.outcome", json!("ok")),
                    ],
                    30,
                    false,
                ),
                span(
                    "GET",
                    &[
                        ("cloudflare.handler_type", json!("fetch")),
                        ("cloudflare.outcome", json!("exception")),
                    ],
                    3,
                    false,
                ),
                span(
                    "kv_get",
                    &[
                        ("cloudflare.binding.name", json!("KV")),
                        ("db.operation.name", json!("get")),
                        ("cloudflare.kv.response.cache_status", json!("MISS")),
                    ],
                    7,
                    false,
                ),
                span(
                    "r2_put",
                    &[
                        ("cloudflare.binding.name", json!("FILES")),
                        ("cloudflare.r2.operation", json!("PutObject")),
                        ("cloudflare.r2.request.size", json!("3")),
                        ("cloudflare.r2.response.success", json!(true)),
                    ],
                    11,
                    false,
                ),
                span(
                    "r2_get",
                    &[
                        ("cloudflare.binding.name", json!("FILES")),
                        ("cloudflare.r2.operation", json!("GetObject")),
                        ("cloudflare.r2.response.size", json!(5.0)),
                    ],
                    2,
                    false,
                ),
                span(
                    "d1_run",
                    &[
                        ("cloudflare.d1.response.rows_read", json!(2.0)),
                        ("cloudflare.d1.response.rows_written", json!(1.0)),
                    ],
                    9,
                    false,
                ),
                span("queue_send", &[], 28, true),
                span(
                    "scheduled",
                    &[
                        ("cloudflare.handler_type", json!("scheduled")),
                        ("cloudflare.outcome", json!("ok")),
                        ("faas.cron", json!("* * * * *")),
                    ],
                    12,
                    false,
                ),
                span(
                    "queue",
                    &[
                        ("cloudflare.handler_type", json!("queue")),
                        ("cloudflare.outcome", json!("ok")),
                        ("cloudflare.queue.name", json!("jobs")),
                        ("cloudflare.queue.batch_size", json!("4")),
                    ],
                    38,
                    false,
                ),
                span(
                    "jsrpc",
                    &[
                        ("cloudflare.handler_type", json!("jsrpc")),
                        ("cloudflare.outcome", json!("ok")),
                        ("cloudflare.entrypoint", json!("Visits")),
                        ("cloudflare.durable_object.id", json!("ab")),
                    ],
                    15,
                    false,
                ),
                span(
                    "fetch",
                    &[("http.response.status_code", json!("502"))],
                    4,
                    false,
                ),
            ],
        ));
        t.ingest(&export(
            "celeiro-d1",
            vec![
                span(
                    "jsrpc",
                    &[
                        ("cloudflare.handler_type", json!("jsrpc")),
                        ("cloudflare.outcome", json!("ok")),
                        ("cloudflare.entrypoint", json!("D1Database")),
                        ("cloudflare.durable_object.id", json!("cd")),
                        ("jsrpc.method", json!("run")),
                    ],
                    6,
                    false,
                ),
                span(
                    "durable_object_storage_exec",
                    &[
                        ("cloudflare.entrypoint", json!("D1Database")),
                        ("cloudflare.durable_object.id", json!("cd")),
                        ("cloudflare.durable_object.response.rows_read", json!("3")),
                        (
                            "cloudflare.durable_object.response.rows_written",
                            json!("1"),
                        ),
                    ],
                    1,
                    false,
                ),
                span(
                    "durable_object_storage_getDatabaseSize",
                    &[
                        ("cloudflare.entrypoint", json!("D1Database")),
                        ("cloudflare.durable_object.id", json!("cd")),
                        ("cloudflare.durable_object.response.db_size", json!("16384")),
                    ],
                    0,
                    false,
                ),
            ],
        ));
        let r = t.report();
        assert_eq!(r.spans, 14);
        let get = find(
            &r,
            "invocation",
            &[("service", "demo"), ("handler", "fetch")],
        );
        assert_eq!((get.n, get.err), (2, 1));
        assert_eq!(get.b[0], 1); // ≤5ms: the 3ms one
        assert_eq!(get.b[3], 2); // ≤50ms: both
        assert_eq!(*get.b.last().unwrap(), 2);
        assert_eq!(
            find(
                &r,
                "kv",
                &[("binding", "KV"), ("op", "get"), ("cache", "miss")]
            )
            .n,
            1
        );
        let put = find(&r, "r2", &[("op", "PutObject")]);
        assert_eq!(put.x["bytes_in"], 3.0);
        assert_eq!(put.x["bytes_out"], 0.0);
        assert_eq!(find(&r, "r2", &[("op", "GetObject")]).x["bytes_out"], 5.0);
        let d1 = find(&r, "d1", &[("op", "run")]);
        assert_eq!((d1.x["rows_read"], d1.x["rows_written"]), (2.0, 1.0));
        assert_eq!(find(&r, "queue_send", &[("service", "demo")]).err, 1);
        assert_eq!(find(&r, "cron", &[("cron", "* * * * *")]).n, 1);
        assert_eq!(
            find(&r, "queue_batch", &[("queue", "jobs")]).x["messages"],
            4.0
        );
        assert_eq!(find(&r, "invocation", &[("class", "Visits")]).n, 1);
        assert_eq!(find(&r, "subrequest", &[("service", "demo")]).err, 1);
        assert_eq!(
            find(&r, "d1_db", &[("object", "cd"), ("method", "run")]).n,
            1
        );
        assert_eq!(
            find(&r, "d1_db", &[("object", "cd"), ("method", "")]).x["rows_read"],
            3.0
        );
        let size = r.gauges.iter().find(|g| g.f == "d1_db_size").unwrap();
        assert_eq!(size.v, 16384.0);
        let active: Vec<_> = r.gauges.iter().filter(|g| g.f == "do_active").collect();
        assert_eq!(active.len(), 2); // Visits on demo, D1Database on celeiro-d1
    }

    #[test]
    fn caps_series() {
        let t = Telemetry::default();
        // One service per span: every span a new series.
        for i in 0..MAX_SERIES + 10 {
            t.ingest(&export(
                &format!("w{i}"),
                vec![span("fetch", &[], 1, false)],
            ));
        }
        let r = t.report();
        assert_eq!(r.series.len(), MAX_SERIES);
        assert_eq!(r.dropped_series, 10);
    }
}
