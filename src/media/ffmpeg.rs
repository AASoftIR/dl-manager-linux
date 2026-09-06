//! ffmpeg adapter: remux, audio extraction, basic conversion, subtitle
//! embedding. Every operation is a pure command builder plus one runner that
//! streams `-progress pipe:1` key/value output and the stderr log.

use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq)]
pub enum FfmpegOp {
    /// Change container without re-encoding.
    Remux { input: PathBuf, output: PathBuf },
    /// Extract audio track; `codec` None = stream copy.
    ExtractAudio { input: PathBuf, output: PathBuf, codec: Option<String>, bitrate: Option<String> },
    /// Basic transcode with a preset/crf.
    Convert { input: PathBuf, output: PathBuf, video_codec: String, audio_codec: String, crf: u8 },
    /// Embed subtitle files as soft subs (mkv/mp4).
    EmbedSubtitles { input: PathBuf, subtitles: Vec<(PathBuf, String)>, output: PathBuf },
}

impl FfmpegOp {
    pub fn output(&self) -> &Path {
        match self {
            FfmpegOp::Remux { output, .. }
            | FfmpegOp::ExtractAudio { output, .. }
            | FfmpegOp::Convert { output, .. }
            | FfmpegOp::EmbedSubtitles { output, .. } => output,
        }
    }

    pub fn args(&self) -> Vec<String> {
        let mut a: Vec<String> = vec!["-hide_banner".into(), "-nostdin".into(), "-y".into(), "-progress".into(), "pipe:1".into(), "-loglevel".into(), "warning".into()];
        let s = |p: &Path| p.to_string_lossy().to_string();
        match self {
            FfmpegOp::Remux { input, output } => {
                a.extend(["-i".into(), s(input), "-c".into(), "copy".into(), "-map".into(), "0".into()]);
                if output.extension().map(|e| e == "mp4").unwrap_or(false) {
                    a.extend(["-movflags".into(), "+faststart".into()]);
                }
                a.push(s(output));
            }
            FfmpegOp::ExtractAudio { input, output, codec, bitrate } => {
                a.extend(["-i".into(), s(input), "-vn".into()]);
                match codec {
                    Some(c) => {
                        let enc = match c.as_str() {
                            "mp3" => "libmp3lame",
                            "opus" => "libopus",
                            "aac" | "m4a" => "aac",
                            "flac" => "flac",
                            "vorbis" | "ogg" => "libvorbis",
                            other => other,
                        };
                        a.extend(["-c:a".into(), enc.into()]);
                        if let Some(b) = bitrate {
                            a.extend(["-b:a".into(), b.clone()]);
                        }
                    }
                    None => a.extend(["-c:a".into(), "copy".into()]),
                }
                a.push(s(output));
            }
            FfmpegOp::Convert { input, output, video_codec, audio_codec, crf } => {
                a.extend([
                    "-i".into(), s(input),
                    "-c:v".into(), video_codec.clone(),
                    "-crf".into(), crf.to_string(),
                    "-preset".into(), "medium".into(),
                    "-c:a".into(), audio_codec.clone(),
                    s(output),
                ]);
            }
            FfmpegOp::EmbedSubtitles { input, subtitles, output } => {
                a.extend(["-i".into(), s(input)]);
                for (p, _) in subtitles {
                    a.extend(["-i".into(), s(p)]);
                }
                a.extend(["-map".into(), "0".into()]);
                for i in 0..subtitles.len() {
                    a.extend(["-map".into(), format!("{}", i + 1)]);
                }
                a.extend(["-c".into(), "copy".into()]);
                let sub_codec = if output.extension().map(|e| e == "mp4").unwrap_or(false) { "mov_text" } else { "srt" };
                a.extend(["-c:s".into(), sub_codec.into()]);
                for (i, (_, lang)) in subtitles.iter().enumerate() {
                    a.extend([format!("-metadata:s:s:{i}"), format!("language={lang}")]);
                }
                a.push(s(output));
            }
        }
        a
    }
}

#[derive(Debug, Clone)]
pub enum FfmpegEvent {
    Log(String),
    /// Microseconds of output processed so far, and total output bytes.
    Progress { out_time_us: u64, total_size: u64 },
    Finished(Result<PathBuf, String>),
}

/// Run an ffmpeg operation; writes to `<output>.ftpart` and renames on success.
pub async fn run(ffmpeg: &str, op: FfmpegOp, events: mpsc::Sender<FfmpegEvent>) -> Result<PathBuf> {
    let final_out = op.output().to_path_buf();
    let tmp = crate::util::part_path(&final_out);
    // Redirect the output to the temporary file, preserving the container via -f.
    let mut args = op.args();
    if let Some(last) = args.last_mut() {
        *last = tmp.to_string_lossy().to_string();
    }
    if let Some(ext) = final_out.extension().and_then(|e| e.to_str()) {
        let fmt = match ext {
            "mkv" => "matroska",
            "m4a" | "mp4" => "mp4",
            "webm" => "webm",
            "mp3" => "mp3",
            "opus" | "ogg" => "ogg",
            "flac" => "flac",
            "wav" => "wav",
            other => other,
        };
        let n = args.len();
        args.insert(n - 1, "-f".into());
        args.insert(n, fmt.into());
    }
    let _ = events.send(FfmpegEvent::Log(format!("$ {ffmpeg} {}", super::ytdlp::shell_join(&args)))).await;
    let mut child = Command::new(ffmpeg)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("cannot launch ffmpeg — is it installed?")?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let ev = events.clone();
    let err_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut last = String::new();
        while let Ok(Some(l)) = lines.next_line().await {
            last = l.clone();
            let _ = ev.send(FfmpegEvent::Log(l)).await;
        }
        last
    });
    let mut lines = BufReader::new(stdout).lines();
    let (mut out_time_us, mut total_size) = (0u64, 0u64);
    while let Ok(Some(l)) = lines.next_line().await {
        if let Some((k, v)) = l.split_once('=') {
            match k.trim() {
                "out_time_us" | "out_time_ms" => out_time_us = v.trim().parse().unwrap_or(out_time_us),
                "total_size" => total_size = v.trim().parse().unwrap_or(total_size),
                "progress" => {
                    let _ = events.send(FfmpegEvent::Progress { out_time_us, total_size }).await;
                }
                _ => {}
            }
        }
    }
    let status = child.wait().await?;
    let last_err = err_task.await.unwrap_or_default();
    if !status.success() {
        let _ = tokio::fs::remove_file(&tmp).await;
        let msg = if last_err.is_empty() { format!("ffmpeg exited with {status}") } else { last_err };
        let _ = events.send(FfmpegEvent::Finished(Err(msg.clone()))).await;
        return Err(anyhow!(msg));
    }
    tokio::fs::rename(&tmp, &final_out).await.context("rename ffmpeg output")?;
    let _ = events.send(FfmpegEvent::Finished(Ok(final_out.clone()))).await;
    Ok(final_out)
}

pub async fn version(ffmpeg: &str) -> Option<String> {
    let out = Command::new(ffmpeg).arg("-version").output().await.ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").replace("ffmpeg version ", "").split(' ').next().unwrap_or("").to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remux_args() {
        let op = FfmpegOp::Remux { input: "/a/in.webm".into(), output: "/a/out.mp4".into() };
        let a = op.args();
        assert!(a.windows(2).any(|w| w == ["-c", "copy"]));
        assert!(a.contains(&"+faststart".to_string()));
        assert_eq!(a.last().unwrap(), "/a/out.mp4");
    }

    #[test]
    fn audio_args() {
        let op = FfmpegOp::ExtractAudio { input: "/a/in.mkv".into(), output: "/a/out.mp3".into(), codec: Some("mp3".into()), bitrate: Some("192k".into()) };
        let a = op.args();
        assert!(a.windows(2).any(|w| w == ["-c:a", "libmp3lame"]));
        assert!(a.contains(&"-vn".to_string()));
    }

    #[test]
    fn subtitle_args() {
        let op = FfmpegOp::EmbedSubtitles { input: "/v.mkv".into(), subtitles: vec![("/v.en.srt".into(), "eng".into())], output: "/o.mkv".into() };
        let a = op.args();
        assert!(a.windows(2).any(|w| w == ["-c:s", "srt"]));
        assert!(a.contains(&"language=eng".to_string()));
    }
}
