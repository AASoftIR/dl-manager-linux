//! Integration protocol for browsers, scripts and other apps.
//!
//! Three entry points feed the same [`IpcRequest`] type:
//!
//! 1. **URL scheme** – `flowtransfer://add?url=<enc>&filename=<enc>&dir=<enc>`
//!    registered through the desktop entry (`x-scheme-handler/flowtransfer`).
//! 2. **Unix socket** – newline-delimited JSON on
//!    `$XDG_RUNTIME_DIR/flowtransfer.sock`. Each request receives exactly one
//!    JSON response line.
//! 3. **Native messaging** – `flowtransfer --native-messaging` speaks the
//!    Chrome/Firefox native-messaging framing on stdin/stdout and forwards to
//!    the socket, so a WebExtension can hand off downloads.
//!
//! See `docs/browser-integration.md` for the full specification.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct IpcRequest {
    /// "add" | "show" | "ping" | "pause-all" | "resume-all"
    pub action: String,
    pub url: Option<String>,
    pub filename: Option<String>,
    pub dir: Option<String>,
    pub referrer: Option<String>,
    pub cookies: Option<String>,
    pub user_agent: Option<String>,
    pub headers: HashMap<String, String>,
    /// "auto" | "http" | "media"
    pub mode: Option<String>,
    pub checksum: Option<String>,
    pub proxy: Option<String>,
    /// If true, open the Add dialog pre-filled instead of enqueuing silently.
    pub interactive: bool,
    /// Extension/tab title – used as fallback filename for media.
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct IpcResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

pub fn socket_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join("flowtransfer.sock");
    }
    let uid = unsafe_uid();
    std::env::temp_dir().join(format!("flowtransfer-{uid}.sock"))
}

fn unsafe_uid() -> u32 {
    std::fs::metadata("/proc/self").map(|m| {
        use std::os::unix::fs::MetadataExt;
        m.uid()
    }).unwrap_or(0)
}

/// Parse `flowtransfer://add?url=...` style URIs.
pub fn parse_scheme_url(s: &str) -> Option<IpcRequest> {
    let u = url::Url::parse(s.trim()).ok()?;
    if u.scheme() != "flowtransfer" {
        return None;
    }
    let action = u.host_str().unwrap_or("add").to_string();
    let mut req = IpcRequest { action, ..Default::default() };
    for (k, v) in u.query_pairs() {
        let v = v.into_owned();
        match k.as_ref() {
            "url" => req.url = Some(v),
            "filename" => req.filename = Some(v),
            "dir" => req.dir = Some(v),
            "referrer" | "referer" => req.referrer = Some(v),
            "cookies" => req.cookies = Some(v),
            "mode" => req.mode = Some(v),
            "checksum" => req.checksum = Some(v),
            "proxy" => req.proxy = Some(v),
            "title" => req.title = Some(v),
            "interactive" => req.interactive = v == "1" || v == "true",
            _ => {}
        }
    }
    Some(req)
}

/// Convert any command-line argument into a request: plain URLs, local
/// paths and `flowtransfer://` URIs are all accepted.
pub fn request_from_arg(arg: &str) -> Option<IpcRequest> {
    if let Some(r) = parse_scheme_url(arg) {
        return Some(r);
    }
    if crate::util::looks_like_url(arg) || std::path::Path::new(arg).is_file() {
        return Some(IpcRequest { action: "add".into(), url: Some(arg.to_string()), ..Default::default() });
    }
    None
}

/// Blocking server loop; run on its own thread. Each accepted request is
/// forwarded to the UI which replies through the provided oneshot.
pub fn serve(tx: async_channel::Sender<(IpcRequest, std::sync::mpsc::Sender<IpcResponse>)>) -> Result<()> {
    let path = socket_path();
    // Stale socket from a crashed instance?
    if path.exists() {
        if UnixStream::connect(&path).is_ok() {
            return Err(anyhow!("another instance owns the socket"));
        }
        let _ = std::fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path).context("bind IPC socket")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut line = String::new();
            while reader.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
                let resp = match serde_json::from_str::<IpcRequest>(line.trim()) {
                    Ok(req) if req.action == "ping" => IpcResponse { ok: true, version: Some(env!("CARGO_PKG_VERSION").into()), ..Default::default() },
                    Ok(req) => {
                        let (rtx, rrx) = std::sync::mpsc::channel();
                        if tx.send_blocking((req, rtx)).is_err() {
                            IpcResponse { ok: false, error: Some("application shutting down".into()), ..Default::default() }
                        } else {
                            rrx.recv_timeout(std::time::Duration::from_secs(30))
                                .unwrap_or(IpcResponse { ok: false, error: Some("timeout".into()), ..Default::default() })
                        }
                    }
                    Err(e) => IpcResponse { ok: false, error: Some(format!("invalid request: {e}")), ..Default::default() },
                };
                let mut body = serde_json::to_string(&resp).unwrap_or_default();
                body.push('\n');
                if stream.write_all(body.as_bytes()).is_err() {
                    break;
                }
                line.clear();
            }
        });
    }
    Ok(())
}

/// Client side: send one request to a running instance.
pub fn send(req: &IpcRequest) -> Result<IpcResponse> {
    let mut stream = UnixStream::connect(socket_path()).context("FlowTransfer is not running")?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
    let mut body = serde_json::to_string(req)?;
    body.push('\n');
    stream.write_all(body.as_bytes())?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    Ok(serde_json::from_str(line.trim())?)
}

/// Chrome/Firefox native messaging host loop: 4-byte little-endian length
/// prefixed JSON on stdin/stdout. Forwards each message to the socket.
pub fn native_messaging_loop() -> Result<()> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    loop {
        let mut len_buf = [0u8; 4];
        if input.read_exact(&mut len_buf).is_err() {
            return Ok(()); // browser closed the port
        }
        let len = u32::from_le_bytes(len_buf) as usize;
        if len > 1024 * 1024 {
            return Err(anyhow!("message too large"));
        }
        let mut buf = vec![0u8; len];
        input.read_exact(&mut buf)?;
        let resp = match serde_json::from_slice::<IpcRequest>(&buf) {
            Ok(req) => match send(&req) {
                Ok(r) => r,
                Err(e) => {
                    // Try to launch the app and retry once.
                    let _ = std::process::Command::new("flowtransfer").arg("--gapplication-service").spawn();
                    std::thread::sleep(std::time::Duration::from_millis(1500));
                    send(&req).unwrap_or(IpcResponse { ok: false, error: Some(format!("{e:#}")), ..Default::default() })
                }
            },
            Err(e) => IpcResponse { ok: false, error: Some(format!("invalid request: {e}")), ..Default::default() },
        };
        let out = serde_json::to_vec(&resp)?;
        output.write_all(&(out.len() as u32).to_le_bytes())?;
        output.write_all(&out)?;
        output.flush()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_scheme() {
        let r = parse_scheme_url("flowtransfer://add?url=https%3A%2F%2Fexample.com%2Fa.zip&filename=b.zip&mode=http&interactive=1").unwrap();
        assert_eq!(r.action, "add");
        assert_eq!(r.url.as_deref(), Some("https://example.com/a.zip"));
        assert_eq!(r.filename.as_deref(), Some("b.zip"));
        assert!(r.interactive);
        assert!(parse_scheme_url("https://example.com").is_none());
        assert_eq!(request_from_arg("https://example.com/x").unwrap().url.as_deref(), Some("https://example.com/x"));
        assert!(request_from_arg("nonsense").is_none());
    }

    #[test]
    fn json_shape() {
        let r: IpcRequest = serde_json::from_str(r#"{"action":"add","url":"https://x/y","headers":{"Cookie":"a=b"}}"#).unwrap();
        assert_eq!(r.headers.get("Cookie").unwrap(), "a=b");
        let resp = serde_json::to_string(&IpcResponse { ok: true, id: Some("1".into()), ..Default::default() }).unwrap();
        assert_eq!(resp, r#"{"ok":true,"id":"1"}"#);
    }

    #[test]
    fn socket_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", dir.path());
        let (tx, rx) = async_channel::unbounded::<(IpcRequest, std::sync::mpsc::Sender<IpcResponse>)>();
        std::thread::spawn(move || serve(tx));
        std::thread::spawn(move || {
            while let Ok((req, reply)) = rx.recv_blocking() {
                let _ = reply.send(IpcResponse { ok: true, id: Some(req.url.unwrap_or_default()), ..Default::default() });
            }
        });
        // wait for bind
        for _ in 0..50 {
            if socket_path().exists() { break; }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let ping = send(&IpcRequest { action: "ping".into(), ..Default::default() }).unwrap();
        assert!(ping.ok && ping.version.is_some());
        let add = send(&IpcRequest { action: "add".into(), url: Some("https://x/y".into()), ..Default::default() }).unwrap();
        assert_eq!(add.id.as_deref(), Some("https://x/y"));
    }
}
