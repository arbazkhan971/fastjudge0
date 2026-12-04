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
}
