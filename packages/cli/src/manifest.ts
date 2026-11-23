export type WidgetSize = "2x1" | "3x1" | "4x1" | "6x1" | "3x2";

export interface WidgetDecl {
  id: string;
  title: string;
  entry: string;
  sizes: WidgetSize[];
  refresh_seconds?: number;
}

export interface AppEntrypoint {
  entry: string;
  runtime?: "web" | "native";
}

export interface AppManifest {
  id: string;
  name: string;
  version: string;
  icon: string;
  description?: string;
  app?: AppEntrypoint;
  widgets?: WidgetDecl[];
  permissions?: string[];
  config?: Array<{
    key: string;
    label: string;
    type: "string" | "url" | "secret" | "boolean" | "number";
    required?: boolean;
  }>;
}

const VALID_SIZES = new Set<string>(["2x1", "3x1", "4x1", "6x1", "3x2"]);
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const NIL_UUID = "00000000-0000-0000-0000-000000000000";

export function validateManifest(raw: unknown): AppManifest {
  if (!raw || typeof raw !== "object") {
    throw new Error("manifest.json must be a JSON object");
  }
  const m = raw as Partial<AppManifest>;
  if (typeof m.id !== "string" || !UUID_RE.test(m.id) || m.id === NIL_UUID) {
    throw new Error(`manifest.id must be a non-nil UUID (got ${JSON.stringify(m.id)})`);
  }
  if (typeof m.name !== "string" || m.name.trim().length === 0) {
    throw new Error("manifest.name must be a non-empty string");
  }
  if (typeof m.version !== "string" || m.version.trim().length === 0) {
    throw new Error("manifest.version must be a non-empty string");
  }
  if (typeof m.icon !== "string" || m.icon.trim().length === 0) {
    throw new Error("manifest.icon must be a non-empty string");
  }

  const widgets = m.widgets ?? [];
  if (!Array.isArray(widgets)) {
    throw new Error("manifest.widgets must be an array");
  }
  const seenIds = new Set<string>();
  for (const w of widgets) {
    if (!w || typeof w.id !== "string" || !w.id.trim()) {
      throw new Error("Every widget must have a non-empty string id");
    }
    if (seenIds.has(w.id)) {
      throw new Error(`Duplicate widget id: ${w.id}`);
    }
    seenIds.add(w.id);
    if (typeof w.entry !== "string" || !w.entry.trim()) {
      throw new Error(`Widget '${w.id}' is missing entry path`);
    }
    if (!Array.isArray(w.sizes) || w.sizes.length === 0) {
      throw new Error(`Widget '${w.id}' must declare at least one size`);
    }
    for (const s of w.sizes) {
      if (!VALID_SIZES.has(s)) {
        throw new Error(`Widget '${w.id}' has unsupported size '${s}'`);
      }
    }
  }

  if (!m.app && widgets.length === 0) {
    throw new Error("manifest must declare an `app` entry and/or at least one widget");
  }

  return m as AppManifest;
}
