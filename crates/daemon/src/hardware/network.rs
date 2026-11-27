//! Network link detection from `/sys/class/net`.
//!
//! The Car Thing has no Wi-Fi radio (its BCM20703A2 is Bluetooth-only), so the device
//! normally reaches the internet through Bluetooth PAN tethering (`bnep*`) from the paired
//! phone, or over USB gadget networking (`usb*`) to a computer. A USB Wi-Fi dongle in host
//! mode (`wl*`) is also possible.

use std::fs;
use std::path::Path;

use superbird_protocol::NetworkLink;

/// One network interface as seen in sysfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Iface {
    pub name: String,
    /// `operstate` is `up`, or `unknown` with carrier (common for USB gadget links).
    pub up: bool,
}

/// Picks the link the device is most likely using to reach the internet.
/// Priority: Bluetooth PAN > Wi-Fi dongle > other > USB gadget (usually just a dev cable).
pub fn classify(ifaces: &[Iface]) -> NetworkLink {
    let mut best = NetworkLink::Offline;
    for iface in ifaces.iter().filter(|i| i.up) {
        let link = match iface.name.as_str() {
            "lo" => continue,
            n if n.starts_with("bnep") => NetworkLink::BtPan,
            n if n.starts_with("wl") => NetworkLink::Wifi,
            n if n.starts_with("usb") || n.starts_with("ncm") => NetworkLink::Usb,
            _ => NetworkLink::Other,
        };
        if rank(link) > rank(best) {
            best = link;
        }
    }
    best
}

fn rank(link: NetworkLink) -> u8 {
    match link {
        NetworkLink::Offline => 0,
        NetworkLink::Usb => 1,
        NetworkLink::Other => 2,
        NetworkLink::Wifi => 3,
        NetworkLink::BtPan => 4,
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_owned())
}

/// Reads all interfaces under `root` (normally `/sys/class/net`).
pub fn read_ifaces(root: &Path) -> Option<Vec<Iface>> {
    let entries = fs::read_dir(root).ok()?;
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let dir = entry.path();
        let oper = read_trimmed(&dir.join("operstate")).unwrap_or_default();
        let carrier = read_trimmed(&dir.join("carrier")).as_deref() == Some("1");
        out.push(Iface {
            up: oper == "up" || (oper == "unknown" && carrier),
            name,
        });
    }
    Some(out)
}

/// Current network link. On hosts without sysfs (macOS dev) the host's own network is
/// assumed to be up and reported as [`NetworkLink::Other`]. `SUPERBIRD_NETWORK`
/// (`offline`, `usb`, `bt_pan`, `wifi`, `other`) forces it, for testing setup screens.
pub fn current_link() -> NetworkLink {
    if let Some(forced) = std::env::var("SUPERBIRD_NETWORK").ok().and_then(|v| forced_link(&v)) {
        return forced;
    }
    match read_ifaces(Path::new("/sys/class/net")) {
        Some(ifaces) => classify(&ifaces),
        None => NetworkLink::Other,
    }
}

fn forced_link(v: &str) -> Option<NetworkLink> {
    Some(match v.trim() {
        "offline" => NetworkLink::Offline,
        "usb" => NetworkLink::Usb,
        "bt_pan" => NetworkLink::BtPan,
        "wifi" => NetworkLink::Wifi,
        "other" => NetworkLink::Other,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(name: &str) -> Iface {
        Iface { name: name.into(), up: true }
    }

    fn down(name: &str) -> Iface {
        Iface { name: name.into(), up: false }
    }

    #[test]
    fn offline_when_only_loopback_or_down_links() {
        assert_eq!(classify(&[]), NetworkLink::Offline);
        assert_eq!(classify(&[up("lo"), down("bnep0"), down("usb0")]), NetworkLink::Offline);
    }

    #[test]
    fn bluetooth_pan_beats_usb_dev_cable() {
        assert_eq!(classify(&[up("lo"), up("usb0")]), NetworkLink::Usb);
        assert_eq!(classify(&[up("usb0"), up("bnep0")]), NetworkLink::BtPan);
        assert_eq!(classify(&[up("wlan0"), up("usb0")]), NetworkLink::Wifi);
        assert_eq!(classify(&[up("eth0")]), NetworkLink::Other);
    }

    #[test]
    fn reads_sysfs_layout() {
        let root = std::env::temp_dir().join(format!("thingos-net-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (name, oper, carrier) in [("lo", "unknown", "1"), ("usb0", "unknown", "1"), ("bnep0", "down", "0")] {
            let dir = root.join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("operstate"), format!("{oper}\n")).unwrap();
            fs::write(dir.join("carrier"), format!("{carrier}\n")).unwrap();
        }
        let ifaces = read_ifaces(&root).unwrap();
        assert_eq!(classify(&ifaces), NetworkLink::Usb);
        fs::remove_dir_all(&root).unwrap();
    }
}
