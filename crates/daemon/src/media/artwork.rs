//! Local cache for album artwork so the native shell can draw it.
//!
//! Sources report artwork as a URL (Spotify Web API returns HTTPS image URLs). Slint loads
//! images from files, so `superbirdd` downloads each URL once into a small on-disk cache
//! and hands the shell the file path in `MediaState::artwork_file`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tracing::{debug, warn};

/// Largest artwork we accept. Spotify's 300 px JPEGs are ~30 KB.
const MAX_BYTES: usize = 2 * 1024 * 1024;
/// Files kept on disk; older ones are pruned.
const MAX_FILES: usize = 24;

pub struct ArtworkCache {
    dir: PathBuf,
    http: reqwest::Client,
}

/// Image format sniffed from magic bytes. Slint picks its decoder by file extension.
fn sniff_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

fn cache_key(url: &str) -> String {
    hex::encode(&Sha256::digest(url.as_bytes())[..16])
}

impl ArtworkCache {
    pub fn new(dir: PathBuf) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap_or_default();
        Self { dir, http }
    }

    fn existing(&self, key: &str) -> Option<PathBuf> {
        ["jpg", "png", "webp"]
            .iter()
            .map(|ext| self.dir.join(format!("{key}.{ext}")))
            .find(|p| p.is_file())
    }

    /// Returns a local file for `url`, downloading it on first use. Non-HTTP(S) values,
    /// oversized or non-image responses, and network errors all yield `None` (the shell
    /// then shows its placeholder).
    pub async fn localize(&self, url: &str) -> Option<PathBuf> {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return None;
        }
        let key = cache_key(url);
        if let Some(path) = self.existing(&key) {
            return Some(path);
        }

        let resp = match self.http.get(url).send().await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                debug!(status = %r.status(), "Artwork fetch rejected");
                return None;
            }
            Err(err) => {
                debug!(%err, "Artwork fetch failed");
                return None;
            }
        };
        if resp.content_length().is_some_and(|n| n as usize > MAX_BYTES) {
            return None;
        }
        let bytes = resp.bytes().await.ok()?;
        if bytes.len() > MAX_BYTES {
            return None;
        }
        let ext = sniff_extension(&bytes)?;
        self.store(&key, ext, &bytes).await
    }

    async fn store(&self, key: &str, ext: &str, bytes: &[u8]) -> Option<PathBuf> {
        if let Err(err) = tokio::fs::create_dir_all(&self.dir).await {
            warn!(%err, dir = %self.dir.display(), "Cannot create artwork cache dir");
            return None;
        }
        let path = self.dir.join(format!("{key}.{ext}"));
        let tmp = self.dir.join(format!(".{key}.tmp"));
        tokio::fs::write(&tmp, bytes).await.ok()?;
        tokio::fs::rename(&tmp, &path).await.ok()?;
        prune(&self.dir, MAX_FILES);
        Some(path)
    }
}

/// Keeps only the `keep` most recently modified cache files.
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in files.into_iter().skip(keep) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_common_image_formats() {
        assert_eq!(sniff_extension(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(sniff_extension(b"\x89PNG\r\n\x1a\n...."), Some("png"));
        assert_eq!(sniff_extension(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(sniff_extension(b"<html>"), None);
    }

    #[tokio::test]
    async fn ignores_non_http_values_and_reuses_cached_files() {
        let dir = std::env::temp_dir().join(format!("thingos-art-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache = ArtworkCache::new(dir.clone());
        assert_eq!(cache.localize("/etc/passwd").await, None);
        assert_eq!(cache.localize("file:///etc/passwd").await, None);

        // A previously stored file is returned without any network access.
        let url = "https://i.scdn.co/image/abc";
        let stored = cache.store(&cache_key(url), "jpg", &[0xFF, 0xD8, 0xFF]).await.unwrap();
        assert_eq!(cache.localize(url).await, Some(stored));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prune_keeps_newest_files() {
        let dir = std::env::temp_dir().join(format!("thingos-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..5 {
            std::fs::write(dir.join(format!("{i}.jpg")), b"x").unwrap();
            std::thread::sleep(Duration::from_millis(15));
        }
        prune(&dir, 2);
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["3.jpg", "4.jpg"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
