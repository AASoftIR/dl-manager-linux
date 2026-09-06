//! Core domain types shared by the engine, persistence layer and UI.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub type JobId = uuid::Uuid;

/// What kind of work a job represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobKind {
    /// Plain HTTP/HTTPS download (segmented where supported).
    Http,
    /// Media download delegated to yt-dlp (+ ffmpeg post-processing).
    Media,
    /// Local file copy/move with progress + verification.
    LocalTransfer,
}

impl JobKind {
    pub fn label(&self) -> &'static str {
        match self {
            JobKind::Http => "HTTP",
            JobKind::Media => "Media",
            JobKind::LocalTransfer => "Local",
        }
    }
    pub fn icon_name(&self) -> &'static str {
        match self {
            JobKind::Http => "folder-download-symbolic",
            JobKind::Media => "video-x-generic-symbolic",
            JobKind::LocalTransfer => "drive-harddisk-symbolic",
        }
    }
}

/// Lifecycle state of a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub enum JobState {
    /// Waiting for a free worker slot.
    Queued,
    /// Waiting for a schedule time / allowed window.
    Scheduled,
    /// Actively transferring bytes.
    Running,
    /// Paused by the user (resumable if the protocol permits).
    Paused,
    /// Running checksum verification after transfer.
    Verifying,
    /// Successfully finished.
    Completed,
    /// Failed after exhausting retries.
    Failed,
    /// Cancelled by the user.
    Cancelled,
}

impl JobState {
    pub fn is_terminal(&self) -> bool {
        matches!(self, JobState::Completed | JobState::Failed | JobState::Cancelled)
    }
    pub fn is_active(&self) -> bool {
        matches!(self, JobState::Running | JobState::Verifying)
    }
    pub fn label(&self) -> &'static str {
        match self {
            JobState::Queued => "Queued",
            JobState::Scheduled => "Scheduled",
            JobState::Running => "Downloading",
            JobState::Paused => "Paused",
            JobState::Verifying => "Verifying",
            JobState::Completed => "Completed",
            JobState::Failed => "Failed",
            JobState::Cancelled => "Cancelled",
        }
    }
    pub fn css_class(&self) -> &'static str {
        match self {
            JobState::Running => "state-running",
            JobState::Paused => "state-paused",
            JobState::Completed => "state-completed",
            JobState::Failed => "state-failed",
            JobState::Cancelled => "state-cancelled",
            JobState::Verifying => "state-verifying",
            JobState::Queued | JobState::Scheduled => "state-queued",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Priority {
    Low = 0,
    Normal = 1,
    High = 2,
    Urgent = 3,
}

impl Default for Priority {
    fn default() -> Self {
        Priority::Normal
    }
}

impl Priority {
    pub fn label(&self) -> &'static str {
        match self {
            Priority::Low => "Low",
            Priority::Normal => "Normal",
            Priority::High => "High",
            Priority::Urgent => "Urgent",
        }
    }
    pub fn from_index(i: u32) -> Self {
        match i {
            0 => Priority::Low,
            2 => Priority::High,
            3 => Priority::Urgent,
            _ => Priority::Normal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChecksumAlgo {
    Sha256,
    Sha1,
    Md5,
}

impl ChecksumAlgo {
    pub fn label(&self) -> &'static str {
        match self {
            ChecksumAlgo::Sha256 => "SHA-256",
            ChecksumAlgo::Sha1 => "SHA-1",
            ChecksumAlgo::Md5 => "MD5",
        }
    }
    /// Guess the algorithm from the hex digest length.
    pub fn guess(hex_digest: &str) -> Option<Self> {
        match hex_digest.trim().len() {
            64 => Some(ChecksumAlgo::Sha256),
            40 => Some(ChecksumAlgo::Sha1),
            32 => Some(ChecksumAlgo::Md5),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checksum {
    pub algo: ChecksumAlgo,
    pub expected: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Auth {
    pub username: String,
    pub password: String,
    /// Extra headers e.g. Cookie / Authorization: Bearer ...
    pub headers: Vec<(String, String)>,
    pub referrer: Option<String>,
}

/// Options that only apply to `JobKind::Media`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaOptions {
    /// yt-dlp format selector, e.g. "bestvideo+bestaudio/best" or a concrete format id.
    pub format: String,
    pub audio_only: bool,
    /// Target audio codec when extracting: mp3, m4a, opus, flac …
    pub audio_format: Option<String>,
    pub subtitles: Vec<String>,
    pub embed_subtitles: bool,
    pub embed_thumbnail: bool,
    pub playlist: bool,
    /// yt-dlp output template, relative to destination directory.
    pub output_template: String,
    /// Remux container (mp4, mkv, webm …).
    pub remux_to: Option<String>,
    pub extra_args: Vec<String>,
}

impl Default for MediaOptions {
    fn default() -> Self {
        Self {
            format: "bestvideo*+bestaudio/best".into(),
            audio_only: false,
            audio_format: None,
            subtitles: vec![],
            embed_subtitles: false,
            embed_thumbnail: false,
            playlist: false,
            output_template: "%(title)s [%(id)s].%(ext)s".into(),
            remux_to: None,
            extra_args: vec![],
        }
    }
}

/// Persisted, user-visible download job.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: JobId,
    pub kind: JobKind,
    /// URL or source path.
    pub source: String,
    pub destination_dir: PathBuf,
    /// Final filename (detected or user-chosen). `None` until detected.
    pub filename: Option<String>,
    pub state: JobState,
    pub priority: Priority,
    pub total_size: Option<u64>,
    pub downloaded: u64,
    pub retries: u32,
    pub max_retries: u32,
    pub segments: u8,
    pub speed_limit: Option<u64>,
    pub proxy: Option<String>,
    pub auth: Option<Auth>,
    pub checksum: Option<Checksum>,
    pub media: Option<MediaOptions>,
    pub scheduled_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    /// Detected server support for HTTP ranges (enables pause/resume).
    pub resumable: Option<bool>,
    /// Whether the user has confirmed overwriting an existing file.
    pub overwrite: bool,
}

impl Job {
    pub fn new(kind: JobKind, source: impl Into<String>, destination_dir: PathBuf) -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            kind,
            source: source.into(),
            destination_dir,
            filename: None,
            state: JobState::Queued,
            priority: Priority::Normal,
            total_size: None,
            downloaded: 0,
            retries: 0,
            max_retries: 5,
            segments: 4,
            speed_limit: None,
            proxy: None,
            auth: None,
            checksum: None,
            media: None,
            scheduled_at: None,
            created_at: Utc::now(),
            started_at: None,
            completed_at: None,
            error: None,
            resumable: None,
            overwrite: false,
        }
    }

    pub fn display_name(&self) -> String {
        if let Some(f) = &self.filename {
            return f.clone();
        }
        crate::util::filename_from_url(&self.source).unwrap_or_else(|| self.source.clone())
    }

    pub fn final_path(&self) -> Option<PathBuf> {
        self.filename.as_ref().map(|f| self.destination_dir.join(f))
    }

    /// Temporary path used while transferring (`<file>.ftpart`).
    pub fn part_path(&self) -> Option<PathBuf> {
        self.final_path().map(|p| crate::util::part_path(&p))
    }

    pub fn fraction(&self) -> f64 {
        match self.total_size {
            Some(t) if t > 0 => (self.downloaded as f64 / t as f64).clamp(0.0, 1.0),
            _ => 0.0,
        }
    }

    pub fn can_pause(&self) -> bool {
        self.state == JobState::Running && self.kind != JobKind::LocalTransfer
    }

    pub fn can_resume(&self) -> bool {
        matches!(self.state, JobState::Paused | JobState::Failed | JobState::Cancelled)
    }
}

/// Live progress snapshot (not persisted every tick).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Progress {
    pub downloaded: u64,
    pub total: Option<u64>,
    /// Instantaneous bytes/sec (EMA smoothed).
    pub speed: f64,
    /// Average over the whole run.
    pub avg_speed: f64,
    /// Estimated seconds remaining.
    pub eta_secs: Option<u64>,
}

impl Progress {
    pub fn fraction(&self) -> f64 {
        match self.total {
            Some(t) if t > 0 => (self.downloaded as f64 / t as f64).clamp(0.0, 1.0),
            _ => 0.0,
        }
    }
}

/// A finished job stored in history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: JobId,
    pub kind: JobKind,
    pub source: String,
    pub path: Option<PathBuf>,
    pub state: JobState,
    pub size: Option<u64>,
    pub finished_at: DateTime<Utc>,
    pub error: Option<String>,
    pub duration_secs: u64,
}

impl From<&Job> for HistoryEntry {
    fn from(j: &Job) -> Self {
        let finished_at = j.completed_at.unwrap_or_else(Utc::now);
        let duration_secs = j
            .started_at
            .map(|s| (finished_at - s).num_seconds().max(0) as u64)
            .unwrap_or(0);
        Self {
            id: j.id,
            kind: j.kind,
            source: j.source.clone(),
            path: j.final_path(),
            state: j.state,
            size: j.total_size.or(Some(j.downloaded)),
            finished_at,
            error: j.error.clone(),
            duration_secs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fraction_and_states() {
        let mut j = Job::new(JobKind::Http, "https://example.com/a.iso", PathBuf::from("/tmp"));
        assert_eq!(j.fraction(), 0.0);
        j.total_size = Some(200);
        j.downloaded = 50;
        assert!((j.fraction() - 0.25).abs() < f64::EPSILON);
        assert_eq!(j.display_name(), "a.iso");
        assert!(!JobState::Running.is_terminal());
        assert!(JobState::Completed.is_terminal());
    }

    #[test]
    fn checksum_guess() {
        assert_eq!(ChecksumAlgo::guess(&"a".repeat(64)), Some(ChecksumAlgo::Sha256));
        assert_eq!(ChecksumAlgo::guess(&"a".repeat(40)), Some(ChecksumAlgo::Sha1));
        assert_eq!(ChecksumAlgo::guess(&"a".repeat(32)), Some(ChecksumAlgo::Md5));
        assert_eq!(ChecksumAlgo::guess("zz"), None);
    }
}
