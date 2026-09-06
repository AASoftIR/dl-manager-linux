//! End-to-end tests for the HTTP engine against a minimal in-process server
//! (std only) that supports `Range` requests and Content-Disposition.

use flowtransfer::engine::http::{run, HttpConfig};
use flowtransfer::engine::{control_pair, Outcome, RateLimiter, WorkerEvent};
use flowtransfer::model::{Checksum, ChecksumAlgo, Job, JobKind};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

fn payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + 7) % 251) as u8).collect()
}

/// Spawn a blocking HTTP server; returns its base URL.
fn serve(body: Arc<Vec<u8>>, ranges: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let body = body.clone();
            std::thread::spawn(move || {
                let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = [0u8; 4096];
                let mut req = Vec::new();
                loop {
                    let n = match s.read(&mut buf) { Ok(0) | Err(_) => return, Ok(n) => n };
                    req.extend_from_slice(&buf[..n]);
                    if req.windows(4).any(|w| w == b"\r\n\r\n") { break; }
                }
                let text = String::from_utf8_lossy(&req).to_string();
                let range = text.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(|r| r.trim().to_string()));
                let total = body.len();
                let (status, start, end) = match (ranges, range) {
                    (true, Some(r)) => {
                        let (a, b) = r.split_once('-').unwrap();
                        let start: usize = a.parse().unwrap_or(0);
                        let end: usize = if b.is_empty() { total - 1 } else { b.parse().unwrap_or(total - 1) };
                        if start >= total { (416, 0, 0) } else { (206, start, end.min(total - 1)) }
                    }
                    _ => (200, 0, total - 1),
                };
                let slice = if status == 416 { &body[0..0] } else { &body[start..=end] };
                let mut head = format!("HTTP/1.1 {} {}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\nContent-Disposition: attachment; filename=\"payload.bin\"\r\nETag: \"abc\"\r\n",
                    status, match status { 206 => "Partial Content", 416 => "Range Not Satisfiable", _ => "OK" }, slice.len());
                if ranges { head.push_str("Accept-Ranges: bytes\r\n"); }
                if status == 206 { head.push_str(&format!("Content-Range: bytes {start}-{end}/{total}\r\n")); }
                head.push_str("\r\n");
                let _ = s.write_all(head.as_bytes());
                // stream in small chunks to exercise the read loop
                for chunk in slice.chunks(64 * 1024) {
                    if s.write_all(chunk).is_err() { return; }
                }
                let _ = s.flush();
            });
        }
    });
    format!("http://{addr}")
}

fn cfg() -> HttpConfig {
    HttpConfig {
        user_agent: "ft-test".into(),
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(10),
        proxy: None,
        segment_min_size: 1024 * 1024, // 1 MiB → segmented
        max_segments: 4,
    }
}

async fn drain(mut rx: tokio::sync::mpsc::Receiver<WorkerEvent>) -> (Option<String>, Option<bool>, Vec<String>) {
    let (mut name, mut resumable, mut logs) = (None, None, vec![]);
    while let Some(ev) = rx.recv().await {
        match ev {
            WorkerEvent::Meta { filename, resumable: r, .. } => { name = filename; resumable = Some(r); }
            WorkerEvent::Log(l) => logs.push(l),
            _ => {}
        }
    }
    (name, resumable, logs)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn segmented_download_with_checksum() {
    let data = Arc::new(payload(4 * 1024 * 1024 + 123));
    let base = serve(data.clone(), true);
    let dir = tempfile::tempdir().unwrap();
    let mut job = Job::new(JobKind::Http, format!("{base}/files/big.bin"), dir.path().to_path_buf());
    job.segments = 4;
    let expected = {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(&data[..]))
    };
    job.checksum = Some(Checksum { algo: ChecksumAlgo::Sha256, expected: expected.clone() });
    let (_ctl, control) = control_pair();
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    let drain_task = tokio::spawn(drain(rx));
    let out = run(job, cfg(), control, RateLimiter::new(0), tx).await;
    let (name, resumable, logs) = drain_task.await.unwrap();
    match out {
        Outcome::Completed { path, size } => {
            assert_eq!(size as usize, data.len());
            assert_eq!(path.file_name().unwrap(), "payload.bin"); // from Content-Disposition
            assert_eq!(std::fs::read(&path).unwrap(), *data);
            assert!(!path.with_extension("bin.ftpart").exists());
        }
        other => panic!("unexpected outcome {other:?}\nlogs: {logs:#?}"),
    }
    assert_eq!(name.as_deref(), Some("payload.bin"));
    assert_eq!(resumable, Some(true));
    assert!(logs.iter().any(|l| l.contains("4 segment(s)")), "{logs:?}");
    assert!(logs.iter().any(|l| l.contains("checksum OK")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_resumable_single_stream() {
    let data = Arc::new(payload(300 * 1024));
    let base = serve(data.clone(), false);
    let dir = tempfile::tempdir().unwrap();
    let mut job = Job::new(JobKind::Http, format!("{base}/x"), dir.path().to_path_buf());
    job.filename = Some("small.bin".into());
    let (_ctl, control) = control_pair();
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    let drain_task = tokio::spawn(drain(rx));
    let out = run(job, cfg(), control, RateLimiter::new(0), tx).await;
    let (_, resumable, _) = drain_task.await.unwrap();
    assert_eq!(resumable, Some(false));
    match out {
        Outcome::Completed { path, .. } => assert_eq!(std::fs::read(path).unwrap(), *data),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_and_resume_segmented() {
    let data = Arc::new(payload(4 * 1024 * 1024));
    let base = serve(data.clone(), true);
    let dir = tempfile::tempdir().unwrap();
    let mut job = Job::new(JobKind::Http, format!("{base}/resume.bin"), dir.path().to_path_buf());
    job.filename = Some("resume.bin".into());
    // Throttle so we can pause mid-flight.
    let limiter = RateLimiter::new(1024 * 1024);
    let (ctl, control) = control_pair();
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    let drain_task = tokio::spawn(drain(rx));
    let j = job.clone();
    let l = limiter.clone();
    let handle = tokio::spawn(async move { run(j, cfg(), control, l, tx).await });
    tokio::time::sleep(Duration::from_millis(600)).await;
    ctl.pause();
    let out = handle.await.unwrap();
    drain_task.await.unwrap();
    let paused = match out {
        Outcome::Paused { downloaded } => downloaded,
        other => panic!("expected pause, got {other:?}"),
    };
    assert!(paused > 0 && (paused as usize) < data.len(), "paused at {paused}");
    assert!(dir.path().join("resume.bin.ftmeta").exists());

    // Resume: should pick up the meta sidecar and finish.
    let (_ctl, control) = control_pair();
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    let drain_task = tokio::spawn(drain(rx));
    let out = run(job, cfg(), control, RateLimiter::new(0), tx).await;
    let (_, _, logs) = drain_task.await.unwrap();
    assert!(logs.iter().any(|l| l.starts_with("resuming")), "{logs:?}");
    match out {
        Outcome::Completed { path, .. } => {
            assert_eq!(std::fs::read(&path).unwrap(), *data);
            assert!(!dir.path().join("resume.bin.ftmeta").exists());
        }
        other => panic!("unexpected {other:?}\n{logs:#?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checksum_mismatch_fails() {
    let data = Arc::new(payload(200 * 1024));
    let base = serve(data.clone(), true);
    let dir = tempfile::tempdir().unwrap();
    let mut job = Job::new(JobKind::Http, format!("{base}/c.bin"), dir.path().to_path_buf());
    job.filename = Some("c.bin".into());
    job.checksum = Some(Checksum { algo: ChecksumAlgo::Md5, expected: "0".repeat(32) });
    let (_ctl, control) = control_pair();
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    let drain_task = tokio::spawn(drain(rx));
    let out = run(job, cfg(), control, RateLimiter::new(0), tx).await;
    drain_task.await.unwrap();
    match out {
        Outcome::Failed { error, .. } => assert!(error.contains("checksum mismatch")),
        other => panic!("unexpected {other:?}"),
    }
    assert!(!dir.path().join("c.bin").exists());
}
