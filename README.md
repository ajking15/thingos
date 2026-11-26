# ThingOS — Phase 1 Starter Monorepo

A responsive, Apple tvOS-inspired custom Linux OS for the **Spotify Car Thing (Superbird, Amlogic S905D2, 512 MB RAM)** built on top of [`yocto-superbird`](https://github.com/JoeyEamigh/yocto-superbird).

## Architecture Highlights
- **Native 60fps GPU Shell (`crates/shell`)**: Rust + Slint 800×480 UI with dynamic QuickJS `WidgetNode` rendering, Edit Mode (move, resize, add/remove widgets), and WebSocket IPC (`/api/shell/ws`).
- **OOM-Protected System Daemon (`crates/daemon`)**: `superbirdd` runs an `axum` HTTP/WebSocket server on `:8891` (`POST /api/apps/install`, `/apps/{id}/*`, `/api/apps/{id}/ws`, `/api/shell/ws`), manages `cgroup v2` single-active-app freeze/eviction (`app-runtime.slice`), and bridges media playback via **BlueZ AVRCP** (offline iOS/Android Bluetooth) + **Spotify Web API (OAuth 2.0 PKCE)**.
- **WidgetKit-Style QuickJS Sandbox (`crates/widget-runtime`)**: Third-party `.ctapp` widgets run in 2 MiB QuickJS isolates emitting declarative JSON UI trees rendered natively at 60fps.
- **Bun `.ctapp` CLI (`packages/cli`)**: Zero-dependency bundler and deployer (`build`, `build-all`, `push`, `list`, `uninstall`) with SHA-256 verification and hot-reload.
- **Yocto OS Layer (`image/meta-thingos`)**: Pins `meta-superbird`, configures `256 MB` `lz4` `zram`, and enforces `cgroup v2` memory ceilings (`MemoryMax=240M` for on-demand webapps).

## Quick Start (macOS / Linux)
```bash
# Run Rust + Bun CLI unit tests
just test

# Run superbirdd + native 800x480 Slint shell locally
just dev

# Package all first-party .ctapp bundles into ./dist/
just build-apps

# Hot-install a .ctapp (or build & push an app directory directly)
just push-app packages/apps/home-assistant
```

**Security.** On the device superbirdd listens on every attached network (USB, the phone's hotspot), so
installing apps or OTA images, driving the shell, Bluetooth, and reading app config/KV all require
`Authorization: Bearer <admin token>`. The token is generated on first start in the state dir
(`/var/lib/thingos/admin-token`, `./data/admin-token` in host dev, mode 0600); the shell reads it there, the
CLI reads it for `localhost`, and the device owner is shown it once on the phone after first-boot setup
(use it as `ctapp push --token …` or `SUPERBIRD_ADMIN_TOKEN`). Public without a token: health, app list and
assets, OTA status, the setup page (one-time code), the Spotify OAuth browser flow, and LAN casting.
`SUPERBIRD_AUTH=off` disables auth (host dev only). Production images have no empty root password, no root
SSH and no serial autologin; use the dev image for shell access.

**Voice assistant (push-to-talk).** Long-press the dial (or tap the mic in the top bar) to talk to the
paired phone's assistant (Siri / Google Assistant) through the Car Thing's microphones; Back or a dial
click stops. It works like a car kit: superbirdd briefly becomes a Bluetooth hands-free device, sends
`AT+BVRA=1`, and streams the mic over the SCO voice link. The hands-free profile exists only during a
session, so the phone never routes phone calls to the Car Thing. The assistant's spoken replies are not
audible (the device has no speaker); commands still run and replies show on the phone. RAM: nothing
resident when idle (no PipeWire/oFono); a session costs one short-lived `arecord` and a few KB, capped at
30 s. Mic settings: `SUPERBIRD_MIC_DEVICE` (default `plughw:0,0`), `SUPERBIRD_MIC_CHANNELS` (4),
`SUPERBIRD_MIC_GAIN` (2.0). In host dev a session is simulated (press `V`).

**Live home-screen data.** The clock uses the system time zone (`SUPERBIRD_CLOCK_24H=1` for 24-hour).
Weather comes from [Open-Meteo](https://open-meteo.com) (no API key) for the city set in the Weather app's
config (set during first-boot setup, or `PUT /api/apps/<weather-id>/config {"city":"Manvel, TX","units":"F"}`
with the admin token, or `SUPERBIRD_WEATHER_CITY`);
only the city name and its coordinates leave the device. The clock card's "Next:" line is the next item
saved in the Calendar app's agenda for today.

**First-boot phone setup.** Until setup is finished (`<state dir>/onboarding.json`), the shell shows a
three-step screen: pair the phone over Bluetooth (confirm the passkey with the dial), turn on the phone's
Bluetooth tethering, then scan the QR code to open `/setup` on the phone and pick time zone and weather
city. The page is authorized by the one-time code on screen. In host dev the network is already up, so it
starts at the QR step; open the URL locally, tap "Skip setup", or set `SUPERBIRD_SKIP_ONBOARDING=1`.

**Simulating hardware input in host dev.** Start the daemon with `SUPERBIRD_DEV_INPUT=1` to enable
`POST /api/dev/input`, which forwards an `InputEvent` to the shell exactly like a real button press or
dial tick (it is disabled otherwise and never enabled on device):

```bash
curl -X POST localhost:8891/api/dev/input -H "Authorization: Bearer $(cat data/admin-token)" -H 'content-type: application/json' -d '{"type":"button","button":"back","kind":"short"}'
curl -X POST localhost:8891/api/dev/input -H "Authorization: Bearer $(cat data/admin-token)" -H 'content-type: application/json' -d '{"type":"dial_rotate","delta":1}'
```

See [docs/BUILDING_APPS.md](docs/BUILDING_APPS.md) for the full App & Widget Developer Guide (`manifest.json`, `@superbird/sdk`, QuickJS `WidgetNode` schema, and hot-reload workflow).

## Media Bridges (BlueZ AVRCP + Spotify Web API)
- **BlueZ AVRCP** activates automatically on Linux when a phone connects over Bluetooth (`org.bluez.MediaPlayer1` / `MediaTransport1`), providing offline Now Playing metadata and play/pause/skip/volume for both iPhone and Android.
- **Spotify Web API (OAuth 2.0 PKCE)**: set `SPOTIFY_CLIENT_ID` (and optionally `SPOTIFY_REDIRECT_URI`, default `http://localhost:8891/api/spotify/callback`), then open `http://localhost:8891/api/spotify/login` in a browser to authorize. Inspect status at `GET /api/media/status` and manage Connect devices via `GET /api/spotify/devices` and `POST /api/spotify/transfer`.

## Linux Hardware Drivers & Memory Watchdog
- **Raw `evdev` Input FSM** (`crates/daemon/src/input/evdev.rs`): Reads `/dev/input/event*` (override with `SUPERBIRD_EVDEV_DEVICES`) for Top Buttons 1–5, Rotary Dial ticks + click, and Back; detects short/long/double presses (long-press Dial for the voice assistant, long-press Top 4 for Edit Mode, long-press Top 5 for Sleep) and the 5-press Back/Top 5 **Emergency Home** escape chord.
- **Display & Backlight** (`crates/daemon/src/hardware/display.rs`): Smoothly ramps `/sys/class/backlight/*` brightness (`bl_power` for sleep), with auto-dim (`SUPERBIRD_DIM_SECS`, default `60`) and auto-sleep (`SUPERBIRD_SLEEP_SECS`, default `180`).
- **PSI Memory Watchdog** (`crates/daemon/src/lifecycle/psi.rs`): Polls `/proc/pressure/memory` and `/proc/meminfo` at 1 Hz; evicts a frozen `app-runtime.slice` when available RAM drops below `110 MB` (`SUPERBIRD_MEM_EVICT_MB`) or PSI stalls spike, keeping `superbirdd` and `superbird-shell` safe from the OOM killer. Inspect live telemetry at `GET /api/health`.

## On-Demand WebView Runtime & Wayland Compositor
- **Wayland Compositor** (`image/meta-thingos/recipes-thingos/superbird-runtime/files/weston.ini` + `superbird-compositor.service`): Minimal Weston kiosk-shell running on DRM/KMS + Panfrost Mali-G31 GPU at 800×480 (`DSI-1` rotated 270°) inside `thingos-shell.slice` (`OOMScoreAdjust=-600`), hosting `superbird-shell` (`OOMScoreAdjust=-500`) full-screen.
- **Single-Active-App Launcher** (`superbird-webview` + `crates/daemon/src/cgroup.rs`): Spawns WPE WebKit (`cog`, with single-process Chromium fallback) inside `app-runtime.slice` (`MemoryHigh=200M`, `MemoryMax=240M`) pointing at `superbirdd`'s loopback-only app server (`http://127.0.0.1:8892/apps/<uuid>/app/index.html`).
- **Instant Surface Switch & Freeze** (`crates/daemon/src/lifecycle/surface.rs` + `superbird-surface-ctl`): Pressing Back hides the WebView surface, returns focus to `superbird-shell`, and writes `1` to `cgroup.freeze` (0% CPU, warm sub-200 ms resume on re-launch).

## Yocto Image, A/B OTA & Hardware Bring-Up
- **BitBake Recipes** (`image/meta-thingos/`):
  - `recipes-core/superbirdd/superbirdd_git.bb` & `recipes-graphics/superbird-shell/superbird-shell_git.bb` (`EXTERNALSRC` builds directly from `crates/`).
  - `recipes-core/systemd/systemd-thingos-config.bb` (cgroup v2 slices, 256 MB `lz4` zram, A/B boot-confirm unit).
  - `recipes-core/images/thingos-prod-image.bb` (read-only `ext4` + `/bandaid` + A/B `.swu`) and `thingos-dev-image.bb` (`squashfs-lz4` + SSH + `wayvnc`).
- **In-Band A/B OTA** (`crates/daemon/src/ota/`): Static `libswupdate` FFI (`--features swupdate-ffi`) writes `.swu` payloads to the inactive slot (`root_a`/`root_b`), flips `slot_active` in U-Boot env, and arms 3-strike automatic rollback (`POST /api/ota/install`, `GET /api/ota/status`, `POST /api/ota/confirm`, `POST /api/ota/reboot`).

```bash
# 1. One-time case-sensitive Docker volume on Apple Silicon macOS
just image-setup

# 2. Build full Yocto image (uses sstate.bridgething.com mirror for fast cold builds)
just image-build

# 3. Hold Buttons 1 + 4 while plugging in USB (1b8e:c003) and flash
just flash

# 4. Iterate in seconds over USB-CDC-NCM (superbird.local) without reflashing
just push-bandaid
```
