//! Platform-neutral view of BlueZ devices for first-boot setup (tested on any host).
//! The D-Bus side lives in `bt_setup.rs` (Linux only).

use std::time::{Duration, Instant};

/// One `org.bluez.Device1` object, reduced to what setup needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtDevice {
    pub path: String,
    pub name: String,
    pub paired: bool,
    pub connected: bool,
    /// Exposes `org.bluez.Network1` (the phone offers tethering / a NAP).
    pub has_network: bool,
}

/// The phone to use: paired and connected, preferring one that offers tethering.
pub fn choose_phone(devices: &[BtDevice]) -> Option<&BtDevice> {
    let usable = || devices.iter().filter(|d| d.paired && d.connected);
    usable().find(|d| d.has_network).or_else(|| usable().next())
}

/// Spacing between tethering (`Network1.Connect("nap")`) attempts while offline.
pub const PAN_RETRY: Duration = Duration::from_secs(10);

/// Whether to try connecting the phone's tethering now.
pub fn should_try_pan(network_offline: bool, phone: Option<&BtDevice>, last_try: Option<Instant>, now: Instant) -> bool {
    network_offline
        && phone.is_some_and(|p| p.has_network)
        && last_try.is_none_or(|t| now.saturating_duration_since(t) >= PAN_RETRY)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str, paired: bool, connected: bool, has_network: bool) -> BtDevice {
        BtDevice {
            path: format!("/org/bluez/hci0/dev_{name}"),
            name: name.into(),
            paired,
            connected,
            has_network,
        }
    }

    #[test]
    fn picks_a_connected_paired_phone_preferring_tethering() {
        let devices = vec![
            dev("headphones", true, true, false),
            dev("old-phone", true, false, true),
            dev("iPhone", true, true, true),
            dev("stranger", false, true, true),
        ];
        assert_eq!(choose_phone(&devices).unwrap().name, "iPhone");
        assert_eq!(choose_phone(&devices[..2]).unwrap().name, "headphones");
        assert!(choose_phone(&devices[3..]).is_none(), "unpaired devices never count");
    }

    #[test]
    fn pan_attempts_are_spaced_and_only_when_useful() {
        let phone = dev("iPhone", true, true, true);
        let t0 = Instant::now();
        assert!(should_try_pan(true, Some(&phone), None, t0));
        assert!(!should_try_pan(true, Some(&phone), Some(t0), t0 + Duration::from_secs(3)));
        assert!(should_try_pan(true, Some(&phone), Some(t0), t0 + PAN_RETRY));
        assert!(!should_try_pan(false, Some(&phone), None, t0), "already online");
        assert!(!should_try_pan(true, Some(&dev("buds", true, true, false)), None, t0));
        assert!(!should_try_pan(true, None, None, t0));
    }
}
