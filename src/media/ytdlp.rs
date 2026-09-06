//! yt-dlp adapter: metadata probing and download with structured progress.
//!
//! FlowTransfer never re-implements extraction; it drives the `yt-dlp` binary
//! with a stable, documented command line and parses a custom
//! `--progress-template` so the UI receives real byte counts.

use crate::engine::{Control, Outcome, Signal, WorkerEvent};
use crate::model::{Job, MediaOptions, Progress};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

pub const PROGRESS_TEMPLATE: &str = "download:FT|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s|%(info.playlist_index)s|%(info.playlist_count)s";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MediaFormat {
    pub format_id: String,
    pub ext: String,
    pub resolution: Option<String>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
    pub filesize: Option<u64>,
    pub filesize_approx: Option<u64>,
    pub tbr: Option<f64>,
    pub format_note: Option<String>,
}

impl MediaFormat {
    pub fn is_audio_only(&self) -> bool {
        matches!(self.vcodec.as_deref(), Some("none")) && !matches!(self.acodec.as_deref(), Some("none"))
    }
    pub fn is_video_only(&self) -> bool {
        matches!(self.acodec.as_deref(), Some("none")) && !matches!(self.vcodec.as_deref(), Some("none"))
    }
    pub fn label(&self) -> String {
        let mut parts = vec![self.format_id.clone(), self.ext.clone()];
        if let Some(r) = &self.resolution {
            parts.push(r.clone());
        }
        if let Some(f) = self.fps {
            parts.push(format!("{f:.0}fps"));
        }
        if let Some(n) = &self.format_note {
            parts.push(n.clone());
        }
        if self.is_audio_only() {
            parts.push("audio".into());
        } else if self.is_video_only() {
            parts.push("video only".into());
        }
        if let Some(s) = self.filesize.or(self.filesize_approx) {
            parts.push(format!("~{}", crate::util::format_bytes(s)));
        }
        parts.join(" · ")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MediaInfo {
    pub id: String,
    pub title: String,
    pub uploader: Option<String>,
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
    pub webpage_url: Option<String>,
    pub is_playlist: bool,
    pub entry_count: usize,
    pub entries: Vec<PlaylistEntry>,
    pub formats: Vec<MediaFormat>,
    pub subtitles: Vec<String>,
    pub auto_captions: Vec<String>,
    pub extractor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PlaylistEntry {
    pub id: String,
    pub title: String,
    pub url: Option<String>,
    pub duration: Option<f64>,
}

#[derive(Deserialize)]
struct RawInfo {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    uploader: Option<String>,
    channel: Option<String>,
    duration: Option<f64>,
    thumbnail: Option<String>,
    #[serde(default)]
    thumbnails: Vec<RawThumb>,
    webpage_url: Option<String>,
    #[serde(rename = "_type")]
    kind: Option<String>,
    #[serde(default)]
    entries: Vec<RawEntry>,
    playlist_count: Option<usize>,
    #[serde(default)]
    formats: Vec<MediaFormat>,
    #[serde(default)]
    subtitles: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    automatic_captions: serde_json::Map<String, serde_json::Value>,
    extractor_key: Option<String>,
}

#[derive(Deserialize)]
struct RawThumb {
    url: String,
}

#[derive(Deserialize)]
struct RawEntry {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    url: Option<String>,
    duration: Option<f64>,
}

pub fn parse_info_json(json: &str) -> Result<MediaInfo> {
    let raw: RawInfo = serde_json::from_str(json).context("parse yt-dlp JSON")?;
    let is_playlist = raw.kind.as_deref() == Some("playlist") || raw.kind.as_deref() == Some("multi_video");
    let thumbnail = raw.thumbnail.or_else(|| raw.thumbnails.last().map(|t| t.url.clone()));
    let mut formats = raw.formats;
    formats.retain(|f| !f.format_id.starts_with("sb")); // storyboards
    formats.reverse(); // best first
    let entries: Vec<PlaylistEntry> = raw
        .entries
        .into_iter()
        .map(|e| PlaylistEntry { id: e.id, title: e.title, url: e.url, duration: e.duration })
        .collect();
    Ok(MediaInfo {
        id: raw.id,
        title: raw.title,
        uploader: raw.uploader.or(raw.channel),
        duration: raw.duration,
        thumbnail,
        webpage_url: raw.webpage_url,
        is_playlist,
        entry_count: raw.playlist_count.unwrap_or(entries.len()),
        entries,
        formats,
        subtitles: raw.subtitles.keys().cloned().collect(),
        auto_captions: raw.automatic_captions.keys().cloned().collect(),
        extractor: raw.extractor_key,
    })
}

/// Query metadata (`yt-dlp -J`). Playlists and channels are flattened so the
/// probe stays fast even for thousands of entries.
pub async fn probe(ytdlp: &str, url: &str, proxy: Option<&str>) -> Result<MediaInfo> {
    let mut cmd = Command::new(ytdlp);
    cmd.args(["-J", "--no-warnings", "--flat-playlist", "--no-check-certificate"]);
    if let Some(p) = proxy.filter(|p| !p.is_empty()) {
        cmd.args(["--proxy", p]);
    }
    cmd.arg("--").arg(url);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(90), cmd.output())
        .await
        .map_err(|_| anyhow!("yt-dlp timed out"))?
        .context("failed to launch yt-dlp — is it installed?")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let last = err.lines().rev().find(|l| l.contains("ERROR")).unwrap_or("yt-dlp failed");
        return Err(anyhow!("{last}"));
    }
    parse_info_json(&String::from_utf8_lossy(&out.stdout))
}

/// Build the argument list for a media download. Exposed for logs & tests.
pub fn build_args(job: &Job, opts: &MediaOptions, ffmpeg_path: &str, global_proxy: Option<&str>) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "--newline".into(),
        "--no-colors".into(),
        "--no-warnings".into(),
        "--continue".into(),
        "--progress-template".into(),
        PROGRESS_TEMPLATE.into(),
        "--print".into(),
        "after_move:FTPATH|%(filepath)s".into(),
        "-P".into(),
        job.destination_dir.to_string_lossy().to_string(),
        "-o".into(),
        opts.output_template.clone(),
        "--ffmpeg-location".into(),
        ffmpeg_path.to_string(),
        "--retries".into(),
        job.max_retries.to_string(),
    ];
    if opts.audio_only {
        a.push("-x".into());
        if let Some(f) = &opts.audio_format {
            a.extend(["--audio-format".into(), f.clone()]);
        }
        a.extend(["-f".into(), "bestaudio/best".into()]);
    } else {
        a.extend(["-f".into(), opts.format.clone()]);
        if let Some(r) = &opts.remux_to {
            if !r.is_empty() {
                a.extend(["--remux-video".into(), r.clone()]);
            }
        }
    }
    if !opts.subtitles.is_empty() {
        a.extend(["--write-subs".into(), "--write-auto-subs".into(), "--sub-langs".into(), opts.subtitles.join(",")]);
        if opts.embed_subtitles {
            a.push("--embed-subs".into());
        }
    }
    if opts.embed_thumbnail {
        a.push("--embed-thumbnail".into());
    }
    a.push(if opts.playlist { "--yes-playlist".into() } else { "--no-playlist".into() });
    if let Some(p) = job.proxy.as_deref().filter(|p| !p.is_empty()).or(global_proxy) {
        a.extend(["--proxy".into(), p.to_string()]);
    }
    if let Some(l) = job.speed_limit.filter(|l| *l > 0) {
        a.extend(["--limit-rate".into(), l.to_string()]);
    }
    if let Some(auth) = &job.auth {
        if !auth.username.is_empty() {
            a.extend(["-u".into(), auth.username.clone(), "-p".into(), auth.password.clone()]);
        }
        for (k, v) in &auth.headers {
            a.extend(["--add-header".into(), format!("{k}:{v}")]);
        }
        if let Some(r) = &auth.referrer {
            a.extend(["--referer".into(), r.clone()]);
        }
    }
    a.extend(opts.extra_args.iter().cloned());
    a.push("--".into());
    a.push(job.source.clone());
    a
}

/// Parse a `FT|…` progress line.
pub fn parse_progress_line(line: &str) -> Option<Progress> {
    let rest = line.strip_prefix("FT|")?;
    let f: Vec<&str> = rest.split('|').collect();
    if f.len() < 6 {
        return None;
    }
    let num = |s: &str| -> Option<f64> { s.trim().parse::<f64>().ok() };
    let downloaded = num(f[0])? as u64;
    let total = num(f[1]).or_else(|| num(f[2])).map(|t| t as u64);
    let speed = num(f[3]).unwrap_or(0.0);
    let eta = num(f[4]).map(|e| e as u64);
    Some(Progress { downloaded, total, speed, avg_speed: speed, eta_secs: eta })
}

/// Run a media download job. `pause` kills yt-dlp; `--continue` resumes later.
pub async fn run(
    job: Job,
    ytdlp: String,
    ffmpeg: String,
    global_proxy: Option<String>,
    mut control: Control,
    events: mpsc::Sender<WorkerEvent>,
) -> Outcome {
    let opts = job.media.clone().unwrap_or_default();
    let args = build_args(&job, &opts, &ffmpeg, global_proxy.as_deref());
    let _ = events.send(WorkerEvent::Log(format!("$ {ytdlp} {}", shell_join(&args)))).await;
    let _ = events.send(WorkerEvent::Meta { filename: None, total: None, resumable: true }).await;

    let mut child = match Command::new(&ytdlp)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return Outcome::Failed { error: format!("cannot launch yt-dlp: {e}"), downloaded: 0, retryable: false }
        }
    };
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let ev2 = events.clone();
    let stderr_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut last_err = String::new();
        while let Ok(Some(l)) = lines.next_line().await {
            if l.contains("ERROR") {
                last_err = l.clone();
            }
            let _ = ev2.send(WorkerEvent::Log(l)).await;
        }
        last_err
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut final_path: Option<PathBuf> = None;
    let mut last = Progress::default();
    let mut best_total: Option<u64> = None;
    let mut stopped: Option<Signal> = None;
    loop {
        tokio::select! {
            sig = control.stopped() => {
                let _ = child.start_kill();
                stopped = Some(sig);
                break;
            }
            line = lines.next_line() => match line {
                Ok(Some(l)) => {
                    if let Some(mut p) = parse_progress_line(&l) {
                        // Keep the last known total so multi-file (video+audio) merges look sane.
                        best_total = p.total.or(best_total);
                        p.total = p.total.or(best_total);
                        last = p;
                        let _ = events.send(WorkerEvent::Progress(last)).await;
                    } else if let Some(path) = l.strip_prefix("FTPATH|") {
                        final_path = Some(PathBuf::from(path.trim()));
                        let _ = events.send(WorkerEvent::Meta {
                            filename: final_path.as_ref().and_then(|p| p.file_name()).map(|s| s.to_string_lossy().to_string()),
                            total: last.total,
                            resumable: true,
                        }).await;
                    } else {
                        if l.contains("[Merger]") || l.contains("[ExtractAudio]") || l.contains("[EmbedSubtitle]") || l.contains("[VideoRemuxer]") {
                            let _ = events.send(WorkerEvent::Verifying).await;
                        }
                        let _ = events.send(WorkerEvent::Log(l)).await;
                    }
                }
                Ok(None) => break,
                Err(e) => { let _ = events.send(WorkerEvent::Log(format!("stdout error: {e}"))).await; break; }
            }
        }
    }
    let status = child.wait().await;
    let last_err = stderr_task.await.unwrap_or_default();

    if let Some(sig) = stopped {
        return match sig {
            Signal::Cancel => Outcome::Cancelled,
            _ => Outcome::Paused { downloaded: last.downloaded },
        };
    }
    match status {
        Ok(s) if s.success() => {
            let path = final_path.unwrap_or_else(|| job.destination_dir.clone());
            Outcome::Completed { path, size: last.total.unwrap_or(last.downloaded) }
        }
        Ok(s) => Outcome::Failed {
            error: if last_err.is_empty() { format!("yt-dlp exited with {s}") } else { last_err },
            downloaded: last.downloaded,
            retryable: true,
        },
        Err(e) => Outcome::Failed { error: e.to_string(), downloaded: last.downloaded, retryable: true },
    }
}

pub fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| if a.contains(' ') || a.contains('%') || a.contains('|') { format!("'{}'", a.replace('\'', "'\\''")) } else { a.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Check whether yt-dlp is available and return its version.
pub async fn version(ytdlp: &str) -> Option<String> {
    let out = Command::new(ytdlp).arg("--version").output().await.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::JobKind;

    #[test]
    fn parses_progress() {
        let p = parse_progress_line("FT|1024|4096|NA|512.5|6|1|10").unwrap();
        assert_eq!(p.downloaded, 1024);
        assert_eq!(p.total, Some(4096));
        assert_eq!(p.eta_secs, Some(6));
        let p = parse_progress_line("FT|10|NA|200|NA|NA|NA|NA").unwrap();
        assert_eq!(p.total, Some(200));
        assert!(parse_progress_line("[download] 10%").is_none());
    }

    #[test]
    fn parses_info_json() {
        let json = r#"{"id":"abc","title":"T","duration":12.5,"thumbnail":"http://t/1.jpg",
            "formats":[{"format_id":"140","ext":"m4a","vcodec":"none","acodec":"mp4a","filesize":1000},
                       {"format_id":"137","ext":"mp4","vcodec":"avc1","acodec":"none","height":1080,"resolution":"1920x1080"}],
            "subtitles":{"en":[]},"automatic_captions":{"de":[]}}"#;
        let info = parse_info_json(json).unwrap();
        assert_eq!(info.title, "T");
        assert!(!info.is_playlist);
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].format_id, "137");
        assert!(info.formats[1].is_audio_only());
        assert_eq!(info.subtitles, vec!["en"]);
        let pl = parse_info_json(r#"{"_type":"playlist","id":"p","title":"P","entries":[{"id":"1","title":"a"},{"id":"2","title":"b"}]}"#).unwrap();
        assert!(pl.is_playlist);
        assert_eq!(pl.entry_count, 2);
    }

    #[test]
    fn builds_args() {
        let mut job = Job::new(JobKind::Media, "https://youtu.be/x", PathBuf::from("/v"));
        job.speed_limit = Some(1_000_000);
        let opts = MediaOptions { audio_only: true, audio_format: Some("mp3".into()), subtitles: vec!["en".into()], embed_subtitles: true, ..Default::default() };
        let a = build_args(&job, &opts, "ffmpeg", Some("socks5://127.0.0.1:1080"));
        assert!(a.contains(&"-x".to_string()));
        assert!(a.windows(2).any(|w| w == ["--audio-format", "mp3"]));
        assert!(a.windows(2).any(|w| w == ["--proxy", "socks5://127.0.0.1:1080"]));
        assert!(a.windows(2).any(|w| w == ["--limit-rate", "1000000"]));
        assert_eq!(a.last().unwrap(), "https://youtu.be/x");
    }
}
