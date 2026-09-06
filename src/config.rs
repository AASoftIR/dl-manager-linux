//! User settings, persisted as TOML in `$XDG_CONFIG_HOME/flowtransfer/config.toml`.

use anyhow::{Context, Result};
use chrono::{Datelike, NaiveTime, Weekday};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub download_dir: PathBuf,
    pub media_dir: PathBuf,
    pub max_concurrent: usize,
    pub default_segments: u8,
    /// Files smaller than this are never segmented (bytes).
    pub segment_min_size: u64,
    /// Global bandwidth cap in bytes/sec; 0 = unlimited.
    pub global_speed_limit: u64,
    pub max_retries: u32,
    pub retry_delay_secs: u64,
    pub connect_timeout_secs: u64,
    pub read_timeout_secs: u64,
    pub proxy: ProxySettings,
    pub user_agent: String,
    pub theme: Theme,
    pub layout: Layout,
    pub start_minimized: bool,
    pub show_tray_icon: bool,
    pub notify_on_complete: bool,
    /// Opt-in: watch clipboard for URLs when window is focused.
    pub clipboard_detection: bool,
    pub history_auto_cleanup_days: u32,
    pub ask_before_replace: bool,
    pub allowed_windows: Vec<TimeWindow>,
    pub shutdown: ShutdownSettings,
    pub recurring: Vec<RecurringCheck>,
    pub ytdlp_path: String,
    pub ffmpeg_path: String,
    pub media: MediaDefaults,
    pub ipc_enabled: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let dl = dirs::download_dir().unwrap_or_else(|| PathBuf::from("~/Downloads"));
        Self {
            download_dir: dl.clone(),
            media_dir: dirs::video_dir().unwrap_or(dl),
            max_concurrent: 3,
            default_segments: 4,
            segment_min_size: 8 * 1024 * 1024,
            global_speed_limit: 0,
            max_retries: 5,
            retry_delay_secs: 5,
            connect_timeout_secs: 20,
            read_timeout_secs: 60,
            proxy: ProxySettings::default(),
            user_agent: format!("FlowTransfer/{}", env!("CARGO_PKG_VERSION")),
            theme: Theme::System,
            layout: Layout::Cards,
            start_minimized: false,
            show_tray_icon: true,
            notify_on_complete: true,
            clipboard_detection: false,
            history_auto_cleanup_days: 0,
            ask_before_replace: true,
            allowed_windows: vec![],
            shutdown: ShutdownSettings::default(),
            recurring: vec![],
            ytdlp_path: "yt-dlp".into(),
            ffmpeg_path: "ffmpeg".into(),
            media: MediaDefaults::default(),
            ipc_enabled: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Layout {
    #[default]
    Cards,
    Compact,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProxySettings {
    pub mode: ProxyMode,
    /// e.g. `http://127.0.0.1:8080` or `socks5h://127.0.0.1:1080`
    pub url: String,
    pub username: String,
    pub password: String,
}

impl ProxySettings {
    /// Effective proxy URL with credentials embedded, or None.
    pub fn effective_url(&self) -> Option<String> {
        if self.mode == ProxyMode::None || self.url.trim().is_empty() {
            return None;
        }
        let mut u = url::Url::parse(self.url.trim()).ok()?;
        if !self.username.is_empty() {
            let _ = u.set_username(&self.username);
            let _ = u.set_password(Some(&self.password));
        }
        Some(u.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ProxyMode {
    #[default]
    None,
    Http,
    Socks5,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShutdownSettings {
    pub enabled: bool,
    pub action: ShutdownAction,
    /// Custom command used when action == Custom.
    pub custom_command: String,
    /// Seconds of countdown shown before executing (user can cancel).
    pub countdown_secs: u32,
}

impl Default for ShutdownSettings {
    fn default() -> Self {
        Self { enabled: false, action: ShutdownAction::PowerOff, custom_command: String::new(), countdown_secs: 30 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ShutdownAction {
    #[default]
    PowerOff,
    Suspend,
    Hibernate,
    Custom,
}

impl ShutdownAction {
    pub fn command(&self, custom: &str) -> Vec<String> {
        match self {
            ShutdownAction::PowerOff => vec!["systemctl".into(), "poweroff".into()],
            ShutdownAction::Suspend => vec!["systemctl".into(), "suspend".into()],
            ShutdownAction::Hibernate => vec!["systemctl".into(), "hibernate".into()],
            ShutdownAction::Custom => vec!["sh".into(), "-c".into(), custom.to_string()],
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            ShutdownAction::PowerOff => "Power off",
            ShutdownAction::Suspend => "Suspend",
            ShutdownAction::Hibernate => "Hibernate",
            ShutdownAction::Custom => "Custom command",
        }
    }
}

/// A daily time window during which downloads are allowed to run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeWindow {
    pub start: NaiveTime,
    pub end: NaiveTime,
    /// Weekday numbers Mon=1 … Sun=7. Empty = every day.
    pub days: Vec<u32>,
    pub enabled: bool,
}

impl TimeWindow {
    pub fn contains(&self, now: chrono::DateTime<chrono::Local>) -> bool {
        if !self.enabled {
            return false;
        }
        let wd = now.weekday().number_from_monday();
        if !self.days.is_empty() && !self.days.contains(&wd) {
            return false;
        }
        let t = now.time();
        if self.start <= self.end {
            t >= self.start && t < self.end
        } else {
            // window crosses midnight e.g. 23:00 – 06:00
            t >= self.start || t < self.end
        }
    }
}

/// Returns true if downloads may run now given the configured windows.
pub fn within_allowed_windows(windows: &[TimeWindow], now: chrono::DateTime<chrono::Local>) -> bool {
    let enabled: Vec<_> = windows.iter().filter(|w| w.enabled).collect();
    if enabled.is_empty() {
        return true;
    }
    enabled.iter().any(|w| w.contains(now))
}

/// A user-configured recurring media check (e.g. a channel) — never enabled implicitly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecurringCheck {
    pub id: uuid::Uuid,
    pub url: String,
    pub interval_minutes: u32,
    pub enabled: bool,
    pub audio_only: bool,
    pub destination: PathBuf,
    pub last_run: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaDefaults {
    pub format: String,
    pub output_template: String,
    pub audio_format: String,
    pub subtitle_langs: String,
    pub remux_to: String,
}

impl Default for MediaDefaults {
    fn default() -> Self {
        Self {
            format: "bestvideo*+bestaudio/best".into(),
            output_template: "%(title)s [%(id)s].%(ext)s".into(),
            audio_format: "mp3".into(),
            subtitle_langs: "en".into(),
            remux_to: String::new(),
        }
    }
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("flowtransfer")
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("flowtransfer")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

impl Settings {
    pub fn load() -> Self {
        let path = config_path();
        match std::fs::read_to_string(&path) {
            Ok(s) => toml::from_str(&s).unwrap_or_else(|e| {
                tracing::warn!("invalid config, using defaults: {e}");
                Settings::default()
            }),
            Err(_) => Settings::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        let dir = config_dir();
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join("config.toml.tmp");
        let body = toml::to_string_pretty(self).context("serialize settings")?;
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, config_path())?;
        Ok(())
    }

    pub fn weekday_name(n: u32) -> &'static str {
        match Weekday::try_from((n.saturating_sub(1) % 7) as u8).unwrap_or(Weekday::Mon) {
            Weekday::Mon => "Mon",
            Weekday::Tue => "Tue",
            Weekday::Wed => "Wed",
            Weekday::Thu => "Thu",
            Weekday::Fri => "Fri",
            Weekday::Sat => "Sat",
            Weekday::Sun => "Sun",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Local, TimeZone};

    #[test]
    fn roundtrip_toml() {
        let s = Settings::default();
        let txt = toml::to_string(&s).unwrap();
        let back: Settings = toml::from_str(&txt).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn windows_cross_midnight() {
        let w = TimeWindow {
            start: NaiveTime::from_hms_opt(23, 0, 0).unwrap(),
            end: NaiveTime::from_hms_opt(6, 0, 0).unwrap(),
            days: vec![],
            enabled: true,
        };
        let one_am = Local.with_ymd_and_hms(2025, 1, 6, 1, 0, 0).unwrap();
        let noon = Local.with_ymd_and_hms(2025, 1, 6, 12, 0, 0).unwrap();
        assert!(w.contains(one_am));
        assert!(!w.contains(noon));
        assert!(within_allowed_windows(&[], noon));
        assert!(!within_allowed_windows(&[w], noon));
    }

    #[test]
    fn proxy_url() {
        let p = ProxySettings { mode: ProxyMode::Socks5, url: "socks5h://127.0.0.1:1080".into(), username: "u".into(), password: "p".into() };
        assert_eq!(p.effective_url().unwrap(), "socks5h://u:p@127.0.0.1:1080");
        assert!(ProxySettings::default().effective_url().is_none());
    }
}
