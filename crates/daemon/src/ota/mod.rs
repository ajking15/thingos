//! In-band A/B OTA manager: writes `.swu` payloads to the inactive slot (`root_a`/`root_b`),
//! flips `slot_active` in U-Boot env, arms 3-strike automatic rollback (`upgrade_available=1`,
//! `bootcount=0`), and confirms boot health on startup.

pub mod swupdate;

use std::sync::Arc;

use anyhow::{bail, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use tracing::info;

use self::swupdate::{
    validate_swu_magic, FallbackSwupdateWriter, InMemoryEnvBackend, Slot, SwupdateWriter,
    UBootEnvBackend, BOOT_LIMIT,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum OtaPhase {
    Idle,
    Installing { target_slot: Slot },
    RebootRequired { target_slot: Slot, sha256: String },
    Failed { error: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct OtaStatus {
    pub active_slot: Slot,
    pub inactive_slot: Slot,
    pub target_selection: &'static str,
    pub bootcount: u8,
    pub boot_limit: u8,
    pub upgrade_available: bool,
    pub state: OtaPhase,
}

#[derive(Debug, Clone, Serialize)]
pub struct OtaInstallOutcome {
    pub target_slot: Slot,
    pub target_selection: &'static str,
    pub sha256: String,
    pub bytes: usize,
    pub boot_limit: u8,
}

pub struct OtaManager {
    env: Arc<dyn UBootEnvBackend>,
    writer: Arc<dyn SwupdateWriter>,
    phase: Mutex<OtaPhase>,
    install_lock: Mutex<()>,
}

impl OtaManager {
    pub fn discover_default() -> Arc<Self> {
        let env: Arc<dyn UBootEnvBackend> = {
            #[cfg(target_os = "linux")]
            {
                if std::path::Path::new("/usr/bin/fw_printenv").is_file()
                    || std::path::Path::new("/sbin/fw_printenv").is_file()
                {
                    Arc::new(swupdate::FwEnvBackend)
                } else {
                    Arc::new(InMemoryEnvBackend::new(Slot::A))
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                Arc::new(InMemoryEnvBackend::new(Slot::A))
            }
        };

        let writer: Arc<dyn SwupdateWriter> = {
            #[cfg(feature = "swupdate-ffi")]
            {
                Arc::new(swupdate::StaticLibSwupdate)
            }
            #[cfg(not(feature = "swupdate-ffi"))]
            {
                Arc::new(FallbackSwupdateWriter)
            }
        };

        Self::new(env, writer)
    }

    pub fn new(env: Arc<dyn UBootEnvBackend>, writer: Arc<dyn SwupdateWriter>) -> Arc<Self> {
        Arc::new(Self {
            env,
            writer,
            phase: Mutex::new(OtaPhase::Idle),
            install_lock: Mutex::new(()),
        })
    }

    pub fn active_slot(&self) -> Slot {
        self.env
            .get("slot_active")
            .ok()
            .flatten()
            .map(|v| Slot::from_env(&v))
            .unwrap_or(Slot::A)
    }

    pub fn bootcount(&self) -> u8 {
        self.env
            .get("bootcount")
            .ok()
            .flatten()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }

    pub fn upgrade_available(&self) -> bool {
        self.env
            .get("upgrade_available")
            .ok()
            .flatten()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    }

    pub async fn status(&self) -> OtaStatus {
        let active = self.active_slot();
        let inactive = active.other();
        OtaStatus {
            active_slot: active,
            inactive_slot: inactive,
            target_selection: inactive.swu_selection(),
            bootcount: self.bootcount(),
            boot_limit: BOOT_LIMIT,
            upgrade_available: self.upgrade_available(),
            state: self.phase.lock().await.clone(),
        }
    }

    /// Confirms the currently booted A/B slot is healthy, clearing `upgrade_available` and
    /// `bootcount` so U-Boot stops counting toward the 3-strike automatic rollback.
    pub fn confirm_boot_healthy(&self) -> Result<bool> {
        if !self.upgrade_available() && self.bootcount() == 0 {
            return Ok(false);
        }
        self.env.set("upgrade_available", "0")?;
        self.env.set("bootcount", "0")?;
        info!(slot = self.active_slot().label(), "Confirmed A/B boot slot healthy");
        Ok(true)
    }

    /// Streams a `.swu` payload into the inactive slot (`root_a`/`root_b`) via `libswupdate`,
    /// flips `slot_active` in U-Boot env, and arms 3-strike automatic rollback.
    pub async fn install_swu(
        &self,
        bytes: &[u8],
        expected_sha256: Option<&str>,
    ) -> Result<OtaInstallOutcome> {
        let _guard = self.install_lock.lock().await;
        validate_swu_magic(bytes)?;

        let sha256 = hex::encode(Sha256::digest(bytes));
        if let Some(expected) = expected_sha256 {
            if !sha256.eq_ignore_ascii_case(expected.trim()) {
                bail!("SWU SHA-256 mismatch: expected {expected}, got {sha256}");
            }
        }

        let target = self.active_slot().other();
        *self.phase.lock().await = OtaPhase::Installing { target_slot: target };

        let write_res = self.writer.write_swu(bytes, target);
        if let Err(err) = write_res {
            *self.phase.lock().await = OtaPhase::Failed {
                error: format!("{err:#}"),
            };
            return Err(err);
        }

        // Flip U-Boot slot and arm 3-strike automatic rollback.
        self.env.set("slot_active", target.env_value())?;
        self.env.set("upgrade_available", "1")?;
        self.env.set("bootcount", "0")?;
        self.env.set("bootlimit", &BOOT_LIMIT.to_string())?;

        *self.phase.lock().await = OtaPhase::RebootRequired {
            target_slot: target,
            sha256: sha256.clone(),
        };
        info!(
            target = target.swu_selection(),
            %sha256,
            bytes = bytes.len(),
            "A/B OTA staged; reboot required"
        );
        Ok(OtaInstallOutcome {
            target_slot: target,
            target_selection: target.swu_selection(),
            sha256,
            bytes: bytes.len(),
            boot_limit: BOOT_LIMIT,
        })
    }

    /// Triggers a system reboot into the newly flashed slot.
    pub async fn reboot(&self) -> Result<()> {
        info!(slot = self.active_slot().label(), "Rebooting into staged A/B slot");
        #[cfg(target_os = "linux")]
        {
            let _ = tokio::process::Command::new("systemctl")
                .arg("reboot")
                .spawn();
        }
        #[cfg(not(target_os = "linux"))]
        {
            tracing::warn!("Host dev mode: simulated A/B OTA reboot");
        }
        Ok(())
    }
}

/// Pure model of U-Boot's 3-strike automatic rollback check (`altbootcmd`), used for unit tests.
#[cfg(test)]
fn simulate_uboot_boot_check(env: &dyn UBootEnvBackend) -> Slot {
    let slot = Slot::from_env(&env.get("slot_active").unwrap().unwrap_or_default());
    let upgrade = env.get("upgrade_available").unwrap().as_deref() == Some("1");
    if !upgrade {
        return slot;
    }
    let next_count = env
        .get("bootcount")
        .unwrap()
        .and_then(|v| v.parse::<u8>().ok())
        .unwrap_or(0)
        + 1;
    let _ = env.set("bootcount", &next_count.to_string());
    if next_count > BOOT_LIMIT {
        let rolled = slot.other();
        let _ = env.set("slot_active", rolled.env_value());
        let _ = env.set("upgrade_available", "0");
        let _ = env.set("bootcount", "0");
        return rolled;
    }
    slot
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_swu() -> Vec<u8> {
        let mut v = b"070701".to_vec();
        v.extend_from_slice(b"sw-description-mock-payload");
        v
    }

    #[tokio::test]
    async fn installs_to_inactive_slot_flips_env_and_confirms_boot() {
        let env = Arc::new(InMemoryEnvBackend::new(Slot::A));
        let ota = OtaManager::new(env.clone(), Arc::new(FallbackSwupdateWriter));

        assert_eq!(ota.active_slot(), Slot::A);
        let swu = fake_swu();
        let sha = hex::encode(Sha256::digest(&swu));

        let out = ota.install_swu(&swu, Some(&sha)).await.unwrap();
        assert_eq!(out.target_slot, Slot::B);
        assert_eq!(out.target_selection, "root_b");
        assert_eq!(ota.active_slot(), Slot::B);
        assert!(ota.upgrade_available());
        assert_eq!(ota.bootcount(), 0);

        // Confirm healthy boot clears upgrade_available
        assert!(ota.confirm_boot_healthy().unwrap());
        assert!(!ota.upgrade_available());
        assert_eq!(ota.bootcount(), 0);
    }

    #[tokio::test]
    async fn rejects_invalid_magic_and_sha_mismatch() {
        let ota = OtaManager::new(
            Arc::new(InMemoryEnvBackend::new(Slot::A)),
            Arc::new(FallbackSwupdateWriter),
        );
        assert!(ota.install_swu(b"not-a-cpio", None).await.is_err());
        assert!(ota.install_swu(&fake_swu(), Some("deadbeef")).await.is_err());
        assert_eq!(ota.active_slot(), Slot::A);
    }

    #[tokio::test]
    async fn three_strike_automatic_rollback_reverts_slot() {
        let env = Arc::new(InMemoryEnvBackend::new(Slot::A));
        let ota = OtaManager::new(env.clone(), Arc::new(FallbackSwupdateWriter));
        ota.install_swu(&fake_swu(), None).await.unwrap();
        assert_eq!(ota.active_slot(), Slot::B);

        // Strikes 1, 2, 3 attempt Slot B without confirming health
        assert_eq!(simulate_uboot_boot_check(env.as_ref()), Slot::B);
        assert_eq!(simulate_uboot_boot_check(env.as_ref()), Slot::B);
        assert_eq!(simulate_uboot_boot_check(env.as_ref()), Slot::B);
        // 4th boot exceeds bootlimit=3 -> automatic rollback to Slot A!
        assert_eq!(simulate_uboot_boot_check(env.as_ref()), Slot::A);
        assert_eq!(ota.active_slot(), Slot::A);
        assert!(!ota.upgrade_available());
    }
}
