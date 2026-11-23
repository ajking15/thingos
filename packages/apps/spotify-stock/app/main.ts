import { createSuperbirdApp, type MediaState } from "../../../sdk/src/index.ts";

const APP_ID = "019a4f12-8b3c-7000-8000-000000000010";
const app = createSuperbirdApp({ appId: APP_ID });

let currentVol = 68;

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

function fmtTime(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  const m = Math.floor(s / 60);
  return `${m}:${String(s % 60).padStart(2, "0")}`;
}

function renderMedia(m: MediaState): void {
  currentVol = m.volume_pct;
  $("trackTitle").textContent = m.track_title || "Nothing Playing";
  $("trackArtist").textContent = m.artist || "—";
  $("trackAlbum").textContent = m.album || "";
  $("playBtn").textContent = m.is_playing ? "❚❚" : "▶";
  $("volText").textContent = `${m.volume_pct}%`;
  $("posTime").textContent = fmtTime(m.position_ms);
  $("durTime").textContent = fmtTime(m.duration_ms);
  const pct = m.duration_ms > 0 ? Math.min(100, (m.position_ms / m.duration_ms) * 100) : 0;
  $("progressFill").style.width = `${pct}%`;

  const artBox = $("artBox");
  if (m.artwork_path) {
    artBox.innerHTML = `<img src="${m.artwork_path}" alt="Album Art" />`;
  } else {
    artBox.textContent = "♪";
  }
}

app.on("open", () => {
  $("wsStatus").textContent = "Connected to superbirdd";
  loadBridgeInfo();
});
app.on("close", () => {
  $("wsStatus").textContent = "Reconnecting…";
});
app.on("media", renderMedia);
app.on("dial", (delta) => {
  currentVol = Math.max(0, Math.min(100, currentVol + delta * 4));
  $("volText").textContent = `${currentVol}%`;
  app.setVolume(currentVol);
});
app.on("button", ({ button, kind }) => {
  if (kind !== "short") return;
  if (button === "dial_click") app.mediaTogglePlay();
  if (button === "top1") app.mediaPrev();
  if (button === "top2") app.mediaNext();
});

$("playBtn").onclick = () => app.mediaTogglePlay();
$("prevBtn").onclick = () => app.mediaPrev();
$("nextBtn").onclick = () => app.mediaNext();
$("homeBtn").onclick = () => app.returnHome(true);

const deviceSelect = $<HTMLSelectElement>("deviceSelect");
deviceSelect.onchange = async () => {
  if (!deviceSelect.value) return;
  await fetch("/api/spotify/transfer", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ device_id: deviceSelect.value }),
  }).catch(() => {});
};

async function loadBridgeInfo(): Promise<void> {
  try {
    const res = await fetch("/api/media/status");
    if (res.ok) {
      const data = (await res.json()) as {
        media?: MediaState;
        bridge?: { active_source?: string; spotify?: { authenticated?: boolean } };
      };
      if (data.media) renderMedia(data.media);
      $("sourceLabel").textContent = data.bridge?.active_source ?? "local_fallback";
      if (data.bridge?.spotify?.authenticated) {
        const dRes = await fetch("/api/spotify/devices");
        if (dRes.ok) {
          const { devices } = (await dRes.json()) as {
            devices: Array<{ id: string | null; name: string; is_active: boolean }>;
          };
          deviceSelect.innerHTML = devices
            .filter((d) => d.id)
            .map(
              (d) =>
                `<option value="${d.id}" ${d.is_active ? "selected" : ""}>${d.name}</option>`
            )
            .join("");
        }
      }
    }
  } catch {}
}
