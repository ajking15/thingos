import { createSuperbirdApp, type SystemStatus } from "../../../sdk/src/index.ts";

const app = createSuperbirdApp({ appId: "019a4f12-8b3c-7000-8000-000000000004" });

const TABS = ["bluetooth", "wifi", "wallpaper", "ota"] as const;
type TabId = (typeof TABS)[number];

let activeTab: TabId = "bluetooth";
let sys: SystemStatus | null = null;
let btDevice = "No phone paired";
let wallpaper = "linear-gradient(135deg, #0f172a, #0a101d)";
let message = "";

const panel = document.getElementById("panel")!;
const tabButtons = Array.from(document.querySelectorAll<HTMLButtonElement>(".tab[data-tab]"));

const WALLPAPERS = [
  "linear-gradient(135deg, #0f172a, #0a101d)",
  "linear-gradient(135deg, #0c4a6e, #0a101d)",
  "linear-gradient(135deg, #3b0764, #0a101d)",
  "linear-gradient(135deg, #064e3b, #0a101d)",
];

function selectTab(tab: TabId): void {
  activeTab = tab;
  message = "";
  tabButtons.forEach((b) => b.classList.toggle("active", b.dataset.tab === tab));
  void render();
}

async function render(): Promise<void> {
  if (activeTab === "bluetooth") {
    panel.innerHTML = `
      <h2>Bluetooth Pairing (BlueZ AVRCP)</h2>
      <div class="card">
        <div>Connected Phone: <strong>${btDevice}</strong></div>
        <div style="font-size:13px;color:#94a3b8">Pair your iPhone or Android device with this Car Thing (it shows up as <strong>ThingOS-…</strong>) for Now Playing and playback controls.</div>
        <button class="btn" id="pairBtn">Enable Discovery (120s)</button>
        <div class="status">${message}</div>
      </div>
      <div class="card">
        <div><strong>Phone setup</strong></div>
        <div style="font-size:13px;color:#94a3b8">Set up with a different phone, or change the time zone and weather city. You'll confirm on the Car Thing screen.</div>
        <button class="btn" id="rerunBtn">Set up phone again</button>
        <div class="status" id="rerunStatus"></div>
      </div>`;
    document.getElementById("rerunBtn")!.onclick = async () => {
      const status = document.getElementById("rerunStatus")!;
      try {
        // Only asks: superbirdd brings the home screen forward and the user confirms there.
        const res = await fetch("/api/system/setup/request", { method: "POST" });
        const body = await res.json().catch(() => ({}));
        status.textContent = res.ok
          ? "Confirm on the Car Thing screen: click the dial to start, or press Back to cancel."
          : String(body.error || `Request failed (HTTP ${res.status}).`);
      } catch {
        status.textContent = "Could not reach superbirdd.";
      }
    };
    document.getElementById("pairBtn")!.onclick = async () => {
      try {
        const res = await fetch("/api/bluetooth/discoverable", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ timeout_secs: 120 }),
        });
        message = res.ok
          ? "Bluetooth discovery active for 120s — pair with 'ThingOS' on your phone."
          : `Failed enabling discovery (HTTP ${res.status}).`;
      } catch {
        message = "Could not reach superbirdd Bluetooth service.";
      }
      void render();
    };
    return;
  }

  if (activeTab === "wifi") {
    const cfg = await app.config.get();
    panel.innerHTML = `
      <h2>Wi-Fi USB Dongle Setup</h2>
      <div class="card">
        <label>Network SSID <input type="text" id="ssid" value="${String(cfg.wifi_ssid ?? "")}" placeholder="MyWiFi" /></label>
        <label>Passphrase <input type="password" id="psk" placeholder="••••••••" /></label>
        <button class="btn" id="saveWifi">Save Wi-Fi Credentials</button>
        <div class="status">${message}</div>
      </div>`;
    document.getElementById("saveWifi")!.onclick = async () => {
      const ssid = (document.getElementById("ssid") as HTMLInputElement).value.trim();
      await app.config.set({ wifi_ssid: ssid });
      message = ssid ? `Saved SSID '${ssid}' for USB Wi-Fi dongle.` : "Enter an SSID first.";
      void render();
    };
    return;
  }

  if (activeTab === "wallpaper") {
    panel.innerHTML = `
      <h2>Homescreen Wallpaper</h2>
      <div class="card">
        <div style="font-size:13px;color:#94a3b8">Choose a glass theme preset or upload an 800×480 image:</div>
        <div class="swatches">
          ${WALLPAPERS.map(
            (bg, i) =>
              `<div class="swatch ${bg === wallpaper ? "selected" : ""}" data-idx="${i}" style="background:${bg}"></div>`
          ).join("")}
        </div>
        <label>Upload Custom Image <input type="file" id="wpFile" accept="image/*" /></label>
        <div class="status">${message}</div>
      </div>`;
    panel.querySelectorAll<HTMLElement>(".swatch").forEach((el) => {
      el.onclick = async () => {
        wallpaper = WALLPAPERS[Number(el.dataset.idx)]!;
        await app.kv.set("wallpaper", wallpaper);
        message = "Wallpaper updated.";
        void render();
      };
    });
    (document.getElementById("wpFile") as HTMLInputElement).onchange = async (e) => {
      const file = (e.target as HTMLInputElement).files?.[0];
      if (!file) return;
      await app.kv.set("wallpaper_filename", file.name);
      message = `Uploaded wallpaper: ${file.name}`;
      void render();
    };
    return;
  }

  const slot = sys?.active_slot ?? "A";
  const nextSlot = slot === "A" ? "B" : "A";
  const cfg = await app.config.get();
  panel.innerHTML = `
    <h2>A/B OTA System Update</h2>
    <div class="card">
      <div>Active Boot Slot: <strong>Slot ${slot}</strong> · Target Slot: <strong>Slot ${nextSlot}</strong></div>
      <div>Memory: ${sys?.ram_used_mb ?? 118} / ${sys?.ram_total_mb ?? 512} MB</div>
      <label>RAUC / Image Bundle URL <input type="url" id="otaUrl" value="${String(cfg.ota_url ?? "")}" placeholder="http://192.168.1.10:8080/thingos-prod.swu" /></label>
      <button class="btn" id="triggerOta">Stage Update to Slot ${nextSlot}</button>
      <div class="status">${message}</div>
    </div>`;
  document.getElementById("triggerOta")!.onclick = async () => {
    const url = (document.getElementById("otaUrl") as HTMLInputElement).value.trim();
    await app.config.set({ ota_url: url });
    await app.kv.set("ota_staged", { slot: nextSlot, url, at: Date.now() });
    message = url
      ? `Queued A/B OTA install to Slot ${nextSlot} from ${url}`
      : "Enter an OTA bundle URL first.";
    void render();
  };
}

tabButtons.forEach((b) => {
  b.onclick = () => selectTab(b.dataset.tab as TabId);
});

app.on("dial", (delta) => {
  const idx = TABS.indexOf(activeTab);
  selectTab(TABS[(idx + delta + TABS.length) % TABS.length]!);
});
app.on("system", (s) => {
  sys = s;
  if (activeTab === "ota") void render();
});
document.getElementById("homeBtn")!.onclick = () => app.returnHome(true);

void (async () => {
  try {
    const res = await fetch("/api/media/status");
    if (res.ok) {
      const data = (await res.json()) as {
        bridge?: { avrcp?: { connected?: boolean; device_name?: string | null } };
      };
      if (data.bridge?.avrcp?.connected) {
        btDevice = data.bridge.avrcp.device_name || "Bluetooth Phone";
      }
    }
  } catch {}
  const savedWp = await app.kv.get<string>("wallpaper");
  if (savedWp) wallpaper = savedWp;
  void render();
})();
