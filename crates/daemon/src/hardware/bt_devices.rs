//! Platform-neutral view of BlueZ devices for first-boot setup (tested on any host).
//! The D-Bus side lives in `bt_setup.rs` (Linux only).

use std::time::{Duration, Instant};

use superbird_protocol::{BluetoothDevice, NearbyPhone};

/// Most phones listed on the setup screen.
pub const MAX_NEARBY: usize = 5;

/// One `org.bluez.Device1` object, reduced to what setup needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtDevice {
    pub path: String,
    /// `AA:BB:CC:DD:EE:FF`.
    pub address: String,
    /// `Name` from the device itself; `None` until its name has been read.
    pub name_known: bool,
    pub name: String,
    /// Class of Device says "phone" (BlueZ `Icon == "phone"` or major class 0x02).
    pub is_phone: bool,
    /// Signal strength from the current scan; `None` when not seen by it.
    pub rssi: Option<i16>,
    pub paired: bool,
    pub connected: bool,
    /// Exposes `org.bluez.Network1` (the phone offers tethering / a NAP).
    pub has_network: bool,
}

/// The phone to use, among paired devices: connected with tethering, then tethering, then
/// any connected one, then any paired phone. An iPhone drops the Bluetooth link a few seconds
/// after pairing unless something uses it (Personal Hotspot, a call, audio), so a paired phone
/// still counts while idle; `Network1.Connect` brings the link back once its hotspot is on.
pub fn choose_phone(devices: &[BtDevice]) -> Option<&BtDevice> {
    let paired = || devices.iter().filter(|d| d.paired);
    paired()
        .find(|d| d.connected && d.has_network)
        .or_else(|| paired().find(|d| d.has_network))
        .or_else(|| paired().find(|d| d.connected))
        .or_else(|| paired().find(|d| d.is_phone))
}

/// Phones to offer on the setup screen: unpaired, seen by the current scan, with a real
/// name, strongest signal first.
pub fn nearby_phones(devices: &[BtDevice]) -> Vec<NearbyPhone> {
    let mut found: Vec<&BtDevice> = devices
        .iter()
        .filter(|d| !d.paired && d.is_phone && d.name_known && d.rssi.is_some())
        .collect();
    found.sort_by_key(|d| std::cmp::Reverse(d.rssi));
    found
        .into_iter()
        .take(MAX_NEARBY)
        .map(|d| NearbyPhone { address: d.address.clone(), name: d.name.clone() })
        .collect()
}

/// Most devices listed in Settings → Bluetooth.
pub const MAX_SETTINGS_DEVICES: usize = 8;

/// Devices for Settings → Bluetooth: paired ones, plus named ones the scan sees. Connected
/// first, then paired, then phones, then by signal.
pub fn settings_devices(devices: &[BtDevice]) -> Vec<BluetoothDevice> {
    let mut list: Vec<&BtDevice> = devices
        .iter()
        .filter(|d| d.paired || (d.name_known && d.rssi.is_some()))
        .collect();
    list.sort_by_key(|d| (std::cmp::Reverse((d.connected, d.paired, d.is_phone)), std::cmp::Reverse(d.rssi)));
    list.into_iter()
        .take(MAX_SETTINGS_DEVICES)
        .map(|d| BluetoothDevice {
            address: d.address.clone(),
            name: d.name.clone(),
            paired: d.paired,
            connected: d.connected,
            is_phone: d.is_phone,
            can_tether: d.has_network,
            connect_failed: false,
        })
        .collect()
}

/// Class of Device major class 0x02 is "Phone".
pub fn class_is_phone(class: u32) -> bool {
    (class >> 8) & 0x1f == 0x02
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
            address: format!("AA:BB:CC:DD:EE:{:02X}", name.len()),
            name_known: true,
            name: name.into(),
            is_phone: true,
            rssi: None,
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
        assert_eq!(
            choose_phone(&devices[..2]).unwrap().name,
            "old-phone",
            "a paired phone with tethering beats connected headphones; Connect(nap) reconnects it"
        );
        assert_eq!(choose_phone(&devices[..1]).unwrap().name, "headphones");
        assert!(choose_phone(&devices[3..]).is_none(), "unpaired devices never count");
        let idle_iphone = dev("iPhone", true, false, false);
        assert_eq!(
            choose_phone(std::slice::from_ref(&idle_iphone)).unwrap().name,
            "iPhone",
            "a paired phone whose link dropped is still the phone (waiting for its hotspot)"
        );
        let idle_buds = BtDevice { is_phone: false, ..dev("buds", true, false, false) };
        assert!(choose_phone(std::slice::from_ref(&idle_buds)).is_none());
    }

    #[test]
    fn nearby_lists_unpaired_named_phones_by_signal() {
        let seen = |name: &str, rssi: i16| BtDevice { rssi: Some(rssi), ..dev(name, false, false, false) };
        let devices = vec![
            seen("far iPhone", -80),
            seen("near iPhone", -40),
            BtDevice { is_phone: false, ..seen("speaker", -30) },
            BtDevice { name_known: false, ..seen("AA-BB-CC", -35) },
            BtDevice { paired: true, ..seen("my old phone", -20) },
            dev("not in range", false, false, false),
        ];
        let names: Vec<_> = nearby_phones(&devices).into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["near iPhone", "far iPhone"]);
        let many: Vec<_> = (0..9).map(|i| seen(&format!("phone{i}"), -50 - i)).collect();
        assert_eq!(nearby_phones(&many).len(), MAX_NEARBY);
    }

    #[test]
    fn settings_list_puts_connected_and_paired_first() {
        let seen = |name: &str, rssi: i16| BtDevice { rssi: Some(rssi), ..dev(name, false, false, false) };
        let devices = vec![
            BtDevice { is_phone: false, ..seen("speaker", -30) },
            seen("nearby iPhone", -60),
            dev("paired, away", true, false, true),
            dev("my iPhone", true, true, true),
            BtDevice { name_known: false, ..seen("AA-BB", -20) },
            dev("unpaired, not seen", false, false, false),
        ];
        let names: Vec<_> = settings_devices(&devices).into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["my iPhone", "paired, away", "nearby iPhone", "speaker"]);
    }

    #[test]
    fn phone_class_of_device() {
        assert!(class_is_phone(0x7a020c), "iPhone: phone / smartphone");
        assert!(!class_is_phone(0x7c0000), "this device's own class");
        assert!(!class_is_phone(0x240404), "headset");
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
