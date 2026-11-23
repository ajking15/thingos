import { createSuperbirdApp } from "../../../sdk/src/index.ts";

const app = createSuperbirdApp({ appId: "019a4f12-8b3c-7000-8000-000000000003" });

interface AgendaEvent {
  time: string;
  title: string;
  location: string;
}

const DEFAULT_EVENTS: AgendaEvent[] = [
  { time: "2:00 PM", title: "Superbird OS Sync", location: "Meet · 30m" },
  { time: "4:30 PM", title: "Hardware Bring-Up", location: "Lab Bench" },
  { time: "6:00 PM", title: "Drive Home", location: "CarPlay / Bluetooth" },
];

let events = DEFAULT_EVENTS;
let selected = 0;

function updateClock(): void {
  const now = new Date();
  document.getElementById("clock")!.textContent = now.toLocaleTimeString([], {
    hour: "2-digit",
    minute: "2-digit",
  });
  document.getElementById("date")!.textContent = now.toLocaleDateString([], {
    weekday: "short",
    month: "short",
    day: "numeric",
  });
}

function render(): void {
  const list = document.getElementById("events")!;
  list.innerHTML = "";
  events.forEach((ev, idx) => {
    const el = document.createElement("div");
    el.className = `event ${idx === selected ? "focused" : ""}`;
    el.innerHTML = `
      <div>
        <div class="event-time">${ev.time}</div>
        <div class="event-title">${ev.title}</div>
      </div>
      <div class="event-loc">${ev.location}</div>
    `;
    el.onclick = () => {
      selected = idx;
      render();
    };
    list.appendChild(el);
  });
}

app.on("dial", (delta) => {
  selected = (selected + delta + events.length) % events.length;
  render();
});

document.getElementById("homeBtn")!.onclick = () => app.returnHome(true);

updateClock();
setInterval(updateClock, 15_000);
void (async () => {
  const saved = await app.kv.get<AgendaEvent[]>("events");
  if (Array.isArray(saved) && saved.length > 0) events = saved;
  render();
})();
