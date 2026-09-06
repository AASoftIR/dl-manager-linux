//! Segmented HTTP/HTTPS downloader.
//!
//! * Probes the server with `Range: bytes=0-` to detect resumability, size
//!   and the filename (Content-Disposition) in a single round-trip.
//! * Splits large, range-capable resources into N segments written at
//!   offsets into a pre-allocated `.ftpart` file; never buffers the file.
//! * Persists segment offsets in a `.ftmeta` sidecar (batched every 2 s) so
//!   the download survives pauses, crashes and reboots.
//! * Validates partial files (size, ETag / Last-Modified) before resuming.
//! * Verifies checksums and renames atomically on completion.

use super::{Control, Outcome, ProgressTracker, RateLimiter, Signal, WorkerEvent};
use crate::checksum;
use crate::model::{Auth, Checksum, Job};
use crate::util;
use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use reqwest::header::{ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, ETAG, LAST_MODIFIED, RANGE};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct HttpConfig {
    pub user_agent: String,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub proxy: Option<String>,
    pub segment_min_size: u64,
    pub max_segments: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SegmentMeta {
    start: u64,
    /// Inclusive end offset.
    end: u64,
    done: u64,
}

impl SegmentMeta {
    fn remaining(&self) -> u64 {
        (self.end + 1).saturating_sub(self.start + self.done)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PartMeta {
    source: String,
    total: u64,
    etag: Option<String>,
    last_modified: Option<String>,
    segments: Vec<SegmentMeta>,
}

impl PartMeta {
    fn load(path: &Path) -> Option<Self> {
        let s = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&s).ok()
    }
    fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension("ftmeta.tmp");
        std::fs::write(&tmp, serde_json::to_vec(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
    fn downloaded(&self) -> u64 {
        self.segments.iter().map(|s| s.done).sum()
    }
}

struct Probe {
    final_url: String,
    total: Option<u64>,
    resumable: bool,
    filename: Option<String>,
    etag: Option<String>,
    last_modified: Option<String>,
    /// The probe response, still open, for non-resumable single streams.
    response: Option<reqwest::Response>,
}

pub fn build_client(cfg: &HttpConfig, job_proxy: Option<&str>) -> Result<Client> {
    let mut b = Client::builder()
        .user_agent(cfg.user_agent.clone())
        .connect_timeout(cfg.connect_timeout)
        .read_timeout(cfg.read_timeout)
        .redirect(reqwest::redirect::Policy::limited(10))
        .tcp_keepalive(Duration::from_secs(30));
    if let Some(p) = job_proxy.filter(|p| !p.trim().is_empty()).or(cfg.proxy.as_deref()) {
        b = b.proxy(reqwest::Proxy::all(p).context("invalid proxy URL")?);
    }
    Ok(b.build()?)
}

fn apply_auth(mut req: reqwest::RequestBuilder, auth: Option<&Auth>) -> reqwest::RequestBuilder {
    if let Some(a) = auth {
        if !a.username.is_empty() {
            req = req.basic_auth(&a.username, Some(&a.password));
        }
        for (k, v) in &a.headers {
            if !k.trim().is_empty() {
                req = req.header(k.trim(), v.trim());
            }
        }
        if let Some(r) = &a.referrer {
            req = req.header(reqwest::header::REFERER, r);
        }
    }
    req
}

async fn probe(client: &Client, url: &str, auth: Option<&Auth>) -> Result<Probe> {
    let req = apply_auth(client.get(url), auth).header(RANGE, "bytes=0-");
    let resp = req.send().await.context("connection failed")?;
    let status = resp.status();
    if !(status.is_success() || status == StatusCode::PARTIAL_CONTENT) {
        return Err(anyhow!("server responded {status}"));
    }
    let headers = resp.headers().clone();
    let final_url = resp.url().to_string();
    let hdr = |k: &reqwest::header::HeaderName| headers.get(k).and_then(|v| v.to_str().ok()).map(|s| s.to_string());

    let (total, resumable) = if status == StatusCode::PARTIAL_CONTENT {
        // Content-Range: bytes 0-1023/1024
        let total = hdr(&CONTENT_RANGE)
            .and_then(|cr| cr.rsplit('/').next().and_then(|t| t.parse::<u64>().ok()));
        (total, true)
    } else {
        let total = hdr(&CONTENT_LENGTH).and_then(|l| l.parse::<u64>().ok());
        let accepts = hdr(&ACCEPT_RANGES).map(|v| v.to_lowercase().contains("bytes")).unwrap_or(false);
        (total, accepts && total.is_some())
    };

    let filename = hdr(&CONTENT_DISPOSITION)
        .and_then(|cd| util::filename_from_content_disposition(&cd))
        .or_else(|| util::filename_from_url(&final_url));

    Ok(Probe {
        final_url,
        total,
        resumable,
        filename,
        etag: hdr(&ETAG),
        last_modified: hdr(&LAST_MODIFIED),
        response: Some(resp),
    })
}

/// Run an HTTP download job to completion, pause or failure.
pub async fn run(
    job: Job,
    cfg: HttpConfig,
    mut control: Control,
    global_limiter: Arc<RateLimiter>,
    events: mpsc::Sender<WorkerEvent>,
) -> Outcome {
    match run_inner(&job, &cfg, &mut control, global_limiter, &events).await {
        Ok(o) => o,
        Err(e) => {
            let msg = format!("{e:#}");
            let _ = events.send(WorkerEvent::Log(format!("error: {msg}"))).await;
            let retryable = !msg.contains("responded 4");
            Outcome::Failed { error: msg, downloaded: job.downloaded, retryable }
        }
    }
}

async fn run_inner(
    job: &Job,
    cfg: &HttpConfig,
    control: &mut Control,
    global_limiter: Arc<RateLimiter>,
    events: &mpsc::Sender<WorkerEvent>,
) -> Result<Outcome> {
    let client = build_client(cfg, job.proxy.as_deref())?;
    let log = |s: String| {
        let ev = events.clone();
        async move {
            let _ = ev.send(WorkerEvent::Log(s)).await;
        }
    };
    log(format!("GET {}", job.source)).await;
    let mut p = probe(&client, &job.source, job.auth.as_ref()).await?;
    if p.final_url != job.source {
        log(format!("redirected → {}", p.final_url)).await;
    }

    // Determine paths.
    let filename = job
        .filename
        .clone()
        .or_else(|| p.filename.clone())
        .unwrap_or_else(|| "download".to_string());
    tokio::fs::create_dir_all(&job.destination_dir).await.context("create destination dir")?;
    let mut final_path = job.destination_dir.join(&filename);
    if final_path.exists() && !job.overwrite && job.filename.as_deref() != Some(filename.as_str()) {
        // filename discovered only now and collides → do not clobber silently
        final_path = util::unique_path(&final_path);
        log(format!("file exists, using {}", final_path.display())).await;
    }
    let part_path = util::part_path(&final_path);
    let meta_path = util::meta_path(&final_path);
    let final_name = final_path.file_name().unwrap().to_string_lossy().to_string();

    let _ = events
        .send(WorkerEvent::Meta { filename: Some(final_name.clone()), total: p.total, resumable: p.resumable })
        .await;
    log(format!(
        "size: {}, ranges: {}",
        p.total.map(util::format_bytes).unwrap_or_else(|| "unknown".into()),
        if p.resumable { "yes" } else { "no" }
    ))
    .await;

    let per_job_limiter = RateLimiter::new(job.speed_limit.unwrap_or(0));
    let limiters = [global_limiter.clone(), per_job_limiter];

    let outcome = if p.resumable && p.total.is_some() {
        drop(p.response.take());
        segmented(job, cfg, &client, &p, &part_path, &meta_path, control, &limiters, events).await?
    } else {
        let resp = p.response.take().expect("probe response");
        single_stream(resp, p.total, &part_path, control, &limiters, events).await?
    };

    match outcome {
        StreamResult::Done(size) => {
            finalize(job, &part_path, &meta_path, &final_path, size, job.checksum.as_ref(), control, events).await
        }
        StreamResult::Paused(n) => Ok(Outcome::Paused { downloaded: n }),
        StreamResult::Cancelled => {
            let _ = tokio::fs::remove_file(&part_path).await;
            let _ = tokio::fs::remove_file(&meta_path).await;
            Ok(Outcome::Cancelled)
        }
    }
}

enum StreamResult {
    Done(u64),
    Paused(u64),
    Cancelled,
}

async fn acquire_all(limiters: &[Arc<RateLimiter>], n: u64) {
    for l in limiters {
        l.acquire(n).await;
    }
}

/// Spawn the progress reporter task; returns a handle to stop it.
fn spawn_reporter(
    tracker: Arc<Mutex<ProgressTracker>>,
    events: mpsc::Sender<WorkerEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_millis(300));
        loop {
            iv.tick().await;
            let p = tracker.lock().unwrap().tick();
            if events.send(WorkerEvent::Progress(p)).await.is_err() {
                break;
            }
        }
    })
}

async fn single_stream(
    mut resp: reqwest::Response,
    total: Option<u64>,
    part_path: &Path,
    control: &mut Control,
    limiters: &[Arc<RateLimiter>],
    events: &mpsc::Sender<WorkerEvent>,
) -> Result<StreamResult> {
    let mut file = tokio::fs::File::create(part_path).await.context("create part file")?;
    let tracker = Arc::new(Mutex::new(ProgressTracker::new(0, total)));
    let reporter = spawn_reporter(tracker.clone(), events.clone());
    let mut written: u64 = 0;
    let result = loop {
        tokio::select! {
            sig = control.stopped() => {
                break match sig { Signal::Cancel => StreamResult::Cancelled, _ => StreamResult::Paused(written) };
            }
            chunk = resp.chunk() => {
                match chunk? {
                    Some(bytes) => {
                        acquire_all(limiters, bytes.len() as u64).await;
                        file.write_all(&bytes).await?;
                        written += bytes.len() as u64;
                        tracker.lock().unwrap().add(bytes.len() as u64);
                    }
                    None => break StreamResult::Done(written),
                }
            }
        }
    };
    reporter.abort();
    file.flush().await?;
    if let StreamResult::Done(_) = result {
        file.sync_all().await?;
    }
    // Drop the std::sync::MutexGuard before awaiting the channel send.
    let final_progress = {
        let mut tracker = tracker.lock().unwrap();
        tracker.tick()
    };
    let _ = events.send(WorkerEvent::Progress(final_progress)).await;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
async fn segmented(
    job: &Job,
    cfg: &HttpConfig,
    client: &Client,
    p: &Probe,
    part_path: &Path,
    meta_path: &Path,
    control: &mut Control,
    limiters: &[Arc<RateLimiter>],
    events: &mpsc::Sender<WorkerEvent>,
) -> Result<StreamResult> {
    let total = p.total.unwrap();
    let n_segments = {
        let requested = if job.segments == 0 { cfg.max_segments } else { job.segments } as u64;
        if total < cfg.segment_min_size {
            1
        } else {
            requested.clamp(1, 16).min(total / (1024 * 1024)).max(1)
        }
    };

    // Try to resume from an existing, valid partial file.
    let meta = match PartMeta::load(meta_path) {
        Some(m)
            if m.total == total
                && m.source == job.source
                && m.etag == p.etag
                && m.last_modified == p.last_modified
                && std::fs::metadata(part_path).map(|md| md.len() == total).unwrap_or(false) =>
        {
            let _ = events
                .send(WorkerEvent::Log(format!("resuming, {} already on disk", util::format_bytes(m.downloaded()))))
                .await;
            m
        }
        Some(_) => {
            let _ = events.send(WorkerEvent::Log("partial file invalid, restarting".into())).await;
            let _ = tokio::fs::remove_file(part_path).await;
            new_meta(job, p, total, n_segments)
        }
        None => new_meta(job, p, total, n_segments),
    };

    // Pre-allocate the part file (sparse) so segments can write at offsets.
    if !part_path.exists() || std::fs::metadata(part_path)?.len() != total {
        let f = std::fs::File::create(part_path).context("create part file")?;
        f.set_len(total)?;
    }
    meta.save(meta_path)?;
    let _ = events
        .send(WorkerEvent::Log(format!("{} segment(s) of ~{}", meta.segments.len(), util::format_bytes(total / meta.segments.len() as u64))))
        .await;

    let tracker = Arc::new(Mutex::new(ProgressTracker::new(meta.downloaded(), Some(total))));
    let reporter = spawn_reporter(tracker.clone(), events.clone());
    let shared_meta = Arc::new(Mutex::new(meta));

    // Batched sidecar persistence every 2 seconds.
    let persist = {
        let m = shared_meta.clone();
        let mp = meta_path.to_path_buf();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_secs(2));
            loop {
                iv.tick().await;
                let snapshot = m.lock().unwrap().clone();
                let _ = snapshot.save(&mp);
            }
        })
    };

    let mut tasks = Vec::new();
    let seg_count = shared_meta.lock().unwrap().segments.len();
    for idx in 0..seg_count {
        let client = client.clone();
        let url = p.final_url.clone();
        let auth = job.auth.clone();
        let meta = shared_meta.clone();
        let tracker = tracker.clone();
        let limiters: Vec<Arc<RateLimiter>> = limiters.to_vec();
        let control = control.clone();
        let part = part_path.to_path_buf();
        let events = events.clone();
        tasks.push(tokio::spawn(async move {
            segment_worker(idx, client, url, auth, meta, tracker, limiters, control, part, events).await
        }));
    }

    let mut result = StreamResult::Done(total);
    let mut first_error: Option<anyhow::Error> = None;
    for t in tasks {
        match t.await {
            Ok(Ok(SegOutcome::Done)) => {}
            Ok(Ok(SegOutcome::Stopped(sig))) => {
                result = match sig {
                    Signal::Cancel => StreamResult::Cancelled,
                    _ => StreamResult::Paused(0),
                };
            }
            Ok(Err(e)) => {
                first_error.get_or_insert(e);
            }
            Err(e) => {
                first_error.get_or_insert(anyhow!("segment task panicked: {e}"));
            }
        }
    }
    reporter.abort();
    persist.abort();
    let snapshot = shared_meta.lock().unwrap().clone();
    snapshot.save(meta_path)?;
    // Drop the std::sync::MutexGuard before awaiting the channel send.
    let final_progress = {
        let mut tracker = tracker.lock().unwrap();
        tracker.tick()
    };
    let _ = events.send(WorkerEvent::Progress(final_progress)).await;

    if let Some(e) = first_error {
        return Err(e);
    }
    Ok(match result {
        StreamResult::Paused(_) => StreamResult::Paused(snapshot.downloaded()),
        StreamResult::Done(_) => {
            if snapshot.downloaded() != total {
                return Err(anyhow!("size mismatch after download ({} of {})", snapshot.downloaded(), total));
            }
            StreamResult::Done(total)
        }
        other => other,
    })
}

fn new_meta(job: &Job, p: &Probe, total: u64, n: u64) -> PartMeta {
    let chunk = total / n;
    let mut segments = Vec::with_capacity(n as usize);
    for i in 0..n {
        let start = i * chunk;
        let end = if i == n - 1 { total - 1 } else { (i + 1) * chunk - 1 };
        segments.push(SegmentMeta { start, end, done: 0 });
    }
    PartMeta { source: job.source.clone(), total, etag: p.etag.clone(), last_modified: p.last_modified.clone(), segments }
}

enum SegOutcome {
    Done,
    Stopped(Signal),
}

#[allow(clippy::too_many_arguments)]
async fn segment_worker(
    idx: usize,
    client: Client,
    url: String,
    auth: Option<Auth>,
    meta: Arc<Mutex<PartMeta>>,
    tracker: Arc<Mutex<ProgressTracker>>,
    limiters: Vec<Arc<RateLimiter>>,
    mut control: Control,
    part: PathBuf,
    events: mpsc::Sender<WorkerEvent>,
) -> Result<SegOutcome> {
    let mut file = tokio::fs::OpenOptions::new().write(true).open(&part).await?;
    let mut attempts = 0u32;
    loop {
        let seg = meta.lock().unwrap().segments[idx].clone();
        if seg.remaining() == 0 {
            return Ok(SegOutcome::Done);
        }
        if control.should_stop() {
            return Ok(SegOutcome::Stopped(control.signal()));
        }
        let from = seg.start + seg.done;
        let req = apply_auth(client.get(&url), auth.as_ref()).header(RANGE, format!("bytes={from}-{}", seg.end));
        let resp = match req.send().await {
            Ok(r) if r.status() == StatusCode::PARTIAL_CONTENT => r,
            Ok(r) if r.status() == StatusCode::RANGE_NOT_SATISFIABLE => return Ok(SegOutcome::Done),
            Ok(r) if r.status().is_client_error() => return Err(anyhow!("server responded {}", r.status())),
            Ok(r) => {
                attempts += 1;
                if attempts > 5 {
                    return Err(anyhow!("segment {idx}: unexpected status {}", r.status()));
                }
                tokio::time::sleep(Duration::from_secs(attempts as u64)).await;
                continue;
            }
            Err(e) => {
                attempts += 1;
                if attempts > 5 {
                    return Err(anyhow!("segment {idx}: {e}"));
                }
                let _ = events.send(WorkerEvent::Log(format!("segment {idx}: {e}, retrying"))).await;
                tokio::time::sleep(Duration::from_secs(attempts as u64 * 2)).await;
                continue;
            }
        };
        file.seek(SeekFrom::Start(from)).await?;
        let mut stream = resp.bytes_stream();
        let mut pos = from;
        let stopped = loop {
            tokio::select! {
                sig = control.stopped() => break Some(sig),
                item = stream.next() => match item {
                    Some(Ok(bytes)) => {
                        let allowed = (seg.end + 1).saturating_sub(pos) as usize;
                        let slice = &bytes[..bytes.len().min(allowed)];
                        if slice.is_empty() { break None; }
                        acquire_all(&limiters, slice.len() as u64).await;
                        file.write_all(slice).await?;
                        pos += slice.len() as u64;
                        tracker.lock().unwrap().add(slice.len() as u64);
                        meta.lock().unwrap().segments[idx].done = pos - seg.start;
                    }
                    Some(Err(e)) => {
                        let _ = events.send(WorkerEvent::Log(format!("segment {idx}: stream error {e}, resuming"))).await;
                        attempts += 1;
                        if attempts > 8 { return Err(anyhow!("segment {idx}: {e}")); }
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        break None;
                    }
                    None => break None,
                }
            }
        };
        file.flush().await?;
        if let Some(sig) = stopped {
            return Ok(SegOutcome::Stopped(sig));
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn finalize(
    job: &Job,
    part_path: &Path,
    meta_path: &Path,
    final_path: &Path,
    size: u64,
    checksum: Option<&Checksum>,
    control: &mut Control,
    events: &mpsc::Sender<WorkerEvent>,
) -> Result<Outcome> {
    if let Some(c) = checksum {
        let _ = events.send(WorkerEvent::Verifying).await;
        let _ = events.send(WorkerEvent::Log(format!("verifying {}", c.algo.label()))).await;
        let path = part_path.to_path_buf();
        let algo = c.algo;
        let digest = tokio::select! {
            r = tokio::task::spawn_blocking(move || checksum::compute(&path, algo)) => r??,
            _ = control.stopped() => return Ok(Outcome::Cancelled),
        };
        if !digest.eq_ignore_ascii_case(c.expected.trim()) {
            let _ = tokio::fs::remove_file(part_path).await;
            let _ = tokio::fs::remove_file(meta_path).await;
            return Ok(Outcome::Failed {
                error: format!("checksum mismatch: expected {} got {digest}", c.expected),
                downloaded: 0,
                retryable: true,
            });
        }
        let _ = events.send(WorkerEvent::Log("checksum OK".into())).await;
    }
    let target = if final_path.exists() && !job.overwrite { util::unique_path(final_path) } else { final_path.to_path_buf() };
    tokio::fs::rename(part_path, &target).await.context("atomic rename")?;
    let _ = tokio::fs::remove_file(meta_path).await;
    let _ = events.send(WorkerEvent::Log(format!("saved to {}", target.display()))).await;
    Ok(Outcome::Completed { path: target, size })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_split_covers_total() {
        let job = Job::new(crate::model::JobKind::Http, "https://x/y", PathBuf::from("/tmp"));
        let p = Probe { final_url: "https://x/y".into(), total: Some(1001), resumable: true, filename: None, etag: None, last_modified: None, response: None };
        let m = new_meta(&job, &p, 1001, 4);
        assert_eq!(m.segments.len(), 4);
        assert_eq!(m.segments[0].start, 0);
        assert_eq!(m.segments[3].end, 1000);
        let covered: u64 = m.segments.iter().map(|s| s.end - s.start + 1).sum();
        assert_eq!(covered, 1001);
        assert_eq!(m.segments[1].remaining(), 250);
    }

    #[test]
    fn meta_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let mp = dir.path().join("f.ftmeta");
        let m = PartMeta { source: "s".into(), total: 10, etag: None, last_modified: None, segments: vec![SegmentMeta { start: 0, end: 9, done: 3 }] };
        m.save(&mp).unwrap();
        let back = PartMeta::load(&mp).unwrap();
        assert_eq!(back.downloaded(), 3);
    }
}
