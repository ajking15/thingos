import { createSuperbirdApp, type CastState } from "../../../sdk/src/index.ts";

const APP_ID = "019a4f12-8b3c-7000-8000-000000000005";
const app = createSuperbirdApp({ appId: APP_ID });

const PRESETS = [
  { title: "Lofi Girl Radio", sub: "24/7 beats to relax/study", url: "https://www.youtube.com/watch?v=jfKfPfyJRdk" },
  { title: "Synthwave Radio", sub: "Chill retro visuals", url: "https://www.youtube.com/watch?v=4xDzrJKXOOY" },
  { title: "4K Scenic Drive", sub: "Ambient desk backdrop", url: "https://www.youtube.com/watch?v=LXb3EKWsInQ" },
];

let castState: CastState = { active: null, queue: [], is_playing: false, muted: false, position_sec: 0 };
let activeItemId: string | null = null;
let presetIdx = 0;
let hudTimer: ReturnType<typeof setTimeout> | null = null;

const stage = document.getElementById("stage")!;
const idle = document.getElementById("idle")!;
const ytFrame = document.getElementById("ytFrame") as HTMLIFrameElement;
const videoEl = document.getElementById("videoEl") as HTMLVideoElement;
const hud = document.getElementById("hud")!;
const hudTitle = document.getElementById("hudTitle")!;
const hudPlay = document.getElementById("hudPlay")!;
const hudMute = document.getElementById("hudMute")!;
const presetsEl = document.getElementById("presets")!;

function ytPost(func: string, args: unknown[] = []): void {
  ytFrame.contentWindow?.postMessage(JSON.stringify({ event: "command", func, args }), "*");
}

function showHud(): void {
  if (!castState.active) return;
  hud.classList.remove("hidden", "faded");
  if (hudTimer) clearTimeout(hudTimer);
  hudTimer = setTimeout(() => hud.classList.add("faded"), 3200);
}

function renderPresets(): void {
  presetsEl.innerHTML = "";
  PRESETS.forEach((p, idx) => {
    const el = document.createElement("div");
    el.className = `card ${idx === presetIdx ? "focused" : ""}`;
    el.innerHTML = `<div class="tag">YouTube</div><div class="name">${p.title}</div><div class="sub">${p.sub}</div>`;
    el.onclick = () => void castUrl(p.url, p.title);
    presetsEl.appendChild(el);
  });
}

async function castUrl(url: string, title?: string): Promise<void> {
  await fetch("/api/cast/play", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ url, title }),
  }).catch(() => {});
}

async function sendControl(action: string, value?: number): Promise<void> {
  await fetch("/api/cast/control", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ action, value }),
  }).catch(() => {});
}

function applyCastState(next: CastState): void {
  castState = next;
  if (!next.active) {
    activeItemId = null;
    ytFrame.src = "about:blank";
    videoEl.pause();
    videoEl.removeAttribute("src");
    stage.classList.add("hidden");
    hud.classList.add("hidden");
    idle.classList.remove("hidden");
    renderPresets();
    return;
  }

  idle.classList.add("hidden");
  stage.classList.remove("hidden");
  hudTitle.textContent = next.active.title;
  hudPlay.textContent = next.is_playing ? "❚❚" : "▶";
  hudMute.textContent = next.muted ? "🔇" : "🔊";

  if (next.active.id !== activeItemId) {
    activeItemId = next.active.id;
    if (next.active.kind === "youtube" && next.active.video_id) {
      videoEl.pause();
      videoEl.classList.add("hidden");
      ytFrame.classList.remove("hidden");
      const muteParam = next.muted ? "1" : "0";
      const startParam = next.active.start_sec > 0 ? `&start=${next.active.start_sec}` : "";
      ytFrame.src = `https://www.youtube-nocookie.com/embed/${next.active.video_id}?autoplay=1&enablejsapi=1&playsinline=1&rel=0&modestbranding=1&mute=${muteParam}${startParam}`;
    } else {
      ytFrame.src = "about:blank";
      ytFrame.classList.add("hidden");
      videoEl.classList.remove("hidden");
      videoEl.src = next.active.url;
      videoEl.muted = next.muted;
      if (next.active.start_sec > 0) videoEl.currentTime = next.active.start_sec;
      void videoEl.play().catch(() => {});
    }
  } else {
    if (next.active.kind === "youtube") {
      ytPost(next.is_playing ? "playVideo" : "pauseVideo");
      ytPost(next.muted ? "mute" : "unMute");
    } else {
      videoEl.muted = next.muted;
      if (next.is_playing) void videoEl.play().catch(() => {});
      else videoEl.pause();
    }
  }
  showHud();
}

videoEl.onended = () => void sendControl("next");
stage.onclick = () => showHud();
document.getElementById("homeBtn")!.onclick = () => app.returnHome(true);
hudPlay.onclick = () => void sendControl("toggle_play");
hudMute.onclick = () => void sendControl("toggle_mute");
document.getElementById("hudNext")!.onclick = () => void sendControl("next");
document.getElementById("hudStop")!.onclick = () => void sendControl("stop");

app.on("cast", applyCastState);
app.on("cast_command", ({ action, value }) => {
  if (action === "seek" && typeof value === "number" && castState.active) {
    if (castState.active.kind === "youtube") ytPost("seekTo", [value, true]);
    else videoEl.currentTime = Math.max(0, value);
    showHud();
  }
});

app.on("dial", (delta) => {
  if (!castState.active) {
    presetIdx = (presetIdx + delta + PRESETS.length) % PRESETS.length;
    renderPresets();
    return;
  }
  const nextSec = Math.max(0, castState.position_sec + delta * 10);
  castState.position_sec = nextSec;
  void sendControl("seek", nextSec);
});

app.on("button", ({ button, kind }) => {
  if (kind !== "short") return;
  if (!castState.active) {
    if (button === "dial_click") {
      const p = PRESETS[presetIdx]!;
      void castUrl(p.url, p.title);
    }
    return;
  }
  if (button === "dial_click") void sendControl("toggle_play");
  if (button === "top2") void sendControl("next");
  if (button === "top3") void sendControl("toggle_mute");
});

renderPresets();
void (async () => {
  try {
    const res = await fetch("/api/cast/status");
    if (res.ok) applyCastState((await res.json()) as CastState);
  } catch {}
})();
