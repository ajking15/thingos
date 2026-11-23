import { createSuperbirdApp } from "../../../sdk/src/index.ts";

const app = createSuperbirdApp({ appId: "019a4f12-8b3c-7000-8000-000000000002" });

const DAYS = [
  { name: "Mon", icon: "⛅", hi: 78, lo: 64, note: "Partly cloudy with gentle coastal breeze" },
  { name: "Tue", icon: "☀️", hi: 80, lo: 66, note: "Sunny and warm all day" },
  { name: "Wed", icon: "🌦", hi: 76, lo: 65, note: "Passing afternoon shower (35%)" },
  { name: "Thu", icon: "☀️", hi: 79, lo: 63, note: "Clear skies and low humidity" },
  { name: "Fri", icon: "⛅", hi: 77, lo: 64, note: "Mild breeze, partly sunny" },
];

let selected = 0;
const forecastEl = document.getElementById("forecast")!;
const detailEl = document.getElementById("detailText")!;

function render(): void {
  forecastEl.innerHTML = "";
  DAYS.forEach((d, idx) => {
    const el = document.createElement("div");
    el.className = `day ${idx === selected ? "focused" : ""}`;
    el.innerHTML = `
      <div class="day-name">${d.name}</div>
      <div class="day-icon">${d.icon}</div>
      <div class="day-temp">${d.hi}° / ${d.lo}°</div>
    `;
    el.onclick = () => {
      selected = idx;
      render();
    };
    forecastEl.appendChild(el);
  });
  const cur = DAYS[selected]!;
  detailEl.textContent = `${cur.name}: ${cur.note}`;
}

app.on("dial", (delta) => {
  selected = (selected + delta + DAYS.length) % DAYS.length;
  render();
});

document.getElementById("homeBtn")!.onclick = () => app.returnHome(true);

void (async () => {
  const cfg = await app.config.get();
  if (typeof cfg.city === "string" && cfg.city.trim()) {
    document.getElementById("cityName")!.textContent = cfg.city;
  }
  render();
})();
