//! Admin token for superbirdd's privileged HTTP/WebSocket endpoints.
//!
//! On the device superbirdd listens on all interfaces (USB networking, the phone's hotspot,
//! a USB Wi-Fi dongle), so installing apps or OTA images, driving the shell, and reading app
//! config must not be open to anyone on those networks. Every privileged endpoint requires
//! `Authorization: Bearer <token>`.
//!
//! Token source, in order:
//! 1. `SUPERBIRD_ADMIN_TOKEN` (or the older `SUPERBIRD_INSTALL_TOKEN`).
//! 2. `SUPERBIRD_AUTH=off` disables auth entirely (host dev only; logged loudly).
//! 3. Otherwise `<state dir>/admin-token`, generated on first start (mode 0600).
//!
//! The shell reads the same file to connect; the CLI reads it for `localhost`; the device
//! owner receives it once from the setup page after first-boot setup.

use std::path::{Path, PathBuf};

use tracing::{info, warn};

pub const TOKEN_FILE: &str = "admin-token";

/// Where daemon state lives: next to an `apps` dir (`/var/lib/thingos` on device, `./data`
/// in host dev); any other apps dir (e.g. a test temp dir) keeps state inside it.
pub fn state_dir(apps_dir: &Path) -> PathBuf {
    match (apps_dir.file_name(), apps_dir.parent()) {
        (Some(name), Some(parent)) if name == "apps" => parent.to_path_buf(),
        _ => apps_dir.to_path_buf(),
    }
}

/// 32 random bytes, hex-encoded.
pub fn new_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Reads the token at `path`, creating it (0600) on first use.
pub fn load_or_create(path: &Path) -> std::io::Result<String> {
    if let Ok(existing) = std::fs::read_to_string(path) {
        let t = existing.trim().to_string();
        if t.len() >= 32 {
            return Ok(t);
        }
        warn!(path = %path.display(), "Admin token file is too short; regenerating");
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let token = new_token();
    let tmp = path.with_extension("tmp");
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(token.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    info!(path = %path.display(), "Generated admin token");
    Ok(token)
}

/// Resolves the admin token for this run (see module docs). `None` means auth is disabled.
pub fn resolve(apps_dir: &Path) -> Option<String> {
    let from_env = std::env::var("SUPERBIRD_ADMIN_TOKEN")
        .or_else(|_| std::env::var("SUPERBIRD_INSTALL_TOKEN"))
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    if from_env.is_some() {
        return from_env;
    }
    if matches!(std::env::var("SUPERBIRD_AUTH").as_deref(), Ok("off")) {
        warn!("SUPERBIRD_AUTH=off: privileged endpoints are open to anyone who can reach this port");
        return None;
    }
    let path = state_dir(apps_dir).join(TOKEN_FILE);
    match load_or_create(&path) {
        Ok(t) => Some(t),
        Err(err) => {
            // Never fall back to "open": an unreadable token file locks admin endpoints
            // instead (a random token nobody knows).
            warn!(%err, path = %path.display(), "Cannot read or create admin token; admin endpoints locked");
            Some(new_token())
        }
    }
}

/// Constant-time check of an `Authorization` header value against `expected`.
pub fn bearer_matches(expected: &str, header: Option<&str>) -> bool {
    let provided = header.and_then(|v| v.strip_prefix("Bearer ")).unwrap_or("").trim();
    provided.len() == expected.len()
        && provided
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_dir_rules() {
        assert_eq!(state_dir(Path::new("/var/lib/thingos/apps")), PathBuf::from("/var/lib/thingos"));
        assert_eq!(state_dir(Path::new("./data/apps")), PathBuf::from("./data"));
        assert_eq!(state_dir(Path::new("/tmp/superbirdd-test-1")), PathBuf::from("/tmp/superbirdd-test-1"));
    }

    #[test]
    fn token_file_is_created_once_and_private() {
        let dir = std::env::temp_dir().join(format!("thingos-auth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(TOKEN_FILE);
        let first = load_or_create(&path).unwrap();
        assert_eq!(first.len(), 64);
        assert_eq!(load_or_create(&path).unwrap(), first, "stable across restarts");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        std::fs::write(&path, "short").unwrap();
        assert_ne!(load_or_create(&path).unwrap(), "short", "weak tokens are replaced");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bearer_header_check() {
        let t = "a".repeat(64);
        assert!(bearer_matches(&t, Some(&format!("Bearer {t}"))));
        assert!(!bearer_matches(&t, Some(&format!("Bearer {}", "b".repeat(64)))));
        assert!(!bearer_matches(&t, Some(&t)), "scheme is required");
        assert!(!bearer_matches(&t, None));
    }
}
