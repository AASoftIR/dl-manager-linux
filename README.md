# FlowTransfer

**Beautiful, high-performance download and transfer manager for Linux.**
Native Rust core · GTK4 / libadwaita UI · yt-dlp & ffmpeg adapters · no Electron.

```
┌─────────────────────────────────────────────────────────────────┐
│  ⬇ 42.7 MiB/s      Queue · History                    ⌕  ☰      │
├─────────────────────────────────────────────────────────────────┤
│  ▁▂▃▅▆▇█▇▆▅▆▇█  live speed chart                                │
│  ┌───────────────────────────────────────────────────────────┐  │
│  │ ⬇  archlinux-2026.01.01-x86_64.iso        DOWNLOADING     │  │
│  │ ████████████████████░░░░░░░░░░  63.1 %                    │  │
│  │ 812 MiB / 1.2 GiB · ETA 11s · avg 38 MiB/s · 8 segments   │  │
│  └───────────────────────────────────────────────────────────┘  │
└─────────────────────────────────────────────────────────────────┘
```

## Features

| Area | What you get |
| --- | --- |
| **Engine** | Segmented HTTP/HTTPS with `Range`, pause/resume, retries with backoff, cancellation, redirects, basic auth + custom headers, filename detection (Content‑Disposition / URL), checksum verification (SHA‑256/SHA‑1/MD5), token‑bucket speed limits (global + per job). Files stream straight to disk (`.ftpart` + atomic rename); nothing is buffered in memory. |
| **Queue** | Priorities, concurrency limit, per‑item progress/size/speed/avg/ETA/retries/source/destination/state, live persistence with batched writes, crash recovery, partial‑file validation. |
| **Scheduler** | Start later / at a time, daily allowed windows (auto pause/resume), user‑configured recurring channel checks, optional post‑queue action (power off / suspend / custom) behind a cancellable countdown. |
| **Media** | yt-dlp metadata, thumbnail, format picker, audio‑only, subtitles (+embed), playlists & channels, output templates, remux; ffmpeg remux / audio extraction / conversion / subtitle embedding; full command logs. |
| **Network** | HTTP & SOCKS5 proxies (global or per download), bandwidth limit, timeouts, retries. |
| **History** | Completed / failed / cancelled with search, filter, re‑download and optional auto‑cleanup. |
| **Duplicates** | Detects repeated URLs (normalised), previous completions and existing files — asks before replacing. |
| **Integration** | `flowtransfer://` URL scheme, Unix‑socket JSON API, native‑messaging host + reference WebExtension. See [docs/browser-integration.md](docs/browser-integration.md). |
| **UI** | Animated cards / compact list, live speed chart, global speed pill, tray icon (StatusNotifier), gorgeous empty state, mini mode, dark/light, keyboard shortcuts, drag‑and‑drop, opt‑in clipboard detection. |

## Building on Arch / EndeavourOS

```sh
sudo pacman -S --needed base-devel rustup gtk4 libadwaita sqlite yt-dlp ffmpeg
rustup default stable
git clone https://github.com/flowtransfer/flowtransfer && cd flowtransfer
cargo build --release          # binary in target/release/flowtransfer
cargo test                     # unit + integration tests (spins up a local HTTP server)
```

### Package with makepkg

```sh
cd packaging
FLOWTRANSFER_SRC="$(pwd)/.." makepkg -si
```

The GitHub Actions workflow (`.github/workflows/build.yml`) does exactly this inside an
`archlinux:latest` container: clippy, tests, release build, `makepkg`, `namcap`,
and publishes `flowtransfer-x.y.z-1-x86_64.pkg.tar.zst` on tags.

## Architecture

```
src/
├── main.rs            CLI modes (--send, --native-messaging) → ui::run
├── model.rs           Job / Progress / History types
├── config.rs          TOML settings, time windows, shutdown & recurring checks
├── engine/
│   ├── mod.rs         Control (pause/cancel), RateLimiter, ProgressTracker
│   ├── http.rs        Probe + segmented downloader + resume metadata + finalize
│   └── local.rs       Local copy/move with progress & verification
├── queue.rs           Manager thread: scheduling, retries, duplicates, persistence
├── db.rs              SQLite (WAL) jobs + history, batched upserts
├── media/
│   ├── ytdlp.rs       Probe (-J), command builder, progress-template parser
│   └── ffmpeg.rs      Remux / extract / convert / embed-subs command builder + runner
├── checksum.rs        Streaming digests
├── ipc.rs             URL scheme, Unix socket server/client, native messaging
└── ui/                GTK4/libadwaita: window, cards, chart, dialogs, mini, tray
```

Threading model: the GTK main loop owns the UI. A dedicated **queue thread** runs a
tokio runtime that executes workers; it talks to the UI exclusively over channels.
Progress is aggregated at ~3 Hz per job and persisted at most every 10 s (or on
state changes), so an idle FlowTransfer performs no disk or CPU work.

## Keyboard shortcuts

`Ctrl+N` add · `Ctrl+Shift+V` add from clipboard · `Ctrl+F` filter · `Ctrl+H` history ·
`Ctrl+L` cards/compact · `Ctrl+M` mini mode · `Ctrl+Shift+P/R` pause/resume all ·
`Ctrl+Shift+Del` clear finished · `Ctrl+,` preferences · `Ctrl+Q` quit

## License

GPL-3.0-or-later.
