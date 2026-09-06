//! Queue manager: the single owner of job state.
//!
//! Runs on a dedicated thread with its own tokio runtime so the GTK main
//! loop is never blocked. The UI talks to it through [`QueueHandle`] and
//! receives [`Event`]s over an `async_channel`.

use crate::config::{self, Settings};
use crate::db::{Db, HistoryFilter};
use crate::engine::http::HttpConfig;
use crate::engine::{self, Controller, Outcome, RateLimiter, WorkerEvent};
use crate::media::ytdlp::{self, MediaInfo};
use crate::model::*;
use chrono::Utc;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

const LOG_CAP: usize = 400;
const PROGRESS_FLUSH: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub enum DuplicateKind {
    InQueue(JobId),
    InHistory(HistoryEntry),
    FileExists(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateDecision {
    Skip,
    Replace,
    KeepBoth,
}

pub enum Command {
    Add(Job),
    ResolveDuplicate(JobId, DuplicateDecision),
    Pause(JobId),
    Resume(JobId),
    Cancel(JobId),
    Retry(JobId),
    Remove { id: JobId, delete_file: bool },
    PauseAll,
    ResumeAll,
    SetPriority(JobId, Priority),
    SetSpeedLimit(JobId, Option<u64>),
    UpdateSettings(Settings),
    ProbeMedia { url: String, proxy: Option<String>, reply: oneshot::Sender<Result<MediaInfo, String>> },
    ListHistory(HistoryFilter, oneshot::Sender<Vec<HistoryEntry>>),
    DeleteHistory(JobId),
    ClearHistory,
    GetLog(JobId, oneshot::Sender<Vec<String>>),
    ListJobs(oneshot::Sender<Vec<Job>>),
    Flush,
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum Event {
    Ready(Vec<Job>),
    JobAdded(Job),
    JobUpdated(Job),
    JobRemoved(JobId),
    Progress(JobId, Progress),
    Log(JobId, String),
    /// Aggregate bytes/sec across all running jobs, plus active count.
    GlobalSpeed { speed: f64, active: usize, queued: usize },
    DuplicateDetected { job: Job, kind: DuplicateKind },
    QueueCompleted { completed: usize, failed: usize },
    Notify { title: String, body: String },
    Error(String),
}

#[derive(Clone)]
pub struct QueueHandle {
    tx: mpsc::UnboundedSender<Command>,
}

impl QueueHandle {
    pub fn send(&self, c: Command) {
        let _ = self.tx.send(c);
    }
}

struct Running {
    controller: Controller,
    last: Progress,
    dirty: bool,
}

struct Manager {
    settings: Settings,
    db: Db,
    jobs: HashMap<JobId, Job>,
    order: Vec<JobId>,
    running: HashMap<JobId, Running>,
    logs: HashMap<JobId, VecDeque<String>>,
    pending_dup: HashMap<JobId, Job>,
    retry_at: HashMap<JobId, Instant>,
    auto_paused: HashSet<JobId>,
    global_limiter: Arc<RateLimiter>,
    events: async_channel::Sender<Event>,
    internal_tx: mpsc::UnboundedSender<Internal>,
    session_completed: usize,
    session_failed: usize,
    had_work: bool,
    last_flush: Instant,
    dirty: bool,
}

enum Internal {
    Worker(JobId, WorkerEvent),
    Done(JobId, Outcome),
}

/// Start the manager thread. Returns immediately.
pub fn spawn(settings: Settings, db_path: PathBuf) -> (QueueHandle, async_channel::Receiver<Event>) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = async_channel::unbounded();
    std::thread::Builder::new()
        .name("flowtransfer-queue".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .thread_name("ft-worker")
                .build()
                .expect("tokio runtime");
            rt.block_on(async move {
                match Db::open(&db_path) {
                    Ok(db) => Manager::new(settings, db, ev_tx).run(cmd_rx).await,
                    Err(e) => {
                        let _ = ev_tx.send(Event::Error(format!("database: {e:#}"))).await;
                    }
                }
            });
        })
        .expect("spawn queue thread");
    (QueueHandle { tx: cmd_tx }, ev_rx)
}

impl Manager {
    fn new(settings: Settings, db: Db, events: async_channel::Sender<Event>) -> Self {
        let (internal_tx, _) = mpsc::unbounded_channel();
        Self {
            global_limiter: RateLimiter::new(settings.global_speed_limit),
            settings,
            db,
            jobs: HashMap::new(),
            order: Vec::new(),
            running: HashMap::new(),
            logs: HashMap::new(),
            pending_dup: HashMap::new(),
            retry_at: HashMap::new(),
            auto_paused: HashSet::new(),
            events,
            internal_tx,
            session_completed: 0,
            session_failed: 0,
            had_work: false,
            last_flush: Instant::now(),
            dirty: false,
        }
    }

    fn emit(&self, e: Event) {
        // Unbounded channel: never blocks, only fails once the UI is gone.
        let _ = self.events.try_send(e);
    }

    async fn run(mut self, mut cmds: mpsc::UnboundedReceiver<Command>) {
        let (itx, mut irx) = mpsc::unbounded_channel();
        self.internal_tx = itx;
        self.recover();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let mut slow_tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tokio::select! {
                Some(cmd) = cmds.recv() => {
                    if matches!(cmd, Command::Shutdown) {
                        self.shutdown();
                        return;
                    }
                    self.handle_command(cmd).await;
                }
                Some(msg) = irx.recv() => self.handle_internal(msg),
                _ = tick.tick() => self.tick(),
                _ = slow_tick.tick() => self.slow_tick(),
                else => break,
            }
        }
    }

    /// Load persisted jobs; anything that was running when we died becomes Paused/Queued.
    fn recover(&mut self) {
        match self.db.load_jobs() {
            Ok(jobs) => {
                for mut j in jobs {
                    if j.state.is_active() {
                        // Was transferring when we died: re-queue. The engine validates
                        // the partial file and restarts if it cannot be trusted.
                        j.state = JobState::Queued;
                        if !j.resumable.unwrap_or(false) {
                            j.downloaded = 0;
                        }
                    }
                    self.order.push(j.id);
                    self.jobs.insert(j.id, j);
                }
                self.dirty = true;
            }
            Err(e) => self.emit(Event::Error(format!("failed to load queue: {e:#}"))),
        }
        if self.settings.history_auto_cleanup_days > 0 {
            let _ = self.db.cleanup_history(self.settings.history_auto_cleanup_days);
        }
        let list: Vec<Job> = self.order.iter().filter_map(|id| self.jobs.get(id).cloned()).collect();
        self.emit(Event::Ready(list));
    }

    fn shutdown(&mut self) {
        for (_, r) in self.running.iter() {
            r.controller.pause();
        }
        for id in self.running.keys().cloned().collect::<Vec<_>>() {
            if let Some(j) = self.jobs.get_mut(&id) {
                j.state = if j.resumable.unwrap_or(false) { JobState::Paused } else { JobState::Queued };
            }
        }
        self.flush(true);
    }

    fn log(&mut self, id: JobId, line: String) {
        let buf = self.logs.entry(id).or_default();
        if buf.len() >= LOG_CAP {
            buf.pop_front();
        }
        buf.push_back(format!("[{}] {}", chrono::Local::now().format("%H:%M:%S"), line));
        self.emit(Event::Log(id, line));
    }

    fn update(&mut self, id: JobId) {
        if let Some(j) = self.jobs.get(&id) {
            let _ = self.db.upsert_job(j);
            self.emit(Event::JobUpdated(j.clone()));
        }
    }

    fn flush(&mut self, force: bool) {
        if !self.dirty && !force {
            return;
        }
        for (id, r) in self.running.iter_mut() {
            if r.dirty {
                if let Some(j) = self.jobs.get_mut(id) {
                    j.downloaded = r.last.downloaded;
                    if r.last.total.is_some() {
                        j.total_size = r.last.total;
                    }
                }
                r.dirty = false;
            }
        }
        let jobs: Vec<Job> = self.jobs.values().cloned().collect();
        if let Err(e) = self.db.upsert_jobs(jobs.iter()) {
            tracing::warn!("flush failed: {e}");
        }
        self.dirty = false;
        self.last_flush = Instant::now();
    }

    async fn handle_command(&mut self, cmd: Command) {
        match cmd {
            Command::Add(job) => self.add(job),
            Command::ResolveDuplicate(id, decision) => {
                if let Some(mut job) = self.pending_dup.remove(&id) {
                    match decision {
                        DuplicateDecision::Skip => {}
                        DuplicateDecision::Replace => {
                            job.overwrite = true;
                            self.insert(job);
                        }
                        DuplicateDecision::KeepBoth => {
                            if let Some(p) = job.final_path() {
                                let u = crate::util::unique_path(&p);
                                job.filename = u.file_name().map(|s| s.to_string_lossy().to_string());
                            }
                            self.insert(job);
                        }
                    }
                }
            }
            Command::Pause(id) => self.pause(id, false),
            Command::Resume(id) => self.resume(id),
            Command::Cancel(id) => self.cancel(id),
            Command::Retry(id) => {
                if let Some(j) = self.jobs.get_mut(&id) {
                    j.retries = 0;
                    j.error = None;
                }
                self.resume(id);
            }
            Command::Remove { id, delete_file } => self.remove(id, delete_file),
            Command::PauseAll => {
                for id in self.order.clone() {
                    self.pause(id, false);
                }
            }
            Command::ResumeAll => {
                for id in self.order.clone() {
                    if self.jobs.get(&id).map(|j| j.state == JobState::Paused).unwrap_or(false) {
                        self.resume(id);
                    }
                }
            }
            Command::SetPriority(id, p) => {
                if let Some(j) = self.jobs.get_mut(&id) {
                    j.priority = p;
                }
                self.update(id);
            }
            Command::SetSpeedLimit(id, l) => {
                if let Some(j) = self.jobs.get_mut(&id) {
                    j.speed_limit = l;
                }
                self.update(id);
            }
            Command::UpdateSettings(s) => {
                self.global_limiter.set_limit(s.global_speed_limit);
                self.settings = s;
            }
            Command::ProbeMedia { url, proxy, reply } => {
                let ytdlp = self.settings.ytdlp_path.clone();
                let proxy = proxy.or_else(|| self.settings.proxy.effective_url());
                tokio::spawn(async move {
                    let r = ytdlp::probe(&ytdlp, &url, proxy.as_deref()).await.map_err(|e| format!("{e:#}"));
                    let _ = reply.send(r);
                });
            }
            Command::ListHistory(f, reply) => {
                let _ = reply.send(self.db.list_history(&f).unwrap_or_default());
            }
            Command::DeleteHistory(id) => {
                let _ = self.db.delete_history(id);
            }
            Command::ClearHistory => {
                let _ = self.db.clear_history();
            }
            Command::GetLog(id, reply) => {
                let _ = reply.send(self.logs.get(&id).map(|l| l.iter().cloned().collect()).unwrap_or_default());
            }
            Command::ListJobs(reply) => {
                let _ = reply.send(self.order.iter().filter_map(|id| self.jobs.get(id).cloned()).collect());
            }
            Command::Flush => self.flush(true),
            Command::Shutdown => {}
        }
    }

    // ----- job lifecycle -------------------------------------------------

    fn add(&mut self, mut job: Job) {
        if job.filename.is_none() && job.kind == JobKind::Http {
            job.filename = crate::util::filename_from_url(&job.source);
        }
        if job.scheduled_at.map(|t| t > Utc::now()).unwrap_or(false) {
            job.state = JobState::Scheduled;
        }
        if self.settings.ask_before_replace && !job.overwrite {
            if let Some(kind) = self.detect_duplicate(&job) {
                self.pending_dup.insert(job.id, job.clone());
                self.emit(Event::DuplicateDetected { job, kind });
                return;
            }
        }
        self.insert(job);
    }

    fn detect_duplicate(&self, job: &Job) -> Option<DuplicateKind> {
        let norm = crate::util::normalize_url(&job.source);
        if let Some(existing) = self.jobs.values().find(|j| crate::util::normalize_url(&j.source) == norm) {
            return Some(DuplicateKind::InQueue(existing.id));
        }
        if let Some(p) = job.final_path() {
            if p.exists() {
                return Some(DuplicateKind::FileExists(p));
            }
        }
        if let Ok(Some(h)) = self.db.find_history_by_source(&job.source) {
            return Some(DuplicateKind::InHistory(h));
        }
        None
    }

    fn insert(&mut self, job: Job) {
        let id = job.id;
        let _ = self.db.upsert_job(&job);
        self.order.push(id);
        self.emit(Event::JobAdded(job.clone()));
        self.jobs.insert(id, job);
        self.had_work = true;
        self.tick();
    }

    fn pause(&mut self, id: JobId, auto: bool) {
        let Some(job) = self.jobs.get_mut(&id) else { return };
        match job.state {
            JobState::Running | JobState::Verifying => {
                if let Some(r) = self.running.get(&id) {
                    r.controller.pause();
                }
                if auto {
                    self.auto_paused.insert(id);
                }
                // state transitions when the worker reports back
            }
            JobState::Queued | JobState::Scheduled => {
                job.state = JobState::Paused;
                self.update(id);
            }
            _ => {}
        }
    }

    fn resume(&mut self, id: JobId) {
        let Some(job) = self.jobs.get_mut(&id) else { return };
        if job.can_resume() {
            job.state = JobState::Queued;
            job.error = None;
            self.auto_paused.remove(&id);
            self.retry_at.remove(&id);
            self.update(id);
            self.had_work = true;
            self.tick();
        }
    }

    fn cancel(&mut self, id: JobId) {
        let Some(job) = self.jobs.get_mut(&id) else { return };
        if let Some(r) = self.running.get(&id) {
            r.controller.cancel();
        } else if !job.state.is_terminal() {
            job.state = JobState::Cancelled;
            job.completed_at = Some(Utc::now());
            if let Some(p) = job.part_path() {
                let _ = std::fs::remove_file(&p);
                let _ = std::fs::remove_file(crate::util::meta_path(&job.final_path().unwrap()));
            }
            self.finish(id);
        }
    }

    fn remove(&mut self, id: JobId, delete_file: bool) {
        if self.running.contains_key(&id) {
            if let Some(r) = self.running.get(&id) {
                r.controller.cancel();
            }
        }
        if let Some(job) = self.jobs.remove(&id) {
            if let Some(final_path) = job.final_path() {
                let _ = std::fs::remove_file(crate::util::part_path(&final_path));
                let _ = std::fs::remove_file(crate::util::meta_path(&final_path));
                if delete_file && job.state == JobState::Completed {
                    let _ = std::fs::remove_file(&final_path);
                }
            }
        }
        self.order.retain(|x| *x != id);
        self.logs.remove(&id);
        self.retry_at.remove(&id);
        let _ = self.db.delete_job(id);
        self.emit(Event::JobRemoved(id));
    }

    /// Move a terminal job into history and notify.
    fn finish(&mut self, id: JobId) {
        let Some(job) = self.jobs.get(&id).cloned() else { return };
        let _ = self.db.add_history(&HistoryEntry::from(&job));
        self.update(id);
        match job.state {
            JobState::Completed => {
                self.session_completed += 1;
                if self.settings.notify_on_complete {
                    self.emit(Event::Notify { title: "Download complete".into(), body: job.display_name() });
                }
            }
            JobState::Failed => {
                self.session_failed += 1;
                self.emit(Event::Notify { title: "Download failed".into(), body: format!("{}: {}", job.display_name(), job.error.clone().unwrap_or_default()) });
            }
            _ => {}
        }
    }

    // ----- scheduling ----------------------------------------------------

    fn tick(&mut self) {
        let now = Utc::now();
        let local_now = chrono::Local::now();
        let allowed = config::within_allowed_windows(&self.settings.allowed_windows, local_now);

        // Scheduled → Queued
        for id in self.order.clone() {
            if let Some(j) = self.jobs.get_mut(&id) {
                if j.state == JobState::Scheduled && j.scheduled_at.map(|t| t <= now).unwrap_or(true) {
                    j.state = JobState::Queued;
                    self.update(id);
                }
            }
        }
        // Retry timers
        let due: Vec<JobId> = self.retry_at.iter().filter(|(_, t)| **t <= Instant::now()).map(|(id, _)| *id).collect();
        for id in due {
            self.retry_at.remove(&id);
            if let Some(j) = self.jobs.get_mut(&id) {
                if j.state == JobState::Failed {
                    j.state = JobState::Queued;
                    self.update(id);
                }
            }
        }

        if !allowed {
            let running: Vec<JobId> = self.running.keys().cloned().collect();
            for id in running {
                if !self.auto_paused.contains(&id) {
                    self.pause(id, true);
                }
            }
        } else {
            // Resume anything we auto-paused when the window closed.
            for id in self.auto_paused.clone() {
                if self.jobs.get(&id).map(|j| j.state == JobState::Paused).unwrap_or(false) {
                    self.auto_paused.remove(&id);
                    if let Some(j) = self.jobs.get_mut(&id) {
                        j.state = JobState::Queued;
                    }
                    self.update(id);
                }
            }
            // Start queued jobs by priority.
            let mut candidates: Vec<&Job> = self.jobs.values().filter(|j| j.state == JobState::Queued).collect();
            candidates.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.created_at.cmp(&b.created_at)));
            let free = self.settings.max_concurrent.saturating_sub(self.running.len());
            let to_start: Vec<JobId> = candidates.iter().take(free).map(|j| j.id).collect();
            for id in to_start {
                self.start(id);
            }
        }

        // Global speed indicator (only when something is active; zero otherwise)
        let speed: f64 = self.running.values().map(|r| r.last.speed).sum();
        let queued = self.jobs.values().filter(|j| matches!(j.state, JobState::Queued | JobState::Scheduled)).count();
        if !self.running.is_empty() || queued > 0 || self.had_work {
            self.emit(Event::GlobalSpeed { speed, active: self.running.len(), queued });
        }

        // Queue completed?
        if self.had_work && self.running.is_empty() && queued == 0 && self.retry_at.is_empty() && self.pending_dup.is_empty() {
            self.had_work = false;
            let (c, f) = (self.session_completed, self.session_failed);
            self.session_completed = 0;
            self.session_failed = 0;
            if c + f > 0 {
                self.emit(Event::QueueCompleted { completed: c, failed: f });
            }
        }

        if self.dirty && self.last_flush.elapsed() >= PROGRESS_FLUSH {
            self.flush(false);
        }
    }

    fn slow_tick(&mut self) {
        // Recurring media checks, only where the user explicitly enabled them.
        let now = Utc::now();
        let mut changed = false;
        let archive = config::data_dir().join("download-archive.txt");
        let mut new_jobs = Vec::new();
        for rc in self.settings.recurring.iter_mut() {
            if !rc.enabled {
                continue;
            }
            let due = rc.last_run.map(|t| now - t >= chrono::Duration::minutes(rc.interval_minutes.max(5) as i64)).unwrap_or(true);
            if !due {
                continue;
            }
            rc.last_run = Some(now);
            changed = true;
            let mut job = Job::new(JobKind::Media, rc.url.clone(), rc.destination.clone());
            job.priority = Priority::Low;
            job.media = Some(MediaOptions {
                audio_only: rc.audio_only,
                playlist: true,
                extra_args: vec![
                    "--download-archive".into(),
                    archive.to_string_lossy().to_string(),
                    "--lazy-playlist".into(),
                    "--break-on-existing".into(),
                    "--playlist-end".into(),
                    "25".into(),
                ],
                ..Default::default()
            });
            job.overwrite = true; // archive handles dedupe
            new_jobs.push(job);
        }
        for job in new_jobs {
            self.insert(job);
        }
        if changed {
            let _ = self.settings.save();
        }
    }

    fn start(&mut self, id: JobId) {
        let Some(job) = self.jobs.get_mut(&id) else { return };
        job.state = JobState::Running;
        job.error = None;
        if job.started_at.is_none() {
            job.started_at = Some(Utc::now());
        }
        let job_clone = job.clone();
        let (controller, control) = engine::control_pair();
        let (wtx, mut wrx) = mpsc::channel::<WorkerEvent>(64);
        let itx = self.internal_tx.clone();
        let itx2 = self.internal_tx.clone();
        tokio::spawn(async move {
            while let Some(ev) = wrx.recv().await {
                if itx.send(Internal::Worker(id, ev)).is_err() {
                    break;
                }
            }
        });
        let http_cfg = HttpConfig {
            user_agent: self.settings.user_agent.clone(),
            connect_timeout: Duration::from_secs(self.settings.connect_timeout_secs),
            read_timeout: Duration::from_secs(self.settings.read_timeout_secs),
            proxy: self.settings.proxy.effective_url(),
            segment_min_size: self.settings.segment_min_size,
            max_segments: self.settings.default_segments,
        };
        let limiter = self.global_limiter.clone();
        let ytdlp = self.settings.ytdlp_path.clone();
        let ffmpeg = self.settings.ffmpeg_path.clone();
        let proxy = self.settings.proxy.effective_url();
        tokio::spawn(async move {
            let outcome = match job_clone.kind {
                JobKind::Http => engine::http::run(job_clone, http_cfg, control, limiter, wtx).await,
                JobKind::Media => ytdlp::run(job_clone, ytdlp, ffmpeg, proxy, control, wtx).await,
                JobKind::LocalTransfer => engine::local::run(job_clone, control, limiter, wtx).await,
            };
            let _ = itx2.send(Internal::Done(id, outcome));
        });
        let initial = Progress { downloaded: job_clone_downloaded(&self.jobs, id), ..Default::default() };
        self.running.insert(id, Running { controller, last: initial, dirty: false });
        self.log(id, "started".into());
        self.update(id);
    }

    fn handle_internal(&mut self, msg: Internal) {
        match msg {
            Internal::Worker(id, ev) => match ev {
                WorkerEvent::Meta { filename, total, resumable } => {
                    if let Some(j) = self.jobs.get_mut(&id) {
                        if filename.is_some() {
                            j.filename = filename;
                        }
                        if total.is_some() {
                            j.total_size = total;
                        }
                        j.resumable = Some(resumable);
                    }
                    self.update(id);
                }
                WorkerEvent::Progress(p) => {
                    if let Some(r) = self.running.get_mut(&id) {
                        r.last = p;
                        r.dirty = true;
                        self.dirty = true;
                    }
                    self.emit(Event::Progress(id, p));
                }
                WorkerEvent::Log(l) => self.log(id, l),
                WorkerEvent::Verifying => {
                    if let Some(j) = self.jobs.get_mut(&id) {
                        j.state = JobState::Verifying;
                    }
                    self.update(id);
                }
            },
            Internal::Done(id, outcome) => {
                let last = self.running.remove(&id).map(|r| r.last).unwrap_or_default();
                let Some(job) = self.jobs.get_mut(&id) else { return };
                job.downloaded = last.downloaded;
                if last.total.is_some() {
                    job.total_size = last.total;
                }
                match outcome {
                    Outcome::Completed { path, size } => {
                        job.state = JobState::Completed;
                        job.completed_at = Some(Utc::now());
                        job.total_size = Some(size);
                        job.downloaded = size;
                        if path.is_file() {
                            job.filename = path.file_name().map(|s| s.to_string_lossy().to_string());
                            if let Some(parent) = path.parent() {
                                job.destination_dir = parent.to_path_buf();
                            }
                        }
                        self.log(id, "completed".into());
                        self.finish(id);
                    }
                    Outcome::Paused { downloaded } => {
                        job.state = JobState::Paused;
                        job.downloaded = downloaded.max(last.downloaded);
                        self.log(id, "paused".into());
                        self.update(id);
                    }
                    Outcome::Cancelled => {
                        job.state = JobState::Cancelled;
                        job.completed_at = Some(Utc::now());
                        job.downloaded = 0;
                        self.log(id, "cancelled".into());
                        self.finish(id);
                    }
                    Outcome::Failed { error, downloaded, retryable } => {
                        job.downloaded = downloaded.max(last.downloaded);
                        job.error = Some(error.clone());
                        if retryable && job.retries < job.max_retries {
                            job.retries += 1;
                            job.state = JobState::Failed;
                            let delay = Duration::from_secs(self.settings.retry_delay_secs.max(1) * job.retries as u64);
                            let retries = job.retries;
                            let max = job.max_retries;
                            self.retry_at.insert(id, Instant::now() + delay);
                            self.log(id, format!("failed: {error} — retry {retries}/{max} in {}s", delay.as_secs()));
                            self.update(id);
                        } else {
                            job.state = JobState::Failed;
                            job.completed_at = Some(Utc::now());
                            self.log(id, format!("failed: {error}"));
                            self.finish(id);
                        }
                    }
                }
                self.dirty = true;
                self.tick();
            }
        }
    }
}

fn job_clone_downloaded(jobs: &HashMap<JobId, Job>, id: JobId) -> u64 {
    jobs.get(&id).map(|j| j.downloaded).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager() -> (Manager, async_channel::Receiver<Event>) {
        let (tx, rx) = async_channel::unbounded();
        let mut s = Settings::default();
        s.ask_before_replace = true;
        let m = Manager::new(s, Db::in_memory().unwrap(), tx);
        (m, rx)
    }

    #[tokio::test]
    async fn detects_duplicate_and_resolves() {
        let (mut m, rx) = manager();
        let dir = tempfile::tempdir().unwrap();
        let j1 = Job::new(JobKind::Http, "https://example.invalid/a.bin", dir.path().to_path_buf());
        m.add(j1.clone());
        // second identical URL should be flagged
        let j2 = Job::new(JobKind::Http, "https://example.invalid/a.bin?utm_source=x", dir.path().to_path_buf());
        m.add(j2.clone());
        let mut dup = false;
        while let Ok(ev) = rx.try_recv() {
            if let Event::DuplicateDetected { kind: DuplicateKind::InQueue(id), .. } = ev {
                assert_eq!(id, j1.id);
                dup = true;
            }
        }
        assert!(dup);
        assert!(m.pending_dup.contains_key(&j2.id));
        m.handle_command(Command::ResolveDuplicate(j2.id, DuplicateDecision::Skip)).await;
        assert!(!m.jobs.contains_key(&j2.id));
        // cancel the first (it is Running against an invalid host or Queued)
        m.handle_command(Command::Remove { id: j1.id, delete_file: false }).await;
        assert!(m.jobs.is_empty());
    }

    #[tokio::test]
    async fn scheduled_jobs_wait() {
        let (mut m, _rx) = manager();
        let dir = tempfile::tempdir().unwrap();
        let mut j = Job::new(JobKind::Http, "https://example.invalid/b.bin", dir.path().to_path_buf());
        j.scheduled_at = Some(Utc::now() + chrono::Duration::hours(1));
        m.add(j.clone());
        assert_eq!(m.jobs[&j.id].state, JobState::Scheduled);
        assert!(m.running.is_empty());
        m.handle_command(Command::Pause(j.id)).await;
        assert_eq!(m.jobs[&j.id].state, JobState::Paused);
        m.handle_command(Command::SetPriority(j.id, Priority::Urgent)).await;
        assert_eq!(m.jobs[&j.id].priority, Priority::Urgent);
    }

    #[tokio::test]
    async fn local_transfer_end_to_end() {
        let (mut m, rx) = manager();
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.bin");
        std::fs::write(&src, vec![1u8; 512 * 1024]).unwrap();
        let dst = dir.path().join("dst");
        let j = Job::new(JobKind::LocalTransfer, src.to_string_lossy().to_string(), dst.clone());
        let id = j.id;
        // Pull internal channel so Done reaches the manager.
        let (itx, mut irx) = mpsc::unbounded_channel();
        m.internal_tx = itx;
        m.add(j);
        assert_eq!(m.jobs[&id].state, JobState::Running);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), irx.recv()).await {
                Ok(Some(msg)) => m.handle_internal(msg),
                _ => {}
            }
            if m.jobs[&id].state.is_terminal() {
                break;
            }
        }
        assert_eq!(m.jobs[&id].state, JobState::Completed);
        assert!(dst.join("src.bin").exists());
        let hist = m.db.list_history(&HistoryFilter::default()).unwrap();
        assert_eq!(hist.len(), 1);
        let mut completed_event = false;
        while let Ok(ev) = rx.try_recv() {
            if let Event::QueueCompleted { completed, .. } = ev {
                completed_event = completed == 1;
            }
        }
        assert!(completed_event);
    }
}
