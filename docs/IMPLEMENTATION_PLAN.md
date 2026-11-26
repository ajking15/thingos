# ThingOS Implementation Plan: from prototype to a shippable device

Status as of 2026-11-25. Based on a review of this repo, the HTML prototype
(`superbird-tvos-prototype.html`), and a live run of `superbirdd` + `superbird-shell`
on macOS. The external technical document (Google Doc) was not readable from
here, so anything it specifies that conflicts with this plan wins.

## Where things stand

**Works today (host build):** the daemon and shell build and run; the shell
connects over `/api/shell/ws`; the 6×2 widget grid, edit mode (move / resize /
add / remove), widget picker, Control Center, StandBy clock, volume HUD, page
dots and dock all render; QuickJS widgets render through the same
`WidgetNode` pipeline as built-ins; cgroup freeze/evict, PSI watchdog,
backlight control, evdev button FSM and OTA plumbing exist in the daemon.

**Not device-ready.** The biggest problems are on the image side, not the UI:

| # | Problem | Where | Impact |
|---|---|---|---|
| D1 | kas uses `distro: superbird`, so `meta-thingos/conf/distro/thingos.conf` (Panfrost Mesa, Weston DRM/kiosk) is never applied | `image/kas/thingos.yml` | GPU accel and Weston config may silently be missing |
| D2 | Prod image installs `chromium-ozone-wayland`, not `cog`/`wpewebkit`; webview falls back to single-process Chromium inside a 240 MB cap | `thingos-prod-image.bb`, `superbird-runtime.bb` | Full-screen apps will OOM or be very slow |
| D3 | Prod image does not install the `superbirdd`/`superbird-shell` packages; it copies Ubuntu-cross-compiled binaries in `ROOTFS_POSTPROCESS`, and silently skips them if missing | `thingos-prod-image.bb`, `build-image.yml` | glibc/ABI mismatch risk; an image can ship with no shell |
| D4 | Hardware keys reach the shell twice: once from `superbirdd` evdev over IPC, once from Weston/libinput as keyboard events (`1`–`4`, Enter, Esc) handled by the shell's `FocusScope` | `evdev.rs`, `main.slint` | Every button press can fire twice on device |
| D5 | **No Wi-Fi radio on the board** (see Hardware inventory), yet the daemon hardcodes `wifi_connected: true` and the Settings app asks for an SSID | `daemon/src/state.rs:592`, `packages/apps/settings` | No path to the internet is designed yet; Wi-Fi UI is misleading |
| D6 | ~~Prod image has empty root password, root SSH, serial autologin; daemon binds `0.0.0.0:8891` with no install token by default~~ **Fixed** (6.1): admin token on privileged endpoints (`claude/security`), prod image locked down (`claude/image-bringup`) | `thingos-prod-image.bb`, `superbirdd.service` | Anyone on the network/USB can install apps or get root |
| D7 | No `.swu` is produced (no sw-description / swupdate image recipe); signing is off | `image/meta-thingos` | A/B OTA path cannot be exercised |
| D8 | `yocto-superbird` pinned to `main` | `image/kas/thingos.yml` | Builds are not reproducible |
| D9 | `kernel-modules` excluded by `BAD_RECOMMENDATIONS` | `thingos-prod-image.bb` | Only matters for drivers built as modules (e.g. BT PAN/`bnep`, USB host add-ons); upstream builds the board drivers in |

D1, D3 (fail-loud part), D4 and D8, plus a broken dev image (not a `core-image`, removed
`debug-tweaks` feature, `cog`/`wpewebkit` that no layer provides), are addressed on branch
`claude/image-bringup`. That branch has not been built yet.

## Hardware inventory (from meta-superbird's `meson-g12a-superbird.dts`)

| Part | Detail | Use in ThingOS |
|---|---|---|
| Display | 480×800 MIPI DSI panel, rotated to 800×480, PWM backlight | Shell; `display.rs` backlight |
| Touch | TLSC6x capacitive controller (i2c0 @ 0x2e) | Goes through Weston to Slint `TouchArea`s |
| Buttons | `gpio-keys-polled`: Preset 1–4 (`KEY_1`–`KEY_4`), "Mute" (`KEY_M`, our Top 5), Back (`KEY_ESC`), wheel click (`KEY_ENTER`) | `superbirdd` evdev FSM only |
| Dial | `rotary-encoder` named `rotary`, `REL_HWHEEL` | `superbirdd` evdev FSM only |
| Bluetooth | BCM20703A2 on uart_A (**Bluetooth only**) | AVRCP media, phone tethering (PAN) |
| Wi-Fi | **None.** Upstream documents USB Wi-Fi dongles in USB host mode only | Not a v1 connectivity path |
| Microphones | 4 digital PDM mics | Optional voice (Phase 5) |
| Speaker | None | No local audio playback |
| Ambient light | TMD2772 (i2c2 @ 0x39) | Auto-brightness (Phase 5) |
| Accelerometer | Present | Orientation / wake-on-pickup (Phase 5) |
| MFi coprocessor | Apple auth chip (i2c3) | iAP2 with iPhones |
| USB | Gadget (CDC-NCM, `superbird.local`); host mode via `superbird-usb-role` | Dev link, onboarding, sideloading |

**UI gaps vs the prototype** (from the side-by-side screenshot):

| # | Gap | Cause / location |
|---|---|---|
| U1 | Icons render as striped "missing glyph" boxes (weather, play/pause, bulb, ☀ in the pill) | `tree_layout.rs::icon_glyph` maps to Unicode symbols; no font is bundled |
| U2 | Flat background, no wallpaper, no glass look | `main.slint` window background `#0a101d` |
| U3 | Dock shows text labels on flat tiles; no frozen-app dot; hardcoded app list | `main.slint` dock `for app_label in [...]` |
| U4 | Top bar has no Wi-Fi/BT status; shows dev RAM text | `main.slint` top bar |
| U5 | Now Playing 3×1 has no prev/next, no progress, no album art | `builtin.rs::now_playing` |
| U6 | No App Library drawer | missing |
| U7 | Control Center lacks volume slider, wallpaper, Free RAM, RAM breakdown | `main.slint` CC |
| U8 | Weather is hardcoded (72°, West Palm Beach); clock "next event" is placeholder | `builtin.rs`, state seed |

## Open decisions (need an owner answer before the phase that uses them)

1. **Technical document**: export the Google Doc to `docs/` so it can be checked against this plan. *(Blocks: final scope sign-off.)*
2. **Connectivity model** (the board has no Wi-Fi): Bluetooth PAN tethering from the paired phone for internet, USB-NCM to a computer, or both? Recommendation: BT PAN as the default, USB-NCM for setup/dev. *(Blocks: 1.6, 3.1.)* The hardware inventory above is from the device tree; still confirm touch and sensors on a real unit.
3. **Web runtime**: WPE WebKit (`cog`) or Chromium? No layer in the current build provides WPE (upstream ships `meta-chromium` with a cached cast-shell Chromium), so WPE means adding `meta-webkit` and building WebKit from source, likely beyond the 180-minute CI job. Chromium is cached but risks the 240 MB app cap. Decide after measuring Chromium RSS on device (Phase 4). *(Blocks: 1.3.)*
4. **Third-party trust model**: open sideloading with a pairing token, or signed apps only? *(Blocks: Phase 6.)*
5. **Data providers**: weather source, calendar source (ICS / CalDAV / Google), Spotify client ID ownership. *(Blocks: Phase 3.)*
6. **Wallpaper assets**: licensed images we own; do not ship Apple aerials. *(Blocks: 2.3.)*

Resolution is settled: the panel is a 480×800 DSI panel rotated 270° to
**800×480** (`weston.ini`), matching the code and prototype.

## Phase 1: Device bring-up (make the image boot to a working shell)

Goal: flash a unit, boot to the shell, every hardware control works exactly once, device gets online.

| Task | Change | Size |
|---|---|---|
| 1.1 | Set `distro: thingos` in kas (or move the Mesa/Weston `PACKAGECONFIG` lines into `local_conf_header`); pin `yocto-superbird` to a commit SHA | S |
| 1.2 | Build `superbirdd` and `superbird-shell` with the existing Yocto cargo recipes and add them to `IMAGE_INSTALL` in prod. Vendor crates (`cargo vendor` or `cargo-update-recipe-crates`) so bitbake builds offline. Remove the prebuilt-binary copy step, or make it fail loudly | M |
| 1.3 | Add `meta-webkit` to kas; install `cog` + `wpewebkit` in prod; drop `chromium-ozone-wayland` | M |
| 1.4 | Fix double input: add a udev rule tagging the gpio-keys / rotary devices `LIBINPUT_IGNORE_DEVICE=1` so Weston ignores them (daemon stays the single source), and compile the shell's keyboard shortcuts in only for host dev (`cfg(debug_assertions)` or an env flag) | S |
| 1.5 | Verify display on device: connector name (`DSI-1`), rotation, Panfrost EGL in Weston, Slint `winit-femtovg` on GL. Fallback if femtovg is slow: `winit-skia` or `linuxkms` | M |
| 1.6 | **Connectivity (no Wi-Fi):** Bluetooth PAN client to the paired phone's hotspot via BlueZ `org.bluez.Network1` (+ `bnep` and DHCP), with USB-NCM as the alternative. Replace the hardcoded `wifi_connected` with a real `network` status (`bt_pan` / `usb` / `offline`) in `SystemStatus`; remove the Wi-Fi fields from the Settings app | M |
| 1.7 | Confirm BT (BCM20703A2 firmware), `bnep`, touch and the ALS drivers are built in or installed (revisit `kernel-modules` exclusion) | S |
| 1.8 | Touch: verify TLSC6x events reach Weston and Slint `TouchArea`s on device | S |
| 1.9 | Boot-time budget: measure power-on to interactive shell; target ≤ 15 s cold | S |

**Done when:** a freshly flashed unit boots to the shell, buttons 1–5 / dial / back fire once each, the dial scrolls focus, the device gets online through the paired phone, and `GET /api/health` reports real memory numbers.

## Phase 2: Visual parity with the prototype (shell)

Goal: the device looks like the prototype render.

| Task | Change | Size |
|---|---|---|
| 2.1 | **Icon system (fixes U1).** Bundle a permissively licensed SVG icon set (e.g. Lucide, ISC) into the shell; render `Icon`/`Toggle` with `Image` + `colorize` instead of text glyphs. Keep the name → asset map in one place; document the supported names in `widget-sdk` | S |
| 2.2 | **Bundle fonts.** Ship Inter (OFL) via Slint `import "fonts/Inter.ttf"`; stop depending on system fonts (the device has almost none) | S |
| 2.3 | **Wallpaper layer.** `Image` background with crossfade between ≤ 4 wallpapers (W key / CC button / 60 s auto). No continuous Ken Burns on device; a slow drift only if the frame-time budget allows. Pause animation while asleep | M |
| 2.4 | **Glass cards.** Pre-blur each wallpaper offline (build step) and draw the blurred version clipped behind cards/dock/CC, plus translucent tint and 1 px border. Avoids live blur on Mali-G31 | M |
| 2.5 | **Dock.** Data-driven from installed apps (icon, color, name), focus lift + ring, frozen-app dot (daemon reports `frozen_app_id` in `SystemStatus`) | S |
| 2.6 | **Top bar.** Status badge + CC pill with ☀ / Wi-Fi / BT icons from `SystemStatus`; move RAM text into CC | S |
| 2.7 | **Now Playing.** 3×1 layout with album art (`MediaState.artwork_path`), prev / play-pause / next, progress. Add an `image` `WidgetNode` so third-party widgets can show art too | M |
| 2.8 | **App Library drawer.** Slide-up 5-column grid of installed apps (grabber + Back from home), dial navigable, launch via `ShellCommand::LaunchApp` | M |
| 2.9 | **Control Center parity.** Volume slider (dial scrub), Wallpaper, Free RAM (`EvictActiveApp`), Sleep, segmented RAM bar (OS / daemon / shell / app) | S |
| 2.10 | **Motion pass.** Tune focus scale/ring, spring easing, and transitions to the prototype; verify 60 fps on device | S |

**Done when:** a side-by-side capture of device and prototype matches on layout, icons, dock, top bar, CC and drawer; no missing glyphs anywhere.

**Phone setup follow-ups (3.1), needed before it works on a device:**

- ~~**Image prerequisites.**~~ Done on `claude/image-bringup`: kernel `CONFIG_BT_BNEP=y`
  and DHCP on `bnep*` added. Already provided by meta-superbird: `tzdata`, a writable time
  zone for `timedatectl` (`superbird-timezone`), BCM20703A2 bring-up (`superbird-bluetooth`),
  BlueZ network profiles, systemd networkd/resolved/timedated.
- ~~**Clock follows a time zone change live.**~~ Done: shell and daemon read the offset via
  `tzset`/`localtime_r` (chrono's `Local` misses the device's symlink layout); verified on
  Linux with the device's `/etc/localtime` chain.
- **Verify on real phones** that the phone can open the device's address on its own hotspot
  (iPhone Personal Hotspot and Android Bluetooth tethering). If not, fall back to
  `SUPERBIRD_SETUP_HOST=thingos.local` over USB.
- ~~**Spotify login can't go through the phone as-is.**~~ Done: HTTPS relay page
  (`docs/spotify-callback/index.html`). One-time owner setup: enable GitHub Pages from `/docs`,
  create a Spotify developer app with redirect URI
  `https://<you>.github.io/<repo>/spotify-callback/`, then Settings → Spotify on the device and
  enter the client ID + that URI on the phone page. To verify on real phones: the relay's
  redirect from HTTPS to the device's private `http://` address (the page also shows a button
  if a browser blocks the automatic redirect).
- ~~**Re-run setup** from the Settings app.~~ Done (`claude/setup-rerun`): Settings asks,
  the shell shows a native confirmation, and only a confirmation on the device restarts setup.
- **Web apps share one origin** (`127.0.0.1:8892`), so the daemon can't tell which app made a
  request, and one app could read another's KV/config by guessing its id. Give each app its
  own origin or a per-launch token before third-party apps ship.

**Progress (host-verified with screenshots, not yet on device):** 2.1–2.9 are implemented
(branches `claude/superbird-tvos-analysis-6e2853` and `claude/shell-visuals`). 2.10 (motion
pass on device) remains. Follow-ups found along the way:

- ~~**Remember the chosen wallpaper.**~~ Done: manual choices are saved in the homescreen
  state file (auto-rotation does not write).
- ~~**Touch should count as activity.**~~ Done: the shell watches touch/pointer events
  (Slint winit hook, `crates/shell/src/activity.rs`) and sends a throttled
  `ShellCommand::UserActivity`; a touch on a sleeping screen only wakes it. Still to confirm
  on device with the TLSC6x touchscreen.
- **Remember the chosen wallpaper** across restarts (it currently starts at
  `SUPERBIRD_WALLPAPER`, default the first built-in).
- **Glass cost on device:** each glass element draws a slice of a 200×120 frosted texture
  plus a tint, with no clipping layers; confirm frame time on the Mali-G31 (Phase 4).

## Phase 3: Live data, onboarding, first-party apps

| Task | Change | Size |
|---|---|---|
| 3.1 | **First-boot onboarding.** No keyboard and no Wi-Fi: pair the phone over Bluetooth, enable PAN tethering, then show a QR code that opens a setup page served by the daemon (reachable over the tether or USB-NCM) for timezone, location and Spotify login. **Implemented** (branch `claude/phone-setup`): onboarding screen, BlueZ pairing agent with on-screen passkey, tethering connect, one-time-code setup page (time zone, weather city/units). Not yet run on hardware; see the follow-ups below | L |
| 3.2 | ~~Weather: daemon-side fetch + cache from the chosen provider using configured location; built-in widget reads it~~ **Done** (Open-Meteo, city from the Weather app config; also feeds the Weather app's widget) | M |
| 3.3 | ~~Calendar: next-event line in the clock widget, agenda from the chosen source~~ **Done** (`claude/native-apps`): an `.ics` link (Google secret address, iCloud public calendar, Outlook) entered on the phone setup page; `calendar.rs` handles time zones, all-day, `RRULE`/`EXDATE`/moved occurrences; refreshed every 15 min | M |
| 3.4 | ~~Spotify: PKCE login via the QR flow; Now Playing from Web API when online, AVRCP when only BT is available~~ **Done** (`claude/native-apps`): Settings → Spotify shows a QR code; the phone page takes the client ID and logs in through an HTTPS relay (`docs/spotify-callback/`); Now Playing switches Spotify Connect devices. AVRCP still covers playback without a login | M |
| 3.8 | **First-party apps are native shell screens** (`claude/native-apps`): Now Playing, Weather (hourly + 7-day), Calendar (week agenda), Settings (phone, internet, brightness, wallpaper, Spotify, setup, memory, about) and Assistant are drawn by the shell (`ui/apps.slint`, `src/apps.rs`) instead of WebViews: ~no extra RAM, instant open, dial/buttons everywhere, testable on the host. The WebView runtime stays for third-party apps (Home Assistant, YouTube & Cast) | L |
| 3.5 | Home Assistant: URL + token via config; lights/climate widgets live | S |
| 3.6 | Bluetooth pairing UI (discoverable toggle exists at `/api/bluetooth/discoverable`) | S |
| 3.7 | Timezone / NTP / 12–24 h setting so the clock is correct. **Partly done:** live local clock and `SUPERBIRD_CLOCK_24H`; setting the time zone and NTP on device remain | S |

## Phase 4: Performance and memory budget (on device)

Targets to verify with real measurements, not estimates:

| Metric | Target | Slice limit today |
|---|---|---|
| Weston + shell RSS | ≤ 60 MB | `thingos-shell.slice` MemoryMax 75 M |
| `superbirdd` RSS (with N QuickJS widgets) | ≤ 32 MB | `system-daemon.slice` MemoryMax 40 M |
| Web app (WPE) RSS | ≤ 200 MB | `app-runtime.slice` MemoryMax 240 M |
| Home screen frame time | ≤ 16 ms during focus moves | |
| Back → home | ≤ 150 ms | |
| Warm app resume (thaw) | ≤ 200 ms | |
| Idle CPU on home | ≤ 5 % | |

Tasks: add a `just perf` script that collects these over SSH; run a soak test (24 h with app launches/evictions); tune slice limits; test PSI eviction under pressure.

## Phase 5: Hardware features beyond buttons

- **Backlight / auto-dim / sleep**: implemented in `display.rs`; verify sysfs path and curve on device.
- **Ambient light sensor (TMD2772)**: auto-brightness via IIO, feeding `display.rs`.
- **Accelerometer**: wake on pickup; optional orientation hints.
- **Microphones (4× PDM)**: **implemented** (`claude/voice-assistant`): long-press the dial (or
  the top-bar mic) passes the mic to the phone's Siri / Google Assistant over Bluetooth
  hands-free voice recognition, implemented in superbirdd (no PipeWire/oFono; nothing resident
  when idle). Hands-free connects only for the session so calls never route to the device.
  To verify on hardware: the mic PCM name and gain, Broadcom SCO-over-HCI routing, and
  iPhone/Android behaviour. Spoken replies are inaudible (no speaker); a narrowband (CVSD) link
  is used for now, wideband (mSBC) is a possible upgrade.
- **MFi chip**: iAP2 accessory auth for richer iPhone integration than AVRCP.
- **USB gadget**: already used for dev (NCM); reuse for onboarding (3.1) and app sideloading.

## Phase 6: Third-party platform and production hardening

| Task | Change | Size |
|---|---|---|
| 6.1 | Prod security: remove empty root password, root SSH, serial autologin from prod; require install token (paired via onboarding) or signed bundles; bind 8891 to USB/LAN policy. **Done:** generated admin token required on every privileged endpoint (install/OTA/shell/app data/Bluetooth), handed to the owner after setup; prod image has no SSH or empty root password. Open: signed `.ctapp` bundles, and LAN casting is intentionally unauthenticated | M |
| 6.2 | OTA: add a swupdate image recipe producing a signed `.swu`; enable `SWUPDATE_SIGNING`; test A/B flip + 3-strike rollback on device | L |
| 6.3 | Permissions audit: verify `kv`, `media.*`, `net.*` permissions are enforced server-side for both web apps and QuickJS widgets | M |
| 6.4 | SDK stabilization: version the manifest (`min_os_version`), freeze `WidgetNode` v1 (add `image`), publish `@superbird/sdk` + `ctapp` CLI, keep `docs/BUILDING_APPS.md` in sync | M |
| 6.5 | Developer simulator: `just dev` already runs the real shell on macOS; document it and add a mock data mode | S |
| 6.6 | Factory reset (button chord at boot) and crash-loop recovery to home | S |
| 6.7 | CI: build the Yocto prod image from recipes (1.2), fail on missing binaries, keep host `cargo test` + `bun test`, add a device smoke test checklist | M |

## Suggested order

1. Phase 1 (1.1 → 1.4 first: they unblock everything on device) in parallel with Phase 2.1 + 2.2 (icons and fonts are host-testable now).
2. Rest of Phase 2 on host, verified on device as Phase 1 lands.
3. Phase 4 measurements as soon as the image boots; feed limits back into Phase 2 (wallpaper/glass cost).
4. Phase 3, then Phase 6 before any release; Phase 5 as the inventory allows.

## First pull requests

1. `fix(shell): SVG icon set + bundled Inter font` (2.1, 2.2). Host-verifiable today.
2. `fix(image): use thingos distro, pin yocto-superbird, build shell/daemon from recipes` (1.1, 1.2).
3. `fix(input): single input path on device` (1.4).
4. `feat(image): WPE WebKit runtime in prod, drop Chromium` (1.3).
5. `feat(daemon): Bluetooth PAN connectivity + real network status` (1.6).
