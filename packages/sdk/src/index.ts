/**
 * @superbird/sdk — Client SDK for full-screen ThingOS web apps.
 *
 * Provides:
 *   - Typed WebSocket bridge to `/api/apps/<uuid>/ws` (hardware dial/button events,
 *     live media state, system status, and automatic hot-reload on `app_installed`)
 *   - Per-app persistent KV store (`/api/apps/<uuid>/kv`, with localStorage fallback)
 *   - Per-app typed settings config (`/api/apps/<uuid>/config`, with localStorage fallback)
 *   - Canonical ThingOS glass theme tokens (`THEME_TOKENS` + `applyThemeTokens`)
 */

export type HardwareButton =
  | "top1"
  | "top2"
  | "top3"
  | "top4"
  | "top5"
  | "dial_click"
  | "back";

export type PressKind = "short" | "long" | "double";

export type InputEvent =
  | { type: "button"; button: HardwareButton; kind: PressKind }
  | { type: "dial_rotate"; delta: number }
  | { type: "emergency_home" };

export interface MediaState {
  track_title: string;
  artist: string;
  album: string;
  /** Artwork as reported by the source (for Spotify, an HTTPS image URL). */
  artwork_path: string | null;
  /** Daemon-local cached copy of the artwork (used by the native shell). */
  artwork_file?: string;
  is_playing: boolean;
  position_ms: number;
  duration_ms: number;
  volume_pct: number;
}

/** How the device reaches the network. The Car Thing has no Wi-Fi radio. */
export type NetworkLink = "bt_pan" | "usb" | "wifi" | "other" | "offline";

export interface SystemStatus {
  brightness_pct: number;
  /** False while the backlight is off (auto-sleep or Sleep). */
  display_on: boolean;
  network: NetworkLink;
  bluetooth_connected: boolean;
  ram_used_mb: number;
  ram_total_mb: number;
  active_slot: string;
  active_app_id: string | null;
  app_frozen: boolean;
}

export type DaemonEvent =
  | { event: "input" } & InputEvent
  | { event: "media_updated" } & MediaState
  | { event: "system_status" } & SystemStatus
  | { event: "app_installed"; app: { id: string; version: string }; sha256: string }
  | { event: "app_uninstalled"; app_id: string }
  | { event: "toast"; message: string }
  | { event: "error"; message: string };

export const THEME_TOKENS = {
  bg: "#0a101d",
  bgElevated: "#121826",
  glass: "rgba(22, 27, 38, 0.72)",
  glassActive: "rgba(30, 41, 59, 0.88)",
  border: "rgba(255, 255, 255, 0.16)",
  borderFocused: "rgba(255, 255, 255, 0.92)",
  text: "#f8fafc",
  muted: "#94a3b8",
  accent: "#38bdf8",
  amber: "#fbbf24",
  emerald: "#34d399",
  rose: "#fb7185",
  spotify: "#1db954",
  radiusCard: "22px",
  radiusPill: "999px",
  fontSans: '-apple-system, BlinkMacSystemFont, "SF Pro Display", system-ui, sans-serif',
  fontMono: '"SF Mono", ui-monospace, Menlo, monospace',
} as const;

export type ThemeTokens = typeof THEME_TOKENS;

/** Injects `--sb-*` CSS custom properties onto `document.documentElement`. */
export function applyThemeTokens(target?: HTMLElement): void {
  const root = target ?? (typeof document !== "undefined" ? document.documentElement : undefined);
  if (!root) return;
  for (const [key, val] of Object.entries(THEME_TOKENS)) {
    const cssVar = `--sb-${key.replace(/[A-Z]/g, (m) => `-${m.toLowerCase()}`)}`;
    root.style.setProperty(cssVar, val);
  }
}

export interface SuperbirdClientOptions {
  appId: string;
  /** Override daemon origin (defaults to `location.origin`). */
  origin?: string;
  /** Reload page automatically when `app_installed` arrives for this app (default: true). */
  hotReload?: boolean;
}

export interface CastItem {
  id: string;
  url: string;
  video_id: string | null;
  kind: "youtube" | "direct_video";
  title: string;
  thumbnail_url: string | null;
  muted: boolean;
  start_sec: number;
}

export interface CastState {
  active: CastItem | null;
  queue: CastItem[];
  is_playing: boolean;
  muted: boolean;
  position_sec: number;
}

type EventMap = {
  open: void;
  close: void;
  input: InputEvent;
  dial: number;
  button: { button: HardwareButton; kind: PressKind };
  media: MediaState;
  cast: CastState;
  cast_command: { action: string; value?: number | null };
  system: SystemStatus;
  error: string;
};

type Listener<T> = (payload: T) => void;

export class SuperbirdKv {
  private readonly baseUrl: string;
  private readonly prefix: string;

  constructor(origin: string, appId: string) {
    this.baseUrl = `${origin}/api/apps/${encodeURIComponent(appId)}/kv`;
    this.prefix = `sb:kv:${appId}:`;
  }

  async get<T = unknown>(key: string, fallback?: T): Promise<T | undefined> {
    try {
      const res = await fetch(`${this.baseUrl}?key=${encodeURIComponent(key)}`);
      if (res.ok) {
        const data = (await res.json()) as { value?: T };
        return data.value !== undefined ? data.value : fallback;
      }
    } catch {}
    if (typeof localStorage !== "undefined") {
      const raw = localStorage.getItem(this.prefix + key);
      if (raw !== null) {
        try {
          return JSON.parse(raw) as T;
        } catch {}
      }
    }
    return fallback;
  }

  async set<T = unknown>(key: string, value: T): Promise<void> {
    if (typeof localStorage !== "undefined") {
      try {
        localStorage.setItem(this.prefix + key, JSON.stringify(value));
      } catch {}
    }
    try {
      await fetch(this.baseUrl, {
        method: "PUT",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ key, value }),
      });
    } catch {}
  }

  async delete(key: string): Promise<void> {
    if (typeof localStorage !== "undefined") {
      try {
        localStorage.removeItem(this.prefix + key);
      } catch {}
    }
    try {
      await fetch(`${this.baseUrl}?key=${encodeURIComponent(key)}`, { method: "DELETE" });
    } catch {}
  }
}

export class SuperbirdConfig<T extends Record<string, unknown> = Record<string, unknown>> {
  private readonly baseUrl: string;
  private readonly storageKey: string;

  constructor(origin: string, appId: string) {
    this.baseUrl = `${origin}/api/apps/${encodeURIComponent(appId)}/config`;
    this.storageKey = `sb:cfg:${appId}`;
  }

  async get(): Promise<Partial<T>> {
    try {
      const res = await fetch(this.baseUrl);
      if (res.ok) {
        const data = (await res.json()) as { config?: Partial<T> };
        if (data.config) return data.config;
      }
    } catch {}
    if (typeof localStorage !== "undefined") {
      const raw = localStorage.getItem(this.storageKey);
      if (raw) {
        try {
          return JSON.parse(raw) as Partial<T>;
        } catch {}
      }
    }
    return {};
  }

  async set(patch: Partial<T>): Promise<Partial<T>> {
    const merged = { ...(await this.get()), ...patch };
    if (typeof localStorage !== "undefined") {
      try {
        localStorage.setItem(this.storageKey, JSON.stringify(merged));
      } catch {}
    }
    try {
      const res = await fetch(this.baseUrl, {
        method: "PUT",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(merged),
      });
      if (res.ok) {
        const data = (await res.json()) as { config?: Partial<T> };
        if (data.config) return data.config;
      }
    } catch {}
    return merged;
  }
}

export class SuperbirdAppClient {
  public readonly appId: string;
  public readonly origin: string;
  public readonly kv: SuperbirdKv;
  public readonly config: SuperbirdConfig;
  public readonly theme: ThemeTokens = THEME_TOKENS;

  private ws: WebSocket | null = null;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private closed = false;
  private readonly hotReload: boolean;
  private readonly listeners = new Map<keyof EventMap, Set<Listener<unknown>>>();

  constructor(options: SuperbirdClientOptions) {
    this.appId = options.appId;
    this.origin = (
      options.origin ??
      (typeof location !== "undefined" ? location.origin : "http://127.0.0.1:8892")
    ).replace(/\/+$/, "");
    this.hotReload = options.hotReload ?? true;
    this.kv = new SuperbirdKv(this.origin, this.appId);
    this.config = new SuperbirdConfig(this.origin, this.appId);
  }

  on<K extends keyof EventMap>(event: K, fn: Listener<EventMap[K]>): () => void {
    let set = this.listeners.get(event);
    if (!set) {
      set = new Set();
      this.listeners.set(event, set);
    }
    set.add(fn as Listener<unknown>);
    return () => set!.delete(fn as Listener<unknown>);
  }

  private emit<K extends keyof EventMap>(event: K, payload: EventMap[K]): void {
    const set = this.listeners.get(event);
    if (!set) return;
    for (const fn of set) {
      fn(payload);
    }
  }

  connect(): this {
    applyThemeTokens();
    this.closed = false;
    this.openSocket();
    return this;
  }

  disconnect(): void {
    this.closed = true;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.ws?.close();
    this.ws = null;
  }

  private openSocket(): void {
    if (this.closed || typeof WebSocket === "undefined") return;
    const wsOrigin = this.origin.replace(/^http/, "ws");
    const url = `${wsOrigin}/api/apps/${encodeURIComponent(this.appId)}/ws`;

    try {
      const ws = new WebSocket(url);
      this.ws = ws;
      ws.onopen = () => this.emit("open", undefined);
      ws.onclose = () => {
        this.emit("close", undefined);
        if (!this.closed) {
          this.reconnectTimer = setTimeout(() => this.openSocket(), 2000);
        }
      };
      ws.onmessage = (ev) => this.handleMessage(String(ev.data));
    } catch {
      if (!this.closed) {
        this.reconnectTimer = setTimeout(() => this.openSocket(), 2000);
      }
    }
  }

  private handleMessage(raw: string): void {
    let msg: Record<string, unknown>;
    try {
      msg = JSON.parse(raw) as Record<string, unknown>;
    } catch {
      return;
    }
    switch (msg.event) {
      case "input": {
        const input = msg as unknown as InputEvent;
        this.emit("input", input);
        if (input.type === "dial_rotate") {
          this.emit("dial", input.delta);
        } else if (input.type === "button") {
          this.emit("button", { button: input.button, kind: input.kind });
        }
        break;
      }
      case "media_updated":
        this.emit("media", msg as unknown as MediaState);
        break;
      case "cast_updated":
        this.emit("cast", msg as unknown as CastState);
        break;
      case "cast_command":
        this.emit("cast_command", {
          action: String(msg.action ?? ""),
          value: typeof msg.value === "number" ? msg.value : null,
        });
        break;
      case "system_status":
        this.emit("system", msg as unknown as SystemStatus);
        break;
      case "app_installed":
        if (this.hotReload && typeof location !== "undefined") {
          location.reload();
        }
        break;
      case "error":
        this.emit("error", String(msg.message ?? "unknown error"));
        break;
    }
  }

  sendCommand(cmd: Record<string, unknown>): boolean {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) return false;
    this.ws.send(JSON.stringify(cmd));
    return true;
  }

  returnHome(freezeActive = true): boolean {
    return this.sendCommand({ cmd: "return_home", freeze_active: freezeActive });
  }

  mediaTogglePlay(): boolean {
    return this.sendCommand({ cmd: "media_toggle_play" });
  }

  mediaNext(): boolean {
    return this.sendCommand({ cmd: "media_next" });
  }

  mediaPrev(): boolean {
    return this.sendCommand({ cmd: "media_prev" });
  }

  setVolume(pct: number): boolean {
    return this.sendCommand({ cmd: "set_volume", pct: Math.max(0, Math.min(100, Math.round(pct))) });
  }
}

export function createSuperbirdApp(options: SuperbirdClientOptions): SuperbirdAppClient {
  return new SuperbirdAppClient(options).connect();
}
