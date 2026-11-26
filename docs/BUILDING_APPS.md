# Building Apps & Widgets for ThingOS

ThingOS supports third-party `.ctapp` bundles containing:
1. **Full-screen Web Apps** (800×480 HTML/CSS/TS executed on demand inside `app-runtime.slice` with WPE WebKit / Chromium, frozen to 0% CPU when you press Back).
2. **Native 60fps Homescreen Widgets** (lightweight JS/TS scripts executed in a 2 MiB QuickJS sandbox emitting declarative `WidgetNode` JSON trees rendered natively by Slint — zero WebView RAM cost on the homescreen).

---

## 1. Directory Layout

```text
my-app/
├── manifest.json          # Required: metadata, entrypoints, widgets, permissions
├── assets/
│   └── icon.png           # App icon
├── app/
│   ├── index.html         # Full-screen 800x480 web app entry (optional)
│   └── main.ts            # Bundled automatically by `ctapp build`
└── widgets/
    └── main.mjs           # QuickJS widget entry (optional)
```

An app must declare at least an `app` entry or one entry in `widgets` (or both).

---

## 2. `manifest.json` Schema

```json
{
  "id": "019a4f12-8b3c-7000-8000-000000000099",
  "name": "My App",
  "version": "0.1.0",
  "icon": "assets/icon.png",
  "description": "Short summary shown in ThingOS",
  "app": {
    "entry": "app/index.html",
    "runtime": "web"
  },
  "widgets": [
    {
      "id": "status-card",
      "title": "Status Card",
      "entry": "widgets/main.mjs",
      "sizes": ["2x1", "3x1", "3x2"],
      "refresh_seconds": 30
    }
  ],
  "permissions": ["kv", "media.read", "media.control"],
  "config": [
    { "key": "api_url", "label": "API URL", "type": "url", "required": true }
  ]
}
```

- `id`: Non-nil UUID (generate one with `uuidgen` or `crypto.randomUUID()`).
- `permissions`:
  - `kv`: Enables `/api/apps/<id>/kv` persistent key-value storage.
  - `media.read`: Streams `media_updated` events over the app WebSocket.
  - `media.control`: Allows `media_toggle_play`, `media_next`, `media_prev`, and `set_volume`.
  - `net.lan`, `net.proxy`, `notifications`: Declared network/notification capabilities.
- `widgets[].sizes`: Any non-empty subset of `"2x1"`, `"3x1"`, `"4x1"`, `"6x1"`, `"3x2"` on the 6×2 homescreen grid.

---

## 3. Building a Full-Screen App with `@superbird/sdk`

Import `createSuperbirdApp` from `packages/sdk/src/index.ts` (bundled automatically by `ctapp build`):

```ts
import { createSuperbirdApp } from "../../../sdk/src/index.ts";

const app = createSuperbirdApp({
  appId: "019a4f12-8b3c-7000-8000-000000000099",
});

// Rotary dial & hardware buttons
app.on("dial", (delta) => console.log("Dial tick:", delta));
app.on("button", ({ button, kind }) => {
  if (button === "dial_click" && kind === "short") {
    console.log("Dial clicked!");
  }
});

// Persistent KV store (requires "kv" permission)
await app.kv.set("counter", 42);
const count = await app.kv.get<number>("counter", 0);

// App config & returning to the homescreen (freezes app for sub-200ms resume)
const cfg = await app.config.get();
document.getElementById("homeBtn")!.onclick = () => app.returnHome(true);
```

- **Hot-reload**: `createSuperbirdApp` listens for `app_installed` and reloads automatically whenever you re-push the bundle.
- **Theme tokens**: `applyThemeTokens()` injects `--sb-bg`, `--sb-glass`, `--sb-border`, `--sb-text`, `--sb-muted`, `--sb-accent`, `--sb-amber`, `--sb-emerald`, `--sb-rose`, and `--sb-radius-card` CSS variables.

---

## 4. Building a QuickJS Homescreen Widget

Widget scripts run in a **2 MiB QuickJS sandbox** (`256 KiB` stack) and must assign `globalThis.renderWidget(state, size)` returning a declarative `WidgetNode` JSON tree (see `packages/widget-sdk/index.ts`):

```js
globalThis.renderWidget = (state, size) => ({
  type: "row",
  space_between: true,
  children: [
    {
      type: "column",
      gap: 4,
      children: [
        { type: "text", value: "MY WIDGET", style: "caption", color: "muted" },
        { type: "text", value: state.title || "Ready", style: "title", color: "primary" },
      ],
    },
    {
      type: "toggle",
      icon: "bulb",
      active: Boolean(state.on),
      action: "toggle_state",
    },
  ],
});
```

### Supported `WidgetNode` Types
- `column`: `{ type: "column", gap?: number, children: WidgetNode[] }`
- `row`: `{ type: "row", gap?: number, space_between?: boolean, children: WidgetNode[] }`
- `text`: `{ type: "text", value: string, style?: "display"|"title"|"subtitle"|"body"|"caption"|"mono", color?: "primary"|"muted"|"accent"|"amber"|"emerald"|"rose" }`
- `icon`: `{ type: "icon", name: string, color?: WidgetColor }`
- `progress`: `{ type: "progress", value: number (0..1), color?: WidgetColor }`
- `toggle`: `{ type: "toggle", icon: string, active: boolean, action: string }`
- `button`: `{ type: "button", label?: string, icon?: string, action: string }` (icon-only buttons render as a compact square)
- `artwork`: `{ type: "artwork", size?: number }`: square album art of the track currently playing (default 64 px; a placeholder tile when nothing has art). It takes no path, so widgets cannot point the shell at arbitrary files.
- `spacer`: `{ type: "spacer" }`

### Icons
Icons are bundled SVGs rendered natively and tinted with the node's color. Supported names
(`IconName` in `packages/widget-sdk/index.ts`):

`bluetooth` `bulb` `calendar` `cast` `check` `chevron-left` `clock` `close` `cloud` `cloud-sun`
`dot` `drop` `fan` `globe` `grid` `heart` `home` `lock` `mic` `minus` `move` `music` `next` `pause`
`phone` `play` `plus` `power` `prev` `rain` `refresh` `resize` `settings` `snow` `speaker` `star`
`sun` `thermometer` `unlock` `usb` `volume` `volume-off` `wifi` `wind`

Common aliases also work (`light`/`lamp` → `bulb`, `weather` → `cloud-sun`, `previous` → `prev`,
`gear` → `settings`, `mute` → `volume-off`, …). An unknown name renders its first letter.

Users can add, move, resize, and remove your widget directly on the homescreen by entering **Edit Mode** (long-press **Top Button 4**, or tap **Edit** in the top bar; long-pressing the dial starts the voice assistant).

---

## 5. Packaging, Hot-Installing & Debugging

```bash
# Build a single app into a .ctapp archive
bun run ctapp build packages/apps/my-app --out dist/my-app.ctapp

# Build & hot-install directly to a running ThingOS daemon (local or superbird.local)
bun run ctapp push packages/apps/my-app --host 127.0.0.1:8891
# or via Justfile (uses SUPERBIRD_HOST, default superbird.local):
just push-app packages/apps/my-app

# List installed apps or uninstall by UUID
bun run ctapp list --host 127.0.0.1:8891
bun run ctapp uninstall <uuid> --host 127.0.0.1:8891
```

When `POST /api/apps/install` succeeds:
1. `superbirdd` verifies the `X-Ctapp-Sha256` checksum and atomically swaps `<apps_dir>/<uuid>/`.
2. Any live homescreen widgets from that app are immediately re-rendered in QuickJS and pushed to `superbird-shell`.
3. If the app's WebView is open, it receives `app_installed` and hot-reloads.
