use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use superbird_protocol::AppManifest;
use tracing::info;
use uuid::Uuid;
use zip::ZipArchive;

/// Hard caps that protect the 512 MB device from hostile or broken bundles (zip bombs etc).
pub const MAX_BUNDLE_FILES: usize = 2_048;
pub const MAX_UNPACKED_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct InstallOutcome {
    pub manifest: AppManifest,
    pub sha256: String,
    pub files: usize,
    pub unpacked_bytes: u64,
    /// `true` when an older copy of the same app id was replaced (hot re-install).
    pub replaced: bool,
}

/// Verifies and unpacks `.ctapp` bundles into `<apps_dir>/<uuid>/`.
pub struct AppInstaller {
    apps_dir: PathBuf,
}

impl AppInstaller {
    pub fn new(apps_dir: impl Into<PathBuf>) -> Self {
        Self {
            apps_dir: apps_dir.into(),
        }
    }

    pub fn app_dir(&self, app_id: Uuid) -> PathBuf {
        self.apps_dir.join(app_id.to_string())
    }

    pub fn list_installed(&self) -> Result<Vec<AppManifest>> {
        let mut manifests = Vec::new();
        if !self.apps_dir.exists() {
            return Ok(manifests);
        }
        for entry in fs::read_dir(&self.apps_dir)? {
            let entry = entry?;
            // Skip staging / trash directories from in-flight installs.
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path().join("manifest.json");
            if path.is_file() {
                let raw = fs::read_to_string(&path)?;
                if let Ok(manifest) = serde_json::from_str::<AppManifest>(&raw) {
                    manifests.push(manifest);
                }
            }
        }
        manifests.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(manifests)
    }

    #[allow(dead_code)]
    pub fn install_bundle(&self, ctapp_path: &Path, expected_sha256: Option<&str>) -> Result<InstallOutcome> {
        let mut file = File::open(ctapp_path)
            .with_context(|| format!("cannot open {}", ctapp_path.display()))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        self.install_bytes(&bytes, expected_sha256)
    }

    /// Verifies, validates and atomically installs an in-memory `.ctapp` archive.
    ///
    /// The bundle is unpacked into a hidden staging directory first and only swapped into
    /// `<apps_dir>/<uuid>/` once every entry was extracted, so a failed upload never leaves a
    /// half-installed app behind and the previous version stays live until the swap.
    pub fn install_bytes(&self, bytes: &[u8], expected_sha256: Option<&str>) -> Result<InstallOutcome> {
        let digest = hex::encode(Sha256::digest(bytes));
        if let Some(expected) = expected_sha256 {
            if !digest.eq_ignore_ascii_case(expected.trim()) {
                bail!("SHA-256 mismatch: expected {expected}, got {digest}");
            }
        }

        let mut archive =
            ZipArchive::new(io::Cursor::new(bytes)).context("invalid .ctapp zip archive")?;
        if archive.len() > MAX_BUNDLE_FILES {
            bail!("bundle has {} entries (max {MAX_BUNDLE_FILES})", archive.len());
        }

        let manifest: AppManifest = {
            let mut mf = archive
                .by_name("manifest.json")
                .context(".ctapp missing manifest.json")?;
            let mut raw = String::new();
            mf.read_to_string(&mut raw)?;
            serde_json::from_str(&raw).context("invalid manifest.json schema")?
        };

        let mut entries = Vec::with_capacity(archive.len());
        let mut unpacked: u64 = 0;
        for i in 0..archive.len() {
            let entry = archive.by_index(i)?;
            let Some(enclosed) = entry.enclosed_name() else {
                bail!("unsafe path inside .ctapp archive: {}", entry.name());
            };
            unpacked = unpacked.saturating_add(entry.size());
            if !entry.is_dir() {
                entries.push(enclosed);
            }
        }
        if unpacked > MAX_UNPACKED_BYTES {
            bail!("bundle unpacks to {unpacked} bytes (max {MAX_UNPACKED_BYTES})");
        }
        validate_manifest(&manifest, &entries)?;

        fs::create_dir_all(&self.apps_dir)
            .with_context(|| format!("cannot create {}", self.apps_dir.display()))?;
        let staging = self.apps_dir.join(format!(".staging-{}", Uuid::now_v7()));
        let result = extract_all(&mut archive, &staging);
        if let Err(err) = result {
            let _ = fs::remove_dir_all(&staging);
            return Err(err);
        }

        let target_dir = self.app_dir(manifest.id);
        let replaced = target_dir.exists();
        if replaced {
            let trash = self.apps_dir.join(format!(".trash-{}", Uuid::now_v7()));
            fs::rename(&target_dir, &trash)?;
            if let Err(err) = fs::rename(&staging, &target_dir) {
                // Roll back so the previous version keeps working.
                let _ = fs::rename(&trash, &target_dir);
                let _ = fs::remove_dir_all(&staging);
                return Err(err).context("failed to activate new app version");
            }
            let _ = fs::remove_dir_all(&trash);
        } else {
            fs::rename(&staging, &target_dir)?;
        }

        info!(id = %manifest.id, name = %manifest.name, version = %manifest.version, sha256 = %digest, replaced, "Installed .ctapp");
        Ok(InstallOutcome {
            manifest,
            sha256: digest,
            files: entries.len(),
            unpacked_bytes: unpacked,
            replaced,
        })
    }

    /// Removes an installed app. Returns `false` if it was not installed.
    pub fn uninstall(&self, app_id: Uuid) -> Result<bool> {
        let dir = self.app_dir(app_id);
        if !dir.exists() {
            return Ok(false);
        }
        fs::remove_dir_all(&dir).with_context(|| format!("failed removing {}", dir.display()))?;
        info!(%app_id, "Uninstalled app");
        Ok(true)
    }
}

fn extract_all(archive: &mut ZipArchive<io::Cursor<&[u8]>>, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(enclosed) = entry.enclosed_name() else {
            bail!("unsafe path inside .ctapp archive");
        };
        let out_path = dest.join(enclosed);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_file = File::create(&out_path)?;
            io::copy(&mut entry, &mut out_file)?;
        }
    }
    Ok(())
}

fn validate_manifest(manifest: &AppManifest, files: &[PathBuf]) -> Result<()> {
    let has = |rel: &str| match safe_relative(rel) {
        Some(p) => files.iter().any(|f| *f == p),
        None => false,
    };
    if manifest.id.is_nil() {
        bail!("manifest.id must be a non-nil UUID");
    }
    if manifest.name.trim().is_empty() {
        bail!("manifest.name must not be empty");
    }
    if manifest.version.trim().is_empty() {
        bail!("manifest.version must not be empty");
    }
    if let Some(app) = &manifest.app {
        if !has(&app.entry) {
            bail!("app entry `{}` is missing from the bundle", app.entry);
        }
    }
    let mut seen = std::collections::HashSet::new();
    for w in &manifest.widgets {
        if !seen.insert(w.id.as_str()) {
            bail!("duplicate widget id `{}`", w.id);
        }
        if w.sizes.is_empty() {
            bail!("widget `{}` must declare at least one size", w.id);
        }
        if !has(&w.entry) {
            bail!("widget `{}` entry `{}` is missing from the bundle", w.id, w.entry);
        }
    }
    if manifest.app.is_none() && manifest.widgets.is_empty() {
        bail!("manifest must declare an `app` entry and/or at least one widget");
    }
    Ok(())
}

/// Normalizes a bundle-relative path, rejecting absolute paths and `..` traversal.
pub fn safe_relative(rel: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    pub const TEST_APP_ID: &str = "019a4f12-8b3c-7000-8000-0000000000aa";

    pub fn manifest_json() -> String {
        format!(
            r#"{{
                "id": "{TEST_APP_ID}",
                "name": "Test App",
                "version": "1.2.3",
                "icon": "assets/icon.png",
                "app": {{ "entry": "app/index.html" }},
                "widgets": [{{ "id": "w", "title": "W", "entry": "widgets/w.js", "sizes": ["3x1"] }}]
            }}"#
        )
    }

    pub fn build_zip(files: &[(&str, &str)]) -> Vec<u8> {
        let mut buf = io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            for (name, body) in files {
                zip.start_file(*name, SimpleFileOptions::default()).unwrap();
                zip.write_all(body.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    pub fn valid_bundle() -> Vec<u8> {
        let manifest = manifest_json();
        build_zip(&[
            ("manifest.json", &manifest),
            ("app/index.html", "<h1>hi</h1>"),
            (
                "widgets/w.js",
                r#"globalThis.renderWidget = (s, size) => ({ type: "text", value: "v" + (s.n || 1) });"#,
            ),
        ])
    }

    pub fn temp_apps_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("superbirdd-test-{}", Uuid::now_v7()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn installs_and_reinstalls_atomically() {
        let dir = temp_apps_dir();
        let installer = AppInstaller::new(&dir);
        let bytes = valid_bundle();
        let sha = hex::encode(Sha256::digest(&bytes));

        let first = installer.install_bytes(&bytes, Some(&sha)).unwrap();
        assert!(!first.replaced);
        assert_eq!(first.manifest.version, "1.2.3");
        let second = installer.install_bytes(&bytes, None).unwrap();
        assert!(second.replaced);

        let listed = installer.list_installed().unwrap();
        assert_eq!(listed.len(), 1);
        assert!(dir.join(TEST_APP_ID).join("widgets/w.js").is_file());
        // No staging/trash leftovers.
        let leftovers = fs::read_dir(&dir).unwrap().count();
        assert_eq!(leftovers, 1);

        assert!(installer.uninstall(first.manifest.id).unwrap());
        assert!(installer.list_installed().unwrap().is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_sha_mismatch_and_missing_entries() {
        let dir = temp_apps_dir();
        let installer = AppInstaller::new(&dir);
        let err = installer.install_bytes(&valid_bundle(), Some("deadbeef")).unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"));

        let manifest = manifest_json();
        let missing = build_zip(&[("manifest.json", &manifest), ("app/index.html", "x")]);
        let err = installer.install_bytes(&missing, None).unwrap_err();
        assert!(err.to_string().contains("widgets/w.js"), "{err}");
        assert!(installer.list_installed().unwrap().is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_path_traversal() {
        let dir = temp_apps_dir();
        let installer = AppInstaller::new(dir.join("apps"));
        let manifest = manifest_json();
        let evil = build_zip(&[
            ("manifest.json", &manifest),
            ("app/index.html", "x"),
            ("widgets/w.js", "x"),
            ("../escape.txt", "pwned"),
        ]);
        assert!(installer.install_bytes(&evil, None).is_err());
        assert!(!dir.join("escape.txt").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn safe_relative_blocks_escapes() {
        assert_eq!(safe_relative("a/./b.js"), Some(PathBuf::from("a/b.js")));
        assert_eq!(safe_relative("../x"), None);
        assert_eq!(safe_relative("/etc/passwd"), None);
        assert_eq!(safe_relative(""), None);
    }
}
