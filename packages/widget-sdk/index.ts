export type WidgetSize = "2x1" | "3x1" | "4x1" | "6x1" | "3x2";
export type WidgetTextStyle = "display" | "title" | "subtitle" | "body" | "caption" | "mono";
export type WidgetColor = "primary" | "muted" | "accent" | "amber" | "emerald" | "rose";

/**
 * Icons bundled with ThingOS (crates/shell/ui/icons). Aliases such as "light",
 * "weather" or "volume-mute" are also accepted; unknown names render the first letter.
 */
export type IconName =
  | "bluetooth" | "bulb" | "calendar" | "cast" | "check" | "chevron-left" | "clock" | "close" | "cloud"
  | "cloud-sun" | "dot" | "drop" | "fan" | "globe" | "grid" | "heart" | "home" | "lock" | "mic" | "minus"
  | "move" | "music" | "next" | "pause" | "phone" | "play" | "plus" | "power" | "prev" | "rain" | "refresh"
  | "resize" | "settings" | "snow" | "speaker" | "star" | "sun" | "thermometer" | "unlock" | "usb"
  | "volume" | "volume-off" | "wifi" | "wind";

export type WidgetNode =
  | { type: "column"; gap?: number; children: WidgetNode[] }
  | { type: "row"; gap?: number; space_between?: boolean; children: WidgetNode[] }
  | { type: "text"; value: string; style?: WidgetTextStyle; color?: WidgetColor }
  | { type: "icon"; name: IconName | (string & {}); color?: WidgetColor }
  | { type: "progress"; value: number; color?: WidgetColor }
  | { type: "toggle"; icon: IconName | (string & {}); active: boolean; action: string }
  | { type: "button"; label?: string; icon?: IconName | (string & {}); action: string }
  /** Album art of the track currently playing (placeholder when none). Square, `size` px. */
  | { type: "artwork"; size?: number }
  | { type: "spacer" };

export interface WidgetDefinition<TState = Record<string, unknown>> {
  refreshSeconds?: number;
  render(state: TState, size: WidgetSize): WidgetNode;
}

export function defineWidget<TState>(def: WidgetDefinition<TState>): WidgetDefinition<TState> {
  return def;
}
