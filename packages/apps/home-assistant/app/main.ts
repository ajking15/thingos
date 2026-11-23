import { createSuperbirdApp } from "../../../sdk/src/index.ts";

const APP_ID = "019a4f12-8b3c-7000-8000-000000000001";
const app = createSuperbirdApp({ appId: APP_ID });

interface Room {
  id: string;
  name: string;
  on: boolean;
  brightness: number;
}

const DEFAULT_ROOMS: Room[] = [
  { id: "living", name: "Living Room", on: true, brightness: 80 },
  { id: "kitchen", name: "Kitchen", on: false, brightness: 60 },
  { id: "studio", name: "Studio Desk", on: true, brightness: 100 },
];

let rooms: Room[] = DEFAULT_ROOMS;
let focused = 0;

const grid = document.getElementById("rooms")!;
const status = document.getElementById("wsStatus")!;

function render(): void {
  grid.innerHTML = "";
  rooms.forEach((r, idx) => {
    const el = document.createElement("div");
    el.className = `card ${r.on ? "on" : ""} ${idx === focused ? "focused" : ""}`;
    el.style.outline = idx === focused ? "2px solid #fff" : "none";
    el.innerHTML = `
      <div>
        <div class="label">Lighting</div>
        <div class="room">${r.name}</div>
      </div>
      <div class="state">${r.on ? `On · ${r.brightness}%` : "Off"}</div>
    `;
    el.onclick = () => toggleRoom(idx);
    grid.appendChild(el);
  });
}

async function toggleRoom(idx: number): Promise<void> {
  const r = rooms[idx];
  if (!r) return;
  r.on = !r.on;
  render();
  await app.kv.set("rooms", rooms);
}

app.on("open", () => (status.textContent = "Connected to superbirdd"));
app.on("close", () => (status.textContent = "Reconnecting…"));
app.on("dial", (delta) => {
  focused = (focused + delta + rooms.length) % rooms.length;
  render();
});
app.on("button", ({ button, kind }) => {
  if (kind === "short" && button === "dial_click") {
    void toggleRoom(focused);
  }
});

document.getElementById("homeBtn")!.onclick = () => app.returnHome(true);

void (async () => {
  const saved = await app.kv.get<Room[]>("rooms");
  if (Array.isArray(saved) && saved.length > 0) {
    rooms = saved;
  }
  render();
})();
