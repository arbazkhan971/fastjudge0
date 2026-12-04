use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

const LATENCY_WINDOW: usize = 2048;

pub struct Metrics {
    pub total_submissions: AtomicU64,
    pub total_batches: AtomicU64,
    pub compile_cache_hits: AtomicU64,
    pub compile_cache_misses: AtomicU64,
    pub batch_harness_runs: AtomicU64,
    pub per_case_fallback_runs: AtomicU64,
    pub upstream_proxied: AtomicU64,
    pub internal_errors: AtomicU64,
    pub in_flight_batches: AtomicUsize,
    pub active_workers: AtomicUsize,
    latencies_ms: Mutex<VecDeque<f64>>,
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            total_submissions: AtomicU64::new(0),
            total_batches: AtomicU64::new(0),
            compile_cache_hits: AtomicU64::new(0),
            compile_cache_misses: AtomicU64::new(0),
            batch_harness_runs: AtomicU64::new(0),
            per_case_fallback_runs: AtomicU64::new(0),
            upstream_proxied: AtomicU64::new(0),
            internal_errors: AtomicU64::new(0),
            in_flight_batches: AtomicUsize::new(0),
            active_workers: AtomicUsize::new(0),
            latencies_ms: Mutex::new(VecDeque::with_capacity(LATENCY_WINDOW)),
        }
    }

    pub fn record_batch_latency_ms(&self, ms: f64) {
        if let Ok(mut guard) = self.latencies_ms.lock() {
            if guard.len() >= LATENCY_WINDOW {
                guard.pop_front();
            }
            guard.push_back(ms);
        }
    }

    pub fn snapshot(&self, total_workers: usize) -> serde_json::Value {
        let mut sorted: Vec<f64> = self
            .latencies_ms
            .lock()
            .map(|g| g.iter().copied().collect())
            .unwrap_or_default();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

        let pct = |p: f64| -> f64 {
            if sorted.is_empty() {
                return 0.0;
            }
            let idx = ((p / 100.0) * (sorted.len().saturating_sub(1) as f64)).round() as usize;
            (sorted[idx.min(sorted.len() - 1)] * 100.0).round() / 100.0
        };

        let active = self.active_workers.load(Ordering::Relaxed);
        serde_json::json!({
            "total_submissions": self.total_submissions.load(Ordering::Relaxed),
            "total_batches": self.total_batches.load(Ordering::Relaxed),
            "compile_cache_hits": self.compile_cache_hits.load(Ordering::Relaxed),
            "compile_cache_misses": self.compile_cache_misses.load(Ordering::Relaxed),
            "batch_harness_runs": self.batch_harness_runs.load(Ordering::Relaxed),
            "per_case_fallback_runs": self.per_case_fallback_runs.load(Ordering::Relaxed),
            "upstream_proxied": self.upstream_proxied.load(Ordering::Relaxed),
            "internal_errors": self.internal_errors.load(Ordering::Relaxed),
            "in_flight_batches": self.in_flight_batches.load(Ordering::Relaxed),
            "workers_total": total_workers,
            "workers_active": active,
            "workers_idle": total_workers.saturating_sub(active),
            "latency_ms": {
                "samples": sorted.len(),
                "p50": pct(50.0),
                "p95": pct(95.0),
                "p99": pct(99.0),
            }
        })
    }

    pub fn prometheus_text(&self, total_workers: usize) -> String {
        let snap = self.snapshot(total_workers);
        let u = |k: &str| snap[k].as_u64().unwrap_or(0);
        let p50 = snap["latency_ms"]["p50"].as_f64().unwrap_or(0.0);
        let p95 = snap["latency_ms"]["p95"].as_f64().unwrap_or(0.0);
        let p99 = snap["latency_ms"]["p99"].as_f64().unwrap_or(0.0);
        let samples = snap["latency_ms"]["samples"].as_u64().unwrap_or(0);

        format!(
            "# HELP fastjudge0_submissions_total Total submissions processed\n\
             # TYPE fastjudge0_submissions_total counter\n\
             fastjudge0_submissions_total {subs}\n\
             # HELP fastjudge0_batches_total Total batches processed\n\
             # TYPE fastjudge0_batches_total counter\n\
             fastjudge0_batches_total {batches}\n\
             # HELP fastjudge0_compile_cache_hits_total Compile artifact cache hits\n\
             # TYPE fastjudge0_compile_cache_hits_total counter\n\
             fastjudge0_compile_cache_hits_total {chits}\n\
             # HELP fastjudge0_compile_cache_misses_total Compile artifact cache misses\n\
             # TYPE fastjudge0_compile_cache_misses_total counter\n\
             fastjudge0_compile_cache_misses_total {cmiss}\n\
             # HELP fastjudge0_batch_harness_runs_total Multi-case isolate batch harness executions\n\
             # TYPE fastjudge0_batch_harness_runs_total counter\n\
             fastjudge0_batch_harness_runs_total {hruns}\n\
             # HELP fastjudge0_per_case_fallback_runs_total Per-case fallback executions\n\
             # TYPE fastjudge0_per_case_fallback_runs_total counter\n\
             fastjudge0_per_case_fallback_runs_total {fb}\n\
             # HELP fastjudge0_upstream_proxied_total Submissions proxied to upstream Judge0\n\
             # TYPE fastjudge0_upstream_proxied_total counter\n\
             fastjudge0_upstream_proxied_total {up}\n\
             # HELP fastjudge0_internal_errors_total Internal sandbox errors\n\
             # TYPE fastjudge0_internal_errors_total counter\n\
             fastjudge0_internal_errors_total {errs}\n\
             # HELP fastjudge0_in_flight_batches Currently executing batches\n\
             # TYPE fastjudge0_in_flight_batches gauge\n\
             fastjudge0_in_flight_batches {inflight}\n\
             # HELP fastjudge0_workers_total Configured isolate workers\n\
             # TYPE fastjudge0_workers_total gauge\n\
             fastjudge0_workers_total {wtot}\n\
             # HELP fastjudge0_workers_active Currently busy isolate workers\n\
             # TYPE fastjudge0_workers_active gauge\n\
             fastjudge0_workers_active {wact}\n\
             # HELP fastjudge0_workers_idle Currently idle isolate workers\n\
             # TYPE fastjudge0_workers_idle gauge\n\
             fastjudge0_workers_idle {widle}\n\
             # HELP fastjudge0_batch_latency_ms Recent batch latency percentiles in milliseconds\n\
             # TYPE fastjudge0_batch_latency_ms summary\n\
             fastjudge0_batch_latency_ms{{quantile=\"0.5\"}} {p50:.2}\n\
             fastjudge0_batch_latency_ms{{quantile=\"0.95\"}} {p95:.2}\n\
             fastjudge0_batch_latency_ms{{quantile=\"0.99\"}} {p99:.2}\n\
             fastjudge0_batch_latency_ms_count {samples}\n",
            subs = u("total_submissions"),
            batches = u("total_batches"),
            chits = u("compile_cache_hits"),
            cmiss = u("compile_cache_misses"),
            hruns = u("batch_harness_runs"),
            fb = u("per_case_fallback_runs"),
            up = u("upstream_proxied"),
            errs = u("internal_errors"),
            inflight = u("in_flight_batches"),
            wtot = u("workers_total"),
            wact = u("workers_active"),
            widle = u("workers_idle"),
            p50 = p50,
            p95 = p95,
            p99 = p99,
            samples = samples,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prometheus_exposition_renders_counters_and_quantiles() {
        let m = Metrics::new();
        m.total_submissions.fetch_add(42, Ordering::Relaxed);
        m.record_batch_latency_ms(12.5);
        m.record_batch_latency_ms(25.0);
        let text = m.prometheus_text(16);
        assert!(text.contains("# TYPE fastjudge0_submissions_total counter"));
        assert!(text.contains("fastjudge0_submissions_total 42"));
        assert!(text.contains("fastjudge0_workers_total 16"));
        assert!(text.contains("fastjudge0_batch_latency_ms{quantile=\"0.95\"}"));
    }
}
