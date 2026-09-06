//! Transfer engine: shared primitives used by every worker type.
//!
//! Workers run on the tokio runtime and never touch GTK. They receive a
//! [`Control`] handle for pause/cancel and emit [`WorkerEvent`]s.

pub mod http;
pub mod local;

use crate::model::Progress;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{watch, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Run,
    Pause,
    Cancel,
}

/// Cooperative pause/cancel handle shared between the queue and a worker.
#[derive(Clone)]
pub struct Control {
    rx: watch::Receiver<Signal>,
}

pub struct Controller {
    tx: watch::Sender<Signal>,
}

pub fn control_pair() -> (Controller, Control) {
    let (tx, rx) = watch::channel(Signal::Run);
    (Controller { tx }, Control { rx })
}

impl Controller {
    pub fn pause(&self) {
        let _ = self.tx.send(Signal::Pause);
    }
    pub fn cancel(&self) {
        let _ = self.tx.send(Signal::Cancel);
    }
}

impl Control {
    pub fn signal(&self) -> Signal {
        *self.rx.borrow()
    }
    pub fn should_stop(&self) -> bool {
        self.signal() != Signal::Run
    }
    /// Resolves as soon as a pause or cancel is requested.
    pub async fn stopped(&mut self) -> Signal {
        loop {
            let s = *self.rx.borrow_and_update();
            if s != Signal::Run {
                return s;
            }
            if self.rx.changed().await.is_err() {
                return Signal::Cancel;
            }
        }
    }
}

/// Simple token-bucket limiter shared across segments / jobs.
/// A limit of 0 means unlimited.
pub struct RateLimiter {
    inner: Mutex<Bucket>,
    limit: AtomicU64,
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

impl RateLimiter {
    pub fn new(bytes_per_sec: u64) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Bucket { tokens: bytes_per_sec as f64, last: Instant::now() }),
            limit: AtomicU64::new(bytes_per_sec),
        })
    }

    pub fn set_limit(&self, bytes_per_sec: u64) {
        self.limit.store(bytes_per_sec, Ordering::Relaxed);
    }

    pub fn limit(&self) -> u64 {
        self.limit.load(Ordering::Relaxed)
    }

    /// Wait until `n` bytes may be transferred.
    pub async fn acquire(&self, n: u64) {
        let limit = self.limit();
        if limit == 0 {
            return;
        }
        loop {
            let wait = {
                let mut b = self.inner.lock().await;
                let now = Instant::now();
                let elapsed = now.duration_since(b.last).as_secs_f64();
                b.last = now;
                // burst capacity = one second worth of bytes
                b.tokens = (b.tokens + elapsed * limit as f64).min(limit as f64);
                if b.tokens >= n as f64 {
                    b.tokens -= n as f64;
                    None
                } else {
                    let deficit = n as f64 - b.tokens;
                    Some(Duration::from_secs_f64(deficit / limit as f64))
                }
            };
            match wait {
                None => return,
                Some(d) => tokio::time::sleep(d.min(Duration::from_millis(500))).await,
            }
        }
    }
}

/// Events emitted by any worker.
#[derive(Debug, Clone)]
pub enum WorkerEvent {
    /// Metadata discovered before transfer starts.
    Meta { filename: Option<String>, total: Option<u64>, resumable: bool },
    Progress(Progress),
    Log(String),
    /// Worker moved into checksum verification.
    Verifying,
}

/// Terminal result of a worker run.
#[derive(Debug)]
pub enum Outcome {
    Completed { path: std::path::PathBuf, size: u64 },
    Paused { downloaded: u64 },
    Cancelled,
    Failed { error: String, downloaded: u64, retryable: bool },
}

/// Tracks bytes and computes smoothed speed / ETA.
pub struct ProgressTracker {
    pub downloaded: Arc<AtomicU64>,
    pub total: Option<u64>,
    start: Instant,
    start_bytes: u64,
    last_tick: Instant,
    last_bytes: u64,
    ema: f64,
}

impl ProgressTracker {
    pub fn new(initial: u64, total: Option<u64>) -> Self {
        let now = Instant::now();
        Self {
            downloaded: Arc::new(AtomicU64::new(initial)),
            total,
            start: now,
            start_bytes: initial,
            last_tick: now,
            last_bytes: initial,
            ema: 0.0,
        }
    }

    pub fn add(&self, n: u64) {
        self.downloaded.fetch_add(n, Ordering::Relaxed);
    }

    pub fn current(&self) -> u64 {
        self.downloaded.load(Ordering::Relaxed)
    }

    /// Produce a snapshot; call at a steady cadence (~250–500 ms).
    pub fn tick(&mut self) -> Progress {
        let now = Instant::now();
        let bytes = self.current();
        let dt = now.duration_since(self.last_tick).as_secs_f64().max(1e-3);
        let inst = (bytes.saturating_sub(self.last_bytes)) as f64 / dt;
        // exponential moving average, alpha tuned for ~2s smoothing at 4Hz
        self.ema = if self.ema == 0.0 { inst } else { self.ema * 0.7 + inst * 0.3 };
        self.last_tick = now;
        self.last_bytes = bytes;
        let elapsed = now.duration_since(self.start).as_secs_f64().max(1e-3);
        let avg = (bytes.saturating_sub(self.start_bytes)) as f64 / elapsed;
        let eta = match self.total {
            Some(t) if t > bytes && self.ema > 1.0 => Some(((t - bytes) as f64 / self.ema) as u64),
            Some(t) if t <= bytes => Some(0),
            _ => None,
        };
        Progress { downloaded: bytes, total: self.total, speed: self.ema, avg_speed: avg, eta_secs: eta }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rate_limiter_throttles() {
        let rl = RateLimiter::new(10_000); // 10 KB/s
        let t = Instant::now();
        // first 10k is burst, next 5k must wait ~0.5s
        rl.acquire(10_000).await;
        rl.acquire(5_000).await;
        assert!(t.elapsed() >= Duration::from_millis(400));
    }

    #[tokio::test]
    async fn control_signals() {
        let (ctl, mut c) = control_pair();
        assert!(!c.should_stop());
        ctl.pause();
        assert_eq!(c.stopped().await, Signal::Pause);
    }

    #[test]
    fn tracker_eta() {
        let mut t = ProgressTracker::new(0, Some(1000));
        t.add(500);
        std::thread::sleep(Duration::from_millis(50));
        let p = t.tick();
        assert_eq!(p.downloaded, 500);
        assert!(p.speed > 0.0);
        assert!(p.eta_secs.is_some());
    }
}
