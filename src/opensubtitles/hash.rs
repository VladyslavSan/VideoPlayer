//! OpenSubtitles' hash of a video file, which finds the subtitles made for
//! that very file: the file's size plus the sum of its first and last
//! 64 KiB, read as little-endian 64-bit numbers (wrapping), written as 16
//! hex digits. A file on a server is hashed from those two pieces alone.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use ureq::Agent;

/// How much of each end is read.
const CHUNK: u64 = 64 * 1024;

/// The hash of a file of `size` bytes from its first and last `CHUNK`.
pub fn compute(size: u64, head: &[u8], tail: &[u8]) -> String {
    let sum = |bytes: &[u8]| {
        let (words, _) = bytes.as_chunks::<8>();
        words.iter().fold(0u64, |sum, word| {
            sum.wrapping_add(u64::from_le_bytes(*word))
        })
    };
    let hash = size.wrapping_add(sum(head)).wrapping_add(sum(tail));
    format!("{hash:016x}")
}

/// The hash of a file on this computer; None for one too small to have one.
pub fn of_file(path: &Path) -> Result<Option<String>> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let size = file.metadata()?.len();
    if size < CHUNK {
        return Ok(None);
    }
    let mut head = vec![0; CHUNK as usize];
    file.read_exact(&mut head)?;
    let mut tail = vec![0; CHUNK as usize];
    file.seek(SeekFrom::Start(size - CHUNK))?;
    file.read_exact(&mut tail)?;
    Ok(Some(compute(size, &head, &tail)))
}

/// The file's size from a `Content-Range` ("bytes 0-65535/734003200").
fn total_size(content_range: &str) -> Option<u64> {
    content_range.rsplit('/').next()?.trim().parse().ok()
}

/// The hash of a file on a server that serves parts of it (`Range`), with
/// `header` ("Name: value") on each request; None for one too small.
pub fn of_web(url: &str, header: Option<&str>) -> Result<Option<String>> {
    let agent = crate::net::agent(
        Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .build(),
    );
    let header = header.and_then(|h| h.split_once(':'));
    let part = |from: u64, to: u64| -> Result<(Vec<u8>, Option<u64>)> {
        let mut request = agent.get(url).header("Range", format!("bytes={from}-{to}"));
        if let Some((name, value)) = header {
            request = request.header(name.trim(), value.trim());
        }
        let mut response = request.call().context("asking for part of the video")?;
        if response.status().as_u16() != 206 {
            bail!(
                "the server doesn't send parts of the video ({})",
                response.status()
            );
        }
        let size = response
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(total_size);
        let bytes = response
            .body_mut()
            .with_config()
            // A server may send more than asked for; it's cut off after.
            .limit(4 * CHUNK)
            .read_to_vec()
            .context("reading part of the video")?;
        Ok((bytes, size))
    };
    let (head, size) = part(0, CHUNK - 1)?;
    let size = size.context("the server didn't say how big the video is")?;
    if size < CHUNK {
        return Ok(None);
    }
    let (tail, _) = part(size - CHUNK, size - 1)?;
    let (Some(head), Some(tail)) = (head.get(..CHUNK as usize), tail.get(..CHUNK as usize)) else {
        bail!("the server sent less of the video than asked for");
    };
    Ok(Some(compute(size, head, tail)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hash_is_the_size_plus_both_ends() {
        let head = [1u8, 0, 0, 0, 0, 0, 0, 0].repeat(CHUNK as usize / 8);
        let tail = [2u8, 0, 0, 0, 0, 0, 0, 0].repeat(CHUNK as usize / 8);
        // 8192 words of 1, 8192 of 2: 24576, plus the size.
        assert_eq!(
            compute(1000, &head, &tail),
            format!("{:016x}", 24576 + 1000)
        );
        // Sums wrap around.
        let full = [0xffu8; 8].repeat(CHUNK as usize / 8);
        assert_eq!(
            compute(1, &full, &[]),
            format!("{:016x}", 1u64.wrapping_sub(8192))
        );
    }

    #[test]
    fn a_file_is_hashed_from_its_ends() {
        let dir = std::env::temp_dir().join(format!("vp-hash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("video.mkv");
        let mut bytes = vec![0u8; 3 * CHUNK as usize];
        bytes[0] = 5;
        let last = bytes.len() - 8;
        bytes[last] = 7;
        std::fs::write(&path, &bytes).unwrap();
        let expected = format!("{:016x}", 3 * CHUNK + 5 + 7);
        assert_eq!(of_file(&path).unwrap(), Some(expected));
        std::fs::write(&path, b"tiny").unwrap();
        assert_eq!(of_file(&path).unwrap(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_size_comes_from_the_content_range() {
        assert_eq!(total_size("bytes 0-65535/734003200"), Some(734003200));
        assert_eq!(total_size("bytes 0-65535/*"), None);
    }
}
