//! Streaming checksum computation (constant memory).

use crate::model::ChecksumAlgo;
use anyhow::Result;
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

const BUF: usize = 1024 * 1024;

pub fn compute(path: &Path, algo: ChecksumAlgo) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut buf = vec![0u8; BUF];
    macro_rules! run {
        ($hasher:expr) => {{
            let mut h = $hasher;
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
            }
            Ok(hex::encode(h.finalize()))
        }};
    }
    match algo {
        ChecksumAlgo::Sha256 => run!(Sha256::new()),
        ChecksumAlgo::Sha1 => run!(Sha1::new()),
        ChecksumAlgo::Md5 => run!(Md5::new()),
    }
}

/// Parse user input like `sha256:abc…`, `abc…` or a `.sha256sum` line.
pub fn parse_user_checksum(input: &str) -> Option<crate::model::Checksum> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let (algo, digest) = if let Some((a, d)) = s.split_once(':') {
        let algo = match a.trim().to_lowercase().as_str() {
            "sha256" | "sha-256" => ChecksumAlgo::Sha256,
            "sha1" | "sha-1" => ChecksumAlgo::Sha1,
            "md5" => ChecksumAlgo::Md5,
            _ => return None,
        };
        (algo, d.trim().to_string())
    } else {
        // "digest  filename" lines from *sum tools
        let digest = s.split_whitespace().next()?.to_string();
        (ChecksumAlgo::guess(&digest)?, digest)
    };
    if !digest.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(crate::model::Checksum { algo, expected: digest.to_lowercase() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_digests() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("hello.txt");
        std::fs::write(&p, b"hello").unwrap();
        assert_eq!(compute(&p, ChecksumAlgo::Sha256).unwrap(), "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824");
        assert_eq!(compute(&p, ChecksumAlgo::Sha1).unwrap(), "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d");
        assert_eq!(compute(&p, ChecksumAlgo::Md5).unwrap(), "5d41402abc4b2a76b9719d911017c592");
    }

    #[test]
    fn parse_input() {
        let c = parse_user_checksum("md5:5D41402ABC4B2A76B9719D911017C592").unwrap();
        assert_eq!(c.algo, ChecksumAlgo::Md5);
        let c = parse_user_checksum("aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d  hello.txt").unwrap();
        assert_eq!(c.algo, ChecksumAlgo::Sha1);
        assert!(parse_user_checksum("zz").is_none());
    }
}
