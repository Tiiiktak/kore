//! In-process daemon metrics registry (counters + latency histograms).
//!
//! A [`Metrics`] instance is cheap to share (`Arc`), records on the hot path with
//! lock-free atomics (labeled counters use a tiny `Mutex<BTreeMap<&'static str, u64>>`),
//! and renders either Prometheus text exposition format or deterministic JSON for
//! `GET /metrics`.
//!
//! Metric names are a stable observability contract:
//!
//! | Name | Type |
//! | --- | --- |
//! | `kore_eventbus_publish_total` | counter |
//! | `kore_eventbus_publish_recipients_total` | counter |
//! | `kore_eventbus_publish_duration_seconds` | histogram |
//! | `kore_eventbus_dropped_total{reason}` | counter |
//! | `kore_outbox_dropped_total{reason}` | counter |
//! | `kore_longpoll_overflow_total` | counter |
//! | `kore_modelstore_mutations_total{kind}` | counter |
//! | `kore_modelstore_flushes_total{kind}` | counter |
//! | `kore_modelstore_flush_duration_seconds` | histogram |
//! | `kore_modelstore_flush_bytes_total` | counter |
//! | `kore_modelstore_flush_revisions_total` | counter |
//! | `kore_modelstore_flush_coalesced_total` | counter |
//!
//! Gauges (sampled at scrape time from daemon state) and the fixed `kore_info`
//! info metric are supplied by the caller of [`Metrics::render_prometheus`] /
//! [`Metrics::render_json`].

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{Map, Value};

/// Histogram upper bounds (seconds) for `kore_eventbus_publish_duration_seconds`.
pub const EVENTBUS_PUBLISH_DURATION_BUCKETS: &[f64] = &[
    0.00005, 0.0001, 0.00025, 0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0,
];

/// Histogram upper bounds (seconds) for `kore_modelstore_flush_duration_seconds`.
pub const MODELSTORE_FLUSH_DURATION_BUCKETS: &[f64] = &[
    0.0001, 0.00025, 0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0,
];

/// Label values that are always present at zero so label families have stable
/// series on the very first scrape.
const EVENTBUS_DROP_REASONS: &[&str] = &["oversize", "backlog_overflow", "queue_overflow"];
const OUTBOX_DROP_REASONS: &[&str] = &["overflow", "evict"];

/// Which ModelStore flush path completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushKind {
    Sync,
    Background,
    Shutdown,
}

impl FlushKind {
    /// Every variant, in stable rendering order.
    pub const ALL: &'static [FlushKind] =
        &[FlushKind::Sync, FlushKind::Background, FlushKind::Shutdown];

    pub fn as_str(self) -> &'static str {
        match self {
            FlushKind::Sync => "sync",
            FlushKind::Background => "background",
            FlushKind::Shutdown => "shutdown",
        }
    }
}

impl fmt::Display for FlushKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

struct Histogram {
    buckets: &'static [f64],
    /// Non-cumulative per-bucket counts; bucket `i` covers values `<= buckets[i]`
    /// and above `buckets[i - 1]`. Values above the last bound are only counted
    /// in `count` (the implicit `+Inf` bucket).
    bucket_counts: Box<[AtomicU64]>,
    count: AtomicU64,
    sum_nanos: AtomicU64,
}

#[derive(Debug, Clone)]
struct HistogramSnapshot {
    /// `(upper_bound_seconds, cumulative_count)` for every finite bucket.
    buckets: Vec<(f64, u64)>,
    sum_seconds: f64,
    count: u64,
}

impl Histogram {
    fn new(buckets: &'static [f64]) -> Self {
        let bucket_counts = (0..buckets.len())
            .map(|_| AtomicU64::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            buckets,
            bucket_counts,
            count: AtomicU64::new(0),
            sum_nanos: AtomicU64::new(0),
        }
    }

    fn record(&self, duration: Duration) {
        let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        let idx = self
            .buckets
            .iter()
            .position(|&bound| nanos <= (bound * 1e9).round() as u64)
            .unwrap_or(self.buckets.len());
        if let Some(slot) = self.bucket_counts.get(idx) {
            slot.fetch_add(1, Ordering::Relaxed);
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum_nanos.fetch_add(nanos, Ordering::Relaxed);
    }

    fn snapshot(&self) -> HistogramSnapshot {
        let mut cumulative = 0u64;
        let mut buckets = Vec::with_capacity(self.buckets.len());
        for (i, &bound) in self.buckets.iter().enumerate() {
            cumulative = cumulative
                .saturating_add(self.bucket_counts[i].load(Ordering::Relaxed));
            buckets.push((bound, cumulative));
        }
        HistogramSnapshot {
            buckets,
            sum_seconds: self.sum_nanos.load(Ordering::Relaxed) as f64 / 1e9,
            count: self.count.load(Ordering::Relaxed),
        }
    }
}

fn inc_labeled(map: &Mutex<BTreeMap<&'static str, u64>>, label: &'static str) {
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    *guard.entry(label).or_insert(0) += 1;
}

fn labeled_snapshot(map: &Mutex<BTreeMap<&'static str, u64>>) -> BTreeMap<&'static str, u64> {
    map.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn preseeded(labels: &[&'static str]) -> Mutex<BTreeMap<&'static str, u64>> {
    Mutex::new(labels.iter().map(|&label| (label, 0)).collect())
}

/// Thread-safe daemon metrics registry.
pub struct Metrics {
    eventbus_publish_total: AtomicU64,
    eventbus_publish_recipients_total: AtomicU64,
    eventbus_publish_duration: Histogram,
    eventbus_dropped: Mutex<BTreeMap<&'static str, u64>>,
    outbox_dropped: Mutex<BTreeMap<&'static str, u64>>,
    longpoll_overflow_total: AtomicU64,
    modelstore_mutations: Mutex<BTreeMap<&'static str, u64>>,
    modelstore_flushes: Mutex<BTreeMap<&'static str, u64>>,
    modelstore_flush_duration: Histogram,
    modelstore_flush_bytes_total: AtomicU64,
    modelstore_flush_revisions_total: AtomicU64,
    modelstore_flush_coalesced_total: AtomicU64,
}

static GLOBAL: OnceLock<Arc<Metrics>> = OnceLock::new();

/// Process-wide metrics instance used by daemon components.
pub fn global() -> Arc<Metrics> {
    Arc::clone(GLOBAL.get_or_init(new))
}

/// Fresh, isolated metrics instance (primarily for unit tests).
pub fn new() -> Arc<Metrics> {
    let modelstore_flushes =
        Mutex::new(FlushKind::ALL.iter().map(|k| (k.as_str(), 0)).collect());
    Arc::new(Metrics {
        eventbus_publish_total: AtomicU64::new(0),
        eventbus_publish_recipients_total: AtomicU64::new(0),
        eventbus_publish_duration: Histogram::new(EVENTBUS_PUBLISH_DURATION_BUCKETS),
        eventbus_dropped: preseeded(EVENTBUS_DROP_REASONS),
        outbox_dropped: preseeded(OUTBOX_DROP_REASONS),
        longpoll_overflow_total: AtomicU64::new(0),
        modelstore_mutations: Mutex::new(BTreeMap::new()),
        modelstore_flushes,
        modelstore_flush_duration: Histogram::new(MODELSTORE_FLUSH_DURATION_BUCKETS),
        modelstore_flush_bytes_total: AtomicU64::new(0),
        modelstore_flush_revisions_total: AtomicU64::new(0),
        modelstore_flush_coalesced_total: AtomicU64::new(0),
    })
}

struct Snapshot {
    eventbus_publish_total: u64,
    eventbus_publish_recipients_total: u64,
    eventbus_publish_duration: HistogramSnapshot,
    eventbus_dropped: BTreeMap<&'static str, u64>,
    outbox_dropped: BTreeMap<&'static str, u64>,
    longpoll_overflow_total: u64,
    modelstore_mutations: BTreeMap<&'static str, u64>,
    modelstore_flushes: BTreeMap<&'static str, u64>,
    modelstore_flush_duration: HistogramSnapshot,
    modelstore_flush_bytes_total: u64,
    modelstore_flush_revisions_total: u64,
    modelstore_flush_coalesced_total: u64,
}

fn load(counter: &AtomicU64) -> u64 {
    counter.load(Ordering::Relaxed)
}

impl Metrics {
    /// Fresh, isolated metrics instance (alias for the module-level
    /// [`crate::metrics::new`]).
    pub fn new() -> Arc<Self> {
        crate::metrics::new()
    }

    /// Process-wide metrics instance (alias for the module-level
    /// [`crate::metrics::global`]).
    pub fn global() -> Arc<Self> {
        crate::metrics::global()
    }

    /// Count one ModelStore mutation request of the given `kind`
    /// (e.g. `"session_updated"`, `"window_created"`, `"block_updated"`).
    pub fn record_mutation(&self, kind: &'static str) {
        inc_labeled(&self.modelstore_mutations, kind);
    }

    /// Record one completed ModelStore flush.
    pub fn record_flush(
        &self,
        kind: FlushKind,
        duration: Duration,
        bytes: usize,
        revisions: u64,
        coalesced: bool,
    ) {
        inc_labeled(&self.modelstore_flushes, kind.as_str());
        self.modelstore_flush_duration.record(duration);
        self.modelstore_flush_bytes_total
            .fetch_add(bytes as u64, Ordering::Relaxed);
        self.modelstore_flush_revisions_total
            .fetch_add(revisions, Ordering::Relaxed);
        if coalesced {
            self.modelstore_flush_coalesced_total
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Record one EventBus publish that fanned out to `recipients` clients.
    pub fn record_eventbus_publish(&self, duration: Duration, recipients: usize) {
        self.eventbus_publish_total.fetch_add(1, Ordering::Relaxed);
        self.eventbus_publish_recipients_total
            .fetch_add(recipients as u64, Ordering::Relaxed);
        self.eventbus_publish_duration.record(duration);
    }

    /// Count one dropped EventBus event. `reason` is e.g. `"oversize"`,
    /// `"backlog_overflow"`, or `"queue_overflow"`.
    pub fn inc_eventbus_dropped(&self, reason: &'static str) {
        inc_labeled(&self.eventbus_dropped, reason);
    }

    /// Count one dropped WS outbox frame. `reason` is e.g. `"overflow"` or `"evict"`.
    pub fn inc_outbox_drop(&self, reason: &'static str) {
        inc_labeled(&self.outbox_dropped, reason);
    }

    /// Count one long-poll subscriber dropped due to overflow.
    pub fn inc_longpoll_overflow(&self) {
        self.longpoll_overflow_total.fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            eventbus_publish_total: load(&self.eventbus_publish_total),
            eventbus_publish_recipients_total: load(&self.eventbus_publish_recipients_total),
            eventbus_publish_duration: self.eventbus_publish_duration.snapshot(),
            eventbus_dropped: labeled_snapshot(&self.eventbus_dropped),
            outbox_dropped: labeled_snapshot(&self.outbox_dropped),
            longpoll_overflow_total: load(&self.longpoll_overflow_total),
            modelstore_mutations: labeled_snapshot(&self.modelstore_mutations),
            modelstore_flushes: labeled_snapshot(&self.modelstore_flushes),
            modelstore_flush_duration: self.modelstore_flush_duration.snapshot(),
            modelstore_flush_bytes_total: load(&self.modelstore_flush_bytes_total),
            modelstore_flush_revisions_total: load(&self.modelstore_flush_revisions_total),
            modelstore_flush_coalesced_total: load(&self.modelstore_flush_coalesced_total),
        }
    }

    /// Render Prometheus text exposition format (`text/plain; version=0.0.4`).
    ///
    /// `gauges` are rendered as gauge families (sorted by name); `info` pairs
    /// become the labels of the fixed `kore_info{...} 1` info metric.
    pub fn render_prometheus(&self, gauges: &[(&str, f64)], info: &[(&str, &str)]) -> String {
        let s = self.snapshot();
        let mut out = String::with_capacity(4096);

        push_header(
            &mut out,
            "kore_eventbus_publish_total",
            "counter",
            "Total EventBus publish operations.",
        );
        out.push_str(&format!(
            "kore_eventbus_publish_total {}\n",
            s.eventbus_publish_total
        ));

        push_header(
            &mut out,
            "kore_eventbus_publish_recipients_total",
            "counter",
            "Total recipient deliveries fanned out by EventBus publish.",
        );
        out.push_str(&format!(
            "kore_eventbus_publish_recipients_total {}\n",
            s.eventbus_publish_recipients_total
        ));

        push_header(
            &mut out,
            "kore_eventbus_publish_duration_seconds",
            "histogram",
            "EventBus publish duration in seconds.",
        );
        push_histogram_body(
            &mut out,
            "kore_eventbus_publish_duration_seconds",
            &s.eventbus_publish_duration,
        );

        push_labeled_counter(
            &mut out,
            "kore_eventbus_dropped_total",
            "reason",
            "Total EventBus events dropped, by reason.",
            &s.eventbus_dropped,
        );
        push_labeled_counter(
            &mut out,
            "kore_outbox_dropped_total",
            "reason",
            "Total WS outbox frames dropped, by reason.",
            &s.outbox_dropped,
        );

        push_header(
            &mut out,
            "kore_longpoll_overflow_total",
            "counter",
            "Total long-poll subscribers dropped due to overflow.",
        );
        out.push_str(&format!(
            "kore_longpoll_overflow_total {}\n",
            s.longpoll_overflow_total
        ));

        push_labeled_counter(
            &mut out,
            "kore_modelstore_mutations_total",
            "kind",
            "Total ModelStore mutation requests, by kind.",
            &s.modelstore_mutations,
        );
        push_labeled_counter(
            &mut out,
            "kore_modelstore_flushes_total",
            "kind",
            "Total ModelStore flushes completed, by kind.",
            &s.modelstore_flushes,
        );

        push_header(
            &mut out,
            "kore_modelstore_flush_duration_seconds",
            "histogram",
            "ModelStore flush duration in seconds.",
        );
        push_histogram_body(
            &mut out,
            "kore_modelstore_flush_duration_seconds",
            &s.modelstore_flush_duration,
        );

        push_header(
            &mut out,
            "kore_modelstore_flush_bytes_total",
            "counter",
            "Total bytes written by ModelStore flushes.",
        );
        out.push_str(&format!(
            "kore_modelstore_flush_bytes_total {}\n",
            s.modelstore_flush_bytes_total
        ));

        push_header(
            &mut out,
            "kore_modelstore_flush_revisions_total",
            "counter",
            "Total store revisions flushed by ModelStore.",
        );
        out.push_str(&format!(
            "kore_modelstore_flush_revisions_total {}\n",
            s.modelstore_flush_revisions_total
        ));

        push_header(
            &mut out,
            "kore_modelstore_flush_coalesced_total",
            "counter",
            "Total ModelStore flushes that coalesced pending mutations.",
        );
        out.push_str(&format!(
            "kore_modelstore_flush_coalesced_total {}\n",
            s.modelstore_flush_coalesced_total
        ));

        let mut sorted_gauges: Vec<(&str, f64)> = gauges.to_vec();
        sorted_gauges.sort_by(|a, b| a.0.cmp(b.0));
        for (name, value) in sorted_gauges {
            push_header(&mut out, name, "gauge", "Gauge sampled at scrape time.");
            out.push_str(&format!("{name} {}\n", format_f64(value)));
        }

        if !info.is_empty() {
            push_header(
                &mut out,
                "kore_info",
                "gauge",
                "Build and version information for this daemon.",
            );
            let mut sorted_info: Vec<(&str, &str)> = info.to_vec();
            sorted_info.sort_by(|a, b| a.0.cmp(b.0));
            out.push_str("kore_info{");
            for (i, (key, value)) in sorted_info.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(key);
                out.push_str("=\"");
                out.push_str(&escape_label_value(value));
                out.push('"');
            }
            out.push_str("} 1\n");
        }

        out
    }

    /// Render the same snapshot as deterministic JSON:
    /// `{"counters": {...}, "histograms": {...}, "gauges": {...}, "info": {...}}`
    /// with every key level sorted.
    ///
    /// Labeled counters are nested by label name then label value, e.g.
    /// `"kore_modelstore_flushes_total": {"kind": {"sync": 1, ...}}`.
    /// Histograms carry `buckets: [{"le": <seconds>, "count": <cumulative>}, ...]`,
    /// `sum` (seconds) and `count`.
    pub fn render_json(&self, gauges: &[(&str, f64)], info: &[(&str, &str)]) -> Value {
        let s = self.snapshot();

        let counters = sorted_object([
            (
                "kore_eventbus_publish_total".to_string(),
                Value::from(s.eventbus_publish_total),
            ),
            (
                "kore_eventbus_publish_recipients_total".to_string(),
                Value::from(s.eventbus_publish_recipients_total),
            ),
            (
                "kore_eventbus_dropped_total".to_string(),
                labeled_json("reason", &s.eventbus_dropped),
            ),
            (
                "kore_outbox_dropped_total".to_string(),
                labeled_json("reason", &s.outbox_dropped),
            ),
            (
                "kore_longpoll_overflow_total".to_string(),
                Value::from(s.longpoll_overflow_total),
            ),
            (
                "kore_modelstore_mutations_total".to_string(),
                labeled_json("kind", &s.modelstore_mutations),
            ),
            (
                "kore_modelstore_flushes_total".to_string(),
                labeled_json("kind", &s.modelstore_flushes),
            ),
            (
                "kore_modelstore_flush_bytes_total".to_string(),
                Value::from(s.modelstore_flush_bytes_total),
            ),
            (
                "kore_modelstore_flush_revisions_total".to_string(),
                Value::from(s.modelstore_flush_revisions_total),
            ),
            (
                "kore_modelstore_flush_coalesced_total".to_string(),
                Value::from(s.modelstore_flush_coalesced_total),
            ),
        ]);

        let histograms = sorted_object([
            (
                "kore_eventbus_publish_duration_seconds".to_string(),
                histogram_json(&s.eventbus_publish_duration),
            ),
            (
                "kore_modelstore_flush_duration_seconds".to_string(),
                histogram_json(&s.modelstore_flush_duration),
            ),
        ]);

        let gauges_json = sorted_object(
            gauges
                .iter()
                .map(|&(name, value)| (name.to_string(), format_json_f64(value))),
        );

        let info_json = sorted_object(
            info.iter()
                .map(|&(key, value)| (key.to_string(), Value::String(value.to_string()))),
        );

        sorted_object([
            ("counters".to_string(), counters),
            ("histograms".to_string(), histograms),
            ("gauges".to_string(), gauges_json),
            ("info".to_string(), info_json),
        ])
    }
}

fn push_header(out: &mut String, name: &str, kind: &str, help: &str) {
    out.push_str("# HELP ");
    out.push_str(name);
    out.push(' ');
    out.push_str(help);
    out.push('\n');
    out.push_str("# TYPE ");
    out.push_str(name);
    out.push(' ');
    out.push_str(kind);
    out.push('\n');
}

fn push_histogram_body(out: &mut String, name: &str, h: &HistogramSnapshot) {
    for &(bound, cumulative) in &h.buckets {
        out.push_str(&format!(
            "{name}_bucket{{le=\"{}\"}} {cumulative}\n",
            format_f64(bound)
        ));
    }
    out.push_str(&format!("{name}_bucket{{le=\"+Inf\"}} {}\n", h.count));
    out.push_str(&format!("{name}_sum {}\n", format_f64(h.sum_seconds)));
    out.push_str(&format!("{name}_count {}\n", h.count));
}

fn push_labeled_counter(
    out: &mut String,
    name: &str,
    label: &str,
    help: &str,
    values: &BTreeMap<&'static str, u64>,
) {
    push_header(out, name, "counter", help);
    for (value, count) in values {
        out.push_str(&format!(
            "{name}{{{label}=\"{}\"}} {count}\n",
            escape_label_value(value)
        ));
    }
}

fn escape_label_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out
}

fn format_f64(value: f64) -> String {
    if value.is_nan() {
        "NaN".to_string()
    } else if value.is_infinite() {
        if value.is_sign_positive() {
            "+Inf".to_string()
        } else {
            "-Inf".to_string()
        }
    } else if value == 0.0 {
        // Avoid "-0".
        "0".to_string()
    } else {
        format!("{value}")
    }
}

fn format_json_f64(value: f64) -> Value {
    serde_json::Number::from_f64(value)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn sorted_object<I>(entries: I) -> Value
where
    I: IntoIterator<Item = (String, Value)>,
{
    let sorted: BTreeMap<String, Value> = entries.into_iter().collect();
    let mut map = Map::new();
    for (key, value) in sorted {
        map.insert(key, value);
    }
    Value::Object(map)
}

fn labeled_json(label: &str, values: &BTreeMap<&'static str, u64>) -> Value {
    let series = sorted_object(
        values
            .iter()
            .map(|(&value, &count)| (value.to_string(), Value::from(count))),
    );
    let mut map = Map::new();
    map.insert(label.to_string(), series);
    Value::Object(map)
}

fn histogram_json(h: &HistogramSnapshot) -> Value {
    let buckets: Vec<Value> = h
        .buckets
        .iter()
        .map(|&(bound, cumulative)| {
            sorted_object([
                ("count".to_string(), Value::from(cumulative)),
                ("le".to_string(), format_json_f64(bound)),
            ])
        })
        .collect();
    sorted_object([
        ("buckets".to_string(), Value::Array(buckets)),
        ("count".to_string(), Value::from(h.count)),
        ("sum".to_string(), format_json_f64(h.sum_seconds)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count_prometheus_line(body: &str, line: &str) -> bool {
        body.lines().any(|l| l == line)
    }

    #[test]
    fn flush_kind_names_are_stable() {
        assert_eq!(FlushKind::Sync.as_str(), "sync");
        assert_eq!(FlushKind::Background.as_str(), "background");
        assert_eq!(FlushKind::Shutdown.as_str(), "shutdown");
        assert_eq!(FlushKind::Sync.to_string(), "sync");
        assert_eq!(FlushKind::Background.to_string(), "background");
        assert_eq!(FlushKind::Shutdown.to_string(), "shutdown");
    }

    #[test]
    fn new_instances_are_isolated_and_global_is_shared() {
        let a = new();
        let b = new();
        assert!(!Arc::ptr_eq(&a, &b));
        a.record_mutation("x");
        assert!(b.snapshot().modelstore_mutations.is_empty());
        assert!(Arc::ptr_eq(&global(), &global()));
    }

    #[test]
    fn counters_accumulate() {
        let m = new();
        m.record_mutation("session_updated");
        m.record_mutation("session_updated");
        m.record_mutation("window_updated");
        m.record_eventbus_publish(Duration::from_micros(50), 3);
        m.record_eventbus_publish(Duration::from_millis(5), 2);
        m.inc_eventbus_dropped("oversize");
        m.inc_eventbus_dropped("oversize");
        m.inc_eventbus_dropped("custom_reason");
        m.inc_outbox_drop("overflow");
        m.inc_outbox_drop("evict");
        m.inc_outbox_drop("evict");
        m.inc_longpoll_overflow();
        m.inc_longpoll_overflow();
        m.inc_longpoll_overflow();
        m.record_flush(FlushKind::Sync, Duration::from_millis(2), 1024, 4, true);
        m.record_flush(FlushKind::Background, Duration::from_micros(200), 512, 2, false);

        let s = m.snapshot();
        assert_eq!(s.eventbus_publish_total, 2);
        assert_eq!(s.eventbus_publish_recipients_total, 5);
        assert_eq!(s.eventbus_dropped["oversize"], 2);
        assert_eq!(s.eventbus_dropped["backlog_overflow"], 0);
        assert_eq!(s.eventbus_dropped["queue_overflow"], 0);
        assert_eq!(s.eventbus_dropped["custom_reason"], 1);
        assert_eq!(s.outbox_dropped["overflow"], 1);
        assert_eq!(s.outbox_dropped["evict"], 2);
        assert_eq!(s.longpoll_overflow_total, 3);
        assert_eq!(s.modelstore_mutations["session_updated"], 2);
        assert_eq!(s.modelstore_mutations["window_updated"], 1);
        assert_eq!(s.modelstore_flushes["sync"], 1);
        assert_eq!(s.modelstore_flushes["background"], 1);
        assert_eq!(s.modelstore_flushes["shutdown"], 0);
        assert_eq!(s.modelstore_flush_bytes_total, 1536);
        assert_eq!(s.modelstore_flush_revisions_total, 6);
        assert_eq!(s.modelstore_flush_coalesced_total, 1);
    }

    #[test]
    fn eventbus_histogram_buckets_accumulate_cumulatively() {
        let m = new();
        m.record_eventbus_publish(Duration::from_micros(50), 1); // == 0.00005 -> bucket 0
        m.record_eventbus_publish(Duration::from_millis(5), 1); // == 0.005 -> bucket 6
        m.record_eventbus_publish(Duration::from_secs(2), 1); // > 1.0 -> +Inf only

        let h = m.snapshot().eventbus_publish_duration;
        assert_eq!(h.count, 3);
        assert_eq!(h.buckets.len(), EVENTBUS_PUBLISH_DURATION_BUCKETS.len());
        let by_le = |le: f64| h.buckets.iter().find(|b| b.0 == le).unwrap().1;
        assert_eq!(by_le(0.00005), 1);
        assert_eq!(by_le(0.0001), 1);
        assert_eq!(by_le(0.0025), 1);
        assert_eq!(by_le(0.005), 2);
        assert_eq!(by_le(1.0), 2);
        assert!((h.sum_seconds - 2.00505).abs() < 1e-9, "sum={}", h.sum_seconds);
    }

    #[test]
    fn flush_histogram_buckets_accumulate_cumulatively() {
        let m = new();
        m.record_flush(FlushKind::Sync, Duration::from_millis(2), 10, 1, false); // 0.0025 -> bucket 4
        m.record_flush(FlushKind::Background, Duration::from_micros(200), 10, 1, false); // 0.00025 -> bucket 1
        m.record_flush(FlushKind::Shutdown, Duration::from_millis(600), 10, 1, false); // 0.6 -> bucket 12

        let h = m.snapshot().modelstore_flush_duration;
        assert_eq!(h.count, 3);
        assert_eq!(h.buckets.len(), MODELSTORE_FLUSH_DURATION_BUCKETS.len());
        let by_le = |le: f64| h.buckets.iter().find(|b| b.0 == le).unwrap().1;
        assert_eq!(by_le(0.0001), 0);
        assert_eq!(by_le(0.00025), 1);
        assert_eq!(by_le(0.001), 1);
        assert_eq!(by_le(0.0025), 2);
        assert_eq!(by_le(0.5), 2);
        assert_eq!(by_le(1.0), 3);
        assert!((h.sum_seconds - 0.6022).abs() < 1e-9, "sum={}", h.sum_seconds);
    }

    #[test]
    fn prometheus_renderer_emits_stable_contract() {
        let m = new();
        m.record_mutation("session_updated");
        m.record_mutation("session_updated");
        m.record_eventbus_publish(Duration::from_micros(50), 2);
        m.record_eventbus_publish(Duration::from_millis(5), 0);
        m.inc_eventbus_dropped("oversize");
        m.inc_outbox_drop("overflow");
        m.inc_longpoll_overflow();
        m.record_flush(FlushKind::Sync, Duration::from_millis(2), 1024, 4, true);
        m.record_flush(FlushKind::Background, Duration::from_micros(200), 512, 2, false);

        let body = m.render_prometheus(
            &[("kore_sessions", 2.0), ("kore_blocks", 7.0)],
            &[("version", "0.8.7"), ("commit", "abc123"), ("dirty", "false")],
        );

        // Fixed counter families.
        assert!(count_prometheus_line(&body, "kore_eventbus_publish_total 2"));
        assert!(count_prometheus_line(&body, "kore_eventbus_publish_recipients_total 2"));
        assert!(count_prometheus_line(&body, "kore_longpoll_overflow_total 1"));
        assert!(count_prometheus_line(&body, "kore_modelstore_flush_bytes_total 1536"));
        assert!(count_prometheus_line(&body, "kore_modelstore_flush_revisions_total 6"));
        assert!(count_prometheus_line(&body, "kore_modelstore_flush_coalesced_total 1"));

        // Labeled counters, including zero-preseeded series.
        assert!(count_prometheus_line(&body, "kore_eventbus_dropped_total{reason=\"oversize\"} 1"));
        assert!(count_prometheus_line(&body, "kore_eventbus_dropped_total{reason=\"backlog_overflow\"} 0"));
        assert!(count_prometheus_line(&body, "kore_eventbus_dropped_total{reason=\"queue_overflow\"} 0"));
        assert!(count_prometheus_line(&body, "kore_outbox_dropped_total{reason=\"overflow\"} 1"));
        assert!(count_prometheus_line(&body, "kore_outbox_dropped_total{reason=\"evict\"} 0"));
        assert!(count_prometheus_line(&body, "kore_modelstore_mutations_total{kind=\"session_updated\"} 2"));
        assert!(count_prometheus_line(&body, "kore_modelstore_flushes_total{kind=\"sync\"} 1"));
        assert!(count_prometheus_line(&body, "kore_modelstore_flushes_total{kind=\"background\"} 1"));
        assert!(count_prometheus_line(&body, "kore_modelstore_flushes_total{kind=\"shutdown\"} 0"));

        // Histogram families.
        assert!(body.contains("# TYPE kore_eventbus_publish_duration_seconds histogram\n"));
        assert!(count_prometheus_line(&body, "kore_eventbus_publish_duration_seconds_bucket{le=\"0.00005\"} 1"));
        assert!(count_prometheus_line(&body, "kore_eventbus_publish_duration_seconds_bucket{le=\"0.005\"} 2"));
        assert!(count_prometheus_line(&body, "kore_eventbus_publish_duration_seconds_bucket{le=\"1\"} 2"));
        assert!(count_prometheus_line(&body, "kore_eventbus_publish_duration_seconds_bucket{le=\"+Inf\"} 2"));
        assert!(count_prometheus_line(&body, "kore_eventbus_publish_duration_seconds_sum 0.00505"));
        assert!(count_prometheus_line(&body, "kore_eventbus_publish_duration_seconds_count 2"));
        assert!(body.contains("# TYPE kore_modelstore_flush_duration_seconds histogram\n"));
        assert!(count_prometheus_line(&body, "kore_modelstore_flush_duration_seconds_bucket{le=\"0.00025\"} 1"));
        assert!(count_prometheus_line(&body, "kore_modelstore_flush_duration_seconds_bucket{le=\"0.0025\"} 2"));
        assert!(count_prometheus_line(&body, "kore_modelstore_flush_duration_seconds_bucket{le=\"5\"} 2"));
        assert!(count_prometheus_line(&body, "kore_modelstore_flush_duration_seconds_bucket{le=\"+Inf\"} 2"));
        assert!(count_prometheus_line(&body, "kore_modelstore_flush_duration_seconds_sum 0.0022"));
        assert!(count_prometheus_line(&body, "kore_modelstore_flush_duration_seconds_count 2"));

        // Gauges sorted by name.
        let sessions_pos = body.find("kore_sessions 2\n").expect("kore_sessions gauge");
        let blocks_pos = body.find("kore_blocks 7\n").expect("kore_blocks gauge");
        assert!(blocks_pos < sessions_pos, "gauges must be sorted by name");

        // Info metric with sorted labels.
        assert!(count_prometheus_line(
            &body,
            "kore_info{commit=\"abc123\",dirty=\"false\",version=\"0.8.7\"} 1"
        ));
        assert!(body.contains("# TYPE kore_info gauge\n"));

        // Every HELP/TYPE family precedes its first sample.
        assert!(body.contains("# HELP kore_modelstore_mutations_total "));
        assert!(body.contains("# TYPE kore_modelstore_mutations_total counter\n"));
    }

    #[test]
    fn prometheus_escapes_label_values() {
        let m = new();
        let body = m.render_prometheus(&[], &[("version", "1.0\"x\ny\\z")]);
        assert!(count_prometheus_line(
            &body,
            "kore_info{version=\"1.0\\\"x\\ny\\\\z\"} 1"
        ));
    }

    #[test]
    fn json_renderer_shape_and_determinism() {
        let m = new();
        m.record_mutation("session_updated");
        m.record_eventbus_publish(Duration::from_micros(50), 2);
        m.inc_eventbus_dropped("oversize");
        m.record_flush(FlushKind::Sync, Duration::from_millis(2), 1024, 4, true);

        let v = m.render_json(
            &[("kore_sessions", 2.0), ("kore_blocks", 7.0)],
            &[("version", "0.8.7"), ("commit", "abc123"), ("dirty", "false")],
        );

        assert_eq!(v["counters"]["kore_eventbus_publish_total"], 1);
        assert_eq!(v["counters"]["kore_eventbus_publish_recipients_total"], 2);
        assert_eq!(v["counters"]["kore_eventbus_dropped_total"]["reason"]["oversize"], 1);
        assert_eq!(v["counters"]["kore_eventbus_dropped_total"]["reason"]["backlog_overflow"], 0);
        assert_eq!(v["counters"]["kore_outbox_dropped_total"]["reason"]["evict"], 0);
        assert_eq!(v["counters"]["kore_longpoll_overflow_total"], 0);
        assert_eq!(v["counters"]["kore_modelstore_mutations_total"]["kind"]["session_updated"], 1);
        assert_eq!(v["counters"]["kore_modelstore_flushes_total"]["kind"]["sync"], 1);
        assert_eq!(v["counters"]["kore_modelstore_flushes_total"]["kind"]["background"], 0);
        assert_eq!(v["counters"]["kore_modelstore_flush_bytes_total"], 1024);
        assert_eq!(v["counters"]["kore_modelstore_flush_revisions_total"], 4);
        assert_eq!(v["counters"]["kore_modelstore_flush_coalesced_total"], 1);

        let eb = &v["histograms"]["kore_eventbus_publish_duration_seconds"];
        assert_eq!(eb["count"], 1);
        let buckets = eb["buckets"].as_array().unwrap();
        assert_eq!(buckets.len(), EVENTBUS_PUBLISH_DURATION_BUCKETS.len());
        assert_eq!(buckets[0]["le"], 0.00005);
        assert_eq!(buckets[0]["count"], 1);
        assert_eq!(buckets[1]["count"], 1);
        assert!((eb["sum"].as_f64().unwrap() - 0.00005).abs() < 1e-12);

        let fl = &v["histograms"]["kore_modelstore_flush_duration_seconds"];
        assert_eq!(fl["count"], 1);
        assert_eq!(fl["buckets"].as_array().unwrap().len(), MODELSTORE_FLUSH_DURATION_BUCKETS.len());
        assert!((fl["sum"].as_f64().unwrap() - 0.002).abs() < 1e-12);

        assert_eq!(v["gauges"]["kore_sessions"], 2.0);
        assert_eq!(v["gauges"]["kore_blocks"], 7.0);
        assert_eq!(v["info"]["version"], "0.8.7");
        assert_eq!(v["info"]["commit"], "abc123");
        assert_eq!(v["info"]["dirty"], "false");

        // Top-level and nested keys serialize in deterministic sorted order.
        let text = serde_json::to_string(&v).unwrap();
        assert_eq!(text, serde_json::to_string(&m.render_json(
            &[("kore_sessions", 2.0), ("kore_blocks", 7.0)],
            &[("version", "0.8.7"), ("commit", "abc123"), ("dirty", "false")],
        )).unwrap());
        let top_keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(top_keys, vec!["counters", "gauges", "histograms", "info"]);
        let kind_keys: Vec<&str> = v["counters"]["kore_modelstore_flushes_total"]["kind"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(kind_keys, vec!["background", "shutdown", "sync"]);
    }
}
