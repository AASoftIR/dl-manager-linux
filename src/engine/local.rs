//! Local file transfer worker (copy or move) with progress, throttling,
//! temporary file + atomic rename and optional checksum verification.

use super::{Control, Outcome, ProgressTracker, RateLimiter, Signal, WorkerEvent};
use crate::checksum;
use crate::model::Job;
use crate::util;
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

const BUF: usize = 1024 * 1024;

pub async fn run(job: Job, mut control: Control, limiter: Arc<RateLimiter>, events: mpsc::Sender<WorkerEvent>) -> Outcome {
    match run_inner(&job, &mut control, limiter, &events).await {
        Ok(o) => o,
        Err(e) => Outcome::Failed { error: format!("{e:#}"), downloaded: 0, retryable: false },
    }
}

async fn run_inner(job: &Job, control: &mut Control, limiter: Arc<RateLimiter>, events: &mpsc::Sender<WorkerEvent>) -> Result<Outcome> {
    let src = PathBuf::from(
        job.source.strip_prefix("file://").or_else(|| job.source.strip_prefix("move://")).unwrap_or(&job.source),
    );
    let md = tokio::fs::metadata(&src).await.with_context(|| format!("source not found: {}", src.display()))?;
    if !md.is_file() {
        return Err(anyhow!("only regular files are supported"));
    }
    let total = md.len();
    let name = job
        .filename
        .clone()
        .or_else(|| src.file_name().map(|s| s.to_string_lossy().to_string()))
        .unwrap_or_else(|| "file".into());
    tokio::fs::create_dir_all(&job.destination_dir).await?;
    let mut final_path = job.destination_dir.join(&name);
    if final_path.exists() && !job.overwrite {
        final_path = util::unique_path(&final_path);
    }
    if final_path == src {
        return Err(anyhow!("source and destination are the same file"));
    }
    let part = util::part_path(&final_path);
    let _ = events
        .send(WorkerEvent::Meta {
            filename: final_path.file_name().map(|s| s.to_string_lossy().to_string()),
            total: Some(total),
            resumable: false,
        })
        .await;
    let _ = events.send(WorkerEvent::Log(format!("copy {} → {}", src.display(), final_path.display()))).await;

    let mut input = tokio::fs::File::open(&src).await?;
    let mut output = tokio::fs::File::create(&part).await?;
    let tracker = Arc::new(Mutex::new(ProgressTracker::new(0, Some(total))));
    let reporter = {
        let t = tracker.clone();
        let ev = events.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_millis(300));
            loop {
                iv.tick().await;
                let p = t.lock().unwrap().tick();
                if ev.send(WorkerEvent::Progress(p)).await.is_err() {
                    break;
                }
            }
        })
    };

    let mut buf = vec![0u8; BUF];
    let mut copied = 0u64;
    let result = loop {
        if control.should_stop() {
            break Err(control.signal());
        }
        let n = input.read(&mut buf).await?;
        if n == 0 {
            break Ok(());
        }
        limiter.acquire(n as u64).await;
        output.write_all(&buf[..n]).await?;
        copied += n as u64;
        tracker.lock().unwrap().add(n as u64);
    };
    reporter.abort();
    output.flush().await?;
    // Never keep a std::sync::MutexGuard alive across an .await.
    // tokio::spawn requires the worker future to be Send.
    let final_progress = {
        let mut tracker = tracker.lock().unwrap();
        tracker.tick()
    };
    let _ = events.send(WorkerEvent::Progress(final_progress)).await;

    match result {
        Err(Signal::Cancel) | Err(Signal::Pause) => {
            drop(output);
            let _ = tokio::fs::remove_file(&part).await;
            // local copies cannot be resumed cheaply; a pause behaves like cancel
            return Ok(Outcome::Cancelled);
        }
        _ => {}
    }
    output.sync_all().await?;
    drop(output);

    if let Some(c) = &job.checksum {
        let _ = events.send(WorkerEvent::Verifying).await;
        let p = part.clone();
        let algo = c.algo;
        let digest = tokio::task::spawn_blocking(move || checksum::compute(&p, algo)).await??;
        if !digest.eq_ignore_ascii_case(c.expected.trim()) {
            let _ = tokio::fs::remove_file(&part).await;
            return Ok(Outcome::Failed { error: format!("checksum mismatch: {digest}"), downloaded: 0, retryable: false });
        }
    } else if copied != total {
        let _ = tokio::fs::remove_file(&part).await;
        return Ok(Outcome::Failed { error: "size mismatch".into(), downloaded: 0, retryable: true });
    }

    tokio::fs::rename(&part, &final_path).await.context("atomic rename")?;
    if job.media.is_none() && job.source.starts_with("move://") {
        let _ = tokio::fs::remove_file(&src).await;
    }
    let _ = events.send(WorkerEvent::Log("done".into())).await;
    Ok(Outcome::Completed { path: final_path, size: total })
}

#[allow(dead_code)]
pub fn is_local_source(s: &str) -> bool {
    s.starts_with('/') || s.starts_with("file://") || s.starts_with("move://") || Path::new(s).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{JobKind, Progress};

    #[tokio::test]
    async fn copies_file_with_progress() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("in.bin");
        std::fs::write(&src, vec![7u8; 3 * 1024 * 1024]).unwrap();
        let dst = dir.path().join("out");
        let mut job = Job::new(JobKind::LocalTransfer, src.to_string_lossy().to_string(), dst.clone());
        job.checksum = Some(crate::model::Checksum {
            algo: crate::model::ChecksumAlgo::Sha256,
            expected: checksum::compute(&src, crate::model::ChecksumAlgo::Sha256).unwrap(),
        });
        let (_ctl, control) = super::super::control_pair();
        let (tx, mut rx) = mpsc::channel(64);
        let out = run(job, control, RateLimiter::new(0), tx).await;
        let mut last = Progress::default();
        while let Ok(ev) = rx.try_recv() {
            if let WorkerEvent::Progress(p) = ev {
                last = p;
            }
        }
        match out {
            Outcome::Completed { path, size } => {
                assert_eq!(size, 3 * 1024 * 1024);
                assert!(path.exists());
                assert_eq!(last.downloaded, size);
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
