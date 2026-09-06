//! Small shared helpers: filename detection, formatting, safe file operations.

use std::path::{Path, PathBuf};

pub const PART_EXT: &str = "ftpart";
pub const META_EXT: &str = "ftmeta";

/// Extract a sensible filename from a URL path, ignoring query strings.
pub fn filename_from_url(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let last = parsed.path_segments()?.filter(|s| !s.is_empty()).last()?;
    let decoded = percent_encoding::percent_decode_str(last).decode_utf8_lossy().to_string();
    let cleaned = sanitize_filename(&decoded);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Parse `Content-Disposition` for `filename*=` (RFC 5987) or `filename=`.
pub fn filename_from_content_disposition(header: &str) -> Option<String> {
    for part in header.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix("filename*=") {
            // filename*=UTF-8''name%20here
            let rest = rest.trim_matches('"');
            let value = rest.splitn(3, '\'').nth(2).unwrap_or(rest);
            let decoded = percent_encoding::percent_decode_str(value).decode_utf8_lossy();
            let s = sanitize_filename(&decoded);
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    for part in header.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix("filename=") {
            let s = sanitize_filename(rest.trim_matches('"'));
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

/// Remove path separators and control characters; cap length.
pub fn sanitize_filename(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = out.trim().trim_matches('.').to_string();
    out = trimmed;
    if out.len() > 200 {
        out.truncate(200);
    }
    out
}

/// Path for the in-progress temporary file.
pub fn part_path(final_path: &Path) -> PathBuf {
    let mut s = final_path.as_os_str().to_owned();
    s.push(".");
    s.push(PART_EXT);
    PathBuf::from(s)
}

/// Path for the segment metadata sidecar.
pub fn meta_path(final_path: &Path) -> PathBuf {
    let mut s = final_path.as_os_str().to_owned();
    s.push(".");
    s.push(META_EXT);
    PathBuf::from(s)
}

/// Produce `name (1).ext`, `name (2).ext` … until a free path is found.
pub fn unique_path(path: &Path) -> PathBuf {
    if !path.exists() && !part_path(path).exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = path.extension().and_then(|s| s.to_str());
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    for i in 1..10_000 {
        let candidate = match ext {
            Some(e) => dir.join(format!("{stem} ({i}).{e}")),
            None => dir.join(format!("{stem} ({i})")),
        };
        if !candidate.exists() && !part_path(&candidate).exists() {
            return candidate;
        }
    }
    path.to_path_buf()
}

/// Normalise a URL for duplicate detection: lowercase host, strip fragment and
/// common tracking params, drop trailing slash.
pub fn normalize_url(raw: &str) -> String {
    let Ok(mut u) = url::Url::parse(raw.trim()) else {
        return raw.trim().to_lowercase();
    };
    u.set_fragment(None);
    let keep: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| {
            let k = k.to_lowercase();
            !(k.starts_with("utm_") || k == "fbclid" || k == "gclid" || k == "ref")
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if keep.is_empty() {
        u.set_query(None);
    } else {
        let q: Vec<String> = keep.iter().map(|(k, v)| format!("{k}={v}")).collect();
        u.set_query(Some(&q.join("&")));
    }
    let mut s = u.to_string();
    while s.ends_with('/') && s.len() > 8 {
        s.pop();
    }
    s
}

/// Cheap heuristic: does this look like a URL we can handle?
pub fn looks_like_url(s: &str) -> bool {
    let s = s.trim();
    if s.len() < 8 || s.contains('\n') || s.contains(' ') {
        return false;
    }
    (s.starts_with("http://") || s.starts_with("https://") || s.starts_with("ftp://"))
        && url::Url::parse(s).is_ok()
}

/// Hosts / patterns which should default to media (yt-dlp) mode.
pub fn is_probably_media_url(s: &str) -> bool {
    let Ok(u) = url::Url::parse(s) else { return false };
    let host = u.host_str().unwrap_or("").to_lowercase();
    const MEDIA_HOSTS: &[&str] = &[
        "youtube.com",
        "youtu.be",
        "vimeo.com",
        "twitch.tv",
        "soundcloud.com",
        "bandcamp.com",
        "dailymotion.com",
        "tiktok.com",
        "twitter.com",
        "x.com",
        "instagram.com",
        "facebook.com",
        "reddit.com",
        "bilibili.com",
        "odysee.com",
        "rumble.com",
        "peertube",
        "nicovideo.jp",
        "ted.com",
        "arte.tv",
        "mediathek",
    ];
    MEDIA_HOSTS.iter().any(|h| host == *h || host.ends_with(&format!(".{h}")) || host.contains(h))
}

pub fn format_bytes(b: u64) -> String {
    humansize::format_size(b, humansize::BINARY)
}

pub fn format_speed(bps: f64) -> String {
    if bps < 1.0 {
        return "0 B/s".into();
    }
    format!("{}/s", humansize::format_size(bps as u64, humansize::BINARY))
}

pub fn format_eta(secs: Option<u64>) -> String {
    match secs {
        None => "—".into(),
        Some(s) if s < 60 => format!("{s}s"),
        Some(s) if s < 3600 => format!("{}m {}s", s / 60, s % 60),
        Some(s) if s < 86_400 => format!("{}h {}m", s / 3600, (s % 3600) / 60),
        Some(s) => format!("{}d {}h", s / 86_400, (s % 86_400) / 3600),
    }
}

pub fn format_duration(secs: u64) -> String {
    format_eta(Some(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_detection() {
        assert_eq!(
            filename_from_url("https://a.b/c/d/archlinux.iso?x=1#f").as_deref(),
            Some("archlinux.iso")
        );
        assert_eq!(filename_from_url("https://a.b/"), None);
        assert_eq!(
            filename_from_content_disposition("attachment; filename=\"report.pdf\"").as_deref(),
            Some("report.pdf")
        );
        assert_eq!(
            filename_from_content_disposition("attachment; filename*=UTF-8''na%C3%AFve%20file.txt")
                .as_deref(),
            Some("naïve file.txt")
        );
    }

    #[test]
    fn sanitize() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(sanitize_filename("  hello.txt  "), "hello.txt");
    }

    #[test]
    fn url_normalization() {
        assert_eq!(
            normalize_url("HTTPS://Example.com/a/?utm_source=x&id=2#frag"),
            "https://example.com/a/?id=2"
        );
        assert_eq!(normalize_url("https://example.com/a/"), "https://example.com/a");
        assert!(looks_like_url("https://example.com/file.zip"));
        assert!(!looks_like_url("hello world"));
        assert!(is_probably_media_url("https://www.youtube.com/watch?v=abc"));
        assert!(!is_probably_media_url("https://kernel.org/linux.tar.xz"));
    }

    #[test]
    fn part_paths() {
        let p = Path::new("/tmp/file.iso");
        assert_eq!(part_path(p), PathBuf::from("/tmp/file.iso.ftpart"));
        assert_eq!(meta_path(p), PathBuf::from("/tmp/file.iso.ftmeta"));
    }

    #[test]
    fn formatting() {
        assert_eq!(format_eta(Some(65)), "1m 5s");
        assert_eq!(format_eta(None), "—");
        assert_eq!(format_speed(0.0), "0 B/s");
    }
}
