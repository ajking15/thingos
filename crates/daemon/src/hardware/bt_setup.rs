//! Bluetooth side of first-boot setup (Linux / BlueZ over D-Bus).
//!
//! - Registers an `org.bluez.Agent1` ("DisplayYesNo") so pairing from the phone shows a
//!   passkey on screen that the user confirms with the dial (see `Onboarding::confirm_pairing`).
//! - Keeps the adapter named `ThingOS-XXXX`, powered, and discoverable/pairable only while
//!   setup is pending.
//! - While setup waits for a phone, scans for nearby phones and lists them on screen. Picking
//!   one starts pairing from this side (`pair_phone`): iPhones don't list devices like this one
//!   in Settings → Bluetooth, but they accept pairing started by the other device while their
//!   Bluetooth settings screen is open, the same way a Mac joins an iPhone's hotspot.
//! - Marks the paired phone trusted and connects its tethering (`Network1.Connect("nap")`),
//!   which creates `bnep0`. Address assignment on `bnep*` is the image's job (DHCP via
//!   systemd-networkd), see docs/IMPLEMENTATION_PLAN.md.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use superbird_protocol::{BluetoothState, NetworkLink};
use tracing::{debug, info, warn};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use super::bt_devices::{
    choose_phone, class_is_phone, nearby_phones, pan_stalled, pan_target, settings_devices, should_try_pan, BtDevice,
};
use crate::state::AppState;

const AGENT_PATH: &str = "/org/thingos/agent";
const ADAPTER_PATH: &str = "/org/bluez/hci0";
/// How long a device-started pairing may take, including the user confirming on both screens.
const PAIR_TIMEOUT: Duration = Duration::from_secs(90);
type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
enum AgentError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
    Canceled(String),
}

struct Agent {
    state: AppState,
}

impl Agent {
    /// New pairings are accepted during setup, while the user is pairing from this device,
    /// or while Settings → Bluetooth is open.
    async fn pairing_open(&self) -> bool {
        !self.state.onboarding.is_done().await
            || self.state.onboarding.is_pairing().await
            || self.state.bt.scan_requested().await
    }
}

#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    async fn release(&self) {
        debug!("BlueZ released the pairing agent");
    }

    async fn request_pin_code(&self, _device: OwnedObjectPath) -> Result<String, AgentError> {
        Err(AgentError::Rejected("PIN pairing is not supported".into()))
    }

    async fn display_pin_code(&self, _device: OwnedObjectPath, _pincode: String) {}

    async fn request_passkey(&self, _device: OwnedObjectPath) -> Result<u32, AgentError> {
        Err(AgentError::Rejected("Passkey entry is not supported".into()))
    }

    async fn display_passkey(&self, _device: OwnedObjectPath, _passkey: u32, _entered: u16) {}

    /// Numeric comparison: show the passkey and wait for the dial click (or Back).
    async fn request_confirmation(&self, device: OwnedObjectPath, passkey: u32) -> Result<(), AgentError> {
        if !self.pairing_open().await {
            return Err(AgentError::Rejected("Pairing is only open during setup or from Settings".into()));
        }
        info!(device = %device.as_str(), "Pairing request; showing passkey");
        let network = self.state.inner.lock().await.network;
        if self.state.onboarding.confirm_pairing(passkey, network).await {
            Ok(())
        } else {
            Err(AgentError::Rejected("Declined on the device".into()))
        }
    }

    /// "Just works" pairing (no passkey): only accepted while setup is pending.
    async fn request_authorization(&self, _device: OwnedObjectPath) -> Result<(), AgentError> {
        if self.pairing_open().await {
            Ok(())
        } else {
            Err(AgentError::Rejected("Pairing is only open during setup or from Settings".into()))
        }
    }

    /// Services from already-paired devices (BlueZ asks only for untrusted ones).
    async fn authorize_service(&self, _device: OwnedObjectPath, _uuid: String) -> Result<(), AgentError> {
        Ok(())
    }

    async fn cancel(&self) {
        self.state.onboarding.answer_pairing(false).await;
    }
}

async fn set_prop(conn: &zbus::Connection, path: &str, iface: &str, name: &str, value: Value<'_>) -> zbus::Result<()> {
    let props = zbus::Proxy::new(conn, "org.bluez", path, "org.freedesktop.DBus.Properties").await?;
    props.call::<_, _, ()>("Set", &(iface, name, value)).await
}

/// Adapter name and power (the user's Settings choice), discoverable + pairable only when
/// asked (setup pending, or Settings → Bluetooth open).
async fn configure_adapter(conn: &zbus::Connection, name: &str, powered: bool, discoverable: bool) -> zbus::Result<()> {
    let a = "org.bluez.Adapter1";
    if !powered {
        return set_prop(conn, ADAPTER_PATH, a, "Powered", Value::Bool(false)).await;
    }
    set_prop(conn, ADAPTER_PATH, a, "Alias", Value::from(name)).await?;
    set_prop(conn, ADAPTER_PATH, a, "Powered", Value::Bool(true)).await?;
    set_prop(conn, ADAPTER_PATH, a, "PairableTimeout", Value::U32(0)).await?;
    set_prop(conn, ADAPTER_PATH, a, "DiscoverableTimeout", Value::U32(0)).await?;
    set_prop(conn, ADAPTER_PATH, a, "Pairable", Value::Bool(discoverable)).await?;
    set_prop(conn, ADAPTER_PATH, a, "Discoverable", Value::Bool(discoverable)).await?;
    Ok(())
}

/// Removes a paired device (Settings → Bluetooth → Forget).
pub async fn forget_device(state: AppState, address: String) {
    let result: anyhow::Result<String> = async {
        let conn = zbus::Connection::system().await?;
        let dev = list_devices(&conn)
            .await?
            .into_iter()
            .find(|d| d.address.eq_ignore_ascii_case(&address))
            .ok_or_else(|| anyhow::anyhow!("not found"))?;
        let adapter = zbus::Proxy::new(&conn, "org.bluez", ADAPTER_PATH, "org.bluez.Adapter1").await?;
        let path = zbus::zvariant::ObjectPath::try_from(dev.path.as_str())?;
        adapter.call::<_, _, ()>("RemoveDevice", &(&path,)).await?;
        Ok(dev.name)
    }
    .await;
    match result {
        Ok(name) => {
            info!(%name, "Forgot Bluetooth device");
            state.bt.set_failed(None).await;
            state.bt.set_error(Some(format!("Forgot {name}. Also forget this Car Thing on the phone, then pair again."))).await;
        }
        Err(err) => {
            warn!(%err, %address, "Forget failed");
            state.bt.set_error(Some("Couldn't forget that device.".into())).await;
        }
    }
    state.bt.wake.notify_one();
}

/// Reconnects a paired device from Settings: a phone's tethering when it offers one, else
/// its profiles.
pub async fn connect_device(state: AppState, address: String) {
    let result: anyhow::Result<String> = async {
        let conn = zbus::Connection::system().await?;
        let dev = list_devices(&conn)
            .await?
            .into_iter()
            .find(|d| d.address.eq_ignore_ascii_case(&address))
            .ok_or_else(|| anyhow::anyhow!("not found"))?;
        if dev.has_network {
            let net = zbus::Proxy::new(&conn, "org.bluez", dev.path.as_str(), "org.bluez.Network1").await?;
            net.call::<_, _, String>("Connect", &("nap",)).await?;
        } else {
            let d = zbus::Proxy::new(&conn, "org.bluez", dev.path.as_str(), "org.bluez.Device1").await?;
            d.call::<_, _, ()>("Connect", &()).await?;
        }
        Ok(dev.name)
    }
    .await;
    match result {
        Ok(name) => {
            info!(%name, "Connected from Settings");
            state.bt.set_error(None).await;
            state.bt.set_failed(None).await;
        }
        Err(err) => {
            warn!(%err, %address, "Connect from Settings failed");
            let msg = if err.to_string().contains("not found") {
                "That device is out of range."
            } else {
                // BlueZ reports a phone that deleted its half of the pairing ("PIN or key
                // missing") as a plain I/O error, so offer forgetting for any failure.
                state.bt.set_failed(Some(address.clone())).await;
                "Couldn't connect. Check its Personal Hotspot / Bluetooth tethering is on. If the phone forgot this Car Thing, click it again to forget it here, then pair again."
            };
            state.bt.set_error(Some(msg.into())).await;
        }
    }
    state.bt.wake.notify_one();
}

pub(crate) async fn list_devices(conn: &zbus::Connection) -> zbus::Result<Vec<BtDevice>> {
    let om = zbus::Proxy::new(conn, "org.bluez", "/", "org.freedesktop.DBus.ObjectManager").await?;
    let objects: ManagedObjects = om.call("GetManagedObjects", &()).await?;
    let flag = |props: &HashMap<String, OwnedValue>, key: &str| {
        props.get(key).and_then(|v| v.downcast_ref::<bool>().ok()).unwrap_or(false)
    };
    let text = |props: &HashMap<String, OwnedValue>, key: &str| {
        props.get(key).and_then(|v| v.downcast_ref::<String>().ok())
    };
    Ok(objects
        .iter()
        .filter_map(|(path, ifaces)| {
            let dev = ifaces.get("org.bluez.Device1")?;
            let class = dev.get("Class").and_then(|v| v.downcast_ref::<u32>().ok()).unwrap_or(0);
            Some(BtDevice {
                path: path.as_str().to_string(),
                address: text(dev, "Address").unwrap_or_default(),
                // BlueZ fills Alias with the address until the device's own Name is known.
                name_known: text(dev, "Name").is_some_and(|n| !n.trim().is_empty()),
                name: text(dev, "Alias")
                    .or_else(|| text(dev, "Name"))
                    .unwrap_or_else(|| "your phone".into()),
                is_phone: text(dev, "Icon").as_deref() == Some("phone") || class_is_phone(class),
                rssi: dev.get("RSSI").and_then(|v| v.downcast_ref::<i16>().ok()),
                paired: flag(dev, "Paired"),
                connected: flag(dev, "Connected"),
                has_network: ifaces.contains_key("org.bluez.Network1"),
            })
        })
        .collect())
}

async fn register_agent(conn: &zbus::Connection, state: AppState) -> zbus::Result<()> {
    conn.object_server().at(AGENT_PATH, Agent { state }).await?;
    let mgr = zbus::Proxy::new(conn, "org.bluez", "/org/bluez", "org.bluez.AgentManager1").await?;
    let path = zbus::zvariant::ObjectPath::try_from(AGENT_PATH)?;
    mgr.call::<_, _, ()>("RegisterAgent", &(&path, "DisplayYesNo")).await?;
    mgr.call::<_, _, ()>("RequestDefaultAgent", &(&path,)).await?;
    info!("Bluetooth pairing agent registered");
    Ok(())
}

/// Runs for the daemon's lifetime; reconnects to the system bus if `bluetoothd` restarts.
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        loop {
            match run(state.clone()).await {
                Ok(()) => return,
                Err(err) => {
                    warn!(%err, "Bluetooth setup loop failed; retrying");
                    state.onboarding.set_phone(None).await;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    });
}

/// Starts or stops the adapter's device scan. "Already running/stopped" errors are ignored.
async fn set_scanning(conn: &zbus::Connection, on: bool) -> zbus::Result<()> {
    let adapter = zbus::Proxy::new(conn, "org.bluez", ADAPTER_PATH, "org.bluez.Adapter1").await?;
    let result = if on {
        adapter.call::<_, _, ()>("StartDiscovery", &()).await
    } else {
        adapter.call::<_, _, ()>("StopDiscovery", &()).await
    };
    match result {
        Ok(()) => Ok(()),
        Err(zbus::Error::MethodError(name, _, _))
            if matches!(name.as_str(), "org.bluez.Error.InProgress" | "org.bluez.Error.NotReady" | "org.bluez.Error.Failed") =>
        {
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// Pairs with a phone from the setup screen's list. The phone shows a "Pair?" prompt with a
/// code and this device shows the same code (agent `RequestConfirmation`); both must accept.
pub async fn pair_phone(state: AppState, address: String) {
    let conn = match zbus::Connection::system().await {
        Ok(c) => c,
        Err(err) => {
            warn!(%err, "Pairing: no system bus");
            return;
        }
    };
    let devices = match list_devices(&conn).await {
        Ok(d) => d,
        Err(err) => {
            warn!(%err, "Pairing: could not list Bluetooth devices");
            return;
        }
    };
    let Some(phone) = devices.into_iter().find(|d| d.address.eq_ignore_ascii_case(&address)) else {
        state.onboarding.end_pairing(Some("That phone is out of range. Try again.".into())).await;
        publish(&state).await;
        return;
    };
    if !state.onboarding.begin_pairing(&phone.name).await {
        return;
    }
    publish(&state).await;
    info!(phone = %phone.name, "Pairing with phone (started on the device)");

    // The setup loop stops its scan on its next tick (`is_pairing`); a scan belongs to the
    // D-Bus connection that started it, so it can't be stopped from this one.
    let error = match pair_and_trust(&conn, &phone.path).await {
        Ok(()) => {
            info!(phone = %phone.name, "Phone paired");
            None
        }
        Err(err) => {
            warn!(%err, phone = %phone.name, "Pairing failed");
            Some(pair_error_text(&err))
        }
    };
    state.onboarding.end_pairing(error).await;
    publish(&state).await;
}

async fn pair_and_trust(conn: &zbus::Connection, path: &str) -> anyhow::Result<()> {
    let dev = zbus::Proxy::new(conn, "org.bluez", path, "org.bluez.Device1").await?;
    match tokio::time::timeout(PAIR_TIMEOUT, dev.call::<_, _, ()>("Pair", &())).await {
        Err(_) => {
            let _ = dev.call::<_, _, ()>("CancelPairing", &()).await;
            anyhow::bail!("timed out");
        }
        Ok(Err(zbus::Error::MethodError(name, _, _))) if name.as_str() == "org.bluez.Error.AlreadyExists" => {}
        Ok(result) => result?,
    }
    set_prop(conn, path, "org.bluez.Device1", "Trusted", Value::Bool(true)).await?;
    Ok(())
}

fn pair_error_text(err: &anyhow::Error) -> String {
    let raw = err.to_string();
    if raw.contains("timed out") {
        "No answer in time. Try again and accept on both screens.".into()
    } else if raw.contains("AuthenticationRejected") || raw.contains("AuthenticationCanceled") || raw.contains("Rejected") {
        "Pairing was declined.".into()
    } else if raw.contains("ConnectionAttemptFailed") || raw.contains("PageTimeout") || raw.contains("HostDown") {
        "Couldn't reach the phone. Keep its Bluetooth settings open and try again.".into()
    } else {
        "Pairing didn't work. Try again.".into()
    }
}

async fn publish(state: &AppState) {
    let network = state.inner.lock().await.network;
    state.onboarding.publish(network).await;
}

async fn run(state: AppState) -> zbus::Result<()> {
    let conn = zbus::Connection::system().await?;
    register_agent(&conn, state.clone()).await?;
    let name = state.onboarding.device_name().to_string();
    // (powered, discoverable) last applied to the adapter.
    let mut adapter: Option<(bool, bool)> = None;
    let mut scanning = false;
    let mut trusted: Option<String> = None;
    let mut last_pan: Option<Instant> = None;
    // Last tethering failure logged, so a phone without its hotspot on doesn't flood the log.
    let mut last_pan_error: Option<String> = None;
    // Rotates tethering attempts between paired phones (see `pan_target`).
    let mut pan_attempt: usize = 0;
    // When the current `bnep*` link was first seen without an IPv4 address.
    let mut pan_no_address_since: Option<Instant> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = state.bt.wake.notified() => {}
        }
        let pending = !state.onboarding.is_done().await;
        let powered = state.bt.user_powered().await;
        let settings_open = state.bt.scan_requested().await;
        // Discoverable during setup, and while Settings → Bluetooth is open.
        let wanted = (powered, powered && (pending || settings_open));
        if adapter != Some(wanted) {
            configure_adapter(&conn, &name, wanted.0, wanted.1).await?;
            info!(%name, powered = wanted.0, discoverable = wanted.1, "Bluetooth adapter configured");
            adapter = Some(wanted);
            if !powered {
                scanning = false; // powering off ends any scan
            }
        }

        let devices = list_devices(&conn).await?;
        let phone = if powered { choose_phone(&devices).cloned() } else { None };
        state.onboarding.set_phone(phone.as_ref().map(|p| p.name.clone())).await;
        state
            .onboarding
            .set_phone_link(phone.as_ref().map(|p| p.address.clone()), phone.as_ref().is_some_and(|p| p.has_network))
            .await;

        // Scan while setup waits for a phone, or while Settings → Bluetooth is open
        // (scanning slows tethering down, so never otherwise).
        let pairing = state.onboarding.is_pairing().await;
        let want_scan = powered && !pairing && ((pending && phone.is_none()) || settings_open);
        if want_scan != scanning {
            match set_scanning(&conn, want_scan).await {
                Ok(()) => {
                    scanning = want_scan;
                    info!(scanning, "Bluetooth scan");
                }
                Err(err) => warn!(%err, "Could not change Bluetooth scanning"),
            }
        }
        state
            .onboarding
            .set_nearby(if scanning && pending { nearby_phones(&devices) } else { Vec::new() })
            .await;

        let (pairing_with, pair_error) = state.onboarding.pairing_status().await;
        state
            .bt
            .update(BluetoothState {
                powered,
                scanning,
                devices: settings_devices(&devices),
                pairing_with,
                error: state.bt.error().await.or(pair_error),
            })
            .await;

        if let Some(p) = &phone {
            // Trusted devices reconnect (and use their services) without asking again.
            if trusted.as_deref() != Some(p.path.as_str()) {
                if let Err(err) = set_prop(&conn, &p.path, "org.bluez.Device1", "Trusted", Value::Bool(true)).await {
                    warn!(%err, phone = %p.name, "Could not mark phone trusted");
                } else {
                    trusted = Some(p.path.clone());
                }
            }
        }

        // A USB link to a computer isn't internet, so keep trying the phone's hotspot then too.
        let needs_internet = matches!(state.inner.lock().await.network, NetworkLink::Offline | NetworkLink::Usb);
        let now = Instant::now();

        // A tethering link the phone never gave an address carries no data: drop it so the
        // next attempt starts over (the phone's DHCP sometimes misses the first request).
        match super::network::tethering_link() {
            Some((iface, false)) => {
                let since = *pan_no_address_since.get_or_insert(now);
                if pan_stalled(Some(since), now) {
                    warn!(%iface, "Phone tethering link got no address; restarting it");
                    for d in devices.iter().filter(|d| d.connected && d.has_network) {
                        if let Ok(net) = zbus::Proxy::new(&conn, "org.bluez", d.path.as_str(), "org.bluez.Network1").await {
                            let _ = net.call::<_, _, ()>("Disconnect", &()).await;
                        }
                    }
                    pan_no_address_since = None;
                    last_pan = None;
                }
            }
            _ => pan_no_address_since = None,
        }

        let target = if powered { pan_target(&devices, pan_attempt) } else { None };
        if should_try_pan(needs_internet, target, last_pan, now) {
            last_pan = Some(now);
            let p = target.expect("checked by should_try_pan");
            let net = zbus::Proxy::new(&conn, "org.bluez", p.path.as_str(), "org.bluez.Network1").await?;
            match net.call::<_, _, String>("Connect", &("nap",)).await {
                Ok(iface) => {
                    info!(%iface, phone = %p.name, "Connected to phone tethering");
                    last_pan_error = None;
                    state.bt.set_error(None).await;
                    state.bt.set_failed(None).await;
                }
                // Normal until the user turns on Personal Hotspot / Bluetooth tethering. The
                // phone accepts the link, finds nothing to serve and drops it, so the device
                // shows "Connected" for a moment, then "Paired".
                Err(err) => {
                    pan_attempt = pan_attempt.wrapping_add(1);
                    let text = err.to_string();
                    if last_pan_error.as_deref() != Some(text.as_str()) {
                        info!(err = %text, phone = %p.name, "Phone tethering refused; is its hotspot on?");
                        last_pan_error = Some(text);
                    }
                    state
                        .bt
                        .set_error(Some(format!(
                            "To stay connected, turn on {}'s Personal Hotspot or Bluetooth tethering.",
                            p.name
                        )))
                        .await;
                }
            }
        }
    }
}
