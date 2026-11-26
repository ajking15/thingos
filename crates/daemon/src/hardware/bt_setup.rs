//! Bluetooth side of first-boot setup (Linux / BlueZ over D-Bus).
//!
//! - Registers an `org.bluez.Agent1` ("DisplayYesNo") so pairing from the phone shows a
//!   passkey on screen that the user confirms with the dial (see `Onboarding::confirm_pairing`).
//! - Keeps the adapter named `ThingOS-XXXX`, powered, and discoverable/pairable only while
//!   setup is pending.
//! - Marks the paired phone trusted and connects its tethering (`Network1.Connect("nap")`),
//!   which creates `bnep0`. Address assignment on `bnep*` is the image's job (DHCP via
//!   systemd-networkd), see docs/IMPLEMENTATION_PLAN.md.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use superbird_protocol::NetworkLink;
use tracing::{debug, info, warn};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use super::bt_devices::{choose_phone, should_try_pan, BtDevice};
use crate::state::AppState;

const AGENT_PATH: &str = "/org/thingos/agent";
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
        if self.state.onboarding.is_done().await {
            return Err(AgentError::Rejected("Pairing is only open during setup".into()));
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
        if self.state.onboarding.is_done().await {
            Err(AgentError::Rejected("Pairing is only open during setup".into()))
        } else {
            Ok(())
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

/// Adapter name/power, and discoverable + pairable only while setup is pending.
async fn configure_adapter(conn: &zbus::Connection, name: &str, setup_pending: bool) -> zbus::Result<()> {
    let a = "org.bluez.Adapter1";
    set_prop(conn, "/org/bluez/hci0", a, "Alias", Value::from(name)).await?;
    set_prop(conn, "/org/bluez/hci0", a, "Powered", Value::Bool(true)).await?;
    set_prop(conn, "/org/bluez/hci0", a, "PairableTimeout", Value::U32(0)).await?;
    set_prop(conn, "/org/bluez/hci0", a, "DiscoverableTimeout", Value::U32(0)).await?;
    set_prop(conn, "/org/bluez/hci0", a, "Pairable", Value::Bool(setup_pending)).await?;
    set_prop(conn, "/org/bluez/hci0", a, "Discoverable", Value::Bool(setup_pending)).await?;
    Ok(())
}

pub(crate) async fn list_devices(conn: &zbus::Connection) -> zbus::Result<Vec<BtDevice>> {
    let om = zbus::Proxy::new(conn, "org.bluez", "/", "org.freedesktop.DBus.ObjectManager").await?;
    let objects: ManagedObjects = om.call("GetManagedObjects", &()).await?;
    let flag = |props: &HashMap<String, OwnedValue>, key: &str| {
        props.get(key).and_then(|v| v.downcast_ref::<bool>().ok()).unwrap_or(false)
    };
    Ok(objects
        .iter()
        .filter_map(|(path, ifaces)| {
            let dev = ifaces.get("org.bluez.Device1")?;
            Some(BtDevice {
                path: path.as_str().to_string(),
                name: dev
                    .get("Alias")
                    .or_else(|| dev.get("Name"))
                    .and_then(|v| v.downcast_ref::<String>().ok())
                    .unwrap_or_else(|| "your phone".into()),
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

async fn run(state: AppState) -> zbus::Result<()> {
    let conn = zbus::Connection::system().await?;
    register_agent(&conn, state.clone()).await?;
    let name = state.onboarding.device_name().to_string();
    let mut adapter_pending: Option<bool> = None;
    let mut trusted: Option<String> = None;
    let mut last_pan: Option<Instant> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(3));
    loop {
        tick.tick().await;
        let pending = !state.onboarding.is_done().await;
        if adapter_pending != Some(pending) {
            configure_adapter(&conn, &name, pending).await?;
            info!(%name, discoverable = pending, "Bluetooth adapter configured");
            adapter_pending = Some(pending);
        }

        let devices = list_devices(&conn).await?;
        let phone = choose_phone(&devices).cloned();
        state.onboarding.set_phone(phone.as_ref().map(|p| p.name.clone())).await;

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

        let offline = state.inner.lock().await.network == NetworkLink::Offline;
        let now = Instant::now();
        if should_try_pan(offline, phone.as_ref(), last_pan, now) {
            last_pan = Some(now);
            let p = phone.as_ref().expect("checked by should_try_pan");
            let net = zbus::Proxy::new(&conn, "org.bluez", p.path.as_str(), "org.bluez.Network1").await?;
            match net.call::<_, _, String>("Connect", &("nap",)).await {
                Ok(iface) => info!(%iface, phone = %p.name, "Connected to phone tethering"),
                // Normal until the user turns on hotspot/tethering on the phone.
                Err(err) => debug!(%err, phone = %p.name, "Phone tethering not available yet"),
            }
        }
    }
}
