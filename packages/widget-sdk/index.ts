export type WidgetSize = "2x1" | "3x1" | "4x1" | "6x1" | "3x2";
export type WidgetTextStyle = "display" | "title" | "subtitle" | "body" | "caption" | "mono";
export type WidgetColor = "primary" | "muted" | "accent" | "amber" | "emerald" | "rose";

export type WidgetNode =
  | { type: "column"; gap?: number; children: WidgetNode[] }
  | { type: "row"; gap?: number; space_between?: boolean; children: WidgetNode[] }
  | { type: "text"; value: string; style?: WidgetTextStyle; color?: WidgetColor }
  | { type: "icon"; name: string; color?: WidgetColor }
  | { type: "progress"; value: number; color?: WidgetColor }
  | { type: "toggle"; icon: string; active: boolean; action: string }
  | { type: "button"; label: string; action: string }
  | { type: "spacer" };

export interface WidgetDefinition<TState = Record<string, unknown>> {
  refreshSeconds?: number;
  render(state: TState, size: WidgetSize): WidgetNode;
}

export function defineWidget<TState>(def: WidgetDefinition<TState>): WidgetDefinition<TState> {
  return def;
}
